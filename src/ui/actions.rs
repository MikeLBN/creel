//! What the commands do.

use super::app::{App, Cmd, Dragged, Loaded, load};
use super::controls::{Menu, Tone, message, problem};
use super::job::{self, Worker};
use super::model::{Loc, Opened, Row};
use super::shell::{self, FileOp};
use super::shell::Target;
use super::win::*;
use super::{dialogs, icons, update as updates};
use creel_engine::create::{self, Item};
use creel_engine::extract::{self, BOMB, Overwrite, Report, size_text};
use creel_engine::update::{Changes, inside};
use creel_engine::{Archive, Ctx, Error, Part, Result, Source, TestSink, hash, open_path, platform, preview};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, MutexGuard};
use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};

type Shared = Arc<Mutex<Box<dyn Archive>>>;

fn lock(a: &Shared) -> MutexGuard<'_, Box<dyn Archive>> {
    a.lock().unwrap_or_else(|e| e.into_inner())
}

fn key(a: &Rc<Opened>) -> usize {
    Arc::as_ptr(&a.archive) as *const () as usize
}

fn counted(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// Shows what went wrong, unless it was the person who stopped it.
fn failed(app: &App, what: &str, r: Option<Result<()>>) {
    match r {
        Some(Ok(())) | Some(Err(Error::Cancelled)) => {}
        Some(Err(e)) => problem(app.h, what, &e.to_string()),
        None => problem(app.h, what, "The archive's data confused the program badly. It is probably damaged. Nothing else was affected."),
    }
}

/// Fills in names like %USERPROFILE%.
pub fn expand(s: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    let w = hs(s);
    let mut b = vec![0u16; 4096];
    let n = unsafe { ExpandEnvironmentStringsW(&w, Some(&mut b)) } as usize;
    if n == 0 || n > b.len() { s.into() } else { from_wide(&b) }
}

// Opening.

pub fn open_archive(app: &'static App, p: &Path, new_tab: bool, launch_if_not: bool) {
    let p = p.to_path_buf();
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let p2 = p.clone();
    job::run(
        app,
        &format!("Opening {name}"),
        move |w| {
            let s = Source::file(&p2)?;
            w.with_password(&s.name.clone(), |pw| load(s.clone(), pw, &w.ctx))
        },
        move |app, r| match r {
            Some(Ok(l)) => {
                let parent = p.parent().map_or(Loc::drives(), Loc::disk);
                arrive(app, l, parent, new_tab);
            }
            Some(Err(Error::NotArchive)) if launch_if_not => {
                if !shell::launch(app.h, &p.to_string_lossy(), PCWSTR::null(), p.parent()) {
                    problem(app.h, "Windows couldn't open the file", &p.to_string_lossy());
                }
            }
            r => failed(app, &format!("{name} didn't open"), r.map(|r| r.map(|_| ()))),
        },
    );
}

fn arrive(app: &'static App, l: Loaded, parent: Loc, new_tab: bool) {
    let o = l.into_opened(parent);
    let mut loc = Loc { archive: Some(o.clone()), path: String::new() };
    // An archive with nothing but one folder at its top opens in there.
    let top = &o.tree.nodes[0].children;
    if let [n] = top[..]
        && o.tree.nodes[n].dir
        && !o.tree.nodes[n].children.is_empty()
    {
        loc.path = String::new();
    }
    if new_tab {
        app.open_tab(loc, true);
    } else {
        app.go(loc, vec![]);
    }
    if let Some(w) = o.info.warnings.first() {
        app.say(w.clone());
    }
}

/// Opens an archive that lies in another one, in memory.
/// With `or_lend`, a file that turns out to be no archive opens in its program.
pub fn open_nested(app: &'static App, a: &Rc<Opened>, row: &Row, new_tab: bool, or_lend: bool) {
    const MAX: usize = 1 << 30;
    let Some(entry) = a.tree.nodes[row.node].entry else { return };
    if row.size.is_some_and(|s| s > MAX as u64) {
        if or_lend {
            return open_lent(app, a, row);
        }
        return problem(app.h, "This archive is too big to open from inside another one", "Extract it first, then open it.");
    }
    let shared = a.archive.clone();
    let name = row.name.clone();
    let parent = app.loc();
    let (from, lend) = (a.clone(), row.clone());
    job::run(
        app,
        &format!("Opening {name}"),
        move |w| {
            let data = unlocked(w, &shared, &name, |g| {
                let mut want = vec![false; g.entries().len()];
                want[entry] = true;
                preview::read_small(&mut ***g, &want, MAX, &w.ctx)
            })?;
            let s = Source::memory(&name, data);
            w.with_password(&name, |pw| load(s.clone(), pw, &w.ctx))
        },
        move |app, r| match r {
            Some(Ok(l)) => arrive(app, l, parent, new_tab),
            Some(Err(Error::NotArchive)) if or_lend => open_lent(app, &from, &lend),
            r => failed(app, "That didn't open", r.map(|r| r.map(|_| ()))),
        },
    );
}

/// Works on a shared archive, asking for its password when needed.
fn unlocked<T>(w: &Worker, a: &Shared, name: &str, mut f: impl FnMut(&mut MutexGuard<'_, Box<dyn Archive>>) -> Result<T>) -> Result<T> {
    w.with_password(name, |pw| {
        let way = super::thumbs::make_way();
        let mut g = loop {
            w.ctx.check()?;
            match a.try_lock() {
                Ok(g) => break g,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        };
        drop(way);
        if let Some(p) = pw {
            g.set_password(p);
        }
        w.ctx.done.store(0, Relaxed);
        let r = f(&mut g);
        if matches!(r, Err(Error::WrongPassword)) {
            // Forget it, so that it isn't tried again silently.
            g.set_password("");
        }
        r
    })
}

/// A file from an archive that is open in its own program.
pub struct Lent {
    dir: PathBuf,
    file: PathBuf,
    stamp: Option<std::time::SystemTime>,
    archive: usize,
    entry: String,
    editable: bool,
}

fn stamp(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// A new empty folder for passing files to other programs.
fn temp_dir() -> std::io::Result<PathBuf> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let d = std::env::temp_dir().join("Creel").join(format!("{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// Removes temporary folders that an earlier run couldn't.
pub fn tidy() {
    let root = std::env::temp_dir().join("Creel");
    for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 2 * 86_400);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let _ = std::fs::remove_dir(&root);
}

/// Unpacks the rows below `base` into a folder. Runs on a worker thread.
struct Take {
    archive: Shared,
    want: Vec<bool>,
    base: String,
    name: String,
    mark: Option<Vec<u8>>,
    size: u64,
}

impl Take {
    fn rows(app: &App, a: &Rc<Opened>, rows: &[Row], base: &str) -> Take {
        let mut want = vec![false; a.entries.len()];
        let nodes: Vec<usize> = rows.iter().map(|r| r.node).collect();
        a.tree.mark(&nodes, &mut want);
        // Files found by a search keep their folders only below this one.
        Take { base: base.into(), ..Take::all(app, a, want) }
    }

    fn all(app: &App, a: &Rc<Opened>, want: Vec<bool>) -> Take {
        let mark = if app.settings.borrow().on("mark", true) { a.mark.clone() } else { None };
        Take { archive: a.archive.clone(), want, base: String::new(), name: a.name.clone(), mark, size: a.size }
    }

    fn run(&self, w: &Worker, dest: &Path, over: Overwrite, keep_broken: bool) -> Result<Report> {
        let mut opt = extract::Options::new(dest);
        opt.overwrite = over;
        opt.base = self.base.clone();
        opt.keep_broken = keep_broken;
        opt.mark = self.mark.clone();
        loop {
            let r = unlocked(w, &self.archive, &self.name, |g| {
                extract::extract(&mut ***g, &self.want, &opt, &w.ctx, &mut |c| w.conflict(c), self.size)
            });
            match r {
                Err(Error::Other(s)) if s == BOMB && !opt.allow_bomb => {
                    let go = w.ask(move |_, h| {
                        message(
                            h,
                            (icons::WARNING, Tone::Warn),
                            "This could be a trap",
                            &format!("{BOMB} Archives like that are made to fill up a disk. Go on only if you know where it's from."),
                            &["Stop", "Unpack anyway"],
                        )
                    });
                    if go.flatten() != Some(1) {
                        return Err(Error::Cancelled);
                    }
                    opt.allow_bomb = true;
                }
                r => return r,
            }
        }
    }
}

/// Opens a file of the archive in its own program.
pub fn open_lent(app: &'static App, a: &Rc<Opened>, row: &Row) {
    let Ok(dir) = temp_dir() else { return problem(app.h, "The file couldn't be opened", "Windows' temporary folder can't be written to.") };
    let take = Take::rows(app, a, std::slice::from_ref(row), &app.loc().path);
    let d2 = dir.clone();
    let about = job::about(format!("Opening {}", row.name), icons::EXTRACT, app.loc().address(), "");
    let r = job::wait(app, about, move |w| take.run(w, &d2, Overwrite::Rename, false));
    let entry = a.tree.path(row.node);
    let file = std::fs::read_dir(&dir).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| first_file(e.path()));
    match (r, file) {
        (Some(Ok(rep)), Some(f)) if rep.files > 0 => {
            app.temp.borrow_mut().push(Lent {
                dir,
                stamp: stamp(&f),
                file: f.clone(),
                archive: key(a),
                entry,
                editable: a.info.editable,
            });
            if !shell::launch(app.h, &f.to_string_lossy(), PCWSTR::null(), f.parent()) {
                problem(app.h, "Windows couldn't open the file", &row.name);
            }
        }
        (r, _) => {
            let _ = std::fs::remove_dir_all(&dir);
            match r {
                Some(Ok(rep)) => {
                    let why = rep.problems.first().map_or("It couldn't be unpacked.".to_string(), |p| p.1.clone());
                    problem(app.h, &format!("{} didn't open", row.name), &why);
                }
                r => failed(app, &format!("{} didn't open", row.name), r.map(|r| r.map(|_| ()))),
            }
        }
    }
}

fn first_file(p: PathBuf) -> PathBuf {
    if p.is_dir() {
        if let Some(e) = std::fs::read_dir(&p).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()) {
            return first_file(e.path());
        }
    }
    p
}

/// Offers to put files back that were changed in their own program. True
/// when that is under way, so that the window stays open for it.
pub fn check_lent(app: &'static App) -> bool {
    let mut hit = None;
    for l in app.temp.borrow_mut().iter_mut() {
        let now = stamp(&l.file);
        if now.is_some() && now != l.stamp {
            l.stamp = now;
            hit = Some((l.file.clone(), l.archive, l.entry.clone(), l.editable));
            break;
        }
    }
    let Some((file, k, entry, editable)) = hit else { return false };
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let Some(a) = app.opened(k).filter(|_| editable) else {
        let r = message(
            app.h,
            (icons::INFO, Tone::Accent),
            &format!("{name} was changed"),
            "It came out of an archive that can't be changed from here. Save the new version to a folder to keep it.",
            &["Save a copy...", "Drop the changes"],
        );
        if r == Some(0)
            && let Some(d) = shell::choose_folder(app.h, None, "Keep the changed file in")
        {
            let _ = shell::file_op(app.h, FileOp::Copy(&[file], &d));
        }
        return false;
    };
    let r = message(
        app.h,
        (icons::QUESTION, Tone::Accent),
        &format!("{name} was changed"),
        &format!("Put the new version into {}?", a.name),
        &["Update the archive", "Leave it"],
    );
    if r != Some(0) {
        return false;
    }
    let mut notes = vec![];
    let folder = entry.rsplit_once('/').map_or(String::new(), |(p, _)| format!("{p}/"));
    let Ok(mut add) = create::gather(&[file], &folder, &Ctx::default(), &mut notes) else { return false };
    if let Some(i) = add.first_mut() {
        i.name = entry;
    }
    change(app, &a, Changes { add, ..Default::default() }, format!("Updating {}", a.name), vec![name]);
    true
}

pub fn clean_lent(app: &App) {
    for l in app.temp.borrow_mut().drain(..) {
        let _ = std::fs::remove_dir_all(&l.dir);
    }
    let _ = std::fs::remove_dir(std::env::temp_dir().join("Creel"));
}

// Extracting.

/// Works on a list of archives on disk, one after the other.
pub struct Many {
    pub list: Vec<PathBuf>,
    pub mark: bool,
}

#[derive(Clone)]
pub enum Into {
    /// Straight into this folder.
    Folder(PathBuf),
    /// Each into a folder of its own name inside this one.
    Own(PathBuf),
    /// Next to each archive; a folder only where files would be strewn about.
    Beside,
    /// Next to each archive, always in a folder of its own.
    BesideOwn,
}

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
    let s = extract::safe_name(s.trim());
    // Without an extension the folder would have the archive's own name.
    if s == n { format!("{s} files") } else { s }
}

impl Many {
    pub fn run(&self, w: &Worker, to: &Into, over: Overwrite, keep: bool) -> Result<(Report, Option<PathBuf>)> {
        let mut all = Report::default();
        let mut last = None;
        let sizes: Vec<f64> = self.list.iter().map(|p| std::fs::metadata(p).map_or(1, |m| m.len().max(1)) as f64).collect();
        for (n, p) in self.list.iter().enumerate() {
            w.ctx.next_part(nth(n, &sizes));
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let one = (|| {
                let s = Source::file(p)?;
                let a = w.with_password(&name, |pw| creel_engine::open(&s, pw, &w.ctx))?;
                let beside = p.parent().unwrap_or(Path::new(".")).to_path_buf();
                let own = |d: &Path| extract::free_name(&d.join(folder_name(p)));
                let dest = match to {
                    Into::Folder(d) => d.clone(),
                    Into::Own(d) => d.join(folder_name(p)),
                    Into::BesideOwn => own(&beside),
                    Into::Beside if extract::needs_folder(a.entries()) => own(&beside),
                    Into::Beside => beside,
                };
                let t = Take {
                    want: vec![true; a.entries().len()],
                    archive: Arc::new(Mutex::new(a)),
                    base: String::new(),
                    name: name.clone(),
                    mark: if self.mark { platform::read_mark(p) } else { None },
                    size: s.len()?,
                };
                last = Some(dest.clone());
                w.route(p, &dest);
                t.run(w, &dest, over, keep)
            })();
            match one {
                Ok(r) => {
                    all.files += r.files;
                    all.folders += r.folders;
                    all.skipped += r.skipped;
                    all.problems.extend(r.problems);
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) if self.list.len() == 1 => return Err(e),
                Err(e) => all.problems.push((name, e.to_string())),
            }
        }
        Ok((all, last))
    }
}

/// The place of archive `n` among others, by their sizes.
fn nth(n: usize, sizes: &[f64]) -> Part {
    let all: f64 = sizes.iter().sum();
    Part { number: n + 1, of: sizes.len(), before: sizes[..n].iter().sum::<f64>() / all, share: if sizes.len() > 1 { sizes[n] / all } else { 1.0 } }
}

/// Tells how an extraction went. Quiet when all is well.
pub fn extracted(app: &'static App, r: Option<Result<(Report, Option<PathBuf>)>>, open: bool) {
    match r {
        Some(Ok((rep, dest))) => {
            let mut s = format!("Extracted {}", counted(rep.files, "file", "files"));
            if rep.skipped > 0 {
                s += &format!(", skipped {}", rep.skipped);
            }
            app.say(s.clone());
            if !rep.problems.is_empty() {
                dialogs::report(owner(app), &counted(rep.problems.len(), "item didn't come out as stored", "items didn't come out as stored"), &format!("{s}."), &rep.problems, false);
            }
            app.refresh_shown();
            if open && let Some(d) = dest {
                shell::launch(app.h, &d.to_string_lossy(), PCWSTR::null(), None);
            }
        }
        r => failed(app, "Extracting didn't work", r.map(|r| r.map(|_| ()))),
    }
}

/// The window to sit on, if there is one to see.
pub fn owner(app: &App) -> HWND {
    if unsafe { IsWindowVisible(app.h).as_bool() } { app.h } else { HWND::default() }
}

/// Where an extraction goes unless told otherwise: to the other half of a
/// split window, or next to the archive.
fn start_folder(app: &App, loc: &Loc) -> PathBuf {
    let next = || loc.outside().folder().or_else(|| shell::known_folder(&FOLDERID_Downloads));
    app.across().or_else(next).unwrap_or_else(|| "C:\\".into())
}

pub fn extract(app: &'static App) {
    let loc = app.loc();
    let rows = app.picked();
    let start = start_folder(app, &loc);
    let Some(a) = &loc.archive else {
        return extract_files(app, app.picked_paths(), &start);
    };
    let (what, take) = if rows.is_empty() {
        (a.name.clone(), Take::all(app, a, vec![true; a.entries.len()]))
    } else {
        let what = if let [r] = &rows[..] { r.name.clone() } else { counted(rows.len(), "item", "items") };
        (what, Take::rows(app, a, &rows, &loc.path))
    };
    let own = rows.is_empty().then(|| folder_name(Path::new(&a.name)));
    let Some(c) = dialogs::extract(app, app.h, &what, &start, own.as_deref()) else { return };
    job::run(
        app,
        job::about(format!("Extracting {what}"), icons::EXTRACT, loc.address(), c.dest.to_string_lossy()),
        move |w| take.run(w, &c.dest, c.overwrite, c.keep_broken).map(|r| (r, Some(c.dest.clone()))),
        move |app, r| extracted(app, r, c.open_after),
    );
}

pub fn extract_files(app: &'static App, list: Vec<PathBuf>, start: &Path) {
    let what = if let [p] = &list[..] {
        p.file_name().unwrap_or_default().to_string_lossy().into_owned()
    } else {
        counted(list.len(), "archive", "archives")
    };
    let own = if let [p] = &list[..] { folder_name(p) } else { "each archive gets its own".into() };
    let one = list.len() == 1;
    let Some(c) = dialogs::extract(app, owner(app), &what, start, Some(&own)) else { return after(app) };
    // The dialog adds the folder's name; with several, each has another.
    let own_wanted = app.settings.borrow().on("extract.own_folder", true);
    let to = match (one, own_wanted) {
        (false, true) => Into::Own(c.dest.parent().unwrap_or(&c.dest).to_path_buf()),
        _ => Into::Folder(c.dest.clone()),
    };
    extract_to(app, list, to, c.overwrite, c.keep_broken, c.open_after);
}

pub fn extract_to(app: &'static App, list: Vec<PathBuf>, to: Into, over: Overwrite, keep: bool, open: bool) {
    let mark = app.settings.borrow().on("mark", true);
    let title = if let [p] = &list[..] {
        format!("Extracting {}", p.file_name().unwrap_or_default().to_string_lossy())
    } else {
        format!("Extracting {} archives", list.len())
    };
    let to_text = if let Into::Folder(d) | Into::Own(d) = &to { d.to_string_lossy().into_owned() } else { "...".into() };
    let about = job::about(title, icons::EXTRACT, list[0].to_string_lossy(), to_text).extra(list.len() > 1);
    let many = Many { list, mark };
    job::run(app, about, move |w| many.run(w, &to, over, keep), move |app, r| {
        extracted(app, r, open);
        after(app);
    });
}

/// Ends the program when it was only started for one job.
fn after(app: &'static App) {
    if app.tabs.borrow().is_empty() {
        app.quit();
    }
}

pub fn test(app: &'static App) {
    let loc = app.loc();
    let finish = |app: &'static App, r: Option<Result<(usize, Vec<(String, String)>)>>| match r {
        Some(Ok((n, bad))) if bad.is_empty() => {
            message(app.h, (icons::DONE, Tone::Good), "No damage found", &format!("{} unpacked and matched their checksums.", counted(n, "file", "files")), &["OK"]);
        }
        Some(Ok((n, bad))) => {
            let t = counted(bad.len(), "file is damaged", "files are damaged");
            dialogs::report(app.h, &t, &format!("{} came out fine.", counted(n, "file", "files")), &bad, false);
        }
        r => failed(app, "The test couldn't finish", r.map(|r| r.map(|_| ()))),
    };
    fn check(a: &mut dyn Archive, want: &[bool], ctx: &Ctx, bad: &mut Vec<(String, String)>) -> Result<usize> {
        let mut t = TestSink::default();
        a.read(want, ctx, &mut t)?;
        bad.extend(t.failed.iter().map(|(i, e)| (a.entries()[*i].path.clone(), e.clone())));
        bad.extend(a.info().warnings.iter().map(|w| ("The archive itself".to_string(), w.clone())));
        Ok(t.ok)
    }
    if let Some(a) = &loc.archive {
        let rows = app.picked();
        let t = if rows.is_empty() { Take::all(app, a, vec![true; a.entries.len()]) } else { Take::rows(app, a, &rows, &loc.path) };
        job::run(
            app,
            job::about(format!("Testing {}", a.name), icons::TEST, loc.address(), ""),
            move |w| {
                let mut bad = vec![];
                let n = unlocked(w, &t.archive, &t.name, |g| {
                    bad.clear();
                    check(&mut ***g, &t.want, &w.ctx, &mut bad)
                })?;
                Ok((n, bad))
            },
            finish,
        );
        return;
    }
    let list = app.picked_paths();
    if list.is_empty() {
        return;
    }
    let title = match &list[..] {
        [p] => format!("Testing {}", p.file_name().unwrap_or_default().to_string_lossy()),
        l => format!("Testing {} archives", l.len()),
    };
    job::run(
        app,
        job::about(title, icons::TEST, list[0].to_string_lossy(), "").extra(list.len() > 1),
        move |w| {
            let (mut n, mut bad) = (0, vec![]);
            let sizes: Vec<f64> = list.iter().map(|p| std::fs::metadata(p).map_or(1, |m| m.len().max(1)) as f64).collect();
            for (k, p) in list.iter().enumerate() {
                w.ctx.next_part(nth(k, &sizes));
                w.route(p, Path::new(""));
                let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let r = w.with_password(&name, |pw| {
                    let mut a = open_path(p, pw, &w.ctx)?;
                    let want = vec![true; a.entries().len()];
                    w.ctx.done.store(0, Relaxed);
                    let mut b = vec![];
                    let n = check(&mut *a, &want, &w.ctx, &mut b)?;
                    Ok((n, b))
                });
                match r {
                    Ok((k, b)) => {
                        n += k;
                        bad.extend(b);
                    }
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(e) => bad.push((name, e.to_string())),
                }
            }
            Ok((n, bad))
        },
        finish,
    );
}

// Making and changing archives.

/// The name an archive of these files gets, without its extension.
pub fn base_name(list: &[PathBuf]) -> PathBuf {
    let dir = list[0].parent().unwrap_or(Path::new("C:\\"));
    let name = match list {
        [p] if p.is_dir() => p.file_name().map(|n| n.to_string_lossy().into_owned()),
        [p] => p.file_stem().map(|n| n.to_string_lossy().into_owned()),
        _ => dir.file_name().map(|n| n.to_string_lossy().into_owned()),
    };
    dir.join(name.unwrap_or_else(|| "Archive".into()))
}

pub fn compress(app: &'static App) {
    let loc = app.loc();
    if let Some(a) = &loc.archive {
        let Some(list) = pick_files(app.h) else { return };
        return add_to(app, a, &loc.path, list);
    }
    compress_files(app, app.picked_paths());
}

pub fn compress_files(app: &'static App, list: Vec<PathBuf>) {
    let what = if let [p] = &list[..] {
        p.file_name().unwrap_or_default().to_string_lossy().into_owned()
    } else {
        counted(list.len(), "item", "items")
    };
    let one = matches!(&list[..], [p] if p.is_file());
    let Some(c) = dialogs::compress(app, owner(app), &what, &base_name(&list), one) else { return after(app) };
    compress_to(app, list, c.dest, c.options, c.delete_after);
}

pub fn compress_to(app: &'static App, list: Vec<PathBuf>, dest: PathBuf, opt: create::Options, delete: bool) {
    let name = dest.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let shown = if opt.volume.is_some() { create::Pieces::path(&dest, 0) } else { dest.clone() };
    let list2 = list.clone();
    let from = match &list[..] {
        [p] => p.to_string_lossy().into_owned(),
        l => l[0].parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
    };
    job::run(
        app,
        job::about(format!("Compressing to {name}"), icons::COMPRESS, from, dest.to_string_lossy()).extra(true),
        move |w| {
            let mut notes = vec![];
            if let Some(d) = dest.parent() {
                std::fs::create_dir_all(d)?;
            }
            w.ctx.name("Looking through the folders");
            let mut items = create::gather(&list, "", &w.ctx, &mut notes)?;
            // An archive being made in one of its own folders.
            items.retain(|i| i.disk != dest && !i.name.contains(".~creel"));
            if items.is_empty() {
                return Err(Error::Other("None of the files could be read.".into()));
            }
            create::create(&dest, &items, &opt, &w.ctx)?;
            let size = std::fs::metadata(if opt.volume.is_some() { create::Pieces::path(&dest, 0) } else { dest.clone() }).map_or(0, |m| m.len());
            let from: u64 = items.iter().map(|i| i.size).sum();
            Ok((items.iter().filter(|i| !i.dir).count(), from, size, notes, opt.volume.is_some()))
        },
        move |app, r| {
            let ok = matches!(&r, Some(Ok(_)));
            match r {
                Some(Ok((n, from, size, notes, split))) => {
                    let s = if split {
                        format!("Compressed {}", counted(n, "file", "files"))
                    } else {
                        format!("Compressed {}, {} into {}", counted(n, "file", "files"), size_text(from), size_text(size))
                    };
                    app.say(s.clone());
                    if !notes.is_empty() {
                        dialogs::report(owner(app), &counted(notes.len(), "item was left out", "items were left out"), &format!("{s}."), &notes, false);
                    } else if delete && let Err(e) = shell::file_op(app.h, FileOp::Delete(&list2, false)) {
                        problem(owner(app), "The files couldn't be moved to the recycle bin", &e.message());
                    }
                }
                r => failed(app, "Compressing didn't work", r.map(|r| r.map(|_| ()))),
            }
            if ok && !app.tabs.borrow().is_empty() && app.loc().folder().as_deref() == shown.parent() {
                let l = app.loc();
                app.go(l, vec![shown.file_name().unwrap_or_default().to_string_lossy().into_owned()]);
            }
            after(app);
        },
    );
}

fn pick_files(owner: HWND) -> Option<Vec<PathBuf>> {
    use windows::Win32::System::Com::*;
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST).ok()?;
        d.SetTitle(w!("Add files")).ok()?;
        d.Show(Some(owner)).ok()?;
        let l = d.GetResults().ok()?;
        let mut out = vec![];
        for i in 0..l.GetCount().ok()? {
            let p = l.GetItemAt(i).ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            out.push(PathBuf::from(p.to_string().ok()?));
            CoTaskMemFree(Some(p.0 as _));
        }
        Some(out)
    }
}

