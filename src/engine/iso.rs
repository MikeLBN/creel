//! CD and DVD images: ISO 9660 with the Joliet and Rock Ridge names. Discs
//! that only have a UDF file system aren't covered.

use super::single::finish;
use super::*;
use std::collections::HashSet;
use std::io::{BufReader, Read, Seek, SeekFrom};

const SECTOR: u64 = 2048;

pub struct Iso {
    r: BufReader<source::Reader>,
    entries: Vec<Entry>,
    /// Files over 4 GB come in several pieces.
    at: Vec<Vec<(u64, u64)>>,
    info: Info,
}

fn le32(b: &[u8]) -> u64 {
    u32::from_le_bytes(b[..4].try_into().unwrap()) as u64
}

fn time(b: &[u8]) -> u64 {
    if b[1] == 0 {
        return 0;
    }
    let secs = platform::unix_from_civil(1900 + b[0] as i64, b[1] as u32, b[2] as u32, b[3] as u32, b[4] as u32, b[5] as u32);
    platform::ticks_from_unix(secs - (b[6] as i8) as i64 * 15 * 60, 0)
}

/// The Rock Ridge name and link target in a record's extra area.
fn rock_ridge(mut s: &[u8]) -> (Option<String>, Option<String>) {
    let (mut name, mut link): (Option<Vec<u8>>, Option<String>) = (None, None);
    while s.len() >= 4 {
        let n = s[2] as usize;
        if n < 4 || n > s.len() {
            break;
        }
        match &s[..2] {
            b"NM" if n > 5 && s[4] & 6 == 0 => name.get_or_insert_default().extend_from_slice(&s[5..n]),
            b"SL" if n > 5 => {
                let l = link.get_or_insert_default();
                let mut c = &s[5..n];
                while c.len() >= 2 {
                    let k = (c[1] as usize).min(c.len() - 2);
                    if !l.is_empty() && !l.ends_with('/') {
                        l.push('/');
                    }
                    match c[0] & 0x0E {
                        2 => l.push('.'),
                        4 => l.push_str(".."),
                        8 => l.push('/'),
                        _ => l.push_str(&String::from_utf8_lossy(&c[2..2 + k])),
                    }
                    c = &c[2 + k..];
                }
            }
            _ => {}
        }
        s = &s[n..];
    }
    (name.map(|n| tarball::text(&n)), link)
}

