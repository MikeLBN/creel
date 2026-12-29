//! Small formats from devices: CramFS, Intel HEX, and disk images that leave
//! out the empty parts (Android's, and the .sparseimage of macOS).

use super::source::seek_to;
use super::tree::*;
use super::*;
use std::io::{Read, Seek, SeekFrom};

enum Run {
    At(u64),
    Fill([u8; 4]),
}

/// A disk made of runs that follow each other.
struct Runs {
    r: source::Reader,
    runs: Vec<(u64, u64, Run)>,
    len: u64,
    pos: u64,
}

impl Read for Runs {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = self.runs.partition_point(|r| r.0 <= self.pos);
        let most = buf.len() as u64;
        let end = self.runs.get(k).map_or(self.len, |r| r.0);
        let hole = |s: &Self| most.min(end.saturating_sub(s.pos)) as usize;
        let n = match k.checked_sub(1).map(|k| &self.runs[k]) {
            Some((start, len, run)) if self.pos < start + len => {
                let o = self.pos - start;
                let n = most.min(len - o) as usize;
                match run {
                    Run::At(at) => {
                        self.r.seek(SeekFrom::Start(at + o))?;
                        match self.r.read(&mut buf[..n])? {
                            0 if n > 0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                            n => n,
                        }
                    }
                    Run::Fill(b) => {
                        buf[..n].iter_mut().zip(b.iter().cycle().skip(o as usize % 4)).for_each(|(d, s)| *d = *s);
                        n
                    }
                }
            }
            _ => {
                let n = hole(self);
                buf[..n].fill(0);
                n
            }
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Runs {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = seek_to(to, self.pos, self.len)?;
        Ok(self.pos)
    }
}

pub fn android(s: &Source) -> Result<source::Reader> {
    let mut r = s.raw()?;
    let h = load(&mut r, 0, 28)?;
    let (block, total, chunks) = (h.le32(12), h.le32(16), h.le32(20));
    let (mut at, mut pos, mut runs) = (h.le16(8) as u64, 0u64, vec![]);
    if chunks > ENTRIES as u64 || h.le16(10) < 12 {
        return bad("its table is unreadable");
    }
    for _ in 0..chunks {
        let c = load(&mut r, at, 12)?;
        let (len, size, head) = (c.le32(4) * block, c.le32(8), h.le16(10) as u64);
        match c.le16(0) {
            0xCAC1 => runs.push((pos, len, Run::At(at + head))),
            0xCAC2 => runs.push((pos, len, Run::Fill(load(&mut r, at + head, 4)?.try_into().unwrap()))),
            0xCAC3 | 0xCAC4 => {}
            _ => return bad("its table is unreadable"),
        }
        pos += if c.le16(0) == 0xCAC4 { 0 } else { len };
        at += size.max(12);
    }
    Ok(Box::new(Runs { r, runs, len: total * block, pos: 0 }))
}

pub fn sparseimage(s: &Source) -> Result<source::Reader> {
    let mut r = s.raw()?;
    let h = load(&mut r, 0, 4096)?;
    let (band, len) = (h.be32(8) * 512, h.be32(16) * 512);
    let count = len.div_ceil(band.max(1));
    if band == 0 || count > 1008 {
        return Err(Error::Unsupported("sparse images of this size".into()));
    }
    let mut runs: Vec<_> = (0..count).map(|i| (h.be32(64 + i as usize * 4), 4096 + i * band)).filter(|e| e.0 > 0).map(|(b, at)| ((b - 1) * band, band.min(len.saturating_sub((b - 1) * band)), Run::At(at))).collect();
    runs.sort_by_key(|r| r.0);
    Ok(Box::new(Runs { r, runs, len, pos: 0 }))
}

struct Cram {
    r: source::Reader,
    at: Vec<Option<(u64, u64)>>,
}

const PAGE: u64 = 4096;

pub fn cramfs(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let node = |r: &mut source::Reader, at: u64| -> Result<(usize, u64, usize, u64)> {
        let d = load(r, at, 12)?;
        let (b, c) = (d.le32(4), d.le32(8));
        Ok((d.le16(0), b & 0xFF_FFFF, (c & 63) as usize * 4, (c >> 6) * 4))
    };
    let (_, size, _, at) = node(&mut r, 64)?;
    let (mut entries, mut places) = (vec![], vec![]);
    let mut stack = vec![(at, size, String::new(), 0)];
    let mut left = ENTRIES;
    while let Some((at, size, prefix, depth)) = stack.pop() {
        let mut pos = 0;
        while pos + 12 <= size {
            let (mode, len, name_len, data) = node(&mut r, at + pos)?;
            let name = load(&mut r, at + pos + 12, name_len as u64)?;
            pos += 12 + name_len as u64;
            left -= 1;
            if left == 0 || depth > 256 {
                return bad("its folders run in circles");
            }
            let path = clean_name(&format!("{prefix}{}", String::from_utf8_lossy(&name).trim_end_matches('\0')));
            let kind = mode & 0xF000;
            if path.len() == prefix.len() || !matches!(kind, 0x4000 | 0x8000 | 0xA000) {
                continue;
            }
            if kind == 0x4000 {
                stack.push((data, len, format!("{path}/"), depth + 1));
            }
            let link = if kind == 0xA000 {
                let mut t = vec![];
                unpack(&mut r, data, len, &mut |d| {
                    t.extend_from_slice(d);
                    Ok(())
                })?;
                Some(Link::Symbolic(String::from_utf8_lossy(&t).into_owned()))
            } else {
                None
            };
            entries.push(Entry { path, dir: kind == 0x4000, size: Some(if kind == 0x8000 { len } else { 0 }), method: "Deflate".into(), link, ..Default::default() });
            places.push((kind == 0x8000).then_some((data, len)));
        }
    }
    Ok(Volume::new("CramFS", entries, Cram { r, at: places }))
}

fn unpack(r: &mut source::Reader, at: u64, len: u64, out: Out) -> Result<()> {
    let n = len.div_ceil(PAGE);
    let t = load(r, at, n * 4)?;
    let mut start = at + n * 4;
    for i in 0..n {
        let end = t.le32(i as usize * 4);
        let most = (len - i * PAGE).min(PAGE);
        if end >> 30 != 0 {
            return Err(Error::Unsupported("this kind of CramFS".into()));
        }
        if end == start {
            zeros(most, out)?;
        } else {
            out(&inflate(&load(r, start, end.saturating_sub(start).min(PAGE * 2))?, most as usize, true)?)?;
        }
        start = end;
    }
    Ok(())
}

impl Files for Cram {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        self.at[i].map_or(Ok(()), |(at, len)| unpack(&mut self.r, at, len, out))
    }
}

