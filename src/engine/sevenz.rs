//! 7z, through the sevenz-rust2 library.

use super::source::{Offset, Reader};
use super::*;
use sevenz_rust2 as sz;
use std::io::{BufReader, Read, Seek, SeekFrom};

/// 7z archives may ask for a dictionary of up to 4 GB. This is the limit this
/// program goes along with, in KB.
const MEMORY_KB: usize = 4 * 1024 * 1024;

pub struct SevenZ {
    pub(super) inner: sz::Archive,
    source: Source,
    offset: u64,
    password: Option<String>,
    entries: Vec<Entry>,
    info: Info,
}

pub(super) fn error(e: sz::Error, has_password: bool) -> Error {
    use sz::Error as E;
    match e {
        E::PasswordRequired => Error::Password,
        E::MaybeBadPassword(e) => match Error::from(e) {
            e @ (Error::Cancelled | Error::Password) => e,
            _ => Error::WrongPassword,
        },
        E::Io(e, _) | E::FileOpen(e, _) => match Error::from(e) {
            Error::Corrupt(_) if has_password => Error::WrongPassword,
            e => e,
        },
        E::ChecksumVerificationFailed | E::NextHeaderCrcMismatch if has_password => Error::WrongPassword,
        E::ChecksumVerificationFailed => Error::Corrupt("a checksum doesn't match".into()),
        E::NextHeaderCrcMismatch => Error::Corrupt("the archive's own list of files is damaged or cut off".into()),
        E::UnsupportedCompressionMethod(m) => Error::Unsupported(format!("compression method {m}")),
        E::MaxMemLimited { actaul_kb, .. } => {
            Error::Unsupported(format!("unpacking this needs {} MB of memory", actaul_kb / 1024))
        }
        E::Unsupported(s) => Error::Unsupported(s.into()),
        E::ExternalUnsupported => Error::Unsupported("header kept in another stream".into()),
        e => Error::Corrupt(e.to_string()),
    }
}

/// Our own errors go through the library's callback and come back out.
pub(super) fn wrap(e: Error) -> sz::Error {
    sz::Error::Io(e.into(), "".into())
}

fn method_name(b: &sz::Block) -> (String, bool) {
    let mut names = vec![];
    let mut encrypted = false;
    for c in b.ordered_coder_iter() {
        let id = c.1.encoder_method_id();
        if id == sz::EncoderMethod::ID_AES256_SHA256 {
            encrypted = true;
        }
        names.push(match sz::EncoderMethod::by_id(id) {
            Some(m) => m.name().to_string(),
            None => id.iter().map(|b| format!("{b:02X}")).collect(),
        });
    }
    names.reverse();
    (names.join(" "), encrypted)
}

pub fn open(source: &Source, password: Option<&str>, offset: u64) -> Result<Box<dyn Archive>> {
    Ok(Box::new(open_raw(source, password, offset)?))
}

pub(super) fn open_raw(source: &Source, password: Option<&str>, offset: u64) -> Result<SevenZ> {
    let pw = password.map(sz::Password::from).unwrap_or_else(sz::Password::empty);
    let mut r = Offset::new(source.reader()?, offset)?;
    let inner = sz::Archive::read_with_memory_limit(&mut r, &pw, MEMORY_KB)
        .map_err(|e| error(e, password.is_some_and(|p| !p.is_empty())))?;
    // Names are hidden when opening the same file with no password fails.
    let names_encrypted = password.is_some() && {
        r.seek(SeekFrom::Start(0))?;
        matches!(
            sz::Archive::read_with_memory_limit(&mut r, &sz::Password::empty(), MEMORY_KB),
            Err(sz::Error::PasswordRequired | sz::Error::MaybeBadPassword(_) | sz::Error::ChecksumVerificationFailed)
        )
    };
    let methods: Vec<_> = inner.blocks.iter().map(method_name).collect();
    let sizes = inner.pack_sizes();
    let firsts = inner.stream_map.block_first_pack_stream_index();
    let mut entries = vec![];
    for (i, f) in inner.files.iter().enumerate() {
        let block = inner.stream_map.file_block_index[i];
        let (method, encrypted) = block.map(|b| methods[b].clone()).unwrap_or_default();
        // A solid block has one packed size for all its files.
        let packed = match block {
            Some(b) if inner.stream_map.block_first_file_index[b] == i => {
                let end = firsts.get(b + 1).copied().unwrap_or(sizes.len());
                sizes.get(firsts[b]..end).map(|s| s.iter().sum())
            }
            Some(_) => None,
            None => Some(0),
        };
        let attrs = if f.has_windows_attributes { f.windows_attributes } else { 0 };
        // The high half holds the Unix mode when bit 15 is set.
        let symlink = attrs & 0x8000 != 0 && (attrs >> 16) & 0o170000 == 0o120000 || attrs & 0x400 != 0;
        entries.push(Entry {
            path: clean_name(&f.name),
            dir: f.is_directory,
            size: Some(f.size),
            packed: if f.is_directory { None } else { packed },
            mtime: if f.has_last_modified_date { f.last_modified_date.into() } else { 0 },
            attrs: attrs & 0xffff & !0x8000,
            crc: (f.has_crc && f.has_stream).then_some(f.crc as u32),
            encrypted,
            method,
            // The target is the entry's content, read when it is needed.
            link: symlink.then(|| Link::Symbolic(String::new())),
        });
    }
    let info = Info {
        format: "7z".into(),
        solid: inner.is_solid,
        names_encrypted,
        editable: source.path.is_some() && !source.is_split() && offset == 0,
        ..Default::default()
    };
    Ok(SevenZ { inner, source: source.clone(), offset, password: password.map(Into::into), entries, info })
}

