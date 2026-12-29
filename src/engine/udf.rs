//! UDF, the file system of DVDs, Blu-rays and Microsoft's Windows discs.

use super::tree::*;
use super::*;
use std::collections::HashSet;
use std::io::{Read, Seek};

type Ext = (u32, u64, u64); // kind, where, length

#[derive(Clone)]
enum Space {
    Plain(u64),
    /// A partition kept inside a file: pieces of (place on the disc, length).
    File(Vec<(u64, u64)>),
}

struct Udf {
    r: source::Reader,
    block: u64,
    spaces: Vec<Space>,
    at: Vec<Vec<Ext>>,
    small: Vec<Vec<u8>>,
}

struct Node {
    dir: bool,
    size: u64,
    mtime: u64,
    link: bool,
    pieces: Vec<Ext>,
    inline: Vec<u8>,
}

fn time(t: &[u8]) -> u64 {
    if t.le16(2) == 0 {
        return 0;
    }
    let zone = ((t.le16(0) as u16) << 4) as i16 >> 4;
    let zone = if zone == -2047 { 0 } else { zone as i64 };
    let secs = platform::unix_from_civil(t.le16(2) as i64, t.u8(4) as u32, t.u8(5) as u32, t.u8(6) as u32, t.u8(7) as u32, t.u8(8) as u32);
    platform::ticks_from_unix(secs - zone * 60, 0)
}

fn text(b: &[u8]) -> String {
    match b.first() {
        Some(16) => utf16(&b[1..], true),
        Some(8) => b[1..].iter().map(|c| *c as char).collect(),
        _ => String::new(),
    }
}

impl Udf {
    /// Where a block of a partition is on the disc.
    fn place(&self, space: usize, lbn: u64) -> Result<u64> {
        match self.spaces.get(space) {
            Some(Space::Plain(start)) => Ok(start + lbn * self.block),
            Some(Space::File(pieces)) => {
                let mut o = lbn * self.block;
                for (at, n) in pieces {
                    if o < *n {
                        return Ok(at + o);
                    }
                    o -= n;
                }
                bad("a place outside the disc")
            }
            None => bad("a partition that isn't there"),
        }
    }

    fn node(&mut self, space: usize, lbn: u64) -> Result<Node> {
        let at = self.place(space, lbn)?;
        let d = load(&mut self.r, at, self.block)?;
        let (ea, ad, data, mt) = match d.le16(0) {
            261 => (d.le32(168), d.le32(172), 176, 84),
            266 => (d.le32(208), d.le32(212), 216, 92),
            _ => return bad("a file's record is unreadable"),
        };
        let kind = d.u8(27);
        let mut n = Node { dir: kind == 4, link: kind == 12, size: d.le64(56), mtime: time(d.cut(mt, 12)), pieces: vec![], inline: vec![] };
        let mut ads = d.cut(data + ea as usize, ad as usize).to_vec();
        let form = d.le16(34) & 7;
        if form == 3 {
            n.inline = ads.cut(0, n.size as usize).to_vec();
            return Ok(n);
        }
        let step = if form == 0 { 8 } else { 16 };
        let (mut o, mut hops) = (0, 0);
        while o + step <= ads.len() && n.pieces.len() < 1 << 20 {
            let len = ads.le32(o);
            let (kind, len) = ((len >> 30) as u32, len & 0x3FFF_FFFF);
            let sp = if form == 0 { space } else { ads.le16(o + 8) };
            let lbn = ads.le32(o + 4);
            o += step;
            if len == 0 {
                break;
            }
            if kind == 3 {
                // The list goes on in another block.
                hops += 1;
                if hops > 10_000 {
                    return bad("a file's list of pieces never ends");
                }
                let at = self.place(sp, lbn)?;
                let b = load(&mut self.r, at, self.block)?;
                ads = b.cut(24, b.le32(20) as usize).to_vec();
                o = 0;
                continue;
            }
            // Pieces in a partition kept in a file may be split again.
            let mut left = len;
            let mut b = lbn;
            while left > 0 {
                let whole = matches!(self.spaces.get(sp), Some(Space::Plain(_)));
                let k = if whole { left } else { left.min(self.block) };
                let at = if kind == 0 { self.place(sp, b)? } else { 0 };
                n.pieces.push((kind, at, k));
                left -= k;
                b += 1;
            }
        }
        Ok(n)
    }

    fn content(&mut self, n: &Node) -> Result<Vec<u8>> {
        if !n.inline.is_empty() || n.size == 0 {
            return Ok(n.inline.clone());
        }
        let mut v = vec![];
        for &(kind, at, len) in &n.pieces {
            if kind == 0 {
                v.extend(load(&mut self.r, at, len)?);
            }
            if v.len() as u64 > TABLE {
                return bad("a folder is impossibly long");
            }
        }
        v.truncate(n.size as usize);
        Ok(v)
    }
}

