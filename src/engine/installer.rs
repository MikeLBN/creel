//! Installers: Windows Installer packages (MSI) through the msi library, and
//! programs made with NSIS.

use super::tree::*;
use super::*;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

// MSI

struct Msi {
    source: Source,
    /// Where each cabinet comes from.
    cabs: Vec<String>,
    /// The cabinet and the name in it, per entry.
    at: Vec<(usize, String)>,
    open: Option<(usize, Box<dyn Archive>, HashMap<String, usize>)>,
}

/// Lets one entry through and passes its data on.
struct One<'a>(Out<'a>, Result<()>);

impl Sink for One<'_> {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, d: &[u8]) -> Result<()> {
        (self.0)(d)
    }
    fn end(&mut self, _: usize, r: Result<()>) -> Result<()> {
        self.1 = r;
        Ok(())
    }
}

/// Names are kept as "SHORT|Long name", and folders as "target:source".
fn long(s: &str) -> &str {
    let s = s.split(':').next().unwrap_or(s);
    s.rsplit('|').next().unwrap_or(s)
}

pub fn msi(s: &Source) -> Result<Volume> {
    let mut p = ::msi::Package::open(s.reader()?).map_err(|_| Error::NotArchive)?;
    let mut table = |name: &str, cols: &[&str]| -> Result<Vec<Vec<::msi::Value>>> {
        if !p.has_table(name) {
            return Ok(vec![]);
        }
        let at: Vec<usize> = {
            let t = p.get_table(name).unwrap();
            cols.iter().map(|c| t.columns().iter().position(|x| x.name() == *c).unwrap_or(usize::MAX)).collect()
        };
        let rows = p.select_rows(::msi::Select::table(name)).map_err(Error::from)?;
        Ok(rows.map(|r| at.iter().map(|&i| if i < r.len() { r[i].clone() } else { ::msi::Value::Null }).collect()).collect())
    };
    let text = |v: &::msi::Value| v.as_str().unwrap_or_default().to_string();
    let files = table("File", &["File", "Component_", "FileName", "FileSize", "Sequence"])?;
    let components = table("Component", &["Component", "Directory_"])?;
    let folders = table("Directory", &["Directory", "Directory_Parent", "DefaultDir"])?;
    let mut media: Vec<(i32, String)> = table("Media", &["LastSequence", "Cabinet"])?.iter().map(|m| (m[0].as_int().unwrap_or(0), text(&m[1]))).collect();
    if files.is_empty() {
        return Err(Error::Unsupported("this installer holds no files of its own".into()));
    }
    media.sort();
    let folders: HashMap<String, (String, String)> = folders.iter().map(|d| (text(&d[0]), (text(&d[1]), text(&d[2])))).collect();
    let components: HashMap<String, String> = components.iter().map(|c| (text(&c[0]), text(&c[1]))).collect();
    let place = |id: &str| {
        let (mut path, mut id) = (vec![], id.to_string());
        while let Some((parent, name)) = folders.get(&id) {
            if parent.is_empty() || *parent == id || path.len() > 64 {
                break;
            }
            let n = long(name);
            if n != "." {
                // Folders of Windows itself go by their name in the package.
                path.push(if n.is_empty() { id.clone() } else { n.to_string() });
            }
            id = parent.clone();
        }
        path.reverse();
        path.join("/")
    };
    let mut rows: Vec<_> = files.iter().map(|f| (f[4].as_int().unwrap_or(0), f)).collect();
    rows.sort_by_key(|r| r.0);
    let (mut entries, mut at) = (vec![], vec![]);
    for (n, f) in rows {
        let dir = components.get(&text(&f[1])).map(|d| place(d)).unwrap_or_default();
        let name = text(&f[2]);
        let path = clean_name(&format!("{dir}/{}", long(&name)));
        let cab = media.iter().position(|m| n <= m.0).unwrap_or(0);
        entries.push(Entry { path, size: Some(f[3].as_int().unwrap_or(0) as u32 as u64), method: "CAB".into(), ..Default::default() });
        at.push((cab, text(&f[0])));
    }
    let cabs = media.into_iter().map(|m| m.1).collect();
    let mut v = Volume::new("MSI", entries, Msi { source: s.clone(), cabs, at, open: None });
    v.label = p.summary_info().subject().unwrap_or_default().to_string();
    Ok(v)
}

