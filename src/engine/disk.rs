//! Virtual disks and disk images: VHD, VHDX, VMDK, VDI, QCOW2, DMG and plain
//! copies. Each is turned into a reader for the whole disk, then the
//! partitions on it are found and their file systems opened.

use super::source::{Slice, seek_to};
use super::tree::*;
use super::*;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

type R = source::Reader;

enum Place {
    Zero,
    /// Where the block starts in the image.
    At(u64),
    Packed(u64, u64),
}

enum Table {
    Vhd { table: u64, count: u64, skip: u64 },
    Vhdx { table: u64, ratio: u64 },
    Vdi { table: u64, count: u64, data: u64 },
    Vmdk { top: u64, per: u64, zlib: bool },
    Qcow { top: u64, count: u64, bits: u32, zstd: bool },
}

/// A disk whose blocks are scattered over the image.
struct Blocks {
    r: R,
    t: Table,
    block: u64,
    len: u64,
    pos: u64,
    /// Pieces of the tables, by where they are in the image.
    pages: HashMap<u64, Vec<u8>>,
    open: Option<(u64, Vec<u8>)>,
}

const PAGE: u64 = 64 * 1024;

impl Blocks {
    fn make(r: R, t: Table, block: u64, len: u64) -> Result<R> {
        if !(512..=256 << 20).contains(&block) || !block.is_power_of_two() {
            return bad("the block size of the disk is wrong");
        }
        Ok(Box::new(Blocks { r, t, block, len, pos: 0, pages: HashMap::new(), open: None }))
    }

    fn entry(&mut self, at: u64, n: usize, big: bool) -> Result<u64> {
        let page = at / PAGE;
        if !self.pages.contains_key(&page) {
            if self.pages.len() > 1024 {
                self.pages.clear();
            }
            self.r.seek(SeekFrom::Start(page * PAGE))?;
            let mut v = vec![];
            (&mut self.r).take(PAGE + 8).read_to_end(&mut v)?;
            self.pages.insert(page, v);
        }
        Ok(self.pages[&page].num((at % PAGE) as usize, n, big))
    }

    fn find(&mut self, b: u64) -> Result<Place> {
        Ok(match self.t {
            Table::Vhd { table, count, skip } => match self.entry(table + b * 4, 4, true)? {
                0xFFFF_FFFF => Place::Zero,
                _ if b >= count => Place::Zero,
                s => Place::At(s * 512 + skip),
            },
            Table::Vhdx { table, ratio } => {
                let e = self.entry(table + (b + b / ratio) * 8, 8, false)?;
                if e & 7 >= 6 { Place::At(e & !0xF_FFFF) } else { Place::Zero }
            }
            Table::Vdi { table, count, data } => match self.entry(table + b * 4, 4, false)? {
                0xFFFF_FFFE.. => Place::Zero,
                _ if b >= count => Place::Zero,
                n => Place::At(data + n * self.block),
            },
            Table::Vmdk { top, per, zlib } => {
                let gt = self.entry(top + b / per * 4, 4, false)?;
                let g = if gt < 2 { 0 } else { self.entry(gt * 512 + b % per * 4, 4, false)? };
                match (g, zlib) {
                    (0 | 1, _) => Place::Zero,
                    (g, false) => Place::At(g * 512),
                    (g, true) => {
                        let h = load(&mut self.r, g * 512, 12)?;
                        Place::Packed(g * 512 + 12, h.le32(8))
                    }
                }
            }
            Table::Qcow { top, count, bits, .. } => {
                let per = self.block / 8;
                if b / per >= count {
                    return Ok(Place::Zero);
                }
                let l2 = self.entry(top + b / per * 8, 8, true)? & 0x00FF_FFFF_FFFF_FE00;
                let e = if l2 == 0 { 0 } else { self.entry(l2 + b % per * 8, 8, true)? };
                if e >> 62 & 1 == 1 {
                    let x = 62 - (bits - 8);
                    let at = e & ((1 << x) - 1);
                    let sectors = (e >> x & ((1 << (bits - 8)) - 1)) + 1;
                    Place::Packed(at, sectors * 512 - (at & 511))
                } else if e & 1 == 1 || e & 0x00FF_FFFF_FFFF_FE00 == 0 {
                    Place::Zero
                } else {
                    Place::At(e & 0x00FF_FFFF_FFFF_FE00)
                }
            }
        })
    }

