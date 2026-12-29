//! ZIP, through the zip library.

use super::*;
use std::io::{BufReader, Read, Seek, SeekFrom};
use zip::result::ZipError;

pub struct Zipper {
    pub(super) zip: zip::ZipArchive<BufReader<source::Reader>>,
    entries: Vec<Entry>,
    info: Info,
    password: Option<String>,
}

pub(super) fn error(e: ZipError) -> Error {
    match e {
        ZipError::Io(e) => e.into(),
        ZipError::InvalidPassword => Error::WrongPassword,
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => Error::Password,
        ZipError::UnsupportedArchive(s) => Error::Unsupported(s.into()),
        ZipError::CompressionMethodNotSupported(m) => Error::Unsupported(format!("compression method {m}")),
        e => Error::Corrupt(e.to_string()),
    }
}

const ZSTD: u16 = 93;

fn method(id: u16) -> String {
    match id {
        0 => "Store",
        6 => "Implode",
        8 => "Deflate",
        9 => "Deflate64",
        12 => "BZip2",
        14 => "LZMA",
        ZSTD => "Zstandard",
        95 => "XZ",
        98 => "PPMd",
        n => return format!("Method {n}"),
    }
    .into()
}

/// What this program needs from the raw directory record, which the library
/// doesn't hand out: whether the name is marked as Unicode, and exact times.
struct Extra {
    mtime: u64,
    unicode_name: Option<String>,
    method: Option<u16>,
    aes: Option<u8>,
}

fn parse_extra(raw_name: &[u8], extra: &[u8]) -> Extra {
    let mut out = Extra { mtime: 0, unicode_name: None, method: None, aes: None };
    let mut e = extra;
    while e.len() >= 4 {
        let id = u16::from_le_bytes([e[0], e[1]]);
        let n = u16::from_le_bytes([e[2], e[3]]) as usize;
        let Some(d) = e.get(4..4 + n) else { break };
        match id {
            // NTFS times, exact to 100 ns.
            0x000A if n >= 32 && d[4..8] == [1, 0, 24, 0] => {
                out.mtime = u64::from_le_bytes(d[8..16].try_into().unwrap());
            }
            0x5455 if n >= 5 && d[0] & 1 != 0 && out.mtime == 0 => {
                let t = i32::from_le_bytes(d[1..5].try_into().unwrap());
                out.mtime = platform::ticks_from_unix(t as i64, 0);
            }
            0x7075 if n > 5 && d[1..5] == crc32fast::hash(raw_name).to_le_bytes() => {
                out.unicode_name = String::from_utf8(d[5..].to_vec()).ok();
            }
            0x9901 if n >= 7 => {
                out.aes = Some(d[4]);
                out.method = Some(u16::from_le_bytes([d[5], d[6]]));
            }
            _ => {}
        }
        e = &e[4 + n..];
    }
    out
}

pub fn open(source: &Source, password: Option<&str>) -> Result<Box<dyn Archive>> {
    Ok(Box::new(open_raw(source, password)?))
}

pub(super) fn open_raw(source: &Source, password: Option<&str>) -> Result<Zipper> {
    let mut zip = zip::ZipArchive::new(source.reader()?).map_err(error)?;
    let mut entries = Vec::with_capacity(zip.len());
    let mut raw = source.reader()?;
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i).map_err(error)?;
        // The 46-byte central record, for the fields the library keeps to itself.
        let mut rec = [0u8; 46];
        let at = zip_base_offset(&f);
        let mut extra = vec![];
        let ok = raw.seek(SeekFrom::Start(at)).is_ok() && raw.read_exact(&mut rec).is_ok() && rec[..4] == *b"PK\x01\x02";
        let word = |o: usize| u16::from_le_bytes([rec[o], rec[o + 1]]);
        if ok {
            raw.seek_relative(word(28) as i64)?;
            extra.resize(word(30) as usize, 0);
            if raw.read_exact(&mut extra).is_err() {
                extra.clear();
            }
        }
        let flags = if ok { word(8) } else { 0x800 };
        let x = parse_extra(f.name_raw(), &extra);
        let name = f.name_raw();
        let path = match x.unicode_name {
            Some(n) => n,
            None if flags & 0x800 != 0 || name.is_ascii() => String::from_utf8_lossy(name).into_owned(),
            // Unmarked but valid UTF-8 is far more likely to be UTF-8, as
            // written by Linux and macOS tools.
            None => match std::str::from_utf8(name) {
                Ok(s) => s.to_string(),
                Err(_) => platform::decode_oem(name),
            },
        };
        let dir = f.is_dir() || path.ends_with(['/', '\\']);
        let mtime = if x.mtime != 0 {
            x.mtime
        } else if ok {
            platform::ticks_from_dos(word(14), word(12))
        } else {
            0
        };
        let ext_attr = f.external_attributes();
        let id = x.method.unwrap_or(if ok { word(10) } else { 0xffff });
        let mut m = method(id);
        if let Some(a) = x.aes {
            m = format!("AES-{} {m}", 64 + a as u32 * 64);
        } else if f.encrypted() {
            m = format!("ZipCrypto {m}");
        }
        entries.push(Entry {
            path: clean_name(&path),
            dir,
            size: Some(f.size()),
            packed: (!dir).then_some(f.compressed_size()),
            mtime,
            attrs: ext_attr & 0x3f,
            // AES entries of the newer kind store 0 instead of a checksum.
            crc: (!dir && !(x.aes.is_some() && f.crc32() == 0)).then_some(f.crc32()),
            encrypted: f.encrypted(),
            method: m,
            link: f.is_symlink().then(|| Link::Symbolic(String::new())),
        });
    }
    let comment = match std::str::from_utf8(zip.comment()) {
        Ok(s) => s.to_string(),
        Err(_) => platform::decode_oem(zip.comment()),
    };
    let info = Info {
        format: "ZIP".into(),
        comment,
        editable: source.path.is_some() && !source.is_split() && zip.offset() == 0,
        ..Default::default()
    };
    Ok(Zipper { zip, entries, info, password: password.map(Into::into) })
}