struct Hex(Vec<Vec<u8>>);

impl Files for Hex {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        out(&self.0[i])
    }
}

/// Firmware written out as text, one line for a few bytes.
pub fn ihex(s: &Source) -> Result<Volume> {
    if s.len()? > TABLE {
        return Err(Error::NotArchive);
    }
    let text = s.head(TABLE as usize)?;
    let (mut base, mut parts) = (0u64, Vec::<(u64, Vec<u8>)>::new());
    for line in text.split(|b| *b == b'\n').map(|l| l.trim_ascii()).filter(|l| !l.is_empty()) {
        let hex = |c: &[u8]| std::str::from_utf8(c).ok().and_then(|c| u8::from_str_radix(c, 16).ok());
        let d: Option<Vec<u8>> = line.strip_prefix(b":").and_then(|l| l.chunks(2).map(hex).collect());
        let d = d.filter(|d| d.len() >= 5 && d.len() == d[0] as usize + 5 && d.iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0).ok_or(Error::NotArchive)?;
        let body = &d[4..d.len() - 1];
        match d[3] {
            0 => {
                let at = base + d.be16(1) as u64;
                match parts.last_mut() {
                    Some((a, v)) if *a + v.len() as u64 == at => v.extend_from_slice(body),
                    _ => parts.push((at, body.to_vec())),
                }
            }
            1 => break,
            2 => base = (body.be16(0) as u64) << 4,
            4 => base = (body.be16(0) as u64) << 16,
            _ => {}
        }
    }
    let entries = parts.iter().map(|(a, v)| Entry { path: format!("{a:08X}.bin"), size: Some(v.len() as u64), method: "Text".into(), ..Default::default() }).collect();
    Ok(Volume::new("Intel HEX", entries, Hex(parts.into_iter().map(|p| p.1).collect())))
}