pub fn open(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let len = s.len()?;
    let (mut sector, mut vds) = (0, vec![]);
    'find: for size in [2048u64, 512, 4096] {
        for at in [256 * size, len.saturating_sub(256 * size), len.saturating_sub(size)] {
            if let Ok(a) = load(&mut r, at, 512)
                && a.le16(0) == 2
                && a.le16(2) <= 3
            {
                for o in [16, 24] {
                    let mut v = load(&mut r, a.le32(o + 4) * size, a.le32(o).min(64 * size));
                    if let Ok(v) = &mut v {
                        vds = std::mem::take(v);
                        sector = size;
                        break 'find;
                    }
                }
            }
        }
    }
    if sector == 0 {
        return Err(Error::NotArchive);
    }
    let (mut parts, mut lv) = (vec![], None);
    for d in vds.chunks(sector as usize) {
        match d.le16(0) {
            5 => parts.push((d.le16(22), d.le32(188) * sector)),
            6 => lv = Some(d.to_vec()),
            8 => break,
            _ => {}
        }
    }
    let Some(lv) = lv else { return bad("the disc's description is missing") };
    let block = lv.le32(212);
    if !matches!(block, 512 | 1024 | 2048 | 4096) {
        return bad("the block size is wrong");
    }
    let start = |n: usize| parts.iter().find(|p| p.0 == n).map(|p| p.1).ok_or(Error::Corrupt("a partition is missing".into()));
    let mut u = Udf { r, block, spaces: vec![], at: vec![], small: vec![] };
    let (mut o, mut later) = (440, vec![]);
    for _ in 0..lv.le32(268).min(16) {
        let n = lv.u8(o + 1);
        if lv.u8(o) == 1 {
            u.spaces.push(Space::Plain(start(lv.le16(o + 4))?));
        } else if lv.is(o + 5, b"*UDF Metadata Partition") {
            later.push((u.spaces.len(), lv.le16(o + 38), lv.le32(o + 40), lv.le32(o + 44)));
            u.spaces.push(Space::File(vec![]));
        } else if lv.is(o + 5, b"*UDF Sparable Partition") {
            u.spaces.push(Space::Plain(start(lv.le16(o + 38))?));
        } else {
            return Err(Error::Unsupported("discs written in several sessions".into()));
        }
        o += n.max(6);
    }
    for (i, part, main, mirror) in later {
        // Its file entry is in the partition it's kept in.
        let base = Space::Plain(start(part)?);
        let old = std::mem::replace(&mut u.spaces, vec![base]);
        let n = u.node(0, main).or_else(|_| u.node(0, mirror));
        u.spaces = old;
        u.spaces[i] = Space::File(n?.pieces.iter().filter(|p| p.0 == 0).map(|p| (p.1, p.2)).collect());
    }
    let at = u.place(lv.le16(256), lv.le32(252))?;
    let fsd = load(&mut u.r, at, 512)?;
    if fsd.le16(0) != 256 {
        return bad("the disc's root folder is missing");
    }
    let mut entries: Vec<Entry> = vec![];
    let mut seen = HashSet::new();
    let mut stack = vec![((fsd.le16(408), fsd.le32(404)), String::new())];
    let mut warnings = vec![];
    while let Some((p, prefix)) = stack.pop() {
        if !seen.insert(p) {
            continue;
        }
        let d = match u.node(p.0, p.1).and_then(|n| u.content(&n)) {
            Ok(d) => d,
            Err(e) if !prefix.is_empty() => {
                warnings.push(format!("{prefix}: {e}"));
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut o = 0;
        while o + 38 <= d.len() && entries.len() < ENTRIES {
            if d.le16(o) != 257 {
                break;
            }
            let (flags, n, extra) = (d.u8(o + 18), d.u8(o + 19), d.le16(o + 36));
            let icb = (d.le16(o + 28), d.le32(o + 24));
            let name = text(d.cut(o + 38 + extra, n));
            o += (38 + extra + n).next_multiple_of(4);
            if flags & 0xC != 0 || name.is_empty() {
                continue;
            }
            let path = clean_name(&format!("{prefix}{name}"));
            let n = match u.node(icb.0, icb.1) {
                Ok(n) => n,
                Err(e) => {
                    warnings.push(format!("{path}: {e}"));
                    continue;
                }
            };
            if n.dir {
                stack.push((icb, format!("{path}/")));
            }
            let size = if n.dir || n.link { 0 } else { n.size };
            entries.push(Entry { path, dir: n.dir, size: Some(size), mtime: n.mtime, attrs: if flags & 1 != 0 { 2 } else { 0 }, method: "Store".into(), ..Default::default() });
            u.at.push(if n.dir || n.link { vec![] } else { n.pieces });
            u.small.push(if n.dir || n.link { vec![] } else { n.inline });
        }
    }
    let mut v = Volume::new("UDF", entries, u);
    v.label = text(lv.cut(84, 127)).trim_end_matches('\0').to_string();
    v.warnings = warnings;
    Ok(v)
}

impl Udf {
    fn give(&mut self, i: usize, size: u64, out: Out) -> Result<()> {
        if !self.small[i].is_empty() {
            return out(&self.small[i]);
        }
        let mut left = size;
        for &(kind, at, n) in &self.at[i] {
            let k = n.min(left);
            if kind == 0 { copy(&mut self.r, at, k, out)? } else { zeros(k, out)? }
            left -= k;
        }
        Ok(())
    }
}

impl Files for Udf {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        // The last piece is counted in bytes, so the pieces add up to the size.
        let size = self.at[i].iter().map(|p| p.2).sum();
        self.give(i, size, out)
    }
}

/// Whether the disc has UDF at all; many carry ISO 9660 beside it.
pub fn there(s: &Source) -> bool {
    let mut r = match s.raw() {
        Ok(r) => r,
        Err(_) => return false,
    };
    let mut b = [0u8; 2];
    r.seek(io::SeekFrom::Start(256 * 2048)).is_ok() && r.read_exact(&mut b).is_ok() && b == [2, 0]
}