fn zip_base_offset<R: Read>(f: &zip::read::ZipFile<'_, R>) -> u64 {
    f.central_header_start()
}

impl Archive for Zipper {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn set_password(&mut self, p: &str) {
        self.password = Some(p.into());
    }
    fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        let pw = self.password.clone().filter(|p| !p.is_empty());
        let mut proven = false;
        for i in (0..self.entries.len()).filter(|&i| want[i]) {
            ctx.check()?;
            let e = &self.entries[i];
            if e.encrypted && pw.is_none() {
                return Err(Error::Password);
            }
            ctx.name(&e.path);
            sink.begin(i)?;
            let res = (|| {
                if e.dir {
                    return Ok(());
                }
                if e.method == "Zstandard" {
                    let size = e.size.unwrap_or(0);
                    let want_crc = e.crc.unwrap_or(0);
                    let f = self.zip.by_index_raw(i).map_err(error)?;
                    let d = ruzstd::decoding::StreamingDecoder::new(f)
                        .map_err(|e| Error::Corrupt(e.to_string()))?;
                    let mut d = CrcReader::new(d.take(size + 1));
                    pump(&mut d, ctx, sink)?;
                    return d.verify(size, want_crc);
                }
                let mut f = match &pw {
                    Some(p) if e.encrypted => self.zip.by_index_decrypt(i, p.as_bytes()),
                    _ => self.zip.by_index(i),
                }
                .map_err(error)?;
                pump(&mut f, ctx, sink)
            })();
            let res = match res {
                // Old ZIP encryption checks one byte of the password, so a
                // wrong one gets through one time in 256 and fails later.
                Err(Error::Corrupt(_)) if e.encrypted && !proven && e.method.starts_with("ZipCrypto") => {
                    Err(Error::WrongPassword)
                }
                r => r,
            };
            match res {
                Err(e @ (Error::Cancelled | Error::WrongPassword | Error::Password)) => {
                    let _ = sink.end(i, Err(Error::Cancelled));
                    return Err(e);
                }
                // The sink's own failures, such as a full disk, end the run.
                Err(e @ (Error::Io(_) | Error::Other(_))) => {
                    let _ = sink.end(i, Err(Error::Cancelled));
                    return Err(e);
                }
                r => {
                    proven |= e.encrypted && r.is_ok();
                    sink.end(i, r)?;
                }
            }
            ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }
}

/// Counts and checksums what goes through it.
pub(super) struct CrcReader<R> {
    inner: R,
    crc: crc32fast::Hasher,
    n: u64,
}

impl<R: Read> CrcReader<R> {
    pub fn new(inner: R) -> Self {
        CrcReader { inner, crc: crc32fast::Hasher::new(), n: 0 }
    }
    pub fn verify(self, size: u64, crc: u32) -> Result<()> {
        if self.n != size {
            return Err(Error::Corrupt("the file's size doesn't match".into()));
        }
        if self.crc.finalize() != crc {
            return Err(Error::Corrupt("a checksum doesn't match".into()));
        }
        Ok(())
    }
}

impl<R: Read> Read for CrcReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.crc.update(&buf[..n]);
        self.n += n as u64;
        Ok(n)
    }
}
