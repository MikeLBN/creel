//! Writes entries to disk without trusting anything the archive says.

use super::*;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Component, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Overwrite {
    Ask,
    Replace,
    Skip,
    /// Keeps both: the new file gets a number.
    Rename,
}

/// What the person chose for one file that is already there.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Choice {
    Replace,
    Skip,
    Rename,
    ReplaceAll,
    SkipAll,
    RenameAll,
    Cancel,
}

pub struct Conflict<'a> {
    pub existing: &'a Path,
    pub entry: &'a Entry,
}

pub struct Options {
    pub dest: PathBuf,
    pub overwrite: Overwrite,
    /// Path inside the archive that becomes the top of `dest`.
    pub base: String,
    /// Everything straight into `dest`, without folders.
    pub flat: bool,
    /// Keeps files whose checksum was wrong.
    pub keep_broken: bool,
    /// The archive's "downloaded from the internet" mark, passed on to files.
    pub mark: Option<Vec<u8>>,
    /// Goes on although the archive unpacks to suspiciously much.
    pub allow_bomb: bool,
}

impl Options {
    pub fn new(dest: impl Into<PathBuf>) -> Self {
        Options {
            dest: dest.into(),
            overwrite: Overwrite::Ask,
            base: String::new(),
            flat: false,
            keep_broken: false,
            mark: None,
            allow_bomb: false,
        }
    }
}

#[derive(Default, Debug)]
pub struct Report {
    pub files: usize,
    pub folders: usize,
    pub skipped: usize,
    /// Path and reason, for everything that didn't come out as stored.
    pub problems: Vec<(String, String)>,
}

/// Turns an archive path into one that stays inside the target folder and
/// that Windows accepts. `None` when it tries to climb out.
pub fn safe_path(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for (n, part) in path.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").enumerate() {
        if part == ".." {
            return None;
        }
        // "C:" at the front of a stored full path.
        if n == 0 && part.len() == 2 && part.as_bytes()[1] == b':' && part.as_bytes()[0].is_ascii_alphabetic() {
            continue;
        }
        out.push(safe_name(part));
    }
    // Belt and braces: whatever happened above, no part may leave the folder.
    let fine = out.components().all(|c| matches!(c, Component::Normal(_)));
    (fine && !out.as_os_str().is_empty()).then_some(out)
}

pub fn safe_name(part: &str) -> String {
    let mut s: String = part
        .chars()
        .map(|c| match c {
            // A colon would write into a hidden stream of another file.
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => '_',
            c if (c as u32) < 32 => '_',
            // Characters that turn text around are used to fake extensions.
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '_',
            c => c,
        })
        .collect();
    // Windows drops these silently, which would make two names one.
    if s.ends_with(['.', ' ']) {
        s.pop();
        s.push('_');
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|r| {
            r.chars().count() == 1 && r.chars().all(|c| c.is_ascii_digit() && c != '0' || "¹²³".contains(c))
        })
    };
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$")
        || numbered("COM")
        || numbered("LPT")
    {
        s.insert(0, '_');
    }
    s
}

/// `name (2).ext`, with the first number that is free.
pub fn free_name(p: &Path) -> PathBuf {
    if fs::symlink_metadata(p).is_err() {
        return p.to_path_buf();
    }
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !p.is_dir() => (s.to_string(), format!(".{e}")),
        _ => (name, String::new()),
    };
    (2..).map(|n| p.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| fs::symlink_metadata(p).is_err()).unwrap()
}

type Ask<'a> = dyn FnMut(&Conflict) -> Choice + 'a;

struct Writer<'a> {
    opt: &'a Options,
    entries: &'a [Entry],
    ctx: &'a Ctx,
    ask: &'a mut Ask<'a>,
    overwrite: Overwrite,
    out: Option<Out>,
    report: Report,
    folders: Vec<(PathBuf, usize)>,
    /// Where each entry ended up, for links to it.
    done: HashMap<String, PathBuf>,
    limit: u64,
    written: u64,
}

struct Out {
    file: Option<BufWriter<File>>,
    /// Data goes to `temp`, which takes the name `path` once it's verified.
    temp: PathBuf,
    path: PathBuf,
    replace: bool,
}

/// An archive that swells more than this, past the first 2 GB, is suspicious.
const BOMB_RATIO: u64 = 1000;
const BOMB_FLOOR: u64 = 2 << 30;

