//! HFS+ and HFSX, the file system in most DMG files.

use super::apple;
use super::tree::*;
use super::*;
use std::collections::{HashMap, HashSet};

type Extents = Vec<(u64, u64)>;

#[derive(Clone, Default)]
struct Fork {
    size: u64,
    pieces: Extents,
}

struct Hfs {
    r: source::Reader,
    block: u64,
    at: Vec<Option<(Fork, Option<Vec<u8>>)>>,
}

fn extents(b: &[u8]) -> Extents {
    b.chunks_exact(8).map(|e| (e.be32(0), e.be32(4))).filter(|e| e.1 > 0).collect()
}

fn fork(b: &[u8]) -> Fork {
    Fork { size: b.be64(0), pieces: extents(b.cut(16, 64)) }
}

fn give(r: &mut source::Reader, block: u64, f: &Fork, out: Out) -> Result<()> {
    let mut left = f.size;
    for &(at, n) in &f.pieces {
        let k = left.min(n * block);
        copy(r, at * block, k, out)?;
        left -= k;
    }
    if left > 0 { bad("the end of the file is missing") } else { Ok(()) }
}

/// The records in the leaves of a B-tree, one after the other.
fn records(r: &mut source::Reader, block: u64, f: &Fork, each: &mut dyn FnMut(&[u8], &[u8])) -> Result<()> {
    if f.size == 0 {
        return Ok(());
    }
    if f.size > TABLE {
        return bad("a table is far too long");
    }
    let mut t = vec![];
    give(r, block, f, &mut |d| {
        t.extend_from_slice(d);
        Ok(())
    })?;
    let size = t.be16(32);
    if size < 512 {
        return bad("a table is unreadable");
    }
    let mut n = t.be32(24) as usize;
    let mut left = t.len() / size;
    while n != 0 && left > 0 {
        left -= 1;
        let d = t.cut(n * size, size);
        if d.u8(8) != 0xFF {
            return bad("a table is broken");
        }
        for i in 0..d.be16(10) {
            let (a, b) = (d.be16(size - 2 * (i + 1)), d.be16(size.saturating_sub(2 * (i + 2))));
            let e = d.cut(a, b.saturating_sub(a));
            let k = 2 + e.be16(0);
            each(e.cut(0, k), e.cut(k.next_multiple_of(2), size));
        }
        n = d.be32(0) as usize;
    }
    Ok(())
}

fn time(t: u64) -> u64 {
    if t == 0 { 0 } else { platform::ticks_from_unix(t as i64 - 2_082_844_800, 0) }
}

struct Item {
    parent: u32,
    name: String,
    id: u32,
    dir: bool,
    mtime: u64,
    fork: Fork,
    link: bool,
    hard: u32,
    squeezed: bool,
}

