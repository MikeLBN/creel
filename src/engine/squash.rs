//! SquashFS 4, as in Linux live discs, snaps and router firmware.

use super::tree::*;
use super::*;
use std::collections::{HashMap, HashSet};
use std::io::Read;

struct Node {
    start: u64,
    size: u64,
    fragment: (u64, usize),
    blocks: Vec<u32>,
}

struct Squash {
    r: source::Reader,
    method: usize,
    block: u64,
    fragments: Vec<(u64, u32)>,
    nodes: Vec<Option<Node>>,
    last: Option<(u64, Vec<u8>)>,
}

const METHODS: [&str; 7] = ["Store", "Deflate", "LZMA", "LZO", "XZ", "LZ4", "Zstandard"];

fn unpack(method: usize, d: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut v = Vec::with_capacity(most.min(1 << 20));
    match method {
        1 => return inflate(d, most, true),
        2 => {
            lzma_rust2::LzmaReader::new_mem_limit(d, 1 << 20, None).map_err(Error::from)?.take(most as u64).read_to_end(&mut v)?;
        }
        4 => {
            lzma_rust2::XzReader::new(d, false).take(most as u64).read_to_end(&mut v)?;
        }
        5 => return lz4_flex::block::decompress(d, most).map_err(|e| Error::Corrupt(e.to_string())),
        6 => {
            let r = ruzstd::decoding::StreamingDecoder::new(d).map_err(|e| Error::Corrupt(e.to_string()))?;
            r.take(most as u64).read_to_end(&mut v)?;
        }
        _ => return lzo(d, most),
    }
    Ok(v)
}

/// LZO1X, as in the Linux kernel.
fn lzo(d: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut v: Vec<u8> = Vec::with_capacity(most.min(1 << 20));
    let mut i = 0;
    // How many bytes were copied as they are just before: 1 to 3, or 4 for more.
    let mut before = 0;
    let long = |i: &mut usize, base: usize| {
        let mut n = base;
        while d.is(*i, &[0]) {
            n += 255;
            *i += 1;
        }
        *i += 1;
        n + d.u8(*i - 1)
    };
    if d.u8(0) > 17 {
        let n = d.u8(0) - 17;
        v.extend_from_slice(d.cut(1, n));
        i = 1 + n;
        before = n.min(4);
    }
    while i < d.len() && v.len() <= most {
        let t = d.u8(i);
        i += 1;
        let (n, back, tail);
        if t < 16 && before == 0 {
            let n = 3 + if t == 0 { long(&mut i, 15) } else { t };
            v.extend_from_slice(d.cut(i, n));
            i += n;
            before = 4;
            continue;
        } else if t < 16 {
            let far = (t >> 2) + (d.u8(i) << 2) + 1;
            (n, back, tail) = if before == 4 { (3, far + 2048, t & 3) } else { (2, far, t & 3) };
            i += 1;
        } else if t >= 64 {
            (n, back, tail) = ((t >> 5) + 1, (t >> 2 & 7) + (d.u8(i) << 3) + 1, t & 3);
            i += 1;
        } else {
            let mask = if t >= 32 { 31 } else { 7 };
            n = 2 + if t & mask == 0 { long(&mut i, mask) } else { t & mask };
            let w = d.le16(i);
            i += 2;
            let far = if t >= 32 { 1 } else { ((t & 8) << 11) + 16384 };
            if far == 16384 && w >> 2 == 0 {
                break;
            }
            (back, tail) = ((w >> 2) + far, w & 3);
        }
        for _ in 0..n {
            let Some(&b) = v.len().checked_sub(back).and_then(|p| v.get(p)) else { return bad("a piece is unreadable") };
            v.push(b);
        }
        v.extend_from_slice(d.cut(i, tail));
        i += tail;
        before = tail;
    }
    if v.len() > most { bad("a piece has the wrong size") } else { Ok(v) }
}

/// The tables are kept in packed blocks of 8 KB. A place in them is the block
/// and the offset inside it once unpacked.
struct Meta<'a> {
    r: &'a mut source::Reader,
    method: usize,
    base: u64,
    seen: HashMap<u64, (Vec<u8>, u64)>,
}

impl Meta<'_> {
    fn block(&mut self, at: u64) -> Result<&(Vec<u8>, u64)> {
        if !self.seen.contains_key(&at) {
            let h = load(self.r, self.base.saturating_add(at), 2)?.le16(0);
            let n = (h & 0x7FFF) as u64;
            let d = load(self.r, self.base + at + 2, n)?;
            let d = if h & 0x8000 != 0 { d } else { unpack(self.method, &d, 8192)? };
            self.seen.insert(at, (d, at + 2 + n));
        }
        Ok(&self.seen[&at])
    }
    fn read(&mut self, at: &mut (u64, usize), n: usize) -> Result<Vec<u8>> {
        let mut v = Vec::with_capacity(n.min(1 << 16));
        while v.len() < n {
            let (d, next) = self.block(at.0)?;
            let c = d.cut(at.1, n - v.len());
            if c.is_empty() && at.1 < d.len().max(1) {
                return bad("a table is cut off");
            }
            v.extend_from_slice(c);
            at.1 += c.len();
            if at.1 >= d.len() {
                *at = (*next, 0);
            }
        }
        Ok(v)
    }
}

