//! FAT12, FAT16, FAT32 and exFAT.

use super::tree::*;
use super::*;
use std::collections::HashSet;
use std::io::{Read, Seek};

struct Fat {
    r: source::Reader,
    bits: u32,
    fat: u64,
    data: u64,
    cluster: u64,
    count: u64,
    /// The part of the table last looked at.
    page: (u64, Vec<u8>),
    /// First cluster, size, and whether the clusters simply follow each other.
    at: Vec<(u64, u64, bool)>,
}

impl Fat {
    fn next(&mut self, c: u64) -> Result<u64> {
        let (o, n) = match self.bits {
            12 => (c + c / 2, 2),
            16 => (c * 2, 2),
            _ => (c * 4, 4),
        };
        let p = o / 65536;
        if self.page.0 != p || self.page.1.is_empty() {
            self.r.seek(io::SeekFrom::Start(self.fat + p * 65536))?;
            let mut v = vec![];
            (&mut self.r).take(65540).read_to_end(&mut v)?;
            self.page = (p, v);
        }
        let v = self.page.1.num((o % 65536) as usize, n, false);
        Ok(match self.bits {
            12 if c % 2 == 1 => v >> 4,
            12 => v & 0xFFF,
            32 => v & 0x0FFF_FFFF,
            _ => v,
        })
    }

    /// Hands out a chain of clusters, up to `size` bytes.
    fn chain(&mut self, mut c: u64, mut size: u64, straight: bool, out: Out) -> Result<()> {
        let mut steps = 0;
        while size > 0 {
            if c < 2 || c >= self.count + 2 || steps > self.count {
                return bad("the list of a file's pieces is broken");
            }
            // Read neighbors in one go.
            let (first, mut n) = (c, 1u64);
            loop {
                steps += 1;
                let next = if straight { c + 1 } else { self.next(c)? };
                let go = next == c + 1 && n * self.cluster < size;
                c = next;
                if !go {
                    break;
                }
                n += 1;
            }
            let k = size.min(n * self.cluster);
            copy(&mut self.r, self.data + (first - 2) * self.cluster, k, out)?;
            size -= k;
        }
        Ok(())
    }

    /// A folder's records, as long as its chain goes.
    fn folder(&mut self, first: u64, size: Option<u64>, straight: bool) -> Result<Vec<u8>> {
        let (mut v, mut c) = (vec![], first);
        let most = size.unwrap_or(TABLE).min(TABLE);
        while c >= 2 && c < self.count + 2 && (v.len() as u64) < most {
            v.extend(load(&mut self.r, self.data + (c - 2) * self.cluster, self.cluster)?);
            c = if straight { c + 1 } else { self.next(c)? };
            // A chain that bites its own tail.
            if v.len() as u64 > self.count * self.cluster {
                return bad("a folder never ends");
            }
        }
        Ok(v)
    }
}

impl Files for Fat {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        let (c, size, straight) = self.at[i];
        self.chain(c, size, straight, out)
    }
}

pub fn looks_like(h: &[u8]) -> bool {
    matches!(h.u8(0), 0xEB | 0xE9) && matches!(h.le16(11), 512 | 1024 | 2048 | 4096) && h.u8(13).is_power_of_two() && matches!(h.u8(16), 1 | 2) && h.le16(14) > 0
}

fn time(date: usize, time: usize) -> u64 {
    if date == 0 { 0 } else { platform::ticks_from_dos(date as u16, time as u16) }
}

