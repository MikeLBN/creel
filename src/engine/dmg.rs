//! Apple disk images. This turns the packed pieces into a reader for the
//! whole disk; `disk` finds the file systems on it.

use super::source::{Reader, seek_to};
use super::tree::*;
use super::*;
use std::io::{Read, Seek, SeekFrom};

struct Run {
    start: u64,
    len: u64,
    kind: u32,
    at: u64,
    packed: u64,
}

struct Dmg {
    r: Reader,
    runs: Vec<Run>,
    len: u64,
    pos: u64,
    open: Option<(usize, Vec<u8>)>,
}

pub fn base64(s: &str) -> Vec<u8> {
    let (mut v, mut acc, mut n) = (vec![], 0u32, 0);
    for c in s.bytes() {
        let d = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        acc = acc << 6 | d as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            v.push((acc >> n) as u8);
        }
    }
    v
}

pub fn reader(s: &Source, koly: &[u8]) -> Result<Reader> {
    let mut r = s.raw()?;
    let xml = load(&mut r, koly.be64(216), koly.be64(224))?;
    let xml = String::from_utf8_lossy(&xml);
    let Some(list) = xml.split("<key>blkx</key>").nth(1) else { return bad("the image's table is missing") };
    let list = list.split("</array>").next().unwrap_or_default();
    let base = koly.be64(24);
    let mut runs = vec![];
    for d in list.split("<data>").skip(1) {
        let t = base64(d.split("</data>").next().unwrap_or_default());
        if !t.is(0, b"mish") {
            return bad("the image's table is unreadable");
        }
        let (first, off) = (t.be64(8), t.be64(24));
        for e in t.cut(204, t.be32(200) as usize * 40).chunks_exact(40) {
            let (kind, n) = (e.be32(0) as u32, e.be64(16));
            // Comments and the end mark carry no data.
            if matches!(kind, 0x7FFF_FFFE | 0xFFFF_FFFF) || n == 0 {
                continue;
            }
            let start = first.wrapping_add(e.be64(8)).saturating_mul(512);
            runs.push(Run { start, len: n.saturating_mul(512), kind, at: base.wrapping_add(off).wrapping_add(e.be64(24)), packed: e.be64(32) });
        }
    }
    runs.sort_by_key(|r| r.start);
    let len = runs.last().map_or(0, |r| r.start.saturating_add(r.len));
    Ok(Box::new(Dmg { r, runs, len, pos: 0, open: None }))
}

/// Apple Data Compression, from the days of Mac OS 9.
fn adc(d: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut v: Vec<u8> = vec![];
    let mut i = 0;
    while i < d.len() && v.len() < most {
        let c = d[i] as usize;
        let (n, back) = if c & 0x80 != 0 {
            let n = (c & 0x7F) + 1;
            v.extend_from_slice(d.cut(i + 1, n));
            i += n + 1;
            continue;
        } else if c & 0x40 != 0 {
            i += 3;
            ((c & 0x3F) + 4, d.be16(i - 2))
        } else {
            i += 2;
            ((c >> 2) + 3, (c & 3) << 8 | d.u8(i - 1))
        };
        for _ in 0..n {
            let Some(&b) = v.len().checked_sub(back + 1).and_then(|p| v.get(p)) else { return bad("a piece is unreadable") };
            v.push(b);
        }
    }
    Ok(v)
}

impl Dmg {
    fn unpack(&mut self, i: usize) -> Result<Vec<u8>> {
        let run = &self.runs[i];
        if run.len > 256 << 20 {
            return bad("a piece is impossibly long");
        }
        let most = run.len as usize;
        let d = load(&mut self.r, run.at, run.packed)?;
        let mut v = vec![];
        match run.kind {
            0x8000_0004 => v = adc(&d, most)?,
            0x8000_0005 => v = inflate(&d, most, true)?,
            0x8000_0006 => {
                bzip2::read::MultiBzDecoder::new(&d[..]).take(run.len).read_to_end(&mut v)?;
            }
            0x8000_0007 => {
                lzfse_rust::decode_bytes(&d, &mut v).map_err(|e| Error::Corrupt(e.to_string()))?;
            }
            0x8000_0008 => {
                lzma_rust2::XzReader::new(&d[..], true).take(run.len).read_to_end(&mut v)?;
            }
            k => return Err(Error::Unsupported(format!("compression method {k:08X}"))),
        }
        if v.len() != most { bad("a piece has the wrong size") } else { Ok(v) }
    }
}

impl Read for Dmg {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let i = self.runs.partition_point(|r| r.start <= self.pos);
        let run = i.checked_sub(1).map(|i| &self.runs[i]).filter(|r| self.pos < r.start + r.len);
        let Some(run) = run else {
            // A gap between two pieces.
            let next = self.runs.get(i).map_or(self.len, |r| r.start);
            let n = (buf.len() as u64).min(next - self.pos) as usize;
            buf[..n].fill(0);
            self.pos += n as u64;
            return Ok(n);
        };
        let o = self.pos - run.start;
        let mut n = (buf.len() as u64).min(run.len - o) as usize;
        match run.kind {
            0 | 2 => buf[..n].fill(0),
            1 => {
                self.r.seek(SeekFrom::Start(run.at.saturating_add(o)))?;
                n = self.r.read(&mut buf[..n])?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            _ => {
                if self.open.as_ref().is_none_or(|x| x.0 != i - 1) {
                    self.open = Some((i - 1, self.unpack(i - 1)?));
                }
                buf[..n].copy_from_slice(&self.open.as_ref().unwrap().1[o as usize..][..n]);
            }
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Dmg {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = seek_to(to, self.pos, self.len)?;
        Ok(self.pos)
    }
}
