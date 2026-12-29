//! TAR, plain or inside any of the single-stream formats.

use super::single::{Codec, finish};
use super::*;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;

/// A compressed TAR unpacks to memory while it is being listed, up to this
/// much, so that previews don't have to start over each time.
const KEEP: u64 = 256 * 1024 * 1024;

pub struct Tarball {
    source: Source,
    codec: Codec,
    entries: Vec<Entry>,
    /// Where each entry's data starts in the unpacked TAR.
    at: Vec<u64>,
    kept: Option<Arc<[u8]>>,
    info: Info,
}

pub fn looks_like_tar(h: &[u8]) -> bool {
    if h.len() < 512 {
        return false;
    }
    let sum: u32 = h[..512].iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u32 }).sum();
    let field = std::str::from_utf8(&h[148..156]).unwrap_or("").trim_matches(['\0', ' ']);
    h[0] != 0 && u32::from_str_radix(field, 8) == Ok(sum)
}

/// Remembers what was read, until it gets too much.
struct Keep<'a, R> {
    r: R,
    kept: Option<Vec<u8>>,
    ctx: &'a Ctx,
}

impl<R: Read> Read for Keep<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ctx.check()?;
        let n = self.r.read(buf)?;
        self.ctx.add(n as u64);
        if let Some(k) = &mut self.kept {
            if (k.len() + n) as u64 > KEEP {
                self.kept = None;
            } else {
                k.extend_from_slice(&buf[..n]);
            }
        }
        Ok(n)
    }
}

pub fn open(source: &Source, codec: Codec, ctx: &Ctx) -> Result<Box<dyn Archive>> {
    let mut entries = vec![];
    let mut at = vec![];
    let mut warnings = vec![];
    let mut kept = None;
    if codec == Codec::Store {
        let mut a = tar::Archive::new(source.reader()?);
        list(a.entries_with_seek()?, &mut entries, &mut at, &mut warnings, ctx)?;
    } else {
        let mut k = Keep { r: codec.decode(source.raw()?)?, kept: Some(vec![]), ctx };
        {
            let mut a = tar::Archive::new(&mut k);
            list(a.entries()?, &mut entries, &mut at, &mut warnings, ctx)?;
        }
        // The rest holds only zeros, but reading it verifies the checksum.
        if warnings.is_empty()
            && let Err(e) = io::copy(&mut k, &mut io::sink())
        {
            match Error::from(e) {
                Error::Cancelled => return Err(Error::Cancelled),
                e => warnings.push(e.to_string()),
            }
        }
        kept = k.kept.map(Into::into);
    }
    if entries.is_empty() && !warnings.is_empty() {
        return Err(Error::Corrupt(warnings.remove(0)));
    }
    let info = Info {
        format: if codec == Codec::Store { "TAR".into() } else { format!("TAR in {}", codec.name()) },
        solid: codec != Codec::Store,
        editable: source.path.is_some() && !source.is_split() && create::can_encode(codec),
        warnings,
        ..Default::default()
    };
    Ok(Box::new(Tarball { source: source.clone(), codec, entries, at, kept, info }))
}

fn list<R: Read>(
    it: tar::Entries<'_, R>,
    entries: &mut Vec<Entry>,
    at: &mut Vec<u64>,
    warnings: &mut Vec<String>,
    ctx: &Ctx,
) -> Result<()> {
    for e in it {
        ctx.check()?;
        let mut e = match e.map_err(Error::from) {
            Ok(e) => e,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                warnings.push(format!("The archive is damaged or cut off after {} files: {e}", entries.len()));
                break;
            }
        };
        entries.push(entry(&mut e));
        at.push(e.raw_file_position());
    }
    Ok(())
}

pub(super) fn text(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.into(),
        Err(_) => platform::decode_oem(b),
    }
}

fn entry<R: Read>(e: &mut tar::Entry<'_, R>) -> Entry {
    let name = text(&e.path_bytes());
    let h = e.header();
    let t = h.entry_type();
    let mut mtime = h.mtime().map_or(0, |m| platform::ticks_from_unix(m as i64, 0));
    let target = e.link_name_bytes().map(|b| text(&b));
    let link = match t {
        tar::EntryType::Symlink => Some(Link::Symbolic(target.unwrap_or_default())),
        tar::EntryType::Link => Some(Link::Hard(clean_name(&target.unwrap_or_default()))),
        _ => None,
    };
    let size = e.size();
    if let Ok(Some(px)) = e.pax_extensions() {
        for p in px.flatten() {
            if p.key() == Ok("mtime")
                && let Some(v) = p.value().ok().and_then(|v| v.parse::<f64>().ok())
            {
                mtime = platform::ticks_from_unix(v.floor() as i64, ((v - v.floor()) * 1e9) as u32);
            }
        }
    }
    let dir = t.is_dir() || name.ends_with('/');
    Entry {
        path: clean_name(&name),
        dir,
        size: Some(if link.is_some() || dir { 0 } else { size }),
        packed: (!dir).then_some(if link.is_some() { 0 } else { size }),
        mtime,
        method: "TAR".into(),
        link,
        ..Default::default()
    }
}

impl Archive for Tarball {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        let mut seek: Option<source::Reader> = match (&self.kept, self.codec) {
            (Some(k), _) => Some(Box::new(Cursor::new(k.clone()))),
            (None, Codec::Store) => Some(Box::new(self.source.reader()?)),
            _ => None,
        };
        let mut stream = if seek.is_none() { Some(self.codec.decode(self.source.raw()?)?) } else { None };
        let mut pos = 0u64;
        for i in (0..self.entries.len()).filter(|&i| want[i]) {
            ctx.check()?;
            let e = &self.entries[i];
            let size = e.size.unwrap_or(0);
            ctx.name(&e.path);
            sink.begin(i)?;
            let res = (|| {
                if size == 0 {
                    return Ok(());
                }
                let mut got = 0;
                if let Some(s) = &mut seek {
                    s.seek(SeekFrom::Start(self.at[i]))?;
                    got += pump_exact(s, size, ctx, sink)?;
                } else if let Some(s) = &mut stream {
                    // Reading on through what lies before, watching Cancel.
                    let mut skip = s.take(self.at[i].saturating_sub(pos));
                    let mut buf = vec![0u8; 128 * 1024];
                    loop {
                        ctx.check()?;
                        let n = skip.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                    }
                    got += pump_exact(s, size, ctx, sink)?;
                    pos = self.at[i] + size;
                }
                if got != size {
                    return Err(Error::Corrupt("the archive is cut off".into()));
                }
                Ok(())
            })();
            finish(sink, i, res)?;
            ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }
}

pub(super) fn pump_exact(r: &mut dyn Read, size: u64, ctx: &Ctx, sink: &mut dyn Sink) -> Result<u64> {
    let mut t = r.take(size);
    pump(&mut t, ctx, sink)?;
    Ok(size - t.limit())
}
