//! APFS, the file system of current Macs. Read as it was at its last save,
//! without the snapshots before that.

use super::apple::*;
use super::tree::*;
use super::*;
use std::collections::{HashMap, HashSet};

struct Disk {
    r: source::Reader,
    block: u64,
}

/// Object numbers and the blocks they are in.
type Map = HashMap<u64, (u64, u64)>;

fn intact(b: &[u8]) -> bool {
    let (mut x, mut y) = (0u64, 0u64);
    for w in b.cut(8, b.len()).chunks_exact(4) {
        x = (x + w.le32(0)) % 0xFFFF_FFFF;
        y = (y + x) % 0xFFFF_FFFF;
    }
    let low = 0xFFFF_FFFF - (x + y) % 0xFFFF_FFFF;
    let high = 0xFFFF_FFFF - (x + low) % 0xFFFF_FFFF;
    b.le64(0) == high << 32 | low
}

impl Disk {
    fn load(&mut self, n: u64) -> Result<Vec<u8>> {
        load(&mut self.r, n.saturating_mul(self.block), self.block)
    }

    /// Every record in a B-tree, in order.
    fn records(&mut self, root: u64, map: Option<&Map>, each: &mut dyn FnMut(&[u8], &[u8])) -> Result<()> {
        let find = |id: u64| match map {
            None => Ok(id),
            Some(m) => m.get(&id).map(|e| e.1).ok_or_else(|| Error::Corrupt("a table is missing a part".into())),
        };
        let mut seen = HashSet::new();
        let mut stack = vec![(find(root)?, u16::MAX as usize)];
        while let Some((at, above)) = stack.pop() {
            if !seen.insert(at) || seen.len() > ENTRIES {
                return bad("a table runs in circles");
            }
            let d = self.load(at)?;
            let (flags, level) = (d.le16(32), d.le16(34));
            if level >= above || !intact(&d) {
                return bad("a table is broken");
            }
            let keys = 56 + d.le16(40) + d.le16(42);
            let end = d.len() - if flags & 1 != 0 { 40 } else { 0 };
            let mut kids = vec![];
            for i in 0..d.le32(36).min(self.block / 4) as usize {
                let (k, kn, v, vn) = if flags & 4 != 0 {
                    let e = d.cut(56 + d.le16(40) + i * 4, 4);
                    (e.le16(0), 16, e.le16(2), 16)
                } else {
                    let e = d.cut(56 + d.le16(40) + i * 8, 8);
                    (e.le16(0), e.le16(2), e.le16(4), e.le16(6))
                };
                let key = d.cut(keys + k, kn);
                let value = if v == 0xFFFF { &[] } else { d[..end].cut(end.saturating_sub(v), vn) };
                if flags & 2 != 0 { each(key, value) } else { kids.push((find(value.le64(0))?, level)) }
            }
            stack.extend(kids.into_iter().rev());
        }
        Ok(())
    }

    fn map(&mut self, at: u64) -> Result<Map> {
        let tree = self.load(at)?.le64(48);
        let mut m = Map::new();
        self.records(tree, None, &mut |k, v| {
            let e = m.entry(k.le64(0)).or_default();
            if k.le64(8) >= e.0 {
                *e = (k.le64(8), v.le64(8));
            }
        })?;
        Ok(m)
    }
}

#[derive(Default)]
struct Node {
    data: u64,
    mtime: u64,
    link: bool,
    size: u64,
}

enum Attr {
    Here(Vec<u8>),
    Stream(u64, u64),
}

/// What is known of a file: its own pieces, or how it is packed.
#[derive(Clone)]
enum Data {
    Plain(Pieces, u64),
    Packed(Vec<u8>, Pieces),
}

struct Apfs {
    disk: Disk,
    at: Vec<Option<Data>>,
}

