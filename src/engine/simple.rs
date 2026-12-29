//! Small containers with a header in front of each file: AR (also DEB), CPIO
//! and RPM.

use super::single::{Codec, finish};
use super::source::Offset;
use super::tree::Num;
use super::*;
use std::io::{Read, Seek, SeekFrom};

/// Files that lie in the archive as they are, one after the other.
pub struct Flat {
    source: Source,
    codec: Codec,
    base: u64,
    entries: Vec<Entry>,
    at: Vec<u64>,
    info: Info,
}

pub fn open_ar(source: &Source) -> Result<Box<dyn Archive>> {
    let mut r = source.reader()?;
    let end = source.len()?;
    let mut pos = 8u64;
    let (mut entries, mut at) = (vec![], vec![]);
    let mut long = vec![];
    let mut warnings = vec![];
    while pos + 60 <= end {
        r.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 60];
        r.read_exact(&mut h)?;
        let f = |a: usize, b: usize| String::from_utf8_lossy(&h[a..b]).trim().to_string();
        let size: u64 = match (f(48, 58).parse(), &h[58..]) {
            (Ok(n), b"`\n") => n,
            _ => {
                warnings.push("The archive is damaged.".into());
                break;
            }
        };
        let mut data = pos + 60;
        let mut len = size;
        pos = data + size + size % 2;
        let raw = f(0, 16);
        let name = if raw == "//" {
            r.by_ref().take(size.min(64 << 20)).read_to_end(&mut long)?;
            continue;
        } else if raw == "/" || raw == "/SYM64/" || raw.starts_with("__.SYMDEF") {
            continue;
        } else if let Some(n) = raw.strip_prefix("#1/").and_then(|n| n.parse::<u64>().ok()) {
            let mut b = vec![];
            r.by_ref().take(n.min(size).min(4096)).read_to_end(&mut b)?;
            data += n.min(size);
            len -= n.min(size);
            tarball::text(&b).trim_end_matches('\0').to_string()
        } else if let Some(o) = raw.strip_prefix('/').and_then(|n| n.parse::<usize>().ok()) {
            let t = long.get(o..).unwrap_or(b"");
            let e = t.iter().position(|&b| b == b'\n' || b == 0).unwrap_or(t.len());
            tarball::text(&t[..e]).trim_end_matches('/').to_string()
        } else {
            raw.trim_end_matches('/').to_string()
        };
        entries.push(Entry {
            path: clean_name(&name),
            size: Some(len),
            packed: Some(len),
            mtime: f(16, 28).parse().map_or(0, |t| platform::ticks_from_unix(t, 0)),
            method: "Store".into(),
            ..Default::default()
        });
        at.push(data);
    }
    let deb = entries.first().is_some_and(|e| e.path == "debian-binary");
    let info = Info { format: if deb { "DEB" } else { "AR" }.into(), warnings, ..Default::default() };
    Ok(Box::new(Flat { source: source.clone(), codec: Codec::Store, base: 0, entries, at, info }))
}

/// Reads and drops `n` bytes.
fn skip(r: &mut dyn Read, n: u64) -> Result<()> {
    let got = std::io::copy(&mut r.take(n), &mut std::io::sink())?;
    if got < n { Err(Error::Corrupt("the archive is cut off".into())) } else { Ok(()) }
}

/// Any of its forms: two in hexadecimal, one in octal, two as plain numbers.
pub fn looks_like_cpio(h: &[u8]) -> bool {
    [b"070701", b"070702", b"070707"].iter().any(|m| h.starts_with(*m)) || binary(h).is_some_and(|big| h.num(20, 2, big) > 1 && matches!(h.num(6, 2, big) >> 12, 1 | 2 | 4 | 6 | 8 | 10 | 12) && h.get(25 + h.num(20, 2, big) as usize) == Some(&0))
}

/// Whether this is a plain header, and if its numbers start with the big end.
fn binary(h: &[u8]) -> Option<bool> {
    if h.starts_with(&[0x71, 0xC7]) { Some(true) } else { h.starts_with(&[0xC7, 0x71]).then_some(false) }
}