pub fn open(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let h = load(&mut r, 0, 96)?;
    let (method, block, count) = (h.le16(20), h.le32(12), h.le32(16));
    if h.le16(28) != 4 {
        return Err(Error::Unsupported("SquashFS older than version 4".into()));
    }
    if !(1..=6).contains(&method) || !(4096..=1 << 20).contains(&block) {
        return bad("the header is wrong");
    }
    let mut fragments = vec![];
    if count > 0 && h.le64(80) != u64::MAX {
        let index = load(&mut r, h.le64(80), count.div_ceil(512) * 8)?;
        let mut m = Meta { r: &mut r, method, base: 0, seen: HashMap::new() };
        for i in 0..index.len() / 8 {
            let n = (count as usize - i * 512).min(512);
            let t = m.read(&mut (index.le64(i * 8), 0), n * 16)?;
            fragments.extend(t.chunks_exact(16).map(|e| (e.le64(0), e.le32(8) as u32)));
        }
    }
    let (inodes, dirs) = (h.le64(64), h.le64(72));
    let (mut entries, mut nodes): (Vec<Entry>, Vec<Option<Node>>) = (vec![], vec![]);
    let mut seen = HashSet::new();
    let root = h.le64(32);
    let mut im = Meta { r: &mut r, method, base: inodes, seen: HashMap::new() };
    // Folder nodes to list: where the node is, and the path so far.
    let mut stack = vec![((root >> 16, (root & 0xFFFF) as usize), String::new())];
    while let Some((mut p, prefix)) = stack.pop() {
        if !seen.insert(p) {
            continue;
        }
        let k = im.read(&mut p, 16)?;
        let (start, size, off) = match k.le16(0) {
            1 => {
                let d = im.read(&mut p, 16)?;
                (d.le32(0), d.le16(8) as u64, d.le16(10))
            }
            8 => {
                let d = im.read(&mut p, 24)?;
                (d.le32(8), d.le32(4), d.le16(18))
            }
            _ => return bad("a folder is unreadable"),
        };
        // An empty folder has a size of 3.
        if size <= 3 {
            continue;
        }
        let mut dm = Meta { r: &mut *im.r, method, base: dirs, seen: HashMap::new() };
        let d = dm.read(&mut (start, off), (size - 3) as usize)?;
        let mut o = 0;
        while o + 12 <= d.len() {
            let (n, node_block) = (d.le32(o) as usize + 1, d.le32(o + 4));
            o += 12;
            for _ in 0..n.min(256) {
                if o + 8 > d.len() || entries.len() > ENTRIES {
                    break;
                }
                let len = d.le16(o + 6) + 1;
                let name = String::from_utf8_lossy(d.cut(o + 8, len)).into_owned();
                let mut p = (node_block, d.le16(o));
                o += 8 + len;
                let place = p;
                let k = im.read(&mut p, 16)?;
                let path = clean_name(&format!("{prefix}{name}"));
                let kind = k.le16(0);
                let mut e = Entry { path, size: Some(0), mtime: platform::ticks_from_unix(k.le32(8) as i64, 0), method: METHODS[method].into(), ..Default::default() };
                let mut node = None;
                match kind {
                    1 | 8 => {
                        e.dir = true;
                        stack.push((place, format!("{}/", e.path)));
                    }
                    2 | 9 => {
                        let f = im.read(&mut p, if kind == 2 { 16 } else { 40 })?;
                        let (start, size, frag, off) =
                            if kind == 2 { (f.le32(0), f.le32(12), f.le32(4), f.le32(8)) } else { (f.le64(0), f.le64(8), f.le32(28), f.le32(32)) };
                        let whole = if frag == 0xFFFF_FFFF { size.div_ceil(block) } else { size / block };
                        if whole > 1 << 26 {
                            return bad("a file is impossibly long");
                        }
                        let t = im.read(&mut p, whole as usize * 4)?;
                        let blocks: Vec<u32> = t.chunks_exact(4).map(|b| b.le32(0) as u32).collect();
                        e.size = Some(size);
                        e.packed = Some(blocks.iter().map(|b| (b & 0xFF_FFFF) as u64).sum());
                        node = Some(Node { start, size, fragment: (frag, off as usize), blocks });
                    }
                    3 | 10 => {
                        let n = im.read(&mut p, 8)?.le32(4).min(65536);
                        e.link = Some(Link::Symbolic(String::from_utf8_lossy(&im.read(&mut p, n as usize)?).into_owned()));
                    }
                    _ => {}
                }
                entries.push(e);
                nodes.push(node);
            }
        }
    }
    Ok(Volume::new("SquashFS", entries, Squash { r, method, block, fragments, nodes, last: None }))
}

impl Files for Squash {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        let Some(n) = &self.nodes[i] else { return Ok(()) };
        let (mut at, mut left) = (n.start, n.size);
        let mut data = |at: u64, b: u32| {
            let d = load(&mut self.r, at, (b & 0xFF_FFFF) as u64)?;
            if b & 0x100_0000 != 0 { Ok(d) } else { unpack(self.method, &d, self.block as usize) }
        };
        for &b in &n.blocks {
            let want = left.min(self.block);
            if b == 0 {
                zeros(want, out)?;
            } else {
                let d = data(at, b)?;
                if d.len() as u64 != want {
                    return bad("a block has the wrong size");
                }
                out(&d)?;
            }
            at += (b & 0xFF_FFFF) as u64;
            left -= want;
        }
        if left > 0 {
            let (f, o) = n.fragment;
            if self.last.as_ref().is_none_or(|l| l.0 != f) {
                let Some(&(at, b)) = self.fragments.get(f as usize) else { return bad("the end of the file is missing") };
                self.last = Some((f, data(at, b)?));
            }
            out(self.last.as_ref().unwrap().1.cut(o, left as usize))?;
        }
        Ok(())
    }
}