/// Puts files into an open archive, below `folder`.
pub fn add_to(app: &'static App, a: &Rc<Opened>, folder: &str, list: Vec<PathBuf>) {
    let prefix = if folder.is_empty() { String::new() } else { format!("{folder}/") };
    let names: Vec<String> = list.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
    let there = names.iter().filter(|n| a.entries.iter().any(|e| e.path.eq_ignore_ascii_case(&format!("{prefix}{n}")))).count();
    if there > 0 {
        let r = message(
            app.h,
            (icons::QUESTION, Tone::Accent),
            &counted(there, "name is in the archive already", "names are in the archive already"),
            &format!("The new files take their place in {}.", a.name),
            &["Replace", "Cancel"],
        );
        if r != Some(0) {
            return;
        }
    }
    let mut notes = vec![];
    let ctx = Ctx::default();
    let Ok(add) = create::gather(&list, &prefix, &ctx, &mut notes) else { return };
    if !notes.is_empty() {
        dialogs::report(app.h, &counted(notes.len(), "item can't be read", "items can't be read"), "The rest is being added.", &notes, false);
    }
    if !add.is_empty() {
        change(app, a, Changes { add, ..Default::default() }, format!("Adding to {}", a.name), names);
    }
}

/// Changes an archive and swaps the new version into every tab showing it.
fn change(app: &'static App, a: &Rc<Opened>, ch: Changes, title: String, select: Vec<String>) {
    let Some(path) = a.source.path.clone() else { return };
    let k = key(a);
    let shared = a.archive.clone();
    let level = 5;
    let icon = match &ch {
        c if !c.add.is_empty() => icons::ADD_FILES,
        c if !c.rename.is_empty() => icons::RENAME,
        _ => icons::DELETE,
    };
    job::run(
        app,
        job::about(title, icon, path.to_string_lossy(), "").extra(true),
        move |w| {
            // Holds the archive, so that nothing reads it while it changes.
            let g = lock(&shared);
            let known = g.password().map(str::to_string);
            let opt = create::Options { level, ..Default::default() };
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let mut first = true;
            w.with_password(&name, |pw| {
                let pw = if std::mem::take(&mut first) { known.as_deref().or(pw) } else { pw };
                creel_engine::update::apply(&path, pw, &ch, &opt, &w.ctx)?;
                load(Source::file(&path)?, pw, &Ctx::default())
            })
        },
        move |app, r| match r {
            Some(Ok(l)) => app.replace_opened(k, l, select),
            r => failed(app, "The archive wasn't changed", r.map(|r| r.map(|_| ()))),
        },
    );
}

