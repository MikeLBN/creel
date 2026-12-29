//! Windows Imaging files (WIM, SWM), with both of their usual methods.

use super::tree::*;
use super::*;
use std::collections::{HashMap, HashSet};

/// Reads bits from 16-bit words, highest first.
struct Bits<'a> {
    d: &'a [u8],
    at: usize,
    buf: u32,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, at: 0, buf: 0, n: 0 }
    }
    fn need(&mut self, n: u32) {
        while self.n < n {
            // Zeros past the end; the size check afterwards notices.
            self.buf |= (self.d.le16(self.at) as u32) << (16 - self.n);
            self.at += 2;
            self.n += 16;
        }
    }
    fn get(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if n > 16 {
            return self.get(16) << (n - 16) | self.get(n - 16);
        }
        self.need(n);
        let v = self.buf >> (32 - n);
        self.buf <<= n;
        self.n -= n;
        v
    }
    fn past(&self) -> bool {
        self.at > self.d.len() + 8
    }
}

/// A canonical Huffman code: a table for short codes, a search for long ones.
struct Code {
    fast: Vec<u16>,
    /// Per length: first code, first place in `order`, how many.
    long: [(u32, u32, u32); 17],
    order: Vec<u16>,
}

const FAST: u32 = 10;

impl Code {
    fn new(lens: &[u8]) -> Result<Code> {
        let mut count = [0u32; 17];
        lens.iter().for_each(|l| count[*l as usize] += 1);
        count[0] = 0;
        let mut long = [(0, 0, 0); 17];
        let (mut code, mut place) = (0u32, 0);
        for l in 1..=16 {
            code <<= 1;
            long[l] = (code, place, count[l]);
            code += count[l];
            place += count[l];
            if code > 1 << l {
                return bad("a code table is wrong");
            }
        }
        let mut order = vec![0u16; place as usize];
        let mut next = long.map(|l| l.1);
        let mut fast = vec![0u16; 1 << FAST];
        for (s, &l) in lens.iter().enumerate().filter(|x| *x.1 > 0) {
            let k = next[l as usize];
            next[l as usize] += 1;
            order[k as usize] = s as u16;
            let l = l as u32;
            if l <= FAST {
                let c = long[l as usize].0 + k - long[l as usize].1;
                let from = (c << (FAST - l)) as usize;
                fast[from..from + (1 << (FAST - l))].fill((s as u16) << 5 | l as u16);
            }
        }
        Ok(Code { fast, long, order })
    }
    #[inline]
    fn get(&self, b: &mut Bits) -> Result<usize> {
        b.need(16);
        let f = self.fast[(b.buf >> (32 - FAST)) as usize];
        if f != 0 {
            let l = f as u32 & 31;
            b.buf <<= l;
            b.n -= l;
            return Ok((f >> 5) as usize);
        }
        for l in FAST + 1..=16 {
            let c = b.buf >> (32 - l);
            let (first, place, n) = self.long[l as usize];
            if c >= first && c - first < n {
                b.buf <<= l;
                b.n -= l;
                return Ok(self.order[(place + c - first) as usize] as usize);
            }
        }
        bad("a code is wrong")
    }
}

fn repeat(v: &mut Vec<u8>, back: usize, n: usize, most: usize) -> Result<()> {
    if back == 0 || back > v.len() || v.len() + n > most {
        return bad("a piece points outside itself");
    }
    let from = v.len() - back;
    if back >= n {
        v.extend_from_within(from..from + n);
    } else {
        for i in from..from + n {
            v.push(v[i]);
        }
    }
    Ok(())
}

