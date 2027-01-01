//! Changing archives. The new version is written next to the old one, tested
//! from start to end, and only then takes its place.

use super::create::{Item, Options, sz_error};
use super::single::Codec;
use super::*;
use sevenz_rust2 as sz;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::sync::mpsc::{Receiver, sync_channel};

#[derive(Default, Debug, Clone)]
pub struct Changes {
    /// Entries to drop, by index.
    pub delete: HashSet<usize>,
    /// New full path per entry.
    pub rename: HashMap<usize, String>,
    pub add: Vec<Item>,
}

/// Renaming or deleting a folder means all that is in it.
pub fn inside(entries: &[Entry], folder: &str) -> impl Iterator<Item = usize> {
    let p = format!("{folder}/");
    entries.iter().enumerate().filter(move |(_, e)| e.path == folder || e.path.starts_with(&p)).map(|(i, _)| i).collect::<Vec<_>>().into_iter()
}

pub fn apply(path: &Path, password: Option<&str>, changes: &Changes, opt: &Options, ctx: &Ctx) -> Result<()> {
    let source = Source::file(path)?;
    let old = open(&source, password, ctx)?;
    if !old.info().editable {
        return Err(Error::Unsupported(format!("changing a {} archive", old.info().format)));
    }
    let stamp = |p: &Path| fs::metadata(p).and_then(|m| Ok((m.len(), m.modified()?)));
    let before = stamp(path)?;

    let mut ch = changes.clone();
    // A file added under a name that exists replaces the old one.
    let new: HashSet<String> = ch.add.iter().map(|i| i.name.to_lowercase()).collect();
    for (i, e) in old.entries().iter().enumerate() {
        if new.contains(&e.path.to_lowercase()) {
            ch.delete.insert(i);
        }
    }
    let expected = old.entries().len() - ch.delete.len() + ch.add.len();
    let mut opt = opt.clone();
    opt.password = password.map(Into::into);
    opt.encrypt_names = old.info().names_encrypted;
    // Only encrypt what is added when the archive was encrypted already.
    if !old.entries().iter().any(|e| e.encrypted) && !old.info().names_encrypted {
        opt.password = None;
    }
    let format = old.info().format.clone();
    drop(old);

    let step = |number| ctx.next_part(Part { number, of: 2, before: 0.0, share: 1.0 });
    step(1);
    let temp = create::temp_beside(path);
    let res = (|| {
        let f = File::options().read(true).write(true).create_new(true).open(&temp)?;
        let mut out = BufWriter::with_capacity(1 << 20, create::Counted::new(f, ctx));
        match format.as_str() {
            "7z" => rewrite_7z(&source, password, &ch, &opt, &mut out, ctx)?,
            "ZIP" => rewrite_zip(&source, password, &ch, &opt, &mut out, ctx)?,
            _ => rewrite_tar(&source, &ch, &opt, &mut out, ctx)?,
        }
        out.into_inner().map_err(|e| e.into_error())?.to.sync_all()?;

        ctx.name("Testing the new archive");
        step(2);
        let mut check = open_path(&temp, password, ctx)?;
        if check.entries().len() != expected {
            return Err(Error::Other(format!(
                "The new archive has {} files instead of {expected}, so the old one was kept.",
                check.entries().len()
            )));
        }
        let mut t = TestSink::default();
        let all = vec![true; expected];
        check.read(&all, ctx, &mut t)?;
        if let Some((i, e)) = t.failed.first() {
            return Err(Error::Other(format!("The new archive failed its test, so the old one was kept. {}: {e}", check.entries()[*i].path)));
        }
        drop(check);
        if stamp(path)? != before {
            return Err(Error::Other("The archive was changed by another program in the meantime, so nothing was replaced.".into()));
        }
        platform::replace(&temp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    res
}

enum Piece {
    Data(Vec<u8>),
    End,
    Failed(Error),
}

/// One file out of the block that is being unpacked on the other thread.
struct FromBlock<'a> {
    rx: &'a Receiver<Piece>,
    buf: Vec<u8>,
    pos: usize,
    ended: bool,
}

impl Read for FromBlock<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while !self.ended && self.pos == self.buf.len() {
            match self.rx.recv() {
                Ok(Piece::Data(d)) => {
                    self.buf = d;
                    self.pos = 0;
                }
                Ok(Piece::End) => self.ended = true,
                Ok(Piece::Failed(e)) => return Err(e.into()),
                Err(_) => return Err(Error::Corrupt("the old archive couldn't be read".into()).into()),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn rewrite_7z<W: Write + io::Seek>(
    source: &Source,
    password: Option<&str>,
    ch: &Changes,
    opt: &Options,
    out: &mut W,
    ctx: &Ctx,
) -> Result<()> {
    let old = sevenz::open_raw(source, password, 0)?;
    let a = &old.inner;
    let name = |i: usize| ch.rename.get(&i).cloned().unwrap_or_else(|| a.files[i].name.clone());
    let mut w = sz::ArchiveWriter::new(out).map_err(sz_error)?;
    let kept = a.files.iter().enumerate().filter(|(i, _)| !ch.delete.contains(i));
    let bytes: u64 = kept.clone().map(|(_, f)| f.size).sum::<u64>() + ch.add.iter().map(|i| i.size).sum::<u64>();
    ctx.total.store(bytes, Relaxed);
    for (i, f) in kept {
        if a.stream_map.file_block_index[i].is_none() {
            let mut e = f.clone();
            e.name = name(i);
            w.push_archive_entry(e, None::<&[u8]>).map_err(sz_error)?;
        }
    }
    let mut src = old.reader()?;
    let pw = old.sz_password();
    for b in 0..a.blocks.len() {
        ctx.check()?;
        let files: Vec<usize> = (0..a.files.len()).filter(|&i| a.stream_map.file_block_index[i] == Some(b)).collect();
        let keep: Vec<usize> = files.iter().copied().filter(|i| !ch.delete.contains(i)).collect();
        if keep.is_empty() {
            continue;
        }
        if keep.len() == files.len() {
            // Untouched data is copied as it is, without unpacking.
            ctx.name(&a.files[keep[0]].name);
            let mut at = files.iter();
            w.push_raw_block(a, b, &mut src, |_| name(*at.next().unwrap())).map_err(sz_error)?;
            ctx.add(files.iter().map(|&i| a.files[i].size).sum());
            continue;
        }
        // Some files leave a solid block: the others are packed again.
        let size = keep.iter().map(|&i| a.files[i].size).sum();
        w.set_content_methods(create::methods_7z(opt, opt.level.max(1), size, false));
        let entries = keep
            .iter()
            .map(|&i| {
                let mut e = a.files[i].clone();
                e.name = name(i);
                e
            })
            .collect();
        let (tx, rx) = sync_channel(16);
        std::thread::scope(|s| -> Result<()> {
            let (src, pw, keep2) = (&mut src, &pw, &keep);
            s.spawn(move || {
                let mut index = a.stream_map.block_first_file_index[b];
                let last = *keep2.last().unwrap();
                let dec = sz::BlockDecoder::new(sevenz::threads(), b, a, pw, src);
                let r = dec.for_each_entries(&mut |_, r| {
                    let i = index;
                    index += 1;
                    if a.stream_map.file_block_index[i] != Some(b) {
                        return Ok(true);
                    }
                    let wanted = keep2.contains(&i);
                    let mut buf = vec![0u8; 128 * 1024];
                    loop {
                        ctx.check().map_err(sevenz::wrap)?;
                        let n = r.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        if wanted {
                            ctx.add(n as u64);
                            tx.send(Piece::Data(buf[..n].to_vec())).map_err(|_| sevenz::wrap(Error::Cancelled))?;
                        }
                    }
                    if wanted {
                        let _ = tx.send(Piece::End);
                    }
                    Ok(i < last)
                });
                if let Err(e) = r {
                    let _ = tx.send(Piece::Failed(sevenz::error(e, false)));
                }
            });
            let readers = keep
                .iter()
                .map(|_| sz::SourceReader::new(FromBlock { rx: &rx, buf: vec![], pos: 0, ended: false }))
                .collect();
            let r = w.push_archive_entries(entries, readers).map(|_| ()).map_err(sz_error);
            drop(rx);
            r
        })?;
    }
    create::add_7z(&mut w, &ch.add, opt, ctx)?;
    let mut head = vec![];
    if let Some(p) = opt.password.as_deref().filter(|p| !p.is_empty()) {
        head.push(sz::encoder_options::AesEncoderOptions::new(p.into()).into());
        w.set_encrypt_header(opt.encrypt_names);
    }
    head.push(sz::EncoderMethod::LZMA.into());
    w.set_content_methods(head);
    w.finish()?;
    Ok(())
}

fn rewrite_zip<W: Write + io::Seek>(
    source: &Source,
    password: Option<&str>,
    ch: &Changes,
    opt: &Options,
    out: &mut W,
    ctx: &Ctx,
) -> Result<()> {
    let mut old = zipper::open_raw(source, password)?;
    let entries = old.entries().to_vec();
    let mut w = zip::ZipWriter::new(out).set_auto_large_file();
    let packed: u64 = entries.iter().enumerate().filter(|(i, _)| !ch.delete.contains(i)).map(|(_, e)| e.packed.unwrap_or(0)).sum();
    ctx.total.store(packed + ch.add.iter().map(|i| i.size).sum::<u64>(), Relaxed);
    for (i, e) in entries.iter().enumerate() {
        ctx.check()?;
        if ch.delete.contains(&i) {
            continue;
        }
        ctx.name(&e.path);
        let f = old.zip.by_index_raw(i).map_err(zipper::error)?;
        match ch.rename.get(&i) {
            Some(n) => {
                let n = if e.dir { format!("{n}/") } else { n.clone() };
                w.raw_copy_file_rename(f, n).map_err(zipper::error)?
            }
            None => w.raw_copy_file(f).map_err(zipper::error)?,
        }
        ctx.add(e.packed.unwrap_or(0));
    }
    let comment = old.zip.comment().to_vec();
    if !comment.is_empty() {
        w.set_raw_comment(comment.into()).map_err(zipper::error)?;
    }
    create::add_zip(&mut w, &ch.add, opt, ctx)?;
    w.finish().map_err(zipper::error)?;
    Ok(())
}

fn rewrite_tar<W: Write>(source: &Source, ch: &Changes, opt: &Options, out: &mut W, ctx: &Ctx) -> Result<()> {
    let head = source.head(512)?;
    let codec = if tarball::looks_like_tar(&head) {
        Codec::Store
    } else if head.starts_with(b"\x1F\x8B") {
        Codec::Gzip
    } else if head.starts_with(b"BZh") {
        Codec::Bzip2
    } else {
        Codec::Xz
    };
    let size = source.len()?;
    let moved: HashMap<String, String> = if ch.rename.is_empty() {
        HashMap::new()
    } else {
        let a = tarball::open(source, codec, ctx)?;
        ch.rename.iter().map(|(i, n)| (a.entries()[*i].path.clone(), n.clone())).collect()
    };
    ctx.total.store(0, Relaxed);
    create::encode(out, codec, opt.level, size.saturating_mul(4), |w| {
        let mut b = tar::Builder::new(w);
        let mut a = tar::Archive::new(codec.decode(source.raw()?)?);
        for (i, e) in a.entries()?.enumerate() {
            ctx.check()?;
            let mut e = e?;
            if ch.delete.contains(&i) {
                continue;
            }
            let mut h = e.header().clone();
            let old = tarball::text(&e.path_bytes());
            ctx.name(&old);
            let mut name = ch.rename.get(&i).cloned().unwrap_or_else(|| old.clone());
            if old.ends_with('/') && !name.ends_with('/') {
                name.push('/');
            }
            if let Some(t) = e.link_name_bytes() {
                let mut t = tarball::text(&t);
                // A hard link follows the file it belongs to.
                if h.entry_type() == tar::EntryType::Link
                    && let Some(n) = moved.get(&clean_name(&t))
                {
                    t = n.clone();
                }
                b.append_link(&mut h, &name, &t)?;
                continue;
            }
            h.set_size(e.size());
            b.append_data(&mut h, &name, Watched { r: &mut e, ctx })?;
        }
        create::add_tar(&mut b, &ch.add, ctx)?;
        b.finish()?;
        Ok(())
    })
}

struct Watched<'a, R> {
    r: R,
    ctx: &'a Ctx,
}

impl<R: Read> Read for Watched<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ctx.check()?;
        let n = self.r.read(buf)?;
        self.ctx.add(n as u64);
        Ok(n)
    }
}