pub fn new_folder(app: &'static App) {
    let loc = app.loc();
    let Some(name) = dialogs::line(app.h, "New folder", "New folder", "Create") else { return };
    let name = extract::safe_name(&name);
    match &loc.archive {
        Some(a) => {
            let full = if loc.path.is_empty() { name.clone() } else { format!("{}/{name}", loc.path) };
            if a.tree.find(&full).is_some() {
                return problem(app.h, "That folder is there already", &name);
            }
            let now = platform::ticks_from_system(std::time::SystemTime::now());
            let i = Item { disk: PathBuf::new(), name: full, dir: true, size: 0, mtime: now, ctime: now, attrs: 0x10 };
            change(app, a, Changes { add: vec![i], ..Default::default() }, format!("Changing {}", a.name), vec![name]);
        }
        None => {
            let p = PathBuf::from(&loc.path).join(&name);
            if p.exists() {
                return problem(app.h, "That name is taken", &name);
            }
            if let Err(e) = shell::file_op(app.h, FileOp::NewFolder(Path::new(&loc.path), &name)) {
                problem(app.h, "The folder couldn't be made", &e.message());
            }
            app.go(loc, vec![name]);
        }
    }
}

pub fn delete(app: &'static App, forever: bool) {
    let loc = app.loc();
    let rows = app.picked();
    if rows.is_empty() {
        return;
    }
    let Some(a) = &loc.archive else {
        if loc.folder().is_none() {
            return;
        }
        let _ = shell::file_op(app.h, FileOp::Delete(&app.picked_paths(), forever));
        app.refresh();
        return;
    };
    if !a.info.editable {
        return;
    }
    let what = if let [r] = &rows[..] { r.name.clone() } else { counted(rows.len(), "item", "items") };
    let r = message(
        app.h,
        (icons::DELETE, Tone::Bad),
        &format!("Delete {what} from the archive?"),
        &format!("It's gone from {} for good; there is no recycle bin for archives.", a.name),
        &["Delete", "Cancel"],
    );
    if r != Some(0) {
        return;
    }
    let mut ch = Changes::default();
    for r in &rows {
        if r.is_dir() {
            ch.delete.extend(inside(&a.entries, &a.tree.path(r.node)));
        } else if let Some(e) = a.tree.nodes[r.node].entry {
            ch.delete.insert(e);
        }
    }
    change(app, a, ch, format!("Deleting from {}", a.name), vec![]);
}