fn xpress(d: &[u8], size: usize) -> Result<Vec<u8>> {
    let lens: Vec<u8> = d.cut(0, 256).iter().flat_map(|b| [b & 15, b >> 4]).collect();
    if lens.len() < 512 {
        return bad("a piece is cut off");
    }
    let code = Code::new(&lens)?;
    let mut b = Bits::new(&d[256..]);
    let mut v = Vec::with_capacity(size);
    while v.len() < size {
        let s = code.get(&mut b)?;
        if s < 256 {
            v.push(s as u8);
            continue;
        }
        let (mut n, log) = (s & 15, (s >> 4 & 15) as u32);
        b.need(16);
        let back = 1usize << log | b.get(log) as usize;
        if n == 15 {
            n += b.d.u8(b.at);
            b.at += 1;
            if n == 15 + 255 {
                n = b.d.le16(b.at);
                b.at += 2;
            }
        }
        repeat(&mut v, back, n + 3, size)?;
        if b.past() {
            return bad("a piece is cut off");
        }
    }
    Ok(v)
}

/// Code lengths are given as changes from the ones before.
fn lengths(b: &mut Bits, lens: &mut [u8]) -> Result<()> {
    let pre: Vec<u8> = (0..20).map(|_| b.get(4) as u8).collect();
    let pre = Code::new(&pre)?;
    let mut i = 0;
    while i < lens.len() {
        let c = pre.get(b)?;
        let (n, v) = match c {
            17 => (4 + b.get(4), 0),
            18 => (20 + b.get(5), 0),
            19 => {
                let n = 4 + b.get(1);
                let c = pre.get(b)?;
                (n, (lens[i] as usize + 17).wrapping_sub(c) % 17)
            }
            c => (1, (lens[i] as usize + 17 - c) % 17),
        };
        let end = (i + n as usize).min(lens.len());
        lens[i..end].fill(v as u8);
        i = end;
    }
    Ok(())
}

fn lzx(d: &[u8], size: usize, window: u32) -> Result<Vec<u8>> {
    let slots = match window {
        ..=15 => 30,
        16 => 32,
        17 => 34,
        18 => 36,
        19 => 38,
        20 => 42,
        _ => 50,
    };
    let extra = |s: usize| if s < 4 { 0 } else { ((s as u32 >> 1) - 1).min(17) };
    let mut base = [0usize; 51];
    for s in 1..51 {
        base[s] = base[s - 1] + (1 << extra(s - 1));
    }
    let mut b = Bits::new(d);
    let mut v: Vec<u8> = Vec::with_capacity(size);
    let (mut main, mut lens) = (vec![0u8; 256 + 8 * slots], [0u8; 249]);
    let mut last = [1usize; 3];
    while v.len() < size {
        let kind = b.get(3);
        let mut n = if b.get(1) == 1 { 32768 } else { b.get(16) as usize };
        if n != 32768 && window >= 16 {
            n = n << 8 | b.get(8) as usize;
        }
        let end = v.len() + n;
        if n == 0 || end > size {
            return bad("a block has the wrong size");
        }
        if kind == 3 {
            // Raw bytes start at the next word. When the bits end right at
            // one, a whole word is skipped.
            let at = if b.n == 0 { b.at + 2 } else { b.at };
            (0..3).for_each(|i| last[i] = d.le32(at + i * 4) as usize);
            let c = d.cut(at + 12, n);
            if c.len() < n {
                return bad("a block is cut off");
            }
            v.extend_from_slice(c);
            b = Bits { d, at: at + 12 + n + (n & 1), buf: 0, n: 0 };
            continue;
        }
        if kind != 1 && kind != 2 {
            return bad("a block is unreadable");
        }
        let aligned = if kind == 2 {
            let l: Vec<u8> = (0..8).map(|_| b.get(3) as u8).collect();
            Some(Code::new(&l)?)
        } else {
            None
        };
        lengths(&mut b, &mut main[..256])?;
        lengths(&mut b, &mut main[256..])?;
        lengths(&mut b, &mut lens)?;
        let (mc, lc) = (Code::new(&main)?, Code::new(&lens)?);
        while v.len() < end {
            let s = mc.get(&mut b)?;
            if s < 256 {
                v.push(s as u8);
                continue;
            }
            let (slot, mut n) = ((s - 256) >> 3, (s - 256) & 7);
            if n == 7 {
                n += lc.get(&mut b)?;
            }
            let back = match slot {
                0 => last[0],
                1 | 2 => {
                    let k = last[slot];
                    last[slot] = last[0];
                    last[0] = k;
                    k
                }
                _ => {
                    let x = extra(slot);
                    let o = match &aligned {
                        Some(a) if x >= 3 => ((b.get(x - 3) as usize) << 3) + a.get(&mut b)?,
                        _ => b.get(x) as usize,
                    };
                    last[2] = last[1];
                    last[1] = last[0];
                    last[0] = base[slot] + o - 2;
                    last[0]
                }
            };
            repeat(&mut v, back, n + 2, end)?;
            if b.past() {
                return bad("a block is cut off");
            }
        }
    }
    // Jumps in program code were made absolute before packing.
    if size > 10 {
        let mut i = 0;
        while i < size - 10 {
            if v[i] == 0xE8 {
                let a = i32::from_le_bytes(v[i + 1..i + 5].try_into().unwrap());
                let p = i as i32;
                if a >= -p && a < 12_000_000 {
                    let r = if a >= 0 { a - p } else { a + 12_000_000 };
                    v[i + 1..i + 5].copy_from_slice(&r.to_le_bytes());
                }
                i += 5;
            } else {
                i += 1;
            }
        }
    }
    Ok(v)
}

