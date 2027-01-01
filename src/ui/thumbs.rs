//! Thumbnails: found in the background, on disk by Windows itself and in
//! archives by reading the pictures; and big icons for everything else.

use super::app::post;
use super::draw::{self, Picture};
use super::model::{Loc, Row, What};
use super::preview;
use super::win::*;
use creel_engine::{Archive, Ctx, Error, Result, Sink, source};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex};
use windows::Win32::UI::Shell::*;

/// The biggest picture read for a thumbnail.
const MAX: u64 = 48 << 20;
/// How many are kept.
const KEPT: usize = 500;

type Shared = Arc<Mutex<Box<dyn Archive>>>;

enum From {
    Disk(PathBuf),
    Archive(Shared, usize),
}

struct Job {
    key: String,
    from: From,
    name: String,
    size: u32,
}

/// The work for one thread: files on disk, or pictures in archives.
#[derive(Default)]
struct Line {
    jobs: Vec<Job>,
    running: bool,
    ctx: Arc<Ctx>,
}

static LINES: [Mutex<Option<Line>>; 2] = [Mutex::new(None), Mutex::new(None)];
/// Others that need an archive now; they go first.
static WAITING: AtomicUsize = AtomicUsize::new(0);

fn line<T>(n: usize, f: impl FnOnce(&mut Line) -> T) -> T {
    f(LINES[n].lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
}

/// Held by whoever waits for an archive: thumbnails stop reading meanwhile.
pub struct Way(());

pub fn make_way() -> Way {
    WAITING.fetch_add(1, SeqCst);
    line(1, |l| l.ctx.cancel.store(true, Relaxed));
    Way(())
}

impl Drop for Way {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, SeqCst);
    }
}

enum Slot {
    Wait,
    /// Has none; its icon does.
    None,
    Some(Rc<Picture>),
}

#[derive(Default)]
pub struct Thumbs {
    found: RefCell<HashMap<String, Slot>>,
    icons: RefCell<HashMap<(i32, u32), Option<Rc<Picture>>>>,
}

impl Thumbs {
    /// The thumbnail of a file, `size` pixels at most. When it isn't known
    /// yet, it's looked for and the lists are painted again.
    pub fn get(&self, loc: &Loc, row: &Row, size: u32) -> Option<Rc<Picture>> {
        if row.what != What::File || row.size == Some(0) {
            return None;
        }
        let picture = preview::is_picture(&row.name) && row.size.is_none_or(|s| s <= MAX);
        let from = match &loc.archive {
            Some(a) => {
                if !picture || row.encrypted && a.password.is_none() {
                    return None;
                }
                From::Archive(a.archive.clone(), a.tree.nodes[row.node].entry?)
            }
            None => {
                loc.folder()?;
                From::Disk(loc.child(&row.name))
            }
        };
        let key = format!("{}|{}|{}|{}|{:?}|{size}", loc.address(), row.name, row.node, row.mtime, row.size);
        let mut found = self.found.borrow_mut();
        match found.get(&key) {
            Some(Slot::Some(p)) => return Some(p.clone()),
            Some(_) => return None,
            None => {}
        }
        if found.len() >= KEPT {
            found.retain(|_, s| matches!(s, Slot::Wait));
        }
        found.insert(key.clone(), Slot::Wait);
        let n = usize::from(matches!(from, From::Archive(..)));
        let start = line(n, |l| {
            l.jobs.push(Job { key, from, name: row.name.clone(), size });
            !std::mem::replace(&mut l.running, true)
        });
        if start {
            std::thread::spawn(move || work(n));
        }
        None
    }

    /// Forgets what is still being looked for; what is on the screen gets
    /// asked for again.
    pub fn reset(&self) {
        for n in 0..2 {
            line(n, |l| {
                l.jobs.clear();
                l.ctx.cancel.store(true, Relaxed);
            });
        }
        self.found.borrow_mut().retain(|_, s| !matches!(s, Slot::Wait));
    }

    /// The big icon with this number in Windows' own list.
    pub fn icon(&self, i: i32, size: u32) -> Option<Rc<Picture>> {
        self.icons.borrow_mut().entry((i, size)).or_insert_with(|| big_icon(i, size).map(Rc::new)).clone()
    }
}