pub fn open(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let h = load(&mut r, 1024, 512)?;
    let block = h.be32(40);
    if !(512..=1 << 20).contains(&block) || !block.is_power_of_two() {
        return bad("the block size is wrong");
    }
    let mut more: HashMap<u32, Vec<(u64, Extents)>> = HashMap::new();
    let mut more_rsrc = more.clone();
    records(&mut r, block, &fork(h.cut(192, 80)), &mut |k, d| {
        let m = if k.u8(2) == 0 { &mut more } else { &mut more_rsrc };
        m.entry(k.be32(4) as u32).or_default().push((k.be32(8), extents(d.cut(0, 64))));
    })?;
    let whole = |id: u32, mut f: Fork, rsrc: bool| {
        if let Some(m) = if rsrc { &more_rsrc } else { &more }.get(&id) {
            let mut m: Vec<_> = m.iter().collect();
            m.sort_by_key(|e| e.0);
            f.pieces.extend(m.into_iter().flat_map(|e| e.1.iter().copied()));
        }
        f
    };
    // How the files that macOS compressed are packed.
    let mut packed: HashMap<u32, Vec<u8>> = HashMap::new();
    let attrs = whole(8, fork(h.cut(352, 80)), false);
    records(&mut r, block, &attrs, &mut |k, d| {
        if d.be32(0) == 0x10 && utf16(k.cut(14, k.be16(12) * 2), true) == "com.apple.decmpfs" {
            packed.insert(k.be32(4) as u32, d.cut(16, d.be32(12) as usize).to_vec());
        }
    })?;
    let mut items: Vec<Item> = vec![];
    let mut label = String::new();
    records(&mut r, block, &whole(4, fork(h.cut(272, 80)), false), &mut |k, d| {
        let kind = d.be16(0);
        if !(1..=2).contains(&kind) || items.len() > ENTRIES {
            return;
        }
        // A slash in a name is a colon to every other program.
        let name = utf16(k.cut(8, k.be16(6) * 2), true).replace('/', ":");
        let (parent, id) = (k.be32(2) as u32, d.be32(8) as u32);
        if parent == 1 {
            label = name;
            return;
        }
        let file = kind == 2;
        items.push(Item {
            parent,
            name,
            id,
            dir: !file,
            mtime: time(d.be32(16)),
            link: file && d.be16(42) & 0xF000 == 0xA000,
            hard: if file && d.is(48, b"hlnkhfs+") { d.be32(44) as u32 } else { 0 },
            squeezed: file && d.u8(41) & 0x20 != 0,
            fork: if file { fork(d.cut(if d.u8(41) & 0x20 != 0 { 168 } else { 88 }, 80)) } else { Fork::default() },
        });
    })?;
    let mut kids: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, e) in items.iter().enumerate() {
        kids.entry(e.parent).or_default().push(i);
    }
    // Files with several names are kept in a hidden folder.
    let private = |s: &str| s.starts_with('\0') || s.starts_with(".HFS+ Private");
    let vault = items.iter().find(|e| e.parent == 2 && e.dir && e.name.trim_start_matches('\0') == "HFS+ Private Data").map(|e| e.id);
    let inodes: HashMap<&str, usize> = vault.and_then(|v| kids.get(&v)).into_iter().flatten().map(|&i| (items[i].name.as_str(), i)).collect();
    let (mut entries, mut at) = (vec![], vec![]);
    let mut seen = HashSet::new();
    let mut stack = vec![(2u32, String::new())];
    while let Some((id, prefix)) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        for &i in kids.get(&id).into_iter().flatten() {
            let mut e = &items[i];
            if private(&e.name) {
                continue;
            }
            let path = clean_name(&format!("{prefix}{}", e.name));
            if e.hard != 0
                && let Some(&k) = inodes.get(format!("iNode{}", e.hard).as_str())
            {
                e = &items[k];
            }
            if e.dir {
                stack.push((e.id, format!("{path}/")));
            }
            let f = whole(e.id, e.fork.clone(), e.squeezed);
            let squeezed = if e.squeezed { packed.get(&e.id).cloned() } else { None };
            let link = if e.link && f.size < 65536 {
                let mut t = vec![];
                give(&mut r, block, &f, &mut |d| {
                    t.extend_from_slice(d);
                    Ok(())
                })?;
                Some(Link::Symbolic(String::from_utf8_lossy(&t).into_owned()))
            } else {
                None
            };
            entries.push(Entry {
                path,
                dir: e.dir,
                size: if e.squeezed { squeezed.as_deref().and_then(apple::size) } else { Some(if link.is_some() { 0 } else { f.size }) },
                mtime: e.mtime,
                method: if e.squeezed { "Compressed by macOS".into() } else { "Store".into() },
                link,
                ..Default::default()
            });
            at.push((!e.dir).then_some((f, squeezed.or(e.squeezed.then(Vec::new)))));
        }
    }
    let mut v = Volume::new("HFS+", entries, Hfs { r, block, at });
    v.label = label;
    Ok(v)
}

impl Files for Hfs {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        match &self.at[i] {
            None => Ok(()),
            Some((f, Some(h))) => {
                let pieces: apple::Pieces = f.pieces.iter().map(|&(at, n)| (at * self.block, n * self.block)).collect();
                apple::unsqueeze(h, &mut |at, n| apple::range(&mut self.r, &pieces, at, n), out)
            }
            Some((f, _)) => give(&mut self.r, self.block, f, out),
        }
    }
}