    fn unpack(&mut self, at: u64, n: u64) -> Result<Vec<u8>> {
        // The last block may end with the file, before its last sector is full.
        self.r.seek(SeekFrom::Start(at))?;
        let mut d = vec![];
        (&mut self.r).take(n.min(self.block * 2 + 4096)).read_to_end(&mut d)?;
        let mut v = match self.t {
            Table::Qcow { zstd: true, .. } => {
                let mut v = vec![];
                let r = ruzstd::decoding::StreamingDecoder::new(&d[..]).map_err(|e| Error::Corrupt(e.to_string()))?;
                r.take(self.block).read_to_end(&mut v)?;
                v
            }
            Table::Qcow { .. } => inflate(&d, self.block as usize, false)?,
            _ => inflate(&d, self.block as usize, true)?,
        };
        v.resize(self.block as usize, 0);
        Ok(v)
    }
}

impl Read for Blocks {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (b, o) = (self.pos / self.block, self.pos % self.block);
        let n = (buf.len() as u64).min(self.block - o).min(self.len.saturating_sub(self.pos)) as usize;
        if n == 0 {
            return Ok(0);
        }
        let n = match self.find(b)? {
            Place::Zero => {
                buf[..n].fill(0);
                n
            }
            Place::At(at) => {
                self.r.seek(SeekFrom::Start(at.checked_add(o).ok_or(io::ErrorKind::InvalidData)?))?;
                match self.r.read(&mut buf[..n])? {
                    0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                    n => n,
                }
            }
            Place::Packed(at, len) => {
                if self.open.as_ref().is_none_or(|x| x.0 != b) {
                    self.open = Some((b, self.unpack(at, len)?));
                }
                buf[..n].copy_from_slice(&self.open.as_ref().unwrap().1[o as usize..][..n]);
                n
            }
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Blocks {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = seek_to(to, self.pos, self.len)?;
        Ok(self.pos)
    }
}

/// Several readers one after the other.
struct Chain {
    parts: Vec<(u64, u64, Option<R>)>,
    pos: u64,
    len: u64,
}

impl Read for Chain {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some((at, len, r)) = self.parts.iter_mut().find(|p| self.pos >= p.0 && self.pos < p.0 + p.1) else { return Ok(0) };
        let o = self.pos - *at;
        let n = (buf.len() as u64).min(*len - o) as usize;
        let n = match r {
            None => {
                buf[..n].fill(0);
                n
            }
            Some(r) => {
                r.seek(SeekFrom::Start(o))?;
                match r.read(&mut buf[..n])? {
                    0 if n > 0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                    n => n,
                }
            }
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Chain {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = seek_to(to, self.pos, self.len)?;
        Ok(self.pos)
    }
}

fn parent<T>() -> Result<T> {
    Err(Error::Unsupported("this disk only holds the changes to another one".into()))
}

fn vhd(s: &Source, foot: &[u8]) -> Result<R> {
    let mut r = s.raw()?;
    let size = foot.be64(48);
    match foot.be32(60) {
        2 => Ok(Box::new(Slice::new(r, 0, size))),
        3 => {
            let h = load(&mut r, foot.be64(16), 1024)?;
            if !h.is(0, b"cxsparse") {
                return bad("the disk's header is unreadable");
            }
            let block = h.be32(32);
            let skip = (block / 4096).max(1).next_multiple_of(512);
            Blocks::make(r, Table::Vhd { table: h.be64(16), count: h.be32(28), skip }, block, size)
        }
        4 => parent(),
        _ => bad("the disk's type is unknown"),
    }
}

fn vdi(s: &Source, h: &[u8]) -> Result<R> {
    if h.le32(0x4C) > 2 {
        return parent();
    }
    let t = Table::Vdi { table: h.le32(0x154), count: h.le32(0x180), data: h.le32(0x158) };
    Blocks::make(s.raw()?, t, h.le32(0x178), h.le64(0x170))
}

fn guid(s: &str) -> Vec<u8> {
    let h: Vec<u8> = s.split('-').flat_map(|p| {
        let b: Vec<u8> = (0..p.len() / 2).map(|i| u8::from_str_radix(&p[i * 2..i * 2 + 2], 16).unwrap()).collect();
        b
    }).collect();
    [h[3], h[2], h[1], h[0], h[5], h[4], h[7], h[6]].into_iter().chain(h[8..].iter().copied()).collect()
}

fn vhdx(s: &Source) -> Result<R> {
    let mut r = s.raw()?;
    let reg = load(&mut r, 192 << 10, 64 << 10)?;
    let region = |id: &str| {
        let id = guid(id);
        (0..reg.le32(8).min(2047) as usize).map(|i| 16 + i * 32).find(|&o| reg.is(o, &id)).map(|o| reg.le64(o + 16))
    };
    let (Some(table), Some(meta)) = (region("2DC27766-F623-4200-9D64-115E9BFD4A08"), region("8B7CA206-4790-4B9A-B8FE-575F050F886E")) else {
        return bad("the disk's tables are missing");
    };
    let m = load(&mut r, meta, 64 << 10)?;
    let mut item = |id: &str, n| {
        let id = guid(id);
        let o = (0..m.le16(10).min(2047)).map(|i| 32 + i * 32).find(|&o| m.is(o, &id));
        o.map_or(bad("a setting of the disk is missing"), |o| load(&mut r, meta + m.le32(o + 16), n))
    };
    let p = item("CAA16737-FA36-4D43-B3B6-33F0AA44E76B", 8)?;
    let size = item("2FA54224-CD1B-4876-B211-5DBED83BF4B8", 8)?.le64(0);
    let sector = item("8141BF1D-A96F-4709-BA47-F233A8FAAB5F", 4)?.le32(0);
    if p.le32(4) & 2 != 0 {
        return parent();
    }
    let block = p.le32(0);
    let ratio = (sector << 23).checked_div(block).unwrap_or(0).max(1);
    Blocks::make(r, Table::Vhdx { table, ratio }, block, size)
}

fn qcow(s: &Source, h: &[u8]) -> Result<R> {
    let v = h.be32(4);
    if h.be64(8) != 0 {
        return parent();
    }
    if h.be32(32) != 0 {
        return Err(Error::Unsupported("encrypted disk images".into()));
    }
    let flags = if v >= 3 { h.be64(72) } else { 0 };
    let bits = h.be32(20) as u32;
    if v < 2 || flags & 0x14 != 0 || !(9..=21).contains(&bits) {
        return Err(Error::Unsupported("this kind of QCOW disk".into()));
    }
    let t = Table::Qcow { top: h.be64(40), count: h.be32(36), bits, zstd: flags & 8 != 0 && h.u8(104) == 1 };
    Blocks::make(s.raw()?, t, 1 << bits, h.be64(24))
}

fn vmdk_sparse(s: &Source) -> Result<R> {
    let mut r = s.raw()?;
    let mut h = load(&mut r, 0, 512)?;
    if h.le64(56) == u64::MAX {
        // Written in one go, so the real header came last.
        h = load(&mut r, s.len()?.saturating_sub(1024), 512)?;
    }
    if !h.is(0, b"KDMV") {
        return bad("the disk's header is unreadable");
    }
    let zlib = h.le16(77) == 1;
    let (per, grain) = (h.le32(44), h.le64(20).saturating_mul(512));
    if per == 0 || per > 1 << 20 {
        return bad("the disk's tables are wrong");
    }
    Blocks::make(r, Table::Vmdk { top: h.le64(56).saturating_mul(512), per, zlib }, grain, h.le64(12).saturating_mul(512))
}

/// A VMDK can be a text that lists the files holding the data.
fn vmdk_text(s: &Source, text: &str) -> Result<R> {
    if text.lines().any(|l| l.to_ascii_lowercase().replace(' ', "").strip_prefix("parentcid=").is_some_and(|p| p != "ffffffff")) {
        return parent();
    }
    let mut c = Chain { parts: vec![], pos: 0, len: 0 };
    for l in text.lines().filter(|l| l.starts_with("RW ") || l.starts_with("RDONLY ")) {
        let mut w = l.split_whitespace().skip(1);
        let len = w.next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0).saturating_mul(512);
        let kind = w.next().unwrap_or_default();
        let r: Option<R> = if kind == "ZERO" {
            None
        } else {
            let name = l.split('"').nth(1).unwrap_or_default();
            // Only files next to this one, never a path of the disk's choosing.
            if name.is_empty() || name.contains(['/', '\\', ':']) || name == ".." {
                return Err(Error::Unsupported("a disk with parts in other folders".into()));
            }
            let Some(dir) = s.path.as_ref().and_then(|p| p.parent()) else {
                return Err(Error::Unsupported("a disk in several files, inside an archive".into()));
            };
            let f = Source::file(&dir.join(name))?;
            Some(if kind == "SPARSE" {
                vmdk_sparse(&f)?
            } else {
                let at = l.rsplit('"').next().and_then(|n| n.trim().parse::<u64>().ok()).unwrap_or(0).saturating_mul(512);
                Box::new(Slice::new(f.raw()?, at, len))
            })
        };
        c.parts.push((c.len, len, r));
        c.len = c.len.saturating_add(len);
    }
    if c.parts.is_empty() {
        return bad("the disk's list of files is empty");
    }
    Ok(Box::new(c))
}

fn text_of(d: &[u8]) -> Option<&str> {
    let d = &d[..d.iter().position(|b| *b == 0).unwrap_or(d.len())];
    std::str::from_utf8(d).ok().filter(|s| s.trim_start().starts_with("# Disk DescriptorFile"))
}

/// The whole disk inside an image, and what kind of image it is.
fn whole(s: &Source) -> Result<Option<(&'static str, R)>> {
    let head = s.head(2048)?;
    let len = s.len()?;
    let tail = if len >= 512 { load(&mut s.raw()?, len - 512, 512)? } else { vec![] };
    Ok(Some(if head.is(0, b"vhdxfile") {
        ("VHDX", vhdx(s)?)
    } else if head.is(0, b"QFI\xFB") {
        ("QCOW2", qcow(s, &head)?)
    } else if head.is(0x40, b"\x7F\x10\xDA\xBE") {
        ("VDI", vdi(s, &head)?)
    } else if head.is(0, b"KDMV") {
        ("VMDK", vmdk_sparse(s)?)
    } else if text_of(&head).is_some() {
        ("VMDK", vmdk_text(s, text_of(&s.head(1 << 20)?).unwrap_or_default())?)
    } else if head.is(0, b"\x3A\xFF\x26\xED") {
        ("Android image", firmware::android(s)?)
    } else if head.is(0, b"sprs") {
        ("DMG", firmware::sparseimage(s)?)
    } else if tail.is(0, b"koly") {
        ("DMG", dmg::reader(s, &tail)?)
    } else if tail.is(0, b"conectix") {
        ("VHD", vhd(s, &tail)?)
    } else if head.is(0, b"encrcdsa") {
        return Err(Error::Unsupported("encrypted DMG images".into()));
    } else {
        return Ok(None);
    }))
}

struct Part {
    at: u64,
    len: u64,
    name: String,
}

/// The partitions, by any of the three tables in use.
fn partitions(s: &Source) -> Result<Vec<Part>> {
    let mut r = s.raw()?;
    let len = s.len()?;
    let h = s.head(8192)?;
    let mut v: Vec<Part> = vec![];
    for sector in [512u64, 4096] {
        let g = h.cut(sector as usize, 512);
        if g.is(0, b"EFI PART") {
            let (n, size) = (g.le32(80).min(1024), g.le32(84).clamp(128, 4096));
            let t = load(&mut r, g.le64(72).saturating_mul(sector), n * size)?;
            for e in t.chunks(size as usize).filter(|e| e.cut(0, 16).iter().any(|b| *b != 0)) {
                let (a, b) = (e.le64(32), e.le64(40));
                let name = utf16(e.cut(56, 72), false);
                let size = b.saturating_sub(a).saturating_add(1).saturating_mul(sector);
                v.push(Part { at: a.saturating_mul(sector), len: size, name: name.trim_end_matches('\0').into() });
            }
            break;
        }
    }
    if v.is_empty() && (h.is(512, b"PM") || h.is(2048, b"PM")) {
        let block = if h.is(512, b"PM") { 512u64 } else { 2048 };
        let n = h.be32(block as usize + 4).min(256);
        let t = load(&mut r, block, n * block)?;
        for e in t.chunks(block as usize) {
            let text = |o| String::from_utf8_lossy(e.cut(o, 32)).trim_end_matches('\0').to_string();
            let kind = text(48);
            if !matches!(kind.as_str(), "Apple_partition_map" | "Apple_Free" | "Apple_Driver_ATAPI") {
                v.push(Part { at: e.be32(8) * block, len: e.be32(12) * block, name: text(16) });
            }
        }
    }
    if v.is_empty() && h.is(510, b"\x55\xAA") {
        let read = |t: &[u8], i: usize| {
            let e = t.cut(446 + i * 16, 16);
            (e.u8(4), e.le32(8) * 512, e.le32(12) * 512)
        };
        for i in 0..4 {
            let (kind, at, size) = read(&h, i);
            if matches!(kind, 5 | 0xF | 0x85) {
                let mut next = at;
                for _ in 0..128 {
                    let Ok(t) = load(&mut r, next, 512) else { break };
                    let (k, a, n) = read(&t, 0);
                    if k != 0 && n != 0 {
                        v.push(Part { at: next + a, len: n, name: String::new() });
                    }
                    match read(&t, 1) {
                        (0, ..) => break,
                        (_, a, _) => next = at + a,
                    }
                }
            } else if kind != 0 && size != 0 {
                v.push(Part { at, len: size, name: String::new() });
            }
        }
    }
    v.retain(|p| p.at < len && p.len > 0);
    v.iter_mut().for_each(|p| p.len = p.len.min(len - p.at));
    Ok(v)
}

/// Opens the file system a source starts with, if it's one we know.
pub fn filesystem(s: &Source) -> Result<Option<Volume>> {
    let h = s.head(40 << 10)?;
    guard(|| {
        Ok(Some(if h.is(3, b"NTFS    ") {
            volumes::ntfs(s)?
        } else if h.is(3, b"EXFAT   ") {
            fat::exfat(s)?
        } else if h.is(0x438, b"\x53\xEF") {
            volumes::ext(s)?
        } else if h.is(1024, b"H+") || h.is(1024, b"HX") {
            hfs::open(s)?
        } else if h.is(32, b"NXSB") {
            apfs::open(s)?
        } else if h.is(0, b"\x45\x3D\xCD\x28") {
            firmware::cramfs(s)?
        } else if h.is(0, b"hsqs") {
            squash::open(s)?
        } else if h.is(510, b"\x55\xAA") && fat::looks_like(&h) {
            fat::open(s)?
        } else if h.is(32769, b"CD001") || h.is(32769, b"BEA01") {
            udf::open(s)?
        } else {
            return Ok(None);
        }))
    })
}

fn known_blank(s: &Source) -> Option<&'static str> {
    let h = s.head(1024).ok()?;
    h.is(3, b"-FVE-FS-").then_some("BitLocker")
}