impl Msi {
    fn cabinet(&self, i: usize) -> Result<Source> {
        let name = self.cabs.get(i).map(String::as_str).unwrap_or_default();
        if let Some(inside) = name.strip_prefix('#') {
            let mut p = ::msi::Package::open(self.source.reader()?)?;
            let mut v = vec![];
            p.read_stream(inside)?.read_to_end(&mut v)?;
            return Ok(Source::memory(inside, v));
        }
        if name.is_empty() || name.contains(['/', '\\', ':']) || name == ".." {
            return Err(Error::Unsupported("files that lie beside the installer".into()));
        }
        match self.source.path.as_ref().and_then(|p| p.parent()) {
            Some(d) if d.join(name).is_file() => Source::file(&d.join(name)),
            _ => bad(&format!("{name} isn't beside the installer")),
        }
    }
}

impl Files for Msi {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        let (cab, name) = self.at[i].clone();
        if self.open.as_ref().is_none_or(|o| o.0 != cab) {
            let a = cabinet::open(&self.cabinet(cab)?)?;
            let names = a.entries().iter().enumerate().map(|(i, e)| (e.path.clone(), i)).collect();
            self.open = Some((cab, a, names));
        }
        let (_, a, names) = self.open.as_mut().unwrap();
        let Some(&k) = names.get(&clean_name(&name)) else { return bad("the installer doesn't hold this file") };
        let mut want = vec![false; a.entries().len()];
        want[k] = true;
        let mut one = One(out, Ok(()));
        a.read(&want, &Ctx::default(), &mut one)?;
        one.1
    }
}

// NSIS

#[derive(Clone, Copy, PartialEq)]
enum Method {
    Store,
    Deflate,
    Lzma(bool),
}

struct Nsis {
    source: Source,
    method: Method,
    solid: bool,
    /// Start of the data in the file, or in the unpacked stream when solid.
    base: u64,
    at: Vec<u64>,
    /// The solid stream and how far it has been read.
    stream: Option<(Box<dyn Read + Send>, u64)>,
}

fn unpacker(mut r: Box<dyn Read + Send>, m: Method) -> Result<Box<dyn Read + Send>> {
    Ok(match m {
        Method::Store => r,
        Method::Deflate => Box::new(flate2::read::DeflateDecoder::new(r)),
        Method::Lzma(filter) => {
            let mut h = vec![0u8; 5 + usize::from(filter)];
            r.read_exact(&mut h)?;
            if filter && h[0] != 0 {
                return Err(Error::Unsupported("this kind of NSIS installer".into()));
            }
            let h = &h[usize::from(filter)..];
            let dict = h.le32(1) as u32;
            if dict > 1 << 30 {
                return bad("the dictionary is far too big");
            }
            Box::new(lzma_rust2::LzmaReader::new_with_props(r, u64::MAX, h[0], dict, None)?)
        }
    })
}

fn is_lzma(b: &[u8]) -> Option<Method> {
    let plain = |b: &[u8]| b.is(0, b"\x5D\0\0") && b.u8(5) == 0 && b.u8(6) & 0x80 == 0;
    if plain(b) {
        Some(Method::Lzma(false))
    } else if b.u8(0) <= 1 && plain(b.cut(1, 32)) {
        Some(Method::Lzma(true))
    } else {
        None
    }
}

/// Finds the NSIS header, which starts on a multiple of 512 bytes.
pub fn find(s: &Source) -> Result<Option<u64>> {
    let h = s.head(8 << 20)?;
    Ok((0..h.len() / 512).map(|i| i * 512).find(|&o| h.is(o + 4, b"\xEF\xBE\xAD\xDENullsoftInst")).map(|o| o as u64))
}

struct Strings<'a> {
    d: &'a [u8],
    wide: bool,
    /// Version 3 marks its variables with small numbers.
    three: bool,
}

const VARS: [&str; 12] = ["$CMDLINE", "$INSTDIR", "$OUTDIR", "$EXEDIR", "$LANGUAGE", "$TEMP", "$PLUGINSDIR", "$EXEPATH", "$EXEFILE", "$HWNDPARENT", "$_CLICK", "$_OUTDIR"];