fn done(key: String, p: Option<Picture>) {
    post(move |a| {
        a.thumbs.found.borrow_mut().insert(key, p.map_or(Slot::None, |p| Slot::Some(Rc::new(p))));
        a.redraw_lists();
    });
}

fn work(n: usize) {
    draw::gentle_thread();
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    loop {
        // Those on the screen are asked for one by one; this lets them gather.
        std::thread::sleep(std::time::Duration::from_millis(if n == 1 { 40 } else { 0 }));
        let ctx = Arc::new(Ctx::default());
        let jobs = line(n, |l| {
            l.ctx = ctx.clone();
            // The last ones asked for are what is on the screen now.
            let Some(last) = l.jobs.pop() else {
                l.running = false;
                return vec![];
            };
            let mut now = vec![];
            if let From::Archive(a, _) = &last.from {
                let same = |j: &mut Job| matches!(&j.from, From::Archive(b, _) if Arc::ptr_eq(a, b));
                now = l.jobs.extract_if(.., same).collect();
            }
            now.push(last);
            now
        });
        if jobs.is_empty() {
            return;
        }
        if n == 1 {
            archive(jobs, &ctx);
        } else {
            for j in jobs {
                let p = guarded(|| disk(&j));
                done(j.key, p);
            }
        }
    }
}

fn guarded<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok().flatten()
}

fn small(d: &[u8], size: u32) -> Option<Picture> {
    preview::decode(d, size, 300 << 20).map(|p| p.0)
}

fn disk(j: &Job) -> Option<Picture> {
    let From::Disk(p) = &j.from else { return None };
    by_windows(p, j.size).or_else(|| {
        if !preview::is_picture(&j.name) {
            return None;
        }
        let mut d = vec![];
        source::open_shared(p).ok()?.take(MAX).read_to_end(&mut d).ok()?;
        small(&d, j.size)
    })
}

/// The thumbnail that Explorer shows, for any kind of file that has one.
fn by_windows(p: &Path, size: u32) -> Option<Picture> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&hp(p), None).ok()?;
        let b = f.GetImage(SIZE { cx: size as i32, cy: size as i32 }, SIIGBF_THUMBNAILONLY).ok()?;
        let p = pixels(b);
        let _ = DeleteObject(b.into());
        p
    }
}

/// Reads all wanted pictures of one archive in one go.
fn archive(jobs: Vec<Job>, ctx: &Ctx) {
    let Some(Job { from: From::Archive(a, _), .. }) = jobs.first() else { return };
    let a = a.clone();
    let mut left: HashMap<usize, Job> = jobs
        .into_iter()
        .filter_map(|j| match j.from {
            From::Archive(_, i) => Some((i, j)),
            _ => None,
        })
        .collect();
    let stopped;
    let mut g = loop {
        if ctx.check().is_err() && WAITING.load(SeqCst) == 0 {
            break None;
        }
        if WAITING.load(SeqCst) == 0 {
            match a.try_lock() {
                Ok(g) => break Some(g),
                Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
                Err(_) => {}
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    };
    if let Some(g) = &mut g {
        let mut want = vec![false; g.entries().len()];
        for i in left.keys() {
            if let Some(w) = want.get_mut(*i) {
                *w = true;
            }
        }
        let r = guarded(|| Some(g.read(&want, ctx, &mut Pictures { left: &mut left, data: vec![], full: false })));
        stopped = matches!(r, Some(Err(Error::Cancelled)));
    } else {
        stopped = true;
    }
    drop(g);
    if !stopped {
        left.into_values().for_each(|j| done(j.key, None));
    } else if !left.is_empty() {
        // Asked for again once painted, if they're still on the screen.
        post(move |a| {
            left.values().for_each(|j| {
                a.thumbs.found.borrow_mut().remove(&j.key);
            });
            a.redraw_lists();
        });
    }
}

struct Pictures<'a> {
    left: &'a mut HashMap<usize, Job>,
    data: Vec<u8>,
    full: bool,
}

impl Sink for Pictures<'_> {
    fn begin(&mut self, _: usize) -> Result<()> {
        self.data.clear();
        self.full = false;
        Ok(())
    }
    fn data(&mut self, d: &[u8]) -> Result<()> {
        self.full |= (self.data.len() + d.len()) as u64 > MAX;
        if !self.full {
            self.data.extend_from_slice(d);
        }
        Ok(())
    }
    fn end(&mut self, i: usize, r: Result<()>) -> Result<()> {
        if let Err(Error::Cancelled) = r {
            return r;
        }
        if let Some(j) = self.left.remove(&i) {
            let p = if self.full || r.is_err() { None } else { guarded(|| small(&self.data, j.size)) };
            done(j.key, p);
        }
        Ok(())
    }
}