#[derive(Clone, Copy)]
struct Res {
    packed: u64,
    flags: usize,
    at: u64,
    size: u64,
}

fn res(b: &[u8]) -> Res {
    Res { packed: b.num(0, 7, false), flags: b.u8(7), at: b.le64(8), size: b.le64(16) }
}

struct Wim {
    r: source::Reader,
    chunk: u64,
    method: usize,
    at: Vec<Option<Res>>,
}

impl Wim {
    fn give(&mut self, x: Res, out: Out) -> Result<()> {
        if x.flags & 0x18 != 0 {
            return Err(Error::Unsupported("the LZMS method of ESD files".into()));
        }
        if x.flags & 4 == 0 {
            return copy(&mut self.r, x.at, x.size, out);
        }
        let n = x.size.div_ceil(self.chunk);
        let wide = if x.size > u32::MAX as u64 { 8 } else { 4 };
        let table = load(&mut self.r, x.at, n.saturating_sub(1) * wide)?;
        let data = x.at + table.len() as u64;
        let ends = x.packed.saturating_sub(table.len() as u64);
        let start = |i: u64| if i == 0 { 0 } else if i == n { ends } else { table.num(((i - 1) * wide) as usize, wide as usize, false) };
        for i in 0..n {
            let size = self.chunk.min(x.size - i * self.chunk) as usize;
            let Some(k) = start(i + 1).checked_sub(start(i)).filter(|k| *k <= size as u64) else { return bad("a piece has the wrong size") };
            let d = load(&mut self.r, data + start(i), k)?;
            let v = match self.method {
                _ if d.len() == size => d,
                2 => xpress(&d, size)?,
                4 => lzx(&d, size, self.chunk.trailing_zeros())?,
                _ => return Err(Error::Unsupported("the LZMS method of ESD files".into())),
            };
            out(&v)?;
        }
        Ok(())
    }
}

impl Files for Wim {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        self.at[i].map_or(Ok(()), |x| self.give(x, out))
    }
}