pub fn open(source: &Source) -> Result<Box<dyn Archive>> {
    let mut r = source.reader()?;
    let len = source.len()?;
    let mut root = None;
    let mut joliet = None;
    let mut label = String::new();
    for i in 16..64 {
        let mut d = vec![0u8; SECTOR as usize];
        r.seek(SeekFrom::Start(i * SECTOR))?;
        if r.read_exact(&mut d).is_err() || &d[1..6] != b"CD001" || d[0] == 255 {
            break;
        }
        let dir = (le32(&d[158..]), le32(&d[166..]));
        if d[0] == 1 && root.is_none() {
            root = Some(dir);
            label = String::from_utf8_lossy(&d[40..72]).trim().to_string();
        }
        if d[0] == 2 && matches!(&d[88..91], b"%/@" | b"%/C" | b"%/E") {
            joliet = Some(dir);
        }
    }
    let root = root.ok_or_else(|| Error::Corrupt("the disc has no table of contents".into()))?;

    let mut walk = |start: (u64, u64), is_joliet: bool| -> Result<(Vec<Entry>, Vec<Vec<(u64, u64)>>, bool)> {
        let (mut entries, mut at) = (vec![], vec![]);
        let mut rr = false;
        let mut seen = HashSet::new();
        let mut stack = vec![(start, String::new())];
        while let Some(((lba, size), prefix)) = stack.pop() {
            // A damaged or hostile disc could point a folder at itself.
            if !seen.insert(lba) || size > 256 << 20 || entries.len() > 5_000_000 {
                continue;
            }
            let mut d = vec![0u8; size as usize];
            r.seek(SeekFrom::Start(lba * SECTOR))?;
            r.read_exact(&mut d)?;
            let mut p = 0;
            let mut more = false;
            while p < d.len() {
                let n = d[p] as usize;
                if n == 0 {
                    // Records don't cross sectors.
                    p = (p / SECTOR as usize + 1) * SECTOR as usize;
                    continue;
                }
                if n < 34 || p + n > d.len() || 33 + d[p + 32] as usize > n {
                    break;
                }
                let e = &d[p..p + n];
                p += n;
                let raw = &e[33..33 + e[32] as usize];
                if raw == [0] || raw == [1] {
                    continue;
                }
                let pad = 33 + raw.len() + usize::from(raw.len() % 2 == 0);
                let (rr_name, link) = if is_joliet { (None, None) } else { rock_ridge(e.get(pad..).unwrap_or(&[])) };
                rr |= rr_name.is_some();
                let name = rr_name.unwrap_or_else(|| {
                    let s = if is_joliet {
                        let w: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                        String::from_utf16_lossy(&w)
                    } else {
                        tarball::text(raw)
                    };
                    let s = s.rsplit_once(';').map_or(s.clone(), |(a, _)| a.to_string());
                    s.strip_suffix('.').map_or(s.clone(), str::to_string)
                });
                let dir = e[25] & 2 != 0;
                let ext = (le32(&e[2..]), le32(&e[10..]));
                let path = clean_name(&format!("{prefix}{name}"));
                if more {
                    let last: &mut Entry = entries.last_mut().unwrap();
                    last.size = last.size.map(|s| s + ext.1);
                    last.packed = last.size;
                    let l: &mut Vec<_> = at.last_mut().unwrap();
                    l.push((ext.0 * SECTOR, ext.1));
                } else {
                    if dir {
                        stack.push((ext, format!("{path}/")));
                    }
                    entries.push(Entry {
                        path,
                        dir,
                        size: Some(if dir { 0 } else { ext.1 }),
                        packed: (!dir).then_some(ext.1),
                        mtime: time(&e[18..25]),
                        attrs: if e[25] & 1 != 0 { 2 } else { 0 },
                        method: "Store".into(),
                        link: link.map(Link::Symbolic),
                        ..Default::default()
                    });
                    at.push(vec![(ext.0 * SECTOR, ext.1)]);
                }
                more = e[25] & 0x80 != 0;
            }
        }
        Ok((entries, at, rr))
    };
    let plain = walk(root, false)?;
    let (entries, at, _) = match joliet {
        Some(j) if !plain.2 => walk(j, true)?,
        _ => plain,
    };
    let mut warnings = vec![];
    if at.iter().flatten().any(|(a, n)| a + n > len) {
        warnings.push("The end of the image is missing.".into());
    }
    let only_notice = entries.len() == 1 && entries[0].path.to_ascii_lowercase().starts_with("readme");
    if only_notice && len > 100 << 20 {
        warnings.push("This disc keeps its files in a UDF file system, which is damaged or of a kind Creel can't read.".into());
    }
    let info = Info { format: "ISO".into(), comment: label, warnings, ..Default::default() };
    Ok(Box::new(Iso { r, entries, at, info }))
}

impl Archive for Iso {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        for i in (0..self.entries.len()).filter(|&i| want[i]) {
            ctx.check()?;
            ctx.name(&self.entries[i].path);
            sink.begin(i)?;
            let res = (|| {
                if self.entries[i].dir {
                    return Ok(());
                }
                for &(at, n) in &self.at[i] {
                    self.r.seek(SeekFrom::Start(at))?;
                    if tarball::pump_exact(&mut self.r, n, ctx, sink)? != n {
                        return Err(Error::Corrupt("the image is cut off".into()));
                    }
                }
                Ok(())
            })();
            finish(sink, i, res)?;
            ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }
}