pub const BOMB: &str = "This archive unpacks to far more data than its size suggests.";

pub fn extract<'a>(
    archive: &mut dyn Archive,
    want: &[bool],
    opt: &'a Options,
    ctx: &'a Ctx,
    ask: &'a mut Ask<'a>,
    archive_size: u64,
) -> Result<Report> {
    let entries = archive.entries().to_vec();
    let total: u64 = entries.iter().zip(want).filter(|(_, w)| **w).fold(0, |a, (e, _)| a.saturating_add(e.size.unwrap_or(0)));
    let limit = if opt.allow_bomb { u64::MAX } else { archive_size.saturating_mul(BOMB_RATIO).max(BOMB_FLOOR) };
    if total > limit {
        return Err(Error::Other(BOMB.into()));
    }
    if let Some(free) = platform::free_space(&opt.dest)
        && total > free
    {
        return Err(Error::Other(format!(
            "There isn't enough room on the disk: this needs {} and {} is free.",
            size_text(total),
            size_text(free)
        )));
    }
    fs::create_dir_all(&opt.dest)?;

    // Links are settled after the files, so they can become copies.
    let mut files = want.to_vec();
    let mut links = vec![];
    for (i, e) in entries.iter().enumerate() {
        if want[i] && let Some(l) = &e.link {
            links.push((i, l.clone()));
            files[i] = false;
        }
    }
    let mut w = Writer {
        opt,
        entries: &entries,
        ctx,
        ask,
        overwrite: opt.overwrite,
        out: None,
        report: Report::default(),
        folders: vec![],
        done: HashMap::new(),
        limit,
        written: 0,
    };
    let res = archive.read(&files, ctx, &mut w);
    w.abandon();
    res?;
    w.links(links, archive)?;
    // Writing into a folder changes its date, so folders come last.
    for (p, i) in std::mem::take(&mut w.folders).into_iter().rev() {
        platform::set_attributes(&p, entries[i].attrs);
        set_folder_time(&p, entries[i].mtime);
    }
    Ok(w.report)
}

#[cfg(windows)]
fn set_folder_time(p: &Path, t: u64) {
    use std::os::windows::fs::OpenOptionsExt;
    if t == 0 {
        return;
    }
    // FILE_FLAG_BACKUP_SEMANTICS, needed to open a folder.
    if let Ok(f) = OpenOptions::new().write(true).custom_flags(0x0200_0000).open(p) {
        let _ = f.set_modified(platform::system_from_ticks(t));
    }
}
#[cfg(not(windows))]
fn set_folder_time(p: &Path, t: u64) {
    if t != 0 && let Ok(f) = File::open(p) {
        let _ = f.set_modified(platform::system_from_ticks(t));
    }
}

pub fn size_text(n: u64) -> String {
    const U: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < 5 {
        v /= 1024.0;
        u += 1;
    }
    match u {
        0 if n == 1 => "1 byte".into(),
        0 => format!("{n} bytes"),
        _ if v < 10.0 => format!("{v:.2} {}", U[u]),
        _ if v < 100.0 => format!("{v:.1} {}", U[u]),
        _ => format!("{v:.0} {}", U[u]),
    }
}