pub fn open(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let h = load(&mut r, 0, 208)?;
    let method = h.le32(16) >> 16 & 0xE;
    let chunk = if h.le32(20) == 0 { 32768 } else { h.le32(20) };
    if !(4096..=64 << 20).contains(&chunk) || !chunk.is_power_of_two() {
        return bad("the size of its pieces is wrong");
    }
    let mut w = Wim { r, chunk, method: method as usize, at: vec![] };
    let mut whole = |x: Res| {
        if x.size > TABLE {
            return bad("a table is far too long");
        }
        let mut v = vec![];
        w.give(x, &mut |d| {
            v.extend_from_slice(d);
            Ok(())
        })?;
        Ok(v)
    };
    let table = whole(res(h.cut(48, 24)))?;
    let xml = whole(res(h.cut(72, 24))).map(|x| utf16(&x, false)).unwrap_or_default();
    let names: Vec<&str> = xml.split("<IMAGE ").skip(1).map(|i| i.split("<NAME>").nth(1).and_then(|n| n.split('<').next()).unwrap_or_default()).collect();
    let mut streams = HashMap::new();
    let mut images = vec![];
    for e in table.chunks_exact(50) {
        let x = res(e);
        if x.flags & 2 != 0 {
            images.push(x);
        } else {
            streams.insert(e.cut(30, 20).to_vec(), (x, e.le16(24)));
        }
    }
    let (part, parts) = (h.le16(40), h.le16(42));
    let mut entries: Vec<Entry> = vec![];
    let mut at = vec![];
    let many = images.len() > 1;
    for (n, &x) in images.iter().enumerate() {
        let d = whole(x)?;
        let root = if many {
            let name = names.get(n).copied().unwrap_or_default().replace(['/', '\\'], "_");
            let p = format!("{} {}", n + 1, name).trim().to_string();
            entries.push(Entry { path: p.clone(), dir: true, size: Some(0), ..Default::default() });
            at.push(None);
            format!("{p}/")
        } else {
            String::new()
        };
        // The security table comes first, then the root folder's record.
        let first = (d.le32(0).max(8) as usize).next_multiple_of(8);
        let mut seen = HashSet::new();
        let mut stack = vec![(d.le64(first + 16) as usize, root)];
        while let Some((mut o, prefix)) = stack.pop() {
            if o == 0 || !seen.insert(o) {
                continue;
            }
            while d.le64(o) > 8 && entries.len() < ENTRIES {
                let len = d.le64(o) as usize;
                let attrs = d.le32(o + 8) as u32;
                let mut hash = d.cut(o + 64, 20);
                let name = utf16(d.cut(o + 102, d.le16(o + 100)), false);
                let (dir, link) = (attrs & 16 != 0, attrs & 0x400 != 0);
                let mut next = o.saturating_add(len).next_multiple_of(8);
                for _ in 0..d.le16(o + 96) {
                    // Other streams; the one with no name is the file itself.
                    if d.le16(next + 36) == 0 && hash.iter().all(|b| *b == 0) {
                        hash = d.cut(next + 16, 20);
                    }
                    let n = d.le64(next) as usize;
                    if n < 38 {
                        break;
                    }
                    next = next.saturating_add(n).next_multiple_of(8);
                }
                let path = clean_name(&format!("{prefix}{name}"));
                let sub = d.le64(o + 16) as usize;
                if dir && !link {
                    stack.push((sub, format!("{path}/")));
                }
                let mtime = d.le64(o + 56);
                o = next;
                if name.is_empty() {
                    continue;
                }
                let empty = hash.iter().all(|b| *b == 0);
                let x = if dir || link || empty { None } else { streams.get(hash).copied() };
                entries.push(Entry {
                    path,
                    dir,
                    size: if dir || empty || link { Some(0) } else { x.map(|x| x.0.size) },
                    packed: x.map(|x| x.0.packed),
                    mtime,
                    attrs: attrs & 0x27,
                    method: match x {
                        Some((x, _)) if x.flags & 0x10 != 0 => "LZMS",
                        Some((x, _)) if x.flags & 4 != 0 => match method {
                            2 => "XPRESS",
                            4 => "LZX",
                            _ => "LZMS",
                        },
                        _ => "Store",
                    }
                    .into(),
                    ..Default::default()
                });
                // Without its data here, the file is in another part of the set.
                let gone = Res { packed: 0, flags: 0, at: u64::MAX / 2, size: 1 };
                at.push(if dir || empty || link { None } else { Some(x.filter(|x| x.1 == part).map_or(gone, |x| x.0)) });
            }
        }
    }
    w.at = at;
    let mut v = Volume::new("WIM", entries, w);
    if parts > 1 {
        v.warnings.push(format!("This is part {part} of {parts}. Files kept in the other parts can't be unpacked."));
    }
    Ok(v)
}