pub fn rename(app: &'static App) {
    if let [i] = app.selected()[..] {
        app.focus_list();
        send(app.list(), LVM_EDITLABELW, i, 0);
    }
}

/// Sets up the field the list shows for a new name. False when the name
/// can't be changed.
pub fn begin_rename(app: &App, e: HWND) -> bool {
    let loc = app.loc();
    let ok = match &loc.archive {
        Some(a) => a.info.editable,
        None => loc.folder().is_some(),
    };
    let rows = app.picked();
    let [r] = &rows[..] else { return false };
    if ok {
        // Selects the name without its extension, as Explorer does.
        let n = match r.name.rsplit_once('.') {
            Some((s, _)) if !r.is_dir() && !s.is_empty() => s.encode_utf16().count() as isize,
            _ => -1,
        };
        unsafe {
            let _ = PostMessageW(Some(e), EM_SETSEL, WPARAM(0), LPARAM(n));
        }
    }
    ok
}

pub fn end_rename(app: &'static App, i: usize, name: &str) {
    let loc = app.loc();
    let name = name.trim();
    let Some(row) = app.with(|t| t.rows.get(i).cloned()) else { return };
    if name.is_empty() || name == row.name {
        return;
    }
    if let Some(c) = name.chars().find(|c| "\\/:*?\"<>|".contains(*c)) {
        return problem(app.h, "That name doesn't work", &format!("Windows doesn't allow {c} in a name."));
    }
    let Some(a) = &loc.archive else {
        let _ = shell::file_op(app.h, FileOp::Rename(&PathBuf::from(&loc.path).join(&row.name), name));
        return app.go(loc, vec![name.into()]);
    };
    let old = a.tree.path(row.node);
    let new = match old.rsplit_once('/') {
        Some((p, _)) => format!("{p}/{name}"),
        None => name.to_string(),
    };
    if a.entries.iter().any(|e| e.path == new) || a.tree.find(&new).is_some() {
        return problem(app.h, "That name is taken", name);
    }
    let mut ch = Changes::default();
    if row.is_dir() {
        for e in inside(&a.entries, &old) {
            ch.rename.insert(e, format!("{new}{}", &a.entries[e].path[old.len()..]));
        }
    } else if let Some(e) = a.tree.nodes[row.node].entry {
        ch.rename.insert(e, new);
    }
    change(app, a, ch, format!("Renaming in {}", a.name), vec![name.into()]);
}