fn pieces(e: Option<&Vec<(u64, u64, u64)>>, size: u64) -> Pieces {
    let mut v = Pieces::new();
    let mut pos = 0u64;
    for &(at, len, disk) in e.into_iter().flatten() {
        if at > pos {
            v.push((0, at - pos));
        }
        v.push((disk, len));
        pos = at.saturating_add(len);
    }
    if size > pos {
        v.push((0, size - pos));
    }
    v
}

fn volume(d: &mut Disk, at: u64, prefix: &str, entries: &mut Vec<Entry>, files: &mut Vec<Option<Data>>, warnings: &mut Vec<String>) -> Result<String> {
    let h = d.load(at)?;
    if !h.is(32, b"APSB") {
        return bad("a volume is unreadable");
    }
    let name = String::from_utf8_lossy(h.cut(704, 256)).trim_end_matches('\0').to_string();
    if h.le64(264) & 1 == 0 {
        warnings.push(format!("The volume {name} is encrypted, and Creel can't open that."));
        return Ok(name);
    }
    let (kind, sealed) = (h.le64(56), h.le64(56) & 0x20 != 0);
    let hashed = kind & 9 != 0;
    if sealed {
        warnings.push(format!("The volume {name} holds macOS itself. Creel can list it, but not every file will open."));
    }
    let map = d.map(h.le64(128))?;
    let (mut nodes, mut attrs, mut extents, mut kids) = (HashMap::new(), HashMap::new(), HashMap::<u64, Vec<_>>::new(), HashMap::<u64, Vec<_>>::new());
    let block = d.block;
    d.records(h.le64(136), (!sealed || map.contains_key(&h.le64(136))).then_some(&map), &mut |k, v| {
        let id = k.le64(0) & ((1 << 60) - 1);
        match k.le64(0) >> 60 {
            3 => {
                let mut n = Node { data: v.le64(8), mtime: v.le64(24), link: v.le16(80) & 0xF000 == 0xA000, size: 0 };
                let mut pos = 96 + v.le16(92) * 4;
                for i in 0..v.le16(92).min(64) {
                    let f = v.cut(96 + i * 4, 4);
                    if f.u8(0) == 8 {
                        n.size = v.le64(pos);
                    }
                    pos += f.le16(2).next_multiple_of(8);
                }
                nodes.insert(id, n);
            }
            4 => {
                let name = String::from_utf8_lossy(k.cut(10, k.le16(8))).trim_end_matches('\0').to_string();
                if matches!(name.as_str(), "com.apple.fs.symlink" | "com.apple.decmpfs" | "com.apple.ResourceFork") {
                    let a = if v.le16(0) & 1 != 0 { Attr::Stream(v.le64(4), v.le64(12)) } else { Attr::Here(v.cut(4, v.le16(2)).to_vec()) };
                    attrs.insert((id, name), a);
                }
            }
            8 => {
                let disk = v.le64(8).saturating_mul(block);
                extents.entry(id).or_default().push((k.le64(8), v.le64(0) & ((1 << 56) - 1), disk));
            }
            9 => {
                let name = if hashed { k.cut(12, (k.le32(8) & 1023) as usize) } else { k.cut(10, k.le16(8)) };
                kids.entry(id).or_default().push((String::from_utf8_lossy(name).trim_end_matches('\0').replace('/', ":"), v.le64(0), v.le16(16) & 15 == 4));
            }
            _ => {}
        }
    })?;
    let whole = |d: &mut Disk, id: u64, name: &str| -> Result<Vec<u8>> {
        match attrs.get(&(id, name.to_string())) {
            Some(Attr::Here(v)) => Ok(v.clone()),
            Some(Attr::Stream(s, n)) if *n < 1 << 20 => range(&mut d.r, &pieces(extents.get(s), *n), 0, *n),
            _ => Ok(vec![]),
        }
    };
    let mut seen = HashSet::new();
    let mut stack = vec![(2u64, prefix.to_string())];
    while let Some((id, prefix)) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        for (name, id, dir) in kids.get(&id).into_iter().flatten() {
            if name.starts_with(".HFS+ Private") || *id == 0 || entries.len() > ENTRIES {
                continue;
            }
            let path = clean_name(&format!("{prefix}{name}"));
            if *dir {
                stack.push((*id, format!("{path}/")));
            }
            let none = Node::default();
            let n = nodes.get(id).unwrap_or(&none);
            let link = if n.link { Some(Link::Symbolic(String::from_utf8_lossy(&whole(d, *id, "com.apple.fs.symlink")?).trim_end_matches('\0').into())) } else { None };
            let packed = whole(d, *id, "com.apple.decmpfs")?;
            let size = size(&packed);
            let data = if size.is_some() {
                let fork = match attrs.get(&(*id, "com.apple.ResourceFork".to_string())) {
                    Some(Attr::Stream(s, n)) => pieces(extents.get(s), *n),
                    _ => vec![],
                };
                Data::Packed(packed, fork)
            } else {
                Data::Plain(pieces(extents.get(&n.data), n.size), n.size)
            };
            entries.push(Entry {
                path,
                dir: *dir,
                size: Some(if *dir || link.is_some() { 0 } else { size.unwrap_or(n.size) }),
                mtime: platform::ticks_from_unix((n.mtime / 1_000_000_000) as i64, (n.mtime % 1_000_000_000) as u32),
                method: if size.is_some() { "Compressed by macOS" } else { "Store" }.into(),
                link,
                ..Default::default()
            });
            files.push((!dir).then_some(data));
        }
    }
    Ok(name)
}

