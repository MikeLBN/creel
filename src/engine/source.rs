//! Where an archive's bytes come from: a file, the pieces of a split file, or
//! memory (an archive inside another archive).

use super::{Error, Result};
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}
pub type Reader = Box<dyn ReadSeek>;

#[derive(Clone)]
pub struct Source {
    pub name: String,
    pub path: Option<PathBuf>,
    pieces: Vec<PathBuf>,
    memory: Option<Arc<[u8]>>,
}

impl Source {
    pub fn file(path: &Path) -> Result<Source> {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut pieces = vec![path.to_path_buf()];
        // name.7z.001, name.7z.002, ... are one file cut into pieces.
        if let Some(stem) = name.strip_suffix(".001") {
            for n in 2.. {
                let p = path.with_file_name(format!("{stem}.{n:03}"));
                if !p.is_file() {
                    break;
                }
                pieces.push(p);
            }
        }
        Ok(Source { name, path: Some(path.to_path_buf()), pieces, memory: None })
    }

    pub fn memory(name: &str, data: Vec<u8>) -> Source {
        Source { name: name.into(), path: None, pieces: vec![], memory: Some(data.into()) }
    }

    /// The name without the number of the first piece.
    pub fn inner_name(&self) -> String {
        self.name.strip_suffix(".001").unwrap_or(&self.name).to_string()
    }

    pub fn is_split(&self) -> bool {
        self.pieces.len() > 1 || self.name.ends_with(".001")
    }

    pub fn raw(&self) -> Result<Reader> {
        if let Some(m) = &self.memory {
            return Ok(Box::new(Cursor::new(m.clone())));
        }
        if self.pieces.len() == 1 {
            return Ok(Box::new(open_shared(&self.pieces[0])?));
        }
        Ok(Box::new(Joined::new(&self.pieces)?))
    }

    pub fn reader(&self) -> Result<BufReader<Reader>> {
        Ok(BufReader::with_capacity(256 * 1024, self.raw()?))
    }

    pub fn len(&self) -> Result<u64> {
        Ok(self.raw()?.seek(SeekFrom::End(0))?)
    }

    pub fn is_empty(&self) -> bool {
        self.len().unwrap_or(0) == 0
    }

    pub fn head(&self, n: usize) -> Result<Vec<u8>> {
        let mut v = Vec::with_capacity(n);
        self.raw()?.take(n as u64).read_to_end(&mut v)?;
        Ok(v)
    }

    /// Looks for `pat` in the first `limit` bytes.
    pub fn find(&self, pat: &[u8], limit: usize) -> Result<Option<u64>> {
        let h = self.head(limit)?;
        Ok(h.windows(pat.len()).position(|w| w == pat).map(|p| p as u64))
    }
}

/// Opens for reading while letting other programs rename or delete the file.
pub fn open_shared(path: &Path) -> Result<File> {
    File::open(path).map_err(|e| {
        Error::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display())))
    })
}

struct Joined {
    parts: Vec<(File, u64)>,
    len: u64,
    pos: u64,
}

impl Joined {
    fn new(paths: &[PathBuf]) -> Result<Joined> {
        let mut parts = vec![];
        let mut len = 0;
        for p in paths {
            let f = open_shared(p)?;
            parts.push((f, len));
            len += parts.last().unwrap().0.metadata()?.len();
        }
        Ok(Joined { parts, len, pos: 0 })
    }
}

impl Read for Joined {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let i = self.parts.partition_point(|p| p.1 <= self.pos) - 1;
        let end = self.parts.get(i + 1).map_or(self.len, |p| p.1);
        let n = buf.len().min((end - self.pos).min(usize::MAX as u64) as usize);
        let (f, start) = &mut self.parts[i];
        f.seek(SeekFrom::Start(self.pos - *start))?;
        let n = f.read(&mut buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Joined {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// A window onto part of a reader, starting at `base`.
pub struct Offset<R> {
    inner: R,
    base: u64,
}

impl<R: Seek> Offset<R> {
    pub fn new(mut inner: R, base: u64) -> io::Result<Self> {
        inner.seek(SeekFrom::Start(base))?;
        Ok(Offset { inner, base })
    }
}

impl<R: Read> Read for Offset<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for Offset<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => self.inner.seek(SeekFrom::Start(
                p.checked_add(self.base).ok_or(io::ErrorKind::InvalidInput)?,
            ))?,
            other => self.inner.seek(other)?,
        };
        p.checked_sub(self.base).ok_or(io::ErrorKind::InvalidInput.into())
    }
}