/// A partition we can't look into, handed out as it is.
struct Raw(Source);

impl Files for Raw {
    fn file(&mut self, _: usize, out: Out) -> Result<()> {
        copy(&mut self.0.raw()?, 0, self.0.len()?, out)
    }
}

fn raw(s: Source) -> Volume {
    let kind = known_blank(&s);
    let e = Entry { path: "partition.img".into(), size: s.len().ok(), method: "Store".into(), ..Default::default() };
    let mut v = Volume::new(kind.unwrap_or("unknown"), vec![e], Raw(s));
    if let Some(k) = kind {
        v.warnings.push(format!("Creel can't look into {k}, so this part is shown as one file."));
    }
    v
}

pub fn open(s: &Source) -> Result<Option<Box<dyn Archive>>> {
    let (kind, disk) = match whole(s)? {
        Some((kind, _)) => {
            let image = s.clone();
            let open = move || whole(&image)?.map(|w| w.1).ok_or(Error::NotArchive);
            (kind, Source::made(&s.name, Arc::new(open)))
        }
        None => ("", s.clone()),
    };
    let name = |fs: &str| if kind.is_empty() { fs.to_string() } else { format!("{kind}, {fs}") };
    if let Some(mut v) = filesystem(&disk)? {
        v.format = name(&v.format);
        return Ok(Some(v.archive()));
    }
    let mut parts = vec![];
    for (i, p) in partitions(&disk)?.into_iter().enumerate() {
        let d = disk.part("partition", p.at, p.len);
        let v = match filesystem(&d) {
            Ok(Some(v)) => v,
            Ok(None) => raw(d),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                let mut v = raw(d);
                v.warnings.push(e.to_string());
                v
            }
        };
        let title = [p.name.as_str(), v.label.as_str()].into_iter().find(|s| !s.trim().is_empty()).unwrap_or("Partition").trim().replace(['/', '\\'], "_");
        parts.push((format!("{} {title}", i + 1), v));
    }
    let real: Vec<usize> = (0..parts.len()).filter(|&i| parts[i].1.format != "unknown").collect();
    if let ([one], false) = (&real[..], kind.is_empty() && parts.is_empty()) {
        // The rest is a boot or spare area of no interest.
        if parts.len() - 1 == parts.iter().filter(|p| p.1.format == "unknown" && p.1.entries[0].size.unwrap_or(0) < 256 << 20).count() {
            let mut v = parts.swap_remove(*one).1;
            v.format = name(&v.format);
            return Ok(Some(v.archive()));
        }
    }
    if parts.is_empty() {
        if kind.is_empty() {
            return Ok(None);
        }
        let mut v = raw(disk);
        v.entries[0].path = "disk.img".into();
        v.format = kind.into();
        return Ok(Some(v.archive()));
    }
    Ok(Some(Box::new(Tree::join(if kind.is_empty() { "Disk image".into() } else { kind.into() }, parts))))
}
