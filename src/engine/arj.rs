//! ARJ archives. Methods 1 to 3 pack like LZH, whose library is used here.

use super::tree::*;
use super::*;

struct Item {
    at: u64,
    packed: u64,
    size: u64,
    method: usize,
    crc: u32,
    /// What the password's letters are shifted by, if it has one.
    lock: Option<u8>,
}

struct Arj {
    r: source::Reader,
    at: Vec<Item>,
}

pub struct Locked {
    info: Info,
    entries: Vec<Entry>,
    files: Arj,
    password: Option<String>,
}

/// One header: its fixed part with the names, and where the data after it is.
fn header(r: &mut source::Reader, at: u64) -> Result<Option<(Vec<u8>, u64)>> {
    let h = load(r, at, 4)?;
    if !h.is(0, b"\x60\xEA") {
        return bad("a file's header is unreadable");
    }
    let n = h.le16(2) as u64;
    if n == 0 {
        return Ok(None);
    }
    let d = load(r, at + 4, n + 4)?;
    if n > 2600 || crc32fast::hash(&d[..n as usize]) as u64 != d.le32(n as usize) {
        return bad("a file's header is damaged");
    }
    let mut next = at + 8 + n;
    loop {
        let x = load(r, next, 2)?.le16(0) as u64;
        next += 2;
        if x == 0 {
            return Ok(Some((d, next)));
        }
        next += x + 4;
    }
}

pub fn open(s: &Source, password: Option<&str>) -> Result<Box<dyn Archive>> {
    let mut r = s.raw()?;
    let Some((main, mut at)) = header(&mut r, 0)? else { return bad("the archive is empty") };
    let mut info = Info { format: "ARJ".into(), ..Default::default() };
    if main.u8(4) & 4 != 0 {
        info.warnings.push("This is one part of a set. Files that span parts can't be unpacked.".into());
    }
    let (mut entries, mut items) = (vec![], vec![]);
    loop {
        let (h, data) = match header(&mut r, at) {
            Ok(Some(h)) => h,
            Ok(None) => break,
            Err(e) if entries.is_empty() => return Err(e),
            Err(e) => {
                info.warnings.push(e.to_string());
                break;
            }
        };
        let (flags, kind) = (h.u8(4), h.u8(6));
        let name = h.cut(h.u8(0), 2600).split(|b| *b == 0).next().unwrap_or_default();
        let name = if matches!(h.u8(3), 0 | 10 | 11) { platform::decode_oem(name) } else { tarball::text(name) };
        let (packed, size) = (h.le32(12), h.le32(16));
        if kind != 4 && !name.is_empty() {
            let dir = kind == 3;
            let t = h.le32(8);
            let unix = matches!(h.u8(3), 2 | 8);
            entries.push(Entry {
                path: clean_name(&name),
                dir,
                size: Some(if dir { 0 } else { size }),
                packed: Some(packed),
                mtime: if unix { platform::ticks_from_unix(t as i64, 0) } else { platform::ticks_from_dos((t >> 16) as u16, t as u16) },
                attrs: if unix { 0 } else { h.le16(26) as u32 & 0x27 },
                crc: (!dir).then(|| h.le32(20) as u32),
                encrypted: flags & 1 != 0,
                method: format!("Method {}", h.u8(5)),
                ..Default::default()
            });
            items.push(Item { at: data, packed, size, method: h.u8(5), crc: h.le32(20) as u32, lock: (flags & 1 != 0).then(|| h.u8(7) as u8) });
        }
        at = data + packed;
    }
    Ok(Box::new(Locked { info, entries, files: Arj { r, at: items }, password: password.map(str::to_string) }))
}

/// The quick method: short codes with a unary start.
fn fastest(d: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut at = 0usize;
    let mut bit = || {
        let b = d.u8(at / 8) >> (7 - at % 8) & 1;
        at += 1;
        b
    };
    let mut number = |from: u32, to: u32, bit: &mut dyn FnMut() -> usize| {
        let (mut w, mut add) = (from, 0);
        while w < to && bit() == 1 {
            add += 1 << w;
            w += 1;
        }
        (0..w).fold(0, |a, _| a << 1 | bit()) + add
    };
    let mut v: Vec<u8> = Vec::with_capacity(size);
    while v.len() < size {
        let n = number(0, 7, &mut bit);
        if n == 0 {
            v.push((0..8).fold(0, |a, _| a << 1 | bit()) as u8);
            continue;
        }
        let back = number(9, 13, &mut bit) + 1;
        for _ in 0..(n + 2).min(size - v.len()) {
            let Some(&b) = v.len().checked_sub(back).and_then(|p| v.get(p)) else { return bad("a piece points outside itself") };
            v.push(b);
        }
    }
    Ok(v)
}

impl Arj {
    fn data(&mut self, i: usize, password: Option<&str>) -> Result<Vec<u8>> {
        let it = &self.at[i];
        if it.size > 2 << 30 {
            return Err(Error::Unsupported("files over 2 GB in ARJ".into()));
        }
        let mut d = load(&mut self.r, it.at, it.packed)?;
        if let Some(shift) = it.lock {
            let Some(p) = password.filter(|p| !p.is_empty()) else { return Err(Error::Password) };
            d.iter_mut().zip(p.as_bytes().iter().cycle()).for_each(|(b, p)| *b ^= p.wrapping_add(shift));
        }
        let v = match it.method {
            0 => d,
            1..=3 => {
                use delharc::decode::Decoder;
                let mut v = vec![0u8; it.size as usize];
                delharc::decode::Lh7Decoder::new(&d[..]).fill_buffer(&mut v).map_err(|e| Error::Corrupt(e.to_string())).map(|_| v)
            }
            .or_else(|e| if it.lock.is_some() { Err(Error::WrongPassword) } else { Err(e) })?,
            4 => fastest(&d, it.size as usize)?,
            _ => return Err(Error::Unsupported(format!("compression method {}", it.method))),
        };
        if crc32fast::hash(&v) != it.crc {
            return if it.lock.is_some() { Err(Error::WrongPassword) } else { bad("a checksum doesn't match") };
        }
        Ok(v)
    }
}

impl Archive for Locked {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn set_password(&mut self, p: &str) {
        self.password = Some(p.into());
    }
    fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        for i in (0..self.entries.len()).filter(|&i| want[i]) {
            ctx.check()?;
            ctx.name(&self.entries[i].path);
            sink.begin(i)?;
            let res = if self.entries[i].dir {
                Ok(())
            } else {
                let (files, pw) = (&mut self.files, self.password.as_deref());
                guard(|| files.data(i, pw)).and_then(|v| {
                    ctx.add(v.len() as u64);
                    sink.data(&v)
                })
            };
            single::finish(sink, i, res)?;
            ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }
}