fn var(n: usize) -> String {
    match n {
        0..=9 => format!("${n}"),
        10..=19 => format!("$R{}", n - 10),
        n => VARS.get(n - 20).map_or(format!("$_{n}_"), |s| s.to_string()),
    }
}

impl Strings<'_> {
    fn get(&self, at: u64) -> String {
        let step = if self.wide { 2 } else { 1 };
        let mut o = at as usize * step;
        let mut s = String::new();
        let (mut raw, mut wide): (Vec<u8>, Vec<u16>) = (vec![], vec![]);
        let flush = |s: &mut String, raw: &mut Vec<u8>, wide: &mut Vec<u16>| {
            s.push_str(&String::from_utf16_lossy(wide));
            s.push_str(&tarball::text(raw));
            raw.clear();
            wide.clear();
        };
        for _ in 0..4096 {
            let c = self.d.num(o, step, false) as usize;
            o += step;
            if c == 0 {
                break;
            }
            // Language, folder, variable, plain character.
            let code = match (self.wide, self.three) {
                (_, true) if c <= 4 => c,
                (false, false) if c >= 252 => 256 - c,
                (true, false) if (0xE000..=0xE003).contains(&c) => [4, 3, 2, 1][c - 0xE000],
                _ => 0,
            };
            if code == 0 {
                if self.wide { wide.push(c as u16) } else { raw.push(c as u8) }
                continue;
            }
            let (a, b) = (self.d.u8(o), self.d.u8(o + 1));
            if code == 4 {
                if self.wide { wide.push(self.d.le16(o) as u16) } else { raw.push(a as u8) }
                o += step;
                continue;
            }
            o += 2;
            flush(&mut s, &mut raw, &mut wide);
            let n = if self.wide && !self.three { self.d.le16(o - 2) & 0x7FFF } else { (a & 0x7F) | (b & 0x7F) << 7 };
            match code {
                3 => s.push_str(&var(n)),
                2 => s.push_str("$FOLDER"),
                _ => s.push_str("$LANG"),
            }
        }
        flush(&mut s, &mut raw, &mut wide);
        s
    }
}