pub fn open_cpio(source: &Source, codec: Codec, base: u64, ctx: &Ctx, format: &str) -> Result<Box<dyn Archive>> {
    let mut r = codec.decode(Box::new(Offset::new(source.raw()?, base)?))?;
    let (mut entries, mut at) = (vec![], vec![]);
    let mut pos = 0u64;
    let mut warnings = vec![];
    let mut one = || -> Result<bool> {
        ctx.check()?;
        let mut magic = [0u8; 6];
        r.read_exact(&mut magic)?;
        let new = &magic == b"070701" || &magic == b"070702";
        let plain = binary(&magic);
        if !new && plain.is_none() && &magic != b"070707" {
            return Err(Error::Corrupt("a file header is unreadable".into()));
        }
        let mut h = vec![0u8; if new { 104 } else if plain.is_some() { 20 } else { 70 }];
        r.read_exact(&mut h)?;
        let num = |a: usize, n: usize| {
            let s = std::str::from_utf8(&h[a..a + n]).unwrap_or("x");
            u64::from_str_radix(s, if new { 16 } else { 8 }).map_err(|_| Error::Corrupt("a file header is unreadable".into()))
        };
        let (mode, time, size, name_len) = if new {
            (num(8, 8)?, num(40, 8)?, num(48, 8)?, num(88, 8)?)
        } else if let Some(big) = plain {
            let n = |a| h.num(a, 2, big);
            (n(0), n(10) << 16 | n(12), n(16) << 16 | n(18), n(14))
        } else {
            (num(12, 6)?, num(42, 11)?, num(59, 11)?, num(53, 6)?)
        };
        if name_len > 64 * 1024 {
            return Err(Error::Corrupt("a file name is too long".into()));
        }
        let mut name = vec![0u8; name_len as usize];
        r.read_exact(&mut name)?;
        pos += 6 + h.len() as u64 + name_len;
        let pad = |p: u64| if new { (4 - p % 4) % 4 } else if plain.is_some() { p % 2 } else { 0 };
        skip(&mut r, pad(pos))?;
        pos += pad(pos);
        let name = tarball::text(&name);
        let name = name.trim_end_matches('\0');
        if name == "TRAILER!!!" {
            return Ok(false);
        }
        let kind = mode & 0o170000;
        let data = pos;
        let mut link = None;
        if kind == 0o120000 && size < 64 * 1024 {
            let mut t = vec![0u8; size as usize];
            r.read_exact(&mut t)?;
            link = Some(Link::Symbolic(tarball::text(&t)));
        } else {
            skip(&mut r, size)?;
        }
        pos += size;
        skip(&mut r, pad(pos))?;
        pos += pad(pos);
        let path = clean_name(name);
        if !path.is_empty() {
            entries.push(Entry {
                path,
                dir: kind == 0o040000,
                size: Some(size),
                packed: (kind != 0o040000).then_some(size),
                mtime: platform::ticks_from_unix(time as i64, 0),
                method: "Store".into(),
                link,
                ..Default::default()
            });
            at.push(data);
        }
        Ok(true)
    };
    loop {
        match one() {
            Ok(true) => {}
            Ok(false) => break,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                warnings.push(e.to_string());
                break;
            }
        }
    }
    if entries.is_empty() && !warnings.is_empty() {
        return Err(Error::Corrupt(warnings.remove(0)));
    }
    let info = Info { format: format.into(), solid: codec != Codec::Store, warnings, ..Default::default() };
    Ok(Box::new(Flat { source: source.clone(), codec, base, entries, at, info }))
}

pub fn open_rpm(source: &Source, ctx: &Ctx) -> Result<Box<dyn Archive>> {
    let mut r = source.reader()?;
    let mut pos = 96u64;
    // Two headers with an index each: the signature, padded, and the main one.
    for padded in [true, false] {
        r.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 16];
        r.read_exact(&mut h)?;
        if h[..3] != [0x8E, 0xAD, 0xE8] {
            return Err(Error::Corrupt("the package header is unreadable".into()));
        }
        let n = u32::from_be_bytes(h[8..12].try_into().unwrap()) as u64;
        let len = u32::from_be_bytes(h[12..].try_into().unwrap()) as u64;
        pos += 16 + n * 16 + len;
        if padded {
            pos = pos.next_multiple_of(8);
        }
    }
    r.seek(SeekFrom::Start(pos))?;
    let mut m = [0u8; 6];
    r.read_exact(&mut m)?;
    let codec = match &m {
        [0x1F, 0x8B, ..] => Codec::Gzip,
        b"\xFD7zXZ\0" => Codec::Xz,
        [0x28, 0xB5, 0x2F, 0xFD, ..] => Codec::Zstd,
        [b'B', b'Z', b'h', ..] => Codec::Bzip2,
        b"070701" | b"070702" => Codec::Store,
        [0x5D, ..] => Codec::Lzma,
        _ => return Err(Error::Unsupported("the way this package is compressed".into())),
    };
    open_cpio(source, codec, pos, ctx, "RPM")
}

impl Archive for Flat {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        let mut r = self.codec.decode(Box::new(Offset::new(self.source.raw()?, self.base)?))?;
        let mut pos = 0;
        for i in (0..self.entries.len()).filter(|&i| want[i]) {
            ctx.check()?;
            let e = &self.entries[i];
            let size = if e.link.is_some() || e.dir { 0 } else { e.size.unwrap_or(0) };
            ctx.name(&e.path);
            sink.begin(i)?;
            let res = (|| {
                if size == 0 {
                    return Ok(());
                }
                skip(&mut r, self.at[i] - pos)?;
                let got = tarball::pump_exact(&mut r, size, ctx, sink)?;
                pos = self.at[i] + got;
                if got != size { Err(Error::Corrupt("the archive is cut off".into())) } else { Ok(()) }
            })();
            finish(sink, i, res)?;
            ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }
}