impl Writer<'_> {
    fn target(&self, e: &Entry) -> Option<PathBuf> {
        let mut p = e.path.as_str();
        if !self.opt.base.is_empty() {
            p = p.strip_prefix(self.opt.base.as_str()).map_or(p, |r| r.trim_start_matches('/'));
        }
        if self.opt.flat {
            p = p.rsplit('/').next().unwrap_or(p);
        }
        Some(self.opt.dest.join(safe_path(p)?))
    }

    fn problem(&mut self, i: usize, why: impl Into<String>) {
        self.report.problems.push((self.entries[i].path.clone(), why.into()));
    }

    /// Picks the final name, or `None` to leave the file out.
    fn settle(&mut self, i: usize, path: PathBuf) -> Result<Option<(PathBuf, bool)>> {
        let Ok(meta) = fs::symlink_metadata(&path) else { return Ok(Some((path, false))) };
        if meta.is_dir() {
            return Ok(Some((free_name(&path), false)));
        }
        let how = match self.overwrite {
            Overwrite::Ask => {
                let c = (self.ask)(&Conflict { existing: &path, entry: &self.entries[i] });
                match c {
                    Choice::Cancel => return Err(Error::Cancelled),
                    Choice::ReplaceAll => self.overwrite = Overwrite::Replace,
                    Choice::SkipAll => self.overwrite = Overwrite::Skip,
                    Choice::RenameAll => self.overwrite = Overwrite::Rename,
                    _ => {}
                }
                match c {
                    Choice::Replace | Choice::ReplaceAll => Overwrite::Replace,
                    Choice::Skip | Choice::SkipAll => Overwrite::Skip,
                    _ => Overwrite::Rename,
                }
            }
            o => o,
        };
        Ok(match how {
            Overwrite::Replace => Some((path, true)),
            Overwrite::Skip => {
                self.report.skipped += 1;
                None
            }
            _ => Some((free_name(&path), false)),
        })
    }

    fn abandon(&mut self) {
        if let Some(mut o) = self.out.take() {
            drop(o.file.take());
            let _ = fs::remove_file(&o.temp);
        }
    }

    fn open(&mut self, i: usize) -> Result<Option<Out>> {
        let e = &self.entries[i];
        if e.dir && e.path.is_empty() {
            // "tar ." also lists the folder itself.
            return Ok(None);
        }
        let Some(path) = self.target(e) else {
            self.problem(i, "Left out: its path leads outside the target folder.");
            return Ok(None);
        };
        if e.dir {
            if self.opt.flat {
                return Ok(None);
            }
            match fs::create_dir_all(&path) {
                Ok(()) => {
                    self.report.folders += 1;
                    self.folders.push((path, i));
                }
                Err(e) => self.problem(i, e.to_string()),
            }
            return Ok(None);
        }
        let Some((path, replace)) = self.settle(i, path)? else { return Ok(None) };
        let dir = path.parent().unwrap().to_path_buf();
        if let Err(e) = fs::create_dir_all(&dir) {
            self.problem(i, e.to_string());
            return Ok(None);
        }
        let temp = dir.join(format!("~creel{}-{i}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(f) => {
                let size = e.size.unwrap_or(0);
                // Reserving the room keeps big files in one piece.
                if size > 1 << 20 {
                    let _ = f.set_len(size);
                }
                Ok(Some(Out { file: Some(BufWriter::with_capacity(256 * 1024, f)), temp, path, replace }))
            }
            Err(e) => {
                self.problem(i, e.to_string());
                Ok(None)
            }
        }
    }

    fn close(&mut self, i: usize, mut o: Out) -> Result<()> {
        let e = &self.entries[i];
        let done = (|| -> std::io::Result<()> {
            let mut f = o.file.take().unwrap().into_inner().map_err(|e| e.into_error())?;
            use std::io::Seek;
            let n = f.stream_position()?;
            f.set_len(n)?;
            if e.mtime != 0 {
                let _ = f.set_modified(platform::system_from_ticks(e.mtime));
            }
            drop(f);
            if let Some(m) = &self.opt.mark {
                platform::write_mark(&o.temp, m)?;
                if e.mtime != 0
                    && let Ok(f) = OpenOptions::new().write(true).open(&o.temp)
                {
                    let _ = f.set_modified(platform::system_from_ticks(e.mtime));
                }
            }
            if o.replace {
                platform::set_attributes(&o.path, 0x20);
            }
            fs::rename(&o.temp, &o.path)?;
            platform::set_attributes(&o.path, e.attrs);
            Ok(())
        })();
        match done {
            Ok(()) => {
                self.report.files += 1;
                self.done.insert(e.path.clone(), o.path.clone());
                Ok(())
            }
            Err(e) => {
                let _ = fs::remove_file(&o.temp);
                // A full disk won't get better with the next file.
                if e.kind() == std::io::ErrorKind::StorageFull {
                    return Err(Error::Io(e));
                }
                self.problem(i, e.to_string());
                Ok(())
            }
        }
    }

    /// Links would let an archive reach outside the folder, so they are never
    /// made: each becomes a copy of what it points at, if that's in here.
    fn links(&mut self, links: Vec<(usize, Link)>, archive: &mut dyn Archive) -> Result<()> {
        for (i, link) in links {
            self.ctx.check()?;
            let e = &self.entries[i];
            let target = match link {
                Link::Hard(t) => Some(t),
                Link::Symbolic(t) => {
                    let t = if t.is_empty() {
                        // The target is stored as the entry's content.
                        let mut want = vec![false; self.entries.len()];
                        want[i] = true;
                        preview::read_small(archive, &want, 64 * 1024, &Ctx::default())
                            .map(|v| String::from_utf8_lossy(&v).into_owned())
                            .unwrap_or_default()
                    } else {
                        t
                    };
                    resolve(&e.path, &t)
                }
            };
            let from = target.as_ref().and_then(|t| self.done.get(t)).cloned();
            let Some(from) = from else {
                self.report.problems.push((e.path.clone(), "Left out: it's a link to something that wasn't unpacked.".into()));
                continue;
            };
            let Some(path) = self.target(e) else {
                self.problem(i, "Left out: its path leads outside the target folder.");
                continue;
            };
            let Some((path, replace)) = self.settle(i, path)? else { continue };
            if path == from {
                continue;
            }
            if let Some(d) = path.parent() {
                fs::create_dir_all(d)?;
            }
            if replace {
                platform::set_attributes(&path, 0x20);
            }
            match fs::copy(&from, &path) {
                Ok(_) => {
                    self.report.files += 1;
                    self.done.insert(e.path.clone(), path);
                }
                Err(e) => self.problem(i, e.to_string()),
            }
        }
        Ok(())
    }
}