pub fn nsis(s: &Source, at: u64) -> Result<Volume> {
    let mut r = s.raw()?;
    let first = load(&mut r, at, 28)?;
    let (size, start) = (first.le32(20), at + 28);
    let sig = load(&mut r, start, 12)?;
    let tail = |from: u64| -> Result<Box<dyn Read + Send>> {
        let mut r = s.reader()?;
        r.seek(SeekFrom::Start(from))?;
        Ok(Box::new(r))
    };
    let bz = |b: &[u8]| b.u8(0) == 0x31 && b.u8(1) < 14;
    if size > TABLE || size < 60 {
        return bad("the installer's header is wrong");
    }
    let (method, solid) = if sig.le32(0) == size {
        (Method::Store, false)
    } else if let Some(m) = is_lzma(&sig) {
        (m, true)
    } else if sig.u8(3) == 0x80 {
        if bz(sig.cut(4, 8)) {
            return Err(Error::Unsupported("NSIS installers packed with BZIP2".into()));
        }
        (is_lzma(sig.cut(4, 8)).unwrap_or(Method::Deflate), false)
    } else if bz(&sig) {
        return Err(Error::Unsupported("NSIS installers packed with BZIP2".into()));
    } else {
        (Method::Deflate, true)
    };
    let mut h = vec![0u8; size as usize];
    let base = if solid {
        let mut u = unpacker(tail(start)?, method)?;
        let mut n = [0u8; 4];
        u.read_exact(&mut n)?;
        if n.le32(0) != size {
            return bad("the installer's header is unreadable");
        }
        u.read_exact(&mut h)?;
        size + 4
    } else {
        let packed = sig.le32(0) & 0x7FFF_FFFF;
        unpacker(Box::new(tail(start + 4)?.take(packed)), if sig.le32(0) >> 31 == 1 { method } else { Method::Store })?.read_exact(&mut h)?;
        start + 4 + packed
    };
    // Eight blocks follow the flags; with 64-bit places in 64-bit installers.
    let block = |i: usize| {
        let wide = h.le32(4 + 4) == 0 && h.le32(4) != 0 && h.le32(4 + 12 + 4) == 0;
        let step = if wide { 12 } else { 8 };
        (h.num(4 + i * step, step - 4, false) as usize, h.le32(4 + i * step + step - 4) as usize)
    };
    let ((code, count), (text, _), (langs, _)) = (block(2), block(3), block(4));
    let d = h.cut(text, langs.saturating_sub(text));
    let wide = d.is(0, b"\0\0");
    // Version 3 never uses the old marks.
    let old = if wide { d.chunks_exact(2).any(|c| (0xE000..=0xE003).contains(&c.le16(0))) } else { d.windows(3).any(|w| w[0] == 253 && w[1] & 0x80 != 0 && w[2] & 0x80 != 0) };
    let strings = Strings { d, wide, three: !old };
    let mut out = "$INSTDIR".to_string();
    let mut found: HashMap<(String, u64), ()> = HashMap::new();
    let mut names: HashMap<String, usize> = HashMap::new();
    let mut list = vec![];
    for e in h.cut(code, count.saturating_mul(28)).chunks_exact(28) {
        let p = |i: usize| e.le32(4 + i * 4);
        match e.le32(0) {
            11 if p(1) != 0 => {
                out = strings.get(p(0)).replace("$_OUTDIR", &out).replace("$OUTDIR", &out);
            }
            20 => {
                let name = strings.get(p(1)).replace("$OUTDIR", &out);
                let full = if name.starts_with('$') || name.contains(':') { name } else { format!("{out}/{name}") };
                let path = clean_name(&full.replacen("$INSTDIR", "", 1));
                if path.is_empty() || found.insert((path.clone(), p(2)), ()).is_some() {
                    continue;
                }
                // The same name again is another version of the file.
                let n = names.entry(path.to_lowercase()).or_insert(0);
                *n += 1;
                let path = match (*n, path.rsplit_once('.')) {
                    (1, _) => path,
                    (n, Some((a, b))) if !b.contains('/') => format!("{a} ({n}).{b}"),
                    (n, _) => format!("{path} ({n})"),
                };
                let time = p(4) << 32 | p(3);
                list.push((p(2), Entry { path, mtime: if time == u64::MAX { 0 } else { time }, method: match method {
                    Method::Store => "Store",
                    Method::Deflate => "Deflate",
                    Method::Lzma(_) => "LZMA",
                }.into(), ..Default::default() }));
            }
            _ => {}
        }
    }
    if list.is_empty() {
        return Err(Error::Unsupported("this installer holds no files of its own".into()));
    }
    list.sort_by_key(|e| e.0);
    if !solid {
        for (o, e) in &mut list {
            let n = load(&mut r, base + *o, 4)?.le32(0);
            e.packed = Some(n & 0x7FFF_FFFF);
            e.size = (n >> 31 == 0).then_some(n);
        }
    }
    let (at, entries) = list.into_iter().unzip();
    Ok(Volume::new("NSIS installer", entries, Nsis { source: s.clone(), method, solid, base, at, stream: None }))
}

impl Files for Nsis {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        let at = self.base + self.at[i];
        if !self.solid {
            let mut r = self.source.reader()?;
            r.seek(SeekFrom::Start(at))?;
            let mut n = [0u8; 4];
            r.read_exact(&mut n)?;
            let n = n.le32(0);
            let m = if n >> 31 == 1 { self.method } else { Method::Store };
            return drain(&mut unpacker(Box::new(r.take(n & 0x7FFF_FFFF)), m)?, u64::MAX, out);
        }
        if self.stream.as_ref().is_none_or(|s| s.1 > at) {
            let mut r = self.source.reader()?;
            let from = find(&self.source)?.unwrap_or(0) + 28;
            r.seek(SeekFrom::Start(from))?;
            self.stream = Some((unpacker(Box::new(r), self.method)?, 0));
        }
        let (mut r, mut pos) = self.stream.take().unwrap();
        let skip = at - pos;
        if io::copy(&mut (&mut r).take(skip), &mut io::sink())? != skip {
            return bad("the installer is cut off");
        }
        let mut n = [0u8; 4];
        r.read_exact(&mut n)?;
        let n = n.le32(0) & 0x7FFF_FFFF;
        let mut got = 0;
        drain(&mut r, n, &mut |d| {
            got += d.len() as u64;
            out(d)
        })?;
        pos = at + 4 + got;
        if got != n {
            return bad("the installer is cut off");
        }
        self.stream = Some((r, pos));
        Ok(())
    }
}