// Clipboard and dragging.

/// Unpacks the selected rows for another program. The names come back in
/// the order of the rows.
fn lend(app: &'static App, a: &Rc<Opened>, rows: &[Row], base: &str, dir: &Path, title: &str) -> bool {
    let take = Take::rows(app, a, rows, base);
    let d = dir.to_path_buf();
    match job::wait(app, job::about(title, icons::EXTRACT, app.loc().address(), ""), move |w| take.run(w, &d, Overwrite::Rename, false)) {
        Some(Ok(r)) if r.problems.is_empty() => true,
        Some(Ok(r)) => {
            dialogs::report(app.h, &counted(r.problems.len(), "item didn't come out as stored", "items didn't come out as stored"), "The others were passed on.", &r.problems, false);
            r.files > 0
        }
        r => {
            failed(app, "The files couldn't be unpacked", r.map(|r| r.map(|_| ())));
            false
        }
    }
}

fn lent_paths(dir: &Path, rows: &[Row], base: &str) -> Vec<PathBuf> {
    rows.iter()
        .map(|r| {
            // Search results lie in their folders below the current one.
            let rel = if r.place.is_empty() { "" } else { r.place.strip_prefix(base).unwrap_or(&r.place).trim_start_matches('/') };
            let full = if rel.is_empty() { r.name.clone() } else { format!("{rel}/{}", r.name) };
            dir.join(extract::safe_path(&full).unwrap_or_default())
        })
        .collect()
}