pub fn open(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let h = load(&mut r, 0, 4096)?;
    let block = h.le32(36);
    if !(4096..=65536).contains(&block) || !block.is_power_of_two() {
        return bad("the block size is wrong");
    }
    let mut d = Disk { r, block };
    // The newest whole copy of the first block counts.
    let mut top = d.load(0)?;
    if h.le32(104) >> 31 == 0 {
        for i in 0..h.le32(104).min(4096) {
            if let Ok(b) = d.load(h.le64(112).saturating_add(i))
                && b.is(32, b"NXSB")
                && b.le64(16) > top.le64(16)
                && intact(&b)
            {
                top = b;
            }
        }
    }
    let map = d.map(top.le64(160))?;
    let volumes: Vec<u64> = (0..100).map(|i| top.le64(184 + i * 8)).filter(|v| *v != 0).filter_map(|v| map.get(&v).map(|e| e.1)).collect();
    let (mut entries, mut at, mut warnings) = (vec![], vec![], vec![]);
    let mut label = String::new();
    for &v in &volumes {
        let mut prefix = String::new();
        if volumes.len() > 1 {
            let h = d.load(v)?;
            let name = clean_name(&String::from_utf8_lossy(h.cut(704, 256)).trim_end_matches('\0').replace('/', ":"));
            entries.push(Entry { path: name.clone(), dir: true, size: Some(0), ..Default::default() });
            at.push(None);
            prefix = name + "/";
        }
        label = volume(&mut d, v, &prefix, &mut entries, &mut at, &mut warnings)?;
    }
    let mut v = Volume::new("APFS", entries, Apfs { disk: d, at });
    v.label = if volumes.len() == 1 { label } else { String::new() };
    v.warnings = warnings;
    Ok(v)
}

impl Files for Apfs {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        let r = &mut self.disk.r;
        match self.at[i].clone() {
            None => Ok(()),
            Some(Data::Packed(h, fork)) => unsqueeze(&h, &mut |at, n| range(r, &fork, at, n), out),
            Some(Data::Plain(pieces, mut left)) => {
                for (at, n) in pieces {
                    let k = left.min(n);
                    if at == 0 { zeros(k, out)? } else { copy(r, at, k, out)? }
                    left -= k;
                }
                Ok(())
            }
        }
    }
}