/// The archive path a symbolic link in `from` leads to.
fn resolve(from: &str, target: &str) -> Option<String> {
    if target.starts_with('/') || target.contains(':') {
        return None;
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for p in target.split(['/', '\\']) {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

impl Sink for Writer<'_> {
    fn begin(&mut self, i: usize) -> Result<()> {
        self.out = self.open(i)?;
        Ok(())
    }

    fn data(&mut self, d: &[u8]) -> Result<()> {
        self.written += d.len() as u64;
        if self.written > self.limit {
            return Err(Error::Other(BOMB.into()));
        }
        if let Some(o) = &mut self.out {
            o.file.as_mut().unwrap().write_all(d).map_err(Error::Io)?;
        }
        Ok(())
    }

    fn end(&mut self, i: usize, res: Result<()>) -> Result<()> {
        let out = self.out.take();
        match res {
            Ok(()) => match out {
                Some(o) => self.close(i, o),
                None => Ok(()),
            },
            Err(e) => {
                let cancelled = matches!(e, Error::Cancelled);
                if let Some(mut o) = out {
                    if self.opt.keep_broken && !cancelled {
                        self.problem(i, format!("{e} The file was kept as far as it could be read."));
                        return self.close(i, o);
                    }
                    drop(o.file.take());
                    let _ = fs::remove_file(&o.temp);
                }
                if !cancelled {
                    self.problem(i, e.to_string());
                }
                Ok(())
            }
        }
    }
}

/// The name of the folder an archive is unpacked into.
pub fn folder_name(p: &Path) -> String {
    let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut s = n.as_str();
    s = s.strip_suffix(".001").unwrap_or(s);
    let low = s.to_lowercase();
    if let Some(i) = low.rfind(".part")
        && low.ends_with(".rar")
        && low[i + 5..low.len() - 4].bytes().all(|b| b.is_ascii_digit())
    {
        s = &s[..i];
    } else if let Some((a, _)) = s.rsplit_once('.').filter(|(a, _)| !a.is_empty()) {
        s = a;
        if s.to_lowercase().ends_with(".tar") {
            s = &s[..s.len() - 4];
        }
    }
    let s = safe_name(s.trim());
    // Without an extension the folder would have the archive's own name.
    if s == n { format!("{s} files") } else { s }
}

/// Picks the folder an "extract here, but tidy" should use: the archive's own
/// single top folder when it has one, else a new folder named after it.
pub fn needs_folder(entries: &[Entry]) -> bool {
    let mut top: Option<&str> = None;
    for e in entries {
        let (first, nested) = match e.path.split_once('/') {
            Some((a, _)) => (a, true),
            None => (e.path.as_str(), e.dir),
        };
        if !nested && entries.len() > 1 {
            return true;
        }
        match top {
            None => top = Some(first),
            Some(t) if t != first => return true,
            _ => {}
        }
    }
    false
}