pub fn copy(app: &'static App, cut: bool) {
    let loc = app.loc();
    let rows = app.picked();
    if rows.is_empty() {
        return;
    }
    let paths = match &loc.archive {
        None if loc.folder().is_none() => return,
        None => app.picked_paths(),
        Some(_) if cut => return,
        Some(a) => {
            let Ok(dir) = temp_dir() else { return };
            if !lend(app, a, &rows, &loc.path, &dir, "Copying from the archive") {
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
            let p = lent_paths(&dir, &rows, &loc.path);
            // Stays until the program closes, for as long as it can be pasted.
            app.temp.borrow_mut().push(Lent { file: dir.join("-"), dir, stamp: None, archive: 0, entry: String::new(), editable: false });
            p
        }
    };
    match shell::copy_files(app.h, &paths, cut) {
        Ok(()) => app.say(format!("{} {}", if cut { "Cut" } else { "Copied" }, counted(paths.len(), "item", "items"))),
        Err(e) => problem(app.h, "The clipboard is in use by another program", &e.message()),
    }
}

pub fn paste(app: &'static App) {
    let Some((list, cut)) = shell::paste_files(app.h) else { return };
    let loc = app.loc();
    match &loc.archive {
        Some(a) => add_to(app, a, &loc.path, list),
        None => take(app, &list, Path::new(&loc.path), cut),
    }
}

/// Copies or moves files into a folder on disk.
pub fn take(app: &'static App, list: &[PathBuf], to: &Path, mv: bool) {
    let names: Vec<String> = list.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
    let r = shell::file_op(app.h, if mv { FileOp::Move(list, to) } else { FileOp::Copy(list, to) });
    if let Err(e) = r {
        problem(app.h, "The files couldn't be copied", &e.message());
    }
    app.arrived(to, &names);
}

pub fn drag(app: &'static App) {
    let loc = app.loc();
    let rows = app.picked();
    if rows.is_empty() {
        return;
    }
    app.home.set(false);
    app.dragged.replace(Some(Dragged { from: loc.clone(), rows: rows.clone() }));
    if let Some(a) = &loc.archive {
        let Ok(dir) = temp_dir() else { return };
        let paths = lent_paths(&dir, &rows, &loc.path);
        let (a2, d2, base) = (a.clone(), dir.clone(), loc.path.clone());
        // Our own window unpacks to the right place by itself. For others,
        // moving out of the temporary folder saves copying the data twice.
        let ready = move || app.home.get() || lend(app, &a2, &rows, &base, &d2, "Extracting");
        shell::drag(paths, DROPEFFECT_COPY | DROPEFFECT_MOVE, Box::new(ready));
        let _ = std::fs::remove_dir_all(&dir);
    } else {
        let link = DROPEFFECT_LINK;
        // Computers and shares can only become favorites.
        let what = if loc.folder().is_some() { DROPEFFECT_COPY | DROPEFFECT_MOVE | link } else { link };
        shell::drag(rows.iter().map(|r| loc.child(&r.name)).collect(), what, Box::new(|| true));
    }
    app.dragged.take();
    app.leave();
    app.refresh_shown();
}

/// Files dropped in this window straight out of one of its archives: into a
/// folder, or into another archive.
pub fn pass(app: &'static App, d: Dragged, into: Option<Rc<Opened>>, path: &str) {
    let Dragged { from, rows } = d;
    let Some(a) = &from.archive else { return };
    if let Some(o) = into {
        let Ok(dir) = temp_dir() else { return };
        if lend(app, a, &rows, &from.path, &dir, "Extracting") {
            add_to(app, &o, path, lent_paths(&dir, &rows, &from.path));
        }
        // Read by the work that adds it, so it stays until the program closes.
        app.temp.borrow_mut().push(Lent { file: dir.join("-"), dir, stamp: None, archive: 0, entry: String::new(), editable: false });
        return;
    }
    let take = Take::rows(app, a, &rows, &from.path);
    let what = if let [r] = &rows[..] { r.name.clone() } else { counted(rows.len(), "item", "items") };
    let dest = PathBuf::from(path);
    let names: Vec<String> = rows.iter().map(|r| extract::safe_name(&r.name)).collect();
    job::run(
        app,
        job::about(format!("Extracting {what}"), icons::EXTRACT, from.address(), dest.to_string_lossy()),
        move |w| take.run(w, &dest, Overwrite::Ask, false).map(|r| (r, dest.clone())),
        move |app, r| {
            if let Some(Ok((_, d))) = &r {
                app.arrived(d, &names);
            }
            extracted(app, r.map(|r| r.map(|(r, d)| (r, Some(d)))), false);
        },
    );
}

/// The menu on a line of the bar on the left.
pub fn side_menu(app: &'static App, path: &str, favorite: Option<usize>, x: i32, y: i32) {
    let m = Menu::new();
    m.item(1, "Open", true).default_item(1).item(2, "Open in a new tab", true);
    let mut l = app.favorites();
    if let Some(i) = favorite {
        m.line().item(3, "Move up", i > 0).item(4, "Move down", i + 1 < l.len()).item(5, "Remove from favorites", true);
    }
    match (m.show(app.h, x, y), favorite) {
        (1, _) => app.visit(path, false),
        (2, _) => app.visit(path, true),
        (3, Some(i)) => {
            l.swap(i, i - 1);
            app.set_favorites(&l);
        }
        (4, Some(i)) => {
            l.swap(i, i + 1);
            app.set_favorites(&l);
        }
        (5, Some(_)) => app.toggle_favorite(path),
        _ => {}
    }
}

pub fn copy_path(app: &App) {
    let loc = app.loc();
    let rows = app.picked();
    let s = if rows.is_empty() {
        loc.address()
    } else {
        rows.iter().map(|r| format!("{}\\{}", loc.address().trim_end_matches('\\'), r.name)).collect::<Vec<_>>().join("\r\n")
    };
    shell::copy_text(app.h, &s);
    app.say("Copied the path");
}

// The rest.

pub fn open_many(app: &'static App) {
    let list = app.picked_paths();
    if list.is_empty() {
        return;
    }
    if list.iter().all(|p| creel_engine::opens_as_archive(&p.to_string_lossy())) && list.len() <= 20 {
        for p in list {
            open_archive(app, &p, true, false);
        }
    }
}

pub fn properties(app: &'static App) {
    let loc = app.loc();
    let rows = app.picked();
    if let Some(a) = &loc.archive {
        let mut f: Vec<(String, String)> = vec![];
        let mut add = |k: &str, v: String| {
            if !v.is_empty() {
                f.push((k.into(), v));
            }
        };
        if let [r] = &rows[..] {
            add("Name", r.name.clone());
            add("In", a.tree.path(a.tree.nodes[r.node].parent));
            add("Type", r.kind.clone());
            if r.is_dir() {
                add("Files", a.tree.nodes[r.node].files.to_string());
            }
            add("Size", r.size.map_or(String::new(), |n| format!("{} ({n} bytes)", size_text(n))));
            add("Packed", r.packed.filter(|p| *p > 0).map_or(String::new(), |n| format!("{} ({n} bytes)", size_text(n))));
            add("Modified", shell::date_text(r.mtime));
            add("Method", r.method.clone());
            add("CRC-32", r.crc.map_or(String::new(), |c| format!("{c:08X}")));
            return dialogs::facts(app.h, "Properties", &f);
        }
        add("Archive", a.name.clone());
        add("Format", a.info.format.clone());
        add("Files", a.tree.nodes[0].files.to_string());
        add("Unpacked", format!("{} ({} bytes)", size_text(a.tree.nodes[0].size), a.tree.nodes[0].size));
        add("Packed", format!("{} ({} bytes)", size_text(a.size), a.size));
        add("Solid", if a.info.solid { "Yes" } else { "No" }.into());
        add("Encrypted", if a.info.names_encrypted { "Yes, names too" } else if a.entries.iter().any(|e| e.encrypted) { "Yes" } else { "No" }.into());
        add("Can be changed", if a.info.editable { "Yes" } else { "No" }.into());
        add("Comment", a.info.comment.lines().next().unwrap_or("").into());
        for w in &a.info.warnings {
            add("Warning", w.clone());
        }
        return dialogs::facts(app.h, "Properties", &f);
    }
    let p = app.picked_paths().first().cloned().or_else(|| loc.folder());
    if let Some(p) = p {
        shell::properties(app.h, &p);
    }
}

fn checksums(app: &'static App) {
    let Some(p) = app.picked_paths().into_iter().find(|p| p.is_file()) else { return };
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    job::run(
        app,
        job::about(format!("Checksums of {name}"), icons::HASH, p.to_string_lossy(), ""),
        move |w| {
            w.ctx.total.store(std::fs::metadata(&p)?.len(), Relaxed);
            hash::file(&p, &w.ctx)
        },
        move |app, r| match r {
            Some(Ok(h)) => dialogs::facts(
                app.h,
                "Checksums",
                &[
                    ("File".into(), name),
                    ("Size".into(), format!("{} bytes", h.size)),
                    ("CRC-32".into(), h.crc32),
                    ("SHA-1".into(), h.sha1),
                    ("SHA-256".into(), h.sha256),
                ],
            ),
            r => failed(app, "The file couldn't be read", r.map(|r| r.map(|_| ()))),
        },
    );
}

pub fn more_menu(app: &'static App, x: i32, y: i32) {
    let disk = app.loc().folder().is_some();
    let rows = app.picked();
    let one_file = disk && matches!(&rows[..], [r] if !r.is_dir());
    let m = Menu::new();
    m.item(1, "Select all\tCtrl+A", true)
        .item(2, "Copy path\tCtrl+Shift+C", true)
        .item(3, "Checksums...", one_file)
        .item(4, "Properties\tAlt+Enter", true)
        .line()
        .check(5, "Show hidden files", app.settings.borrow().on("hidden", false))
        .check(9, "Navigation panel", app.settings.borrow().on("sidebar", true))
        .line()
        .item(6, "Settings...", true)
        .item(7, "Check for updates...", true)
        .item(8, "About Creel", true);
    match m.show(app.h, x, y) {
        1 => {
            app.focus_list();
            let n = app.with(|t| t.rows.len());
            app.select_rows(&(0..n).collect::<Vec<_>>());
        }
        2 => copy_path(app),
        3 => checksums(app),
        4 => properties(app),
        5 => {
            let on = app.settings.borrow().on("hidden", false);
            app.settings.borrow_mut().set_on("hidden", !on);
            app.refresh_shown();
        }
        9 => {
            app.toggle_side();
        }
        6 => dialogs::settings(app),
        7 => updates::check(app),
        8 => dialogs::about(app),
        _ => {}
    }
}

pub fn list_menu(app: &'static App, x: i32, y: i32) {
    let loc = app.loc();
    let rows = app.picked();
    let some = !rows.is_empty();
    let one = rows.len() == 1;
    let inside = loc.archive.is_some();
    let disk = loc.folder().is_some();
    let edit = loc.archive.as_ref().is_some_and(|a| a.info.editable);
    let can = disk || edit;
    let archives = disk && some && rows.iter().all(|r| !r.is_dir() && creel_engine::opens_as_archive(&r.name));
    let file = one && !rows[0].is_dir();
    let can_copy = disk || inside;
    // A folder, a share, a computer or an archive can be kept at hand.
    let pin = match &rows[..] {
        [r] if !inside && r.name.len() > 1 && (r.is_dir() || archives) => Some(loc.child(&r.name).to_string_lossy().into_owned()),
        [] => loc.pin(),
        _ => None,
    };
    let m = Menu::new();
    if some {
        m.item(1, "Open\tEnter", one || archives).default_item(1);
        if one {
            m.item(2, "Open in a new tab\tCtrl+Enter", rows[0].is_dir() || archives || inside && creel_engine::opens_as_archive(&rows[0].name));
        }
        if file && !creel_engine::opens_as_archive(&rows[0].name) {
            m.item(3, "Look inside as an archive\tShift+Enter", true);
        }
        if file && disk {
            m.item(4, "Open with another program...", true);
        }
        m.line();
    }
    if inside {
        m.item(10, if some { "Extract...\tCtrl+E" } else { "Extract all...\tCtrl+E" }, true);
        m.item(13, "Test\tCtrl+Shift+T", true);
        m.item(14, "Add files...", edit);
        m.line();
    } else if archives {
        m.item(10, "Extract...\tCtrl+E", true);
        m.item(11, "Extract here", true);
        let own = if one { format!("Extract to \"{}\"", folder_name(Path::new(&rows[0].name)).replace('&', "&&")) } else { "Extract each to its own folder".into() };
        m.item(12, &own, true);
        m.item(13, "Test\tCtrl+Shift+T", true);
        m.line();
    }
    if disk && some {
        m.item(15, "Compress...\tCtrl+K", true);
        m.line();
    }
    if some && can_copy {
        if disk {
            m.item(20, "Cut\tCtrl+X", true);
        }
        m.item(21, "Copy\tCtrl+C", true);
    }
    m.item(22, "Paste\tCtrl+V", can && shell::can_paste());
    if !some {
        m.item(25, "New folder\tCtrl+Shift+N", can);
        m.item(26, "Refresh\tF5", true);
    }
    if some && can {
        m.line().item(23, "Rename\tF2", one).item(24, "Delete\tDel", true);
    }
    m.line();
    if disk && one {
        m.item(27, "Show in Explorer", true);
        if file {
            m.item(28, "Checksums...", true);
        }
    }
    if let Some(p) = &pin {
        m.item(31, if app.is_favorite(p) { "Remove from favorites" } else { "Add to favorites" }, true);
    }
    m.item(29, "Copy path\tCtrl+Shift+C", true);
    m.item(30, "Properties\tAlt+Enter", true);
    let path = app.picked_paths().first().cloned();
    match m.show(app.h, x, y) {
        1 if one => app.open_row(false, false),
        1 => open_many(app),
        2 => app.open_row(true, false),
        3 => app.open_row(false, true),
        4 => {
            if let Some(p) = path {
                shell::launch(app.h, &p.to_string_lossy(), w!("openas"), p.parent());
            }
        }
        10 => app.command(Cmd::Extract),
        11 => extract_to(app, app.picked_paths(), Into::Beside, Overwrite::Ask, false, false),
        12 => extract_to(app, app.picked_paths(), Into::BesideOwn, Overwrite::Ask, false, false),
        13 => app.command(Cmd::Test),
        14 | 15 => app.command(Cmd::Compress),
        20 => app.command(Cmd::Cut),
        21 => app.command(Cmd::Copy),
        22 => app.command(Cmd::Paste),
        23 => app.command(Cmd::Rename),
        24 => app.command(Cmd::Delete),
        25 => app.command(Cmd::NewFolder),
        26 => app.refresh(),
        27 => {
            if let Some(p) = path {
                shell::reveal(&p);
            }
        }
        28 => checksums(app),
        29 => copy_path(app),
        30 => properties(app),
        31 => {
            if let Some(p) = pin {
                app.toggle_favorite(&p);
            }
        }
        _ => {}
    }
}
