//! Compiled HTML help. Its LZX data is unpacked by the lzxd library.

use super::tree::*;
use super::*;
use std::collections::HashMap;

struct Chm {
    r: source::Reader,
    content: u64,
    /// Section, offset and size per entry.
    at: Vec<(u64, u64, u64)>,
    packed: Option<Packed>,
}

struct Packed {
    /// Where the packed data starts, and each block of 32 KB in it.
    base: u64,
    blocks: Vec<u64>,
    size: u64,
    reset: u64,
    window: lzxd::WindowSize,
    /// Whether the last block is filled up to its full size, as most writers do.
    full: bool,
    /// The unpacker, the next block it can take, and the last one unpacked.
    open: Option<(lzxd::Lzxd, u64, Vec<u8>)>,
}

const BLOCK: u64 = 0x8000;

impl Packed {
    fn block(&mut self, r: &mut source::Reader, n: u64) -> Result<&[u8]> {
        if let Err(e) = self.seek(r, n) {
            self.open = None;
            if !self.full || n + 1 < self.size.div_ceil(BLOCK) {
                return Err(e);
            }
            self.full = false;
            self.seek(r, n)?;
        }
        Ok(&self.open.as_ref().unwrap().2)
    }

    fn seek(&mut self, r: &mut source::Reader, n: u64) -> Result<()> {
        if self.open.as_ref().is_none_or(|o| o.1 > n + 1 || n / self.reset != (o.1.max(1) - 1) / self.reset) {
            self.open = Some((lzxd::Lzxd::new(self.window), n - n % self.reset, vec![]));
        }
        let o = self.open.as_mut().unwrap();
        while o.1 <= n {
            let i = o.1 as usize;
            let Some(&[a, b]) = self.blocks.get(i..i + 2) else { return bad("a place outside the file") };
            let d = load(r, self.base + a, b.saturating_sub(a))?;
            let size = self.size.saturating_sub(o.1 * BLOCK).min(BLOCK);
            let ask = if self.full { BLOCK } else { size };
            o.2 = o.0.decompress_next(&d, ask as usize).map_err(|e| Error::Corrupt(e.to_string()))?.to_vec();
            o.2.truncate(size as usize);
            o.1 += 1;
        }
        Ok(())
    }
}

/// Numbers of seven bits a byte.
fn encint(d: &[u8], o: &mut usize) -> u64 {
    let mut v = 0u64;
    for _ in 0..9 {
        let b = d.u8(*o) as u64;
        *o += 1;
        v = v << 7 | (b & 0x7F);
        if b & 0x80 == 0 {
            break;
        }
    }
    v
}

pub fn open(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let h = load(&mut r, 0, 96)?;
    let (dir, len) = (h.le64(0x48), h.le64(0x50));
    let content = if h.le32(4) >= 3 { h.le64(0x58) } else { dir + len };
    let d = load(&mut r, dir, len)?;
    if !d.is(0, b"ITSP") {
        return bad("the list of pages is missing");
    }
    let (head, chunk) = (d.le32(8) as usize, d.le32(16) as usize);
    if chunk < 32 {
        return bad("the list of pages is unreadable");
    }
    let (mut entries, mut at, mut inner) = (vec![], vec![], HashMap::new());
    for c in d.get(head..).unwrap_or(&[]).chunks(chunk).filter(|c| c.is(0, b"PMGL")) {
        let end = chunk.saturating_sub(c.le32(4) as usize).min(c.len());
        let mut o = 20;
        while o < end {
            let n = encint(c, &mut o) as usize;
            let name = String::from_utf8_lossy(c.cut(o, n)).into_owned();
            o += n;
            let e = (encint(c, &mut o), encint(c, &mut o), encint(c, &mut o));
            if let Some(name) = name.strip_prefix('/') {
                // What the help viewer keeps for itself.
                if name.is_empty() || name.starts_with(['#', '$']) || entries.len() > ENTRIES {
                    continue;
                }
                let dir = name.ends_with('/');
                entries.push(Entry { path: clean_name(name), dir, size: Some(e.2), method: if e.0 == 0 { "Store".into() } else { "LZX".into() }, ..Default::default() });
                at.push(e);
            } else {
                inner.insert(name, e);
            }
        }
    }
    let mut part = |name: &str| inner.get(&format!("::DataSpace/Storage/MSCompressed/{name}")).map(|e| load(&mut r, content + e.1, e.2.min(TABLE)));
    let packed = match (part("ControlData"), part("Transform/{7FC28940-9D31-11D0-9B27-00A0C91E9C7C}/InstanceData/ResetTable")) {
        (Some(c), Some(t)) => {
            let (c, t) = (c?, t?);
            let unit = if c.le32(8) >= 2 { BLOCK } else { 1 };
            let (reset, window) = (c.le32(12) * unit, c.le32(16) * unit);
            use lzxd::WindowSize as W;
            let size = match window {
                0x8000 => W::KB32,
                0x10000 => W::KB64,
                0x20000 => W::KB128,
                0x40000 => W::KB256,
                0x80000 => W::KB512,
                0x100000 => W::MB1,
                0x200000 => W::MB2,
                _ => return bad("the window size is wrong"),
            };
            let from = t.le32(12) as usize;
            let mut blocks: Vec<u64> = (0..t.le32(4) as usize).take(t.len() / 8).map(|i| t.le64(from + i * 8)).collect();
            blocks.push(t.le64(24));
            let base = content + inner.get("::DataSpace/Storage/MSCompressed/Content").map_or(0, |e| e.1);
            let every = reset / (window / 2) * c.le32(20).max(1);
            Some(Packed { base, blocks, size: t.le64(16), reset: every.max(1), window: size, full: true, open: None })
        }
        _ => None,
    };
    Ok(Volume::new("CHM", entries, Chm { r, content, at, packed }))
}

impl Files for Chm {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        let (section, mut o, mut left) = self.at[i];
        if section == 0 {
            return copy(&mut self.r, self.content + o, left, out);
        }
        let Some(p) = &mut self.packed else { return bad("the packed part is missing") };
        while left > 0 {
            let d = p.block(&mut self.r, o / BLOCK)?;
            let c = d.cut((o % BLOCK) as usize, left.min(BLOCK) as usize);
            if c.is_empty() {
                return bad("the end of the file is missing");
            }
            out(c)?;
            o += c.len() as u64;
            left -= c.len() as u64;
        }
        Ok(())
    }
}