pub fn open(s: &Source) -> Result<Volume> {
    let h = s.head(512)?;
    let sector = h.le16(11) as u64;
    let per = h.u8(13) as u64;
    let total = if h.le16(19) != 0 { h.le16(19) as u64 } else { h.le32(32) };
    let size = if h.le16(22) != 0 { h.le16(22) as u64 } else { h.le32(36) };
    let fat = h.le16(14) as u64;
    let root = fat + h.u8(16) as u64 * size;
    let root_len = (h.le16(17) as u64 * 32).div_ceil(sector);
    let data = root + root_len;
    let count = total.saturating_sub(data) / per;
    let bits = if h.le16(22) == 0 && h.le16(17) == 0 { 32 } else if count < 4085 { 12 } else { 16 };
    let mut f = Fat { r: s.raw()?, bits, fat: fat * sector, data: data * sector, cluster: per * sector, count, page: (0, vec![]), at: vec![] };
    let first = if bits == 32 { f.folder(h.le32(44), None, false)? } else { load(&mut f.r, root * sector, root_len * sector)? };
    let (mut entries, mut label): (Vec<Entry>, String) = (vec![], String::new());
    let mut seen = HashSet::new();
    let mut stack = vec![(first, String::new())];
    while let Some((d, prefix)) = stack.pop() {
        let mut long: Vec<u8> = vec![];
        for e in d.chunks_exact(32) {
            match e[0] {
                0 => break,
                0xE5 => {
                    long.clear();
                    continue;
                }
                _ => {}
            }
            let attrs = e[11];
            if attrs & 0x3F == 0x0F {
                // Long names come in pieces, last piece first.
                let mut p = [&e[1..11], &e[14..26], &e[28..32]].concat();
                if e[0] & 0x40 == 0 {
                    p.extend_from_slice(&long);
                }
                long = p;
                continue;
            }
            let mut raw = e[..11].to_vec();
            if raw[0] == 5 {
                raw[0] = 0xE5;
            }
            let name = std::mem::take(&mut long);
            if attrs & 8 != 0 {
                label = platform::decode_oem(&raw).trim().to_string();
                continue;
            }
            let short = || {
                let part = |b: &[u8], lower: bool| {
                    let s = platform::decode_oem(b).trim_end().to_string();
                    if lower { s.to_lowercase() } else { s }
                };
                let (a, b) = (part(&raw[..8], e[12] & 8 != 0), part(&raw[8..], e[12] & 16 != 0));
                if b.is_empty() { a } else { format!("{a}.{b}") }
            };
            let name = if name.is_empty() { short() } else { utf16(&name, false).split('\0').next().unwrap_or_default().to_string() };
            if name == "." || name == ".." || entries.len() > ENTRIES {
                continue;
            }
            let c = e.le16(26) as u64 | if bits == 32 { (e.le16(20) as u64) << 16 } else { 0 };
            let dir = attrs & 16 != 0;
            let path = clean_name(&format!("{prefix}{name}"));
            if dir && seen.insert(c) {
                stack.push((f.folder(c, None, false)?, format!("{path}/")));
            }
            let size = if dir { 0 } else { e.le32(28) };
            entries.push(Entry { path, dir, size: Some(size), mtime: time(e.le16(24), e.le16(22)), attrs: attrs as u32 & 0x27, method: "Store".into(), ..Default::default() });
            f.at.push((c, size, false));
        }
    }
    let mut v = Volume::new(&format!("FAT{bits}"), entries, f);
    v.label = label;
    Ok(v)
}

pub fn exfat(s: &Source) -> Result<Volume> {
    let h = s.head(512)?;
    let (sb, cb) = (h.u8(108) as u32, h.u8(109) as u32);
    if !(9..=12).contains(&sb) || sb + cb > 25 {
        return bad("the disk's header is wrong");
    }
    let cluster = 1u64 << (sb + cb);
    let mut f = Fat { r: s.raw()?, bits: 33, fat: h.le32(80) << sb, data: h.le32(88) << sb, cluster, count: h.le32(92), page: (0, vec![]), at: vec![] };
    let (mut entries, mut label): (Vec<Entry>, String) = (vec![], String::new());
    let mut seen = HashSet::new();
    let mut stack = vec![(f.folder(h.le32(96), None, false)?, String::new())];
    while let Some((d, prefix)) = stack.pop() {
        let mut i = 0;
        while let Some(e) = d.get(i..i + 32) {
            i += 32;
            match e[0] {
                0 => break,
                0x83 => label = utf16(e.cut(2, e.u8(1).min(11) * 2), false),
                0x85 => {
                    let more = d.cut(i, e.u8(1) * 32);
                    i += more.len();
                    let Some(x) = more.chunks_exact(32).find(|x| x[0] == 0xC0) else { continue };
                    let name: Vec<u8> = more.chunks_exact(32).filter(|x| x[0] == 0xC1).flat_map(|x| x[2..32].to_vec()).collect();
                    let name = utf16(name.cut(0, x.u8(3) * 2), false);
                    let (attrs, straight, c, size) = (e.le16(4), x[1] & 2 != 0, x.le32(20), x.le64(24));
                    let dir = attrs & 16 != 0;
                    let path = clean_name(&format!("{prefix}{name}"));
                    if entries.len() > ENTRIES {
                        break;
                    }
                    if dir && size > 0 && seen.insert(c) {
                        stack.push((f.folder(c, Some(size), straight)?, format!("{path}/")));
                    }
                    let mut t = time(e.le16(14), e.le16(12));
                    if e[22] & 0x80 != 0 && t != 0 {
                        // Kept with its distance from UTC, in quarters of an hour.
                        let off = ((e[22] << 1) as i8 >> 1) as i64 * 15 * 60 * 10_000_000;
                        t = platform::utc_to_local(t).saturating_add_signed(-off);
                    }
                    let size = if dir { 0 } else { size };
                    entries.push(Entry { path, dir, size: Some(size), mtime: t, attrs: attrs as u32 & 0x27, method: "Store".into(), ..Default::default() });
                    f.at.push((c, size, straight));
                }
                _ => {}
            }
        }
    }
    let mut v = Volume::new("exFAT", entries, f);
    v.label = label;
    Ok(v)
}
