//! What the readers for file systems and packages share: a list of entries
//! and a way to unpack one of them.

use super::single::finish;
use super::*;
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Takes the unpacked data, piece by piece.
pub type Out<'a> = &'a mut dyn FnMut(&[u8]) -> Result<()>;

pub trait Files: Send {
    /// Unpacks entry number `i` of the list this came with.
    fn file(&mut self, i: usize, out: Out) -> Result<()>;
}

/// One file system or package.
pub struct Volume {
    pub format: String,
    pub label: String,
    pub entries: Vec<Entry>,
    pub files: Box<dyn Files>,
    pub warnings: Vec<String>,
}

impl Volume {
    pub fn new(format: &str, entries: Vec<Entry>, files: impl Files + 'static) -> Volume {
        Volume { format: format.into(), label: String::new(), entries, files: Box::new(files), warnings: vec![] }
    }
    pub fn solid(self, solid: bool) -> Box<dyn Archive> {
        let info = Info { format: self.format, comment: self.label, solid, warnings: self.warnings, ..Default::default() };
        Box::new(Tree { info, entries: self.entries, files: vec![(0, self.files)] })
    }
    pub fn archive(self) -> Box<dyn Archive> {
        self.solid(false)
    }
}

pub struct Tree {
    info: Info,
    entries: Vec<Entry>,
    /// The first entry of each volume.
    files: Vec<(usize, Box<dyn Files>)>,
}

impl Tree {
    /// Several volumes, each in a folder of its own.
    pub fn join(format: String, parts: Vec<(String, Volume)>) -> Tree {
        let mut t = Tree { info: Info { format, ..Default::default() }, entries: vec![], files: vec![] };
        for (name, v) in parts {
            t.entries.push(Entry { path: name.clone(), dir: true, size: Some(0), ..Default::default() });
            t.files.push((t.entries.len(), v.files));
            t.entries.extend(v.entries.into_iter().map(|mut e| {
                e.path = format!("{name}/{}", e.path);
                if let Some(Link::Hard(h)) = &mut e.link {
                    *h = format!("{name}/{h}");
                }
                e
            }));
            t.info.warnings.extend(v.warnings.into_iter().map(|w| format!("{name}: {w}")));
        }
        t
    }
    pub fn warn(&mut self, s: &str) {
        self.info.warnings.push(s.into());
    }
}

/// Damaged files can trip up a library. That must not take the program down.
pub fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(Error::Corrupt("this part makes no sense".into())))
}

impl Archive for Tree {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        for i in (0..self.entries.len()).filter(|&i| want[i]) {
            ctx.check()?;
            let e = &self.entries[i];
            ctx.name(&e.path);
            sink.begin(i)?;
            let res = if e.dir || e.link.is_some() {
                Ok(())
            } else {
                let k = self.files.partition_point(|f| f.0 <= i) - 1;
                let (first, files) = &mut self.files[k];
                let mut n = 0u64;
                let mut out = |d: &[u8]| {
                    ctx.check()?;
                    ctx.add(d.len() as u64);
                    n += d.len() as u64;
                    sink.data(d)
                };
                let r = guard(|| files.file(i - *first, &mut out));
                match (r, e.size) {
                    (Ok(()), Some(s)) if s != n => Err(Error::Corrupt("the file is cut off".into())),
                    (r, _) => r,
                }
            };
            finish(sink, i, res)?;
            ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }
}

/// Numbers out of a header. Reading past the end gives 0, so that nonsense in
/// a file can't stop the program.
pub trait Num {
    fn num(&self, at: usize, n: usize, big: bool) -> u64;
    fn u8(&self, at: usize) -> usize {
        self.num(at, 1, false) as usize
    }
    fn le16(&self, at: usize) -> usize {
        self.num(at, 2, false) as usize
    }
    fn le32(&self, at: usize) -> u64 {
        self.num(at, 4, false)
    }
    fn le64(&self, at: usize) -> u64 {
        self.num(at, 8, false)
    }
    fn be16(&self, at: usize) -> usize {
        self.num(at, 2, true) as usize
    }
    fn be32(&self, at: usize) -> u64 {
        self.num(at, 4, true)
    }
    fn be64(&self, at: usize) -> u64 {
        self.num(at, 8, true)
    }
    fn cut(&self, at: usize, n: usize) -> &[u8];
    fn is(&self, at: usize, what: &[u8]) -> bool {
        self.cut(at, what.len()) == what
    }
}

impl Num for [u8] {
    fn num(&self, at: usize, n: usize, big: bool) -> u64 {
        let c = self.cut(at, n);
        let add = |a: u64, b: &u8| a << 8 | *b as u64;
        if c.len() < n {
            0
        } else if big {
            c.iter().fold(0, add)
        } else {
            c.iter().rev().fold(0, add)
        }
    }
    /// Up to `n` bytes, fewer or none past the end.
    fn cut(&self, at: usize, n: usize) -> &[u8] {
        let end = at.saturating_add(n).min(self.len());
        self.get(at..end).unwrap_or(&[])
    }
}

pub fn utf16(b: &[u8], big: bool) -> String {
    let w: Vec<u16> = b.chunks_exact(2).map(|c| if big { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
    String::from_utf16_lossy(&w)
}

pub fn bad<T>(s: &str) -> Result<T> {
    Err(Error::Corrupt(s.into()))
}

/// More than any real table of contents needs.
pub const TABLE: u64 = 512 << 20;
pub const ENTRIES: usize = 5_000_000;

/// Reads `n` bytes at `at`; all of them have to be there.
pub fn load(r: &mut (impl Read + Seek + ?Sized), at: u64, n: u64) -> Result<Vec<u8>> {
    if n > TABLE {
        return bad("a table is far too long");
    }
    r.seek(SeekFrom::Start(at))?;
    let mut v = Vec::with_capacity((n as usize).min(1 << 20));
    r.take(n).read_to_end(&mut v)?;
    if v.len() as u64 != n { bad("the end of the file is missing") } else { Ok(v) }
}

/// Passes on `n` bytes from `at`.
pub fn copy(r: &mut (impl Read + Seek + ?Sized), at: u64, mut n: u64, out: Out) -> Result<()> {
    r.seek(SeekFrom::Start(at))?;
    let mut buf = vec![0u8; n.min(1 << 18) as usize];
    while n > 0 {
        let k = buf.len().min(n as usize);
        r.read_exact(&mut buf[..k])?;
        out(&buf[..k])?;
        n -= k as u64;
    }
    Ok(())
}

pub fn zeros(mut n: u64, out: Out) -> Result<()> {
    let z = [0u8; 65536];
    while n > 0 {
        let k = n.min(z.len() as u64);
        out(&z[..k as usize])?;
        n -= k;
    }
    Ok(())
}

/// Passes on everything a reader gives, up to `most`.
pub fn drain(r: &mut dyn Read, most: u64, out: Out) -> Result<()> {
    let mut buf = vec![0u8; 1 << 17];
    let mut r = r.take(most);
    loop {
        match r.read(&mut buf)? {
            0 => return Ok(()),
            n => out(&buf[..n])?,
        }
    }
}

/// Unpacks a small piece whose size is known beforehand.
pub fn inflate(d: &[u8], size: usize, zlib: bool) -> Result<Vec<u8>> {
    let mut v = Vec::with_capacity(size.min(1 << 24));
    if zlib {
        flate2::read::ZlibDecoder::new(d).take(size as u64).read_to_end(&mut v)?;
    } else {
        flate2::read::DeflateDecoder::new(d).take(size as u64).read_to_end(&mut v)?;
    }
    Ok(v)
}