impl SevenZ {
    pub(super) fn reader(&self) -> Result<Offset<BufReader<Reader>>> {
        Ok(Offset::new(self.source.reader()?, self.offset)?)
    }
    pub(super) fn sz_password(&self) -> sz::Password {
        self.password.as_deref().map(sz::Password::from).unwrap_or_else(sz::Password::empty)
    }
}

/// Takes the files that only have to be unpacked to get at later ones.
struct Skip;
impl Sink for Skip {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn end(&mut self, _: usize, _: Result<()>) -> Result<()> {
        Ok(())
    }
}

pub fn threads() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32).min(64)
}

impl Archive for SevenZ {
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
        let map = &self.inner.stream_map;
        // Unpacking a solid block means unpacking all of it up to the last
        // file wanted, so that is what the progress bar counts.
        let mut last = vec![None; self.inner.blocks.len()];
        for (i, _) in want.iter().enumerate().filter(|(_, w)| **w) {
            match map.file_block_index[i] {
                Some(b) => last[b] = Some(i),
                None => {
                    sink.begin(i)?;
                    sink.end(i, Ok(()))?;
                    ctx.files_done.fetch_add(1, Relaxed);
                }
            }
        }
        let mut total = 0;
        for (b, l) in last.iter().enumerate() {
            if let Some(l) = l {
                total += self.inner.files[map.block_first_file_index[b]..=*l].iter().map(|f| f.size).sum::<u64>();
            }
        }
        ctx.total.store(total, Relaxed);
        ctx.files_total.store(want.iter().filter(|w| **w).count() as u64, Relaxed);

        let has_pw = self.password.as_ref().is_some_and(|p| !p.is_empty());
        let pw = self.sz_password();
        let mut src = self.reader()?;
        for (b, l) in last.iter().enumerate() {
            let Some(l) = *l else { continue };
            let first = map.block_first_file_index[b];
            if self.entries[first..=l].iter().any(|e| e.encrypted) && !has_pw {
                return Err(Error::Password);
            }
            // The library calls back for every file from the block's first one
            // on, including empty ones in between, which were handled above.
            let mut index = first;
            let mut open = None;
            let mut proven = false;
            let encrypted = self.entries[first..=l].iter().any(|e| e.encrypted);
            let dec = sz::BlockDecoder::new_with_memory_limit(threads(), MEMORY_KB, b, &self.inner, &pw, &mut src);
            let res = dec.for_each_entries(&mut |_, r: &mut dyn Read| {
                let i = index;
                index += 1;
                if map.file_block_index[i] != Some(b) {
                    return Ok(true);
                }
                let mut skip = Skip;
                let out: &mut dyn Sink = if want[i] {
                    ctx.name(&self.entries[i].path);
                    sink.begin(i).map_err(wrap)?;
                    open = Some(i);
                    sink
                } else {
                    &mut skip
                };
                match pump(r, ctx, out) {
                    Ok(()) => proven = true,
                    // Damage in one file; what follows may still be fine. A
                    // failure of the very first file means a wrong password.
                    Err(e @ Error::Corrupt(_)) if proven || !(encrypted && has_pw) => {
                        open = None;
                        out.end(i, Err(e)).map_err(wrap)?;
                        return Ok(i < l);
                    }
                    Err(e) => return Err(wrap(e)),
                }
                open = None;
                out.end(i, Ok(())).map_err(wrap)?;
                if want[i] {
                    ctx.files_done.fetch_add(1, Relaxed);
                }
                Ok(i < l)
            });
            if let Err(e) = res {
                let e = error(e, has_pw && encrypted && !proven);
                if !matches!(e, Error::Corrupt(_) | Error::Unsupported(_)) {
                    if let Some(i) = open {
                        let _ = sink.end(i, Err(Error::Cancelled));
                    }
                    return Err(e);
                }
                let msg = e.to_string();
                if let Some(i) = open {
                    sink.end(i, Err(e))?;
                }
                // The rest of the block can't be unpacked without this part.
                for i in index..=l {
                    if want[i] && map.file_block_index[i] == Some(b) {
                        sink.begin(i)?;
                        sink.end(i, Err(Error::Corrupt(msg.clone())))?;
                    }
                }
            }
        }
        Ok(())
    }
}