/// The pixels of a bitmap from Windows.
fn pixels(b: HBITMAP) -> Option<Picture> {
    unsafe {
        let mut i = BITMAP::default();
        if GetObjectW(b.into(), size_of::<BITMAP>() as i32, Some(&mut i as *mut _ as _)) == 0 || i.bmWidth <= 0 || i.bmHeight == 0 {
            return None;
        }
        let (w, h) = (i.bmWidth, i.bmHeight.abs());
        let mut px = vec![0u8; w as usize * h as usize * 4];
        let mut info = BITMAPINFO { bmiHeader: header(w, h), ..Default::default() };
        let dc = CreateCompatibleDC(None);
        let n = GetDIBits(dc, b, 0, h as u32, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if n == 0 {
            return None;
        }
        let px = solid(px);
        px.iter().any(|b| *b != 0).then_some(Picture { w: w as u32, h: h as u32, px })
    }
}

fn header(w: i32, h: i32) -> BITMAPINFOHEADER {
    BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }
}

/// Pictures without see-through parts may come with none of it filled in.
fn solid(mut px: Vec<u8>) -> Vec<u8> {
    if px.chunks_exact(4).all(|c| c[3] == 0) {
        px.chunks_exact_mut(4).filter(|c| c[0] | c[1] | c[2] != 0).for_each(|c| c[3] = 255);
    }
    px
}

fn big_icon(i: i32, size: u32) -> Option<Picture> {
    let p = icon_from(SHIL_JUMBO as i32, i);
    // An icon that doesn't come that big sits small in a corner.
    if let Some(p) = p
        && p.w > 64
        && p.px.chunks_exact(4).enumerate().any(|(n, c)| c[3] != 0 && (n as u32 % p.w > p.w / 3 || n as u32 / p.w > p.w / 3))
    {
        let img = image::RgbaImage::from_raw(p.w, p.h, p.px)?;
        let img = image::imageops::thumbnail(&img, size, size);
        return Some(Picture { w: size, h: size, px: img.into_raw() });
    }
    [SHIL_EXTRALARGE, SHIL_LARGE, SHIL_SMALL].into_iter().filter_map(|l| icon_from(l as i32, i)).find(|p| p.px.iter().any(|b| *b != 0))
}

fn icon_from(list: i32, i: i32) -> Option<Picture> {
    unsafe {
        let l: IImageList = SHGetImageList(list).ok()?;
        let (mut w, mut h) = (0, 0);
        l.GetIconSize(&mut w, &mut h).ok()?;
        if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) {
            return None;
        }
        let icon = l.GetIcon(i, ILD_TRANSPARENT.0).ok()?;
        let p = painted(icon, w, h);
        let _ = DestroyIcon(icon);
        p
    }
}

/// An icon as a picture.
pub fn painted(icon: HICON, w: i32, h: i32) -> Option<Picture> {
    unsafe {
        let info = BITMAPINFO { bmiHeader: header(w, h), ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let dc = CreateCompatibleDC(None);
        let mut p = None;
        if let Ok(b) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, b.into());
            let _ = DrawIconEx(dc, 0, 0, icon, w, h, 0, None, DI_NORMAL);
            let _ = GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u8, w as usize * h as usize * 4).to_vec();
            p = Some(Picture { w: w as u32, h: h as u32, px: solid(px) });
            SelectObject(dc, old);
            let _ = DeleteObject(b.into());
        }
        let _ = DeleteDC(dc);
        p
    }
}
