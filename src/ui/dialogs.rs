//! The questions the program asks.

use super::app::{App, Favorite};
use super::controls::*;
use super::draw::*;
use super::icons::{self, Icon};
use super::shell;
use super::win::*;
use creel_engine::create::{Format, Method};
use creel_engine::extract::{Choice, Overwrite, size_text};
use creel_engine::{Entry, TarCodec, create, platform};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn ok_cancel(d: &Dialog, ok: &str, w: f32, h: f32) -> HWND {
    let b = d.button(IDOK.0, ok, None, Kind::Primary, r(w - 230.0, h - 48.0, 110.0, 32.0));
    d.button(IDCANCEL.0, "Cancel", None, Kind::Standard, r(w - 112.0, h - 48.0, 92.0, 32.0));
    b
}

/// The eye button that shows what was typed.
fn eye(d: &Dialog, id: i32, frame: R) {
    d.button(id, "", Some(icons::EYE), Kind::Flat, r(frame.right() - 32.0, frame.y + 3.0, 28.0, 26.0));
}

fn toggle_eye(e: HWND) {
    let hidden = send(e, EM_GETPASSWORDCHAR, 0, 0) != 0;
    send(e, EM_SETPASSWORDCHAR, if hidden { 0 } else { 0x25CF }, 0);
    redraw(e);
}

pub fn password(owner: HWND, name: &str, wrong: bool) -> Option<String> {
    let (w, h) = (420.0, 186.0);
    let d = Dialog::new(owner, "Password", (w, h), false);
    d.add(Item::Icon(icons::LOCK, r(20.0, 20.0, 22.0, 22.0), Tone::Accent));
    d.text(name, r(52.0, 20.0, w - 72.0, 22.0), STRONG, Tone::Normal);
    let (s, t) = if wrong { ("That password doesn't open it. Try again.", Tone::Bad) } else { ("This archive needs a password.", Tone::Dim) };
    d.text(s, r(20.0, 54.0, w - 40.0, 20.0), BODY, t);
    let f = r(20.0, 82.0, w - 40.0, 32.0);
    let e = d.field(10, "", "", true, f, 28.0);
    eye(&d, 11, f);
    ok_cancel(&d, "OK", w, h);
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| match id {
        11 => toggle_eye(e),
        _ if code == 0 && (id == IDOK.0 && !text_of(e).is_empty() || id == IDCANCEL.0) => {
            if id == IDOK.0 {
                *TYPED.lock().unwrap() = text_of(e);
            }
            d.close(id);
        }
        _ => {}
    }));
    let r = d.run(e);
    let t = std::mem::take(&mut *TYPED.lock().unwrap());
    (r == IDOK.0).then_some(t)
}

/// Text typed in a dialog that is about to close.
static TYPED: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Asks for one line of text.
pub fn line(owner: HWND, title: &str, text: &str, ok: &str) -> Option<String> {
    let (w, h) = (420.0, 144.0);
    let d = Dialog::new(owner, title, (w, h), false);
    d.text(title, r(20.0, 16.0, w - 40.0, 22.0), STRONG, Tone::Normal);
    let e = d.field(10, "", text, false, r(20.0, 46.0, w - 40.0, 32.0), 0.0);
    ok_cancel(&d, ok, w, h);
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if code == 0 && (id == IDOK.0 && !text_of(e).trim().is_empty() || id == IDCANCEL.0) {
            *TYPED.lock().unwrap() = text_of(e).trim().to_string();
            d.close(id);
        }
    }));
    let r = d.run(e);
    let t = std::mem::take(&mut *TYPED.lock().unwrap());
    (r == IDOK.0).then_some(t)
}

/// Arrow keys move among the buttons from here to the next one marked.
fn group(h: HWND) {
    unsafe {
        let s = GetWindowLongW(h, GWL_STYLE) as u32;
        SetWindowLongW(h, GWL_STYLE, (s | WS_GROUP.0) as i32);
    }
}

/// Lets a favorite have another name and icon. False if nothing changed.
pub fn favorite(owner: HWND, f: &mut Favorite) -> bool {
    const ACROSS: usize = 10;
    let icons: Vec<(&str, Icon)> = std::iter::once(("", f.own_icon())).chain(icons::PICK.into_iter().filter(|i| i.1 != f.own_icon())).collect();
    let (w, rows) = (420.0, icons.len().div_ceil(ACROSS) as f32);
    let h = 152.0 + rows * 38.0;
    let d = Dialog::new(owner, "Favorite", (w, h), false);
    d.text("Name and icon", r(20.0, 16.0, w - 40.0, 22.0), STRONG, Tone::Normal);
    let e = d.field(10, "", &f.shown_name(), false, r(20.0, 46.0, w - 40.0, 32.0), 0.0);
    let all: Vec<HWND> = icons
        .iter()
        .enumerate()
        .map(|(i, (name, icon))| {
            let (x, y) = ((i % ACROSS) as f32 * 38.2, (i / ACROSS) as f32 * 38.0);
            let name = if name.is_empty() { "default" } else { name };
            let b = d.button(100 + i as i32, &name.replace('_', " "), Some(icon), Kind::Pick, r(20.0 + x, 90.0 + y, 36.0, 36.0));
            send(b, BM_SETCHECK, usize::from(icons[i].0 == f.icon), 0);
            b
        })
        .collect();
    group(all[0]);
    group(ok_cancel(&d, "Save", w, h));
    let typed = Rc::new(RefCell::new((String::new(), 0)));
    let out = typed.clone();
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if code == 0 && (id == IDOK.0 || id == IDCANCEL.0) {
            let n = all.iter().position(|b| send(*b, BM_GETCHECK, 0, 0) != 0).unwrap_or(0);
            *out.borrow_mut() = (text_of(e).trim().to_string(), n);
            d.close(id);
        }
    }));
    if d.run(e) != IDOK.0 {
        return false;
    }
    let (name, n) = typed.take();
    f.name = if name == f.own_name() { String::new() } else { name };
    f.icon = icons[n].0.into();
    true
}

pub fn conflict(owner: HWND, old: &Path, new: &Entry) -> Choice {
    let (w, h) = (500.0, 292.0);
    let d = Dialog::new(owner, "File exists", (w, h), false);
    let name = old.file_name().unwrap_or_default().to_string_lossy();
    d.add(Item::Icon(icons::QUESTION, r(20.0, 20.0, 24.0, 24.0), Tone::Accent));
    d.text(&format!("{name} is already there"), r(54.0, 20.0, w - 74.0, 24.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    d.text(&old.parent().unwrap_or(Path::new("")).to_string_lossy(), r(54.0, 46.0, w - 74.0, 18.0), SMALL, Tone::Dim);
    let m = std::fs::metadata(old).ok();
    let old_time = m.as_ref().and_then(|m| m.modified().ok()).map_or(0, platform::ticks_from_system);
    let old_size = m.map_or(0, |m| m.len());
    let half = (w - 52.0) / 2.0;
    for (i, (title, size, time, newer)) in [
        ("On the disk", Some(old_size), old_time, old_time > new.mtime),
        ("In the archive", new.size, new.mtime, new.mtime > old_time),
    ]
    .into_iter()
    .enumerate()
    {
        let x = 20.0 + i as f32 * (half + 12.0);
        d.text(title, r(x, 82.0, half, 20.0), STRONG, Tone::Normal);
        d.text(&size.map_or("Size unknown".into(), size_text), r(x, 104.0, half, 20.0), BODY, Tone::Dim);
        let date = shell::date_text(time);
        let differ = old_time / 20_000_000 != new.mtime / 20_000_000;
        d.text(&if newer && differ { format!("{date}, newer") } else { date }, r(x, 124.0, half, 20.0), BODY, if newer && differ { Tone::Accent } else { Tone::Dim });
    }
    let all = d.check(20, "Do the same for all other files", false, r(20.0, 162.0, 300.0, 24.0));
    let bw = (w - 40.0 - 16.0) / 3.0;
    let y = 200.0;
    let first = d.button(IDOK.0, "Replace", None, Kind::Primary, r(20.0, y, bw, 32.0));
    d.button(101, "Skip", None, Kind::Standard, r(20.0 + bw + 8.0, y, bw, 32.0));
    d.button(102, "Keep both", None, Kind::Standard, r(20.0 + 2.0 * (bw + 8.0), y, bw, 32.0));
    d.button(IDCANCEL.0, "Cancel everything", None, Kind::Flat, r(20.0, y + 42.0, 150.0, 32.0));
    let every = Rc::new(Cell::new(false));
    let e2 = every.clone();
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if code == 0 && matches!(id, 1 | 2 | 101 | 102) {
            e2.set(send(all, BM_GETCHECK, 0, 0) != 0);
            d.close(id);
        }
    }));
    match (d.run(first), every.get()) {
        (1, false) => Choice::Replace,
        (1, true) => Choice::ReplaceAll,
        (101, false) => Choice::Skip,
        (101, true) => Choice::SkipAll,
        (102, false) => Choice::Rename,
        (102, true) => Choice::RenameAll,
        _ => Choice::Cancel,
    }
}

#[derive(Clone)]
pub struct ExtractChoice {
    pub dest: PathBuf,
    pub overwrite: Overwrite,
    pub open_after: bool,
    pub keep_broken: bool,
}

/// `folder` is the name offered for a folder of its own.
pub fn extract(app: &'static App, owner: HWND, what: &str, dest: &Path, folder: Option<&str>) -> Option<ExtractChoice> {
    let (w, h) = (540.0, 330.0);
    let d = Dialog::new(owner, "Extract", (w, h), owner.is_invalid());
    d.add(Item::Icon(icons::EXTRACT, r(20.0, 20.0, 24.0, 24.0), Tone::Accent));
    d.text(&format!("Extract {what}"), r(54.0, 19.0, w - 74.0, 26.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    let f = r(20.0, 86.0, w - 40.0 - 104.0, 32.0);
    let e = d.field(10, "Into this folder", &dest.to_string_lossy(), false, f, 0.0);
    d.button(11, "Browse...", None, Kind::Standard, r(w - 116.0, 86.0, 96.0, 32.0));
    let (own, open, keep, over) = {
        let s = app.settings.borrow();
        (s.on("extract.own_folder", true), s.on("extract.open", false), s.on("extract.keep_broken", false), s.num("extract.overwrite", 0))
    };
    let own_box = folder.map(|n| d.check(12, &format!("In a folder of its own: {n}"), own, r(20.0, 130.0, w - 40.0, 26.0)));
    const OVER: [&str; 4] = ["Ask each time", "Replace them", "Skip them", "Keep both"];
    d.text("When files are already there", r(20.0, 172.0, 200.0, 32.0), BODY, Tone::Normal);
    let over = Rc::new(Cell::new(over.clamp(0, 3) as usize));
    let over_btn = d.button(13, OVER[over.get()], None, Kind::Drop, r(w - 220.0, 172.0, 200.0, 32.0));
    let open_box = d.check(14, "Open the folder afterward", open, r(20.0, 214.0, w - 40.0, 26.0));
    let keep_box = d.check(15, "Keep damaged files as far as they can be read", keep, r(20.0, 242.0, w - 40.0, 26.0));
    ok_cancel(&d, "Extract", w, h);
    let out: Rc<RefCell<Option<ExtractChoice>>> = Rc::default();
    let (out2, over2, folder) = (out.clone(), over.clone(), folder.map(str::to_string));
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if code != 0 {
            return;
        }
        match id {
            11 => {
                let cur = PathBuf::from(text_of(e));
                if let Some(p) = shell::choose_folder(d.h, Some(&cur), "Extract into") {
                    set_text(e, &p.to_string_lossy());
                }
            }
            13 => {
                if let Some(n) = pick(over_btn, &OVER, over2.get()) {
                    over2.set(n);
                    set_text(over_btn, OVER[n]);
                }
            }
            x if x == IDCANCEL.0 => d.close(id),
            x if x == IDOK.0 => {
                let on = |h: HWND| send(h, BM_GETCHECK, 0, 0) != 0;
                let mut dest = PathBuf::from(text_of(e).trim().trim_matches('"'));
                if !dest.is_absolute() {
                    problem(d.h, "That isn't a full path", "Type a folder with its drive, such as D:\\Files, or pick one with Browse.");
                    return;
                }
                let own = own_box.is_some_and(on);
                if own && let Some(f) = &folder {
                    dest.push(f);
                }
                let mut s = app.settings.borrow_mut();
                if own_box.is_some() {
                    s.set_on("extract.own_folder", own);
                }
                s.set_on("extract.open", on(open_box));
                s.set_on("extract.keep_broken", on(keep_box));
                s.set("extract.overwrite", over2.get());
                s.save();
                *out2.borrow_mut() = Some(ExtractChoice {
                    dest,
                    overwrite: [Overwrite::Ask, Overwrite::Replace, Overwrite::Skip, Overwrite::Rename][over2.get()],
                    open_after: on(open_box),
                    keep_broken: on(keep_box),
                });
                d.close(id);
            }
            _ => {}
        }
    }));
    d.run(e);
    out.borrow_mut().take()
}

pub struct CompressChoice {
    pub dest: PathBuf,
    pub options: create::Options,
    pub delete_after: bool,
}

const FORMATS: [(&str, Format); 8] = [
    ("7z", Format::SevenZ),
    ("ZIP", Format::Zip),
    ("TAR", Format::Tar(TarCodec::Store)),
    ("TAR + GZIP", Format::Tar(TarCodec::Gzip)),
    ("TAR + XZ", Format::Tar(TarCodec::Xz)),
    ("TAR + BZIP2", Format::Tar(TarCodec::Bzip2)),
    ("GZIP, one file", Format::Single(TarCodec::Gzip)),
    ("XZ, one file", Format::Single(TarCodec::Xz)),
];
const LEVELS: [(&str, u32); 6] = [("Store only", 0), ("Fastest", 1), ("Fast", 3), ("Normal", 5), ("Small", 7), ("Smallest", 9)];
const SPLITS: [(&str, u64); 7] = [
    ("Don't split", 0),
    ("10 MB", 10 << 20),
    ("25 MB", 25 << 20),
    ("100 MB", 100 << 20),
    ("700 MB, CD", 700 << 20),
    ("4 GB, FAT32", (4 << 30) - 1),
    ("Other size...", 1),
];

fn methods(f: Format) -> &'static [(&'static str, Method)] {
    match f {
        Format::SevenZ => &[("LZMA2", Method::Auto), ("LZMA", Method::Lzma), ("PPMd, for text", Method::Ppmd), ("BZip2", Method::Bzip2)],
        Format::Zip => &[("Deflate, opens anywhere", Method::Auto), ("BZip2", Method::Bzip2), ("PPMd, for text", Method::Ppmd)],
        _ => &[("Standard", Method::Auto)],
    }
}

/// `one_file` is true when a single file is picked, so that the formats for
/// one file make sense.
pub fn compress(app: &'static App, owner: HWND, what: &str, base: &Path, one_file: bool) -> Option<CompressChoice> {
    let (w, h) = (560.0, 470.0);
    let d = Dialog::new(owner, "Compress", (w, h), owner.is_invalid());
    d.add(Item::Icon(icons::COMPRESS, r(20.0, 20.0, 24.0, 24.0), Tone::Accent));
    d.text(&format!("Compress {what}"), r(54.0, 19.0, w - 74.0, 26.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    let set = |k: &str, max: usize, def: i64| (app.settings.borrow().num(k, def).max(0) as usize).min(max);
    let mut fi = set("compress.format", FORMATS.len() - 1, 0);
    if !one_file && matches!(FORMATS[fi].1, Format::Single(_)) {
        fi = 0;
    }
    let state = Rc::new(Cell::new((fi, set("compress.level", LEVELS.len() - 1, 3), 0usize, 0usize)));
    let custom = Rc::new(Cell::new(0u64));
    let named = |base: &Path, f: Format| {
        let mut n = base.as_os_str().to_owned();
        n.push(create::suffix(f));
        PathBuf::from(n)
    };
    let e = d.field(10, "Archive", &named(base, FORMATS[fi].1).to_string_lossy(), false, r(20.0, 86.0, w - 40.0 - 104.0, 32.0), 0.0);
    d.button(11, "Browse...", None, Kind::Standard, r(w - 116.0, 86.0, 96.0, 32.0));
    let half = (w - 56.0) / 2.0;
    let x2 = 20.0 + half + 16.0;
    let (a, b) = (152.0, 218.0);
    for (s, x, y) in [("Format", 20.0, a), ("Compression", x2, a), ("Method", 20.0, b), ("Split into pieces", x2, b)] {
        d.text(s, r(x, y - 22.0, half, 18.0), BODY, Tone::Normal);
    }
    let fmt = d.button(12, FORMATS[fi].0, None, Kind::Drop, r(20.0, a, half, 32.0));
    let lvl = d.button(13, LEVELS[state.get().1].0, None, Kind::Drop, r(x2, a, half, 32.0));
    let met = d.button(14, methods(FORMATS[fi].1)[0].0, None, Kind::Drop, r(20.0, b, half, 32.0));
    let spl = d.button(15, SPLITS[0].0, None, Kind::Drop, r(x2, b, half, 32.0));
    let c = 288.0;
    let pf = r(20.0, c, half, 32.0);
    let p1 = d.field(16, "Password, if you want one", "", true, pf, 28.0);
    eye(&d, 17, pf);
    let p2 = d.field(18, "Password again", "", true, r(x2, c, half, 32.0), 0.0);
    let names = d.check(19, "Hide the file names too", app.settings.borrow().on("compress.names", true), r(20.0, 330.0, w - 40.0, 26.0));
    let del = d.check(20, "Move the files to the recycle bin afterward", false, r(20.0, 358.0, w - 40.0, 26.0));
    let note = d.text("", r(20.0, 390.0, w - 40.0, 20.0), SMALL, Tone::Dim);
    let ok = ok_cancel(&d, "Compress", w, h);
    let _ = ok;

    let update = {
        let state = state.clone();
        move |d: &Dialog| {
            let (f, l, m, _) = state.get();
            let f = FORMATS[f].1;
            let ms = methods(f);
            set_text(met, ms[m.min(ms.len() - 1)].0);
            let box_ = matches!(f, Format::SevenZ | Format::Zip);
            unsafe {
                let _ = EnableWindow(met, ms.len() > 1);
                let _ = EnableWindow(spl, box_);
                let _ = EnableWindow(lvl, f != Format::Tar(TarCodec::Store));
                for h in [p1, p2] {
                    let _ = EnableWindow(h, box_);
                }
                let _ = EnableWindow(names, f == Format::SevenZ && !text_of(p1).is_empty());
            }
            let s = match f {
                Format::Zip if !text_of(p1).is_empty() => "Encrypted ZIP files don't open in Explorer; 7-Zip and Creel open them. File names stay visible.",
                Format::SevenZ if LEVELS[l].1 == 9 => "Smallest takes longer and needs more memory to make.",
                Format::Tar(_) | Format::Single(_) if !text_of(p1).is_empty() => "This format can't have a password.",
                _ => "",
            };
            d.set_text(note, s);
        }
    };
    update(&d);

    let out: Rc<RefCell<Option<CompressChoice>>> = Rc::default();
    let out2 = out.clone();
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        let (f, l, m, s) = state.get();
        if id == 16 && code == EN_CHANGE {
            update(d);
        }
        if code != 0 {
            return;
        }
        match id {
            11 => {
                let cur = PathBuf::from(text_of(e));
                if let Some(p) = shell::choose_folder(d.h, cur.parent(), "Put the archive in") {
                    set_text(e, &p.join(cur.file_name().unwrap_or_default()).to_string_lossy());
                }
            }
            12 => {
                let n = if one_file { FORMATS.len() } else { FORMATS.len() - 2 };
                let list: Vec<&str> = FORMATS[..n].iter().map(|f| f.0).collect();
                if let Some(n) = pick(fmt, &list, f) {
                    // The name follows the format.
                    let cur = text_of(e);
                    let old = create::suffix(FORMATS[f].1);
                    let stem = if cur.to_lowercase().ends_with(old) { &cur[..cur.len() - old.len()] } else { &cur };
                    set_text(e, &format!("{stem}{}", create::suffix(FORMATS[n].1)));
                    state.set((n, l, 0, if matches!(FORMATS[n].1, Format::SevenZ | Format::Zip) { s } else { 0 }));
                    set_text(fmt, FORMATS[n].0);
                    if state.get().3 == 0 {
                        set_text(spl, SPLITS[0].0);
                    }
                    update(d);
                }
            }
            13 => {
                let list: Vec<&str> = LEVELS.iter().map(|f| f.0).collect();
                if let Some(n) = pick(lvl, &list, l) {
                    state.set((f, n, m, s));
                    set_text(lvl, LEVELS[n].0);
                    update(d);
                }
            }
            14 => {
                let list: Vec<&str> = methods(FORMATS[f].1).iter().map(|f| f.0).collect();
                if let Some(n) = pick(met, &list, m) {
                    state.set((f, l, n, s));
                    update(d);
                }
            }
            15 => {
                let list: Vec<&str> = SPLITS.iter().map(|f| f.0).collect();
                if let Some(n) = pick(spl, &list, s) {
                    let mut label = SPLITS[n].0.to_string();
                    if SPLITS[n].1 == 1 {
                        let Some(mb) = line(d.h, "Size of each piece in MB", "50", "OK").and_then(|t| t.replace(',', ".").parse::<f64>().ok()).filter(|v| *v >= 0.1)
                        else {
                            return;
                        };
                        custom.set((mb * 1048576.0) as u64);
                        label = format!("{mb} MB");
                    }
                    state.set((f, l, m, n));
                    set_text(spl, &label);
                }
            }
            17 => {
                toggle_eye(p1);
                toggle_eye(p2);
            }
            x if x == IDCANCEL.0 => d.close(id),
            x if x == IDOK.0 => {
                let on = |h: HWND| send(h, BM_GETCHECK, 0, 0) != 0;
                let dest = PathBuf::from(text_of(e).trim().trim_matches('"'));
                if !dest.is_absolute() || dest.file_name().is_none() {
                    problem(d.h, "That isn't a full path", "Type where the archive should go, such as D:\\Files\\photos.7z.");
                    return;
                }
                let format = FORMATS[f].1;
                let can = matches!(format, Format::SevenZ | Format::Zip);
                let pw = if can { text_of(p1) } else { String::new() };
                if pw != text_of(p2) && can {
                    problem(d.h, "The passwords differ", "Type the same password in both fields.");
                    unsafe {
                        let _ = SetFocus(Some(p2));
                    }
                    return;
                }
                let volume = match SPLITS[s].1 {
                    _ if !can => None,
                    0 => None,
                    1 => Some(custom.get()),
                    n => Some(n),
                };
                let target = if volume.is_some() { create::Pieces::path(&dest, 0) } else { dest.clone() };
                if target.exists() {
                    let a = message(
                        d.h,
                        (icons::QUESTION, Tone::Accent),
                        "There is already a file with that name",
                        &target.to_string_lossy(),
                        if volume.is_some() { &["Pick another name"] } else { &["Pick another name", "Replace it"] },
                    );
                    if a != Some(1) {
                        return;
                    }
                }
                let mut st = app.settings.borrow_mut();
                st.set("compress.format", f);
                st.set("compress.level", l);
                if !pw.is_empty() && format == Format::SevenZ {
                    st.set_on("compress.names", on(names));
                }
                st.save();
                let ms = methods(format);
                *out2.borrow_mut() = Some(CompressChoice {
                    dest,
                    delete_after: on(del),
                    options: create::Options {
                        format,
                        method: ms[m.min(ms.len() - 1)].1,
                        level: LEVELS[l].1,
                        solid: true,
                        encrypt_names: !pw.is_empty() && format == Format::SevenZ && on(names),
                        password: (!pw.is_empty()).then_some(pw),
                        volume,
                    },
                });
                d.close(id);
            }
            _ => {}
        }
    }));
    d.run(e);
    out.borrow_mut().take()
}

/// What didn't work, file by file.
pub fn report(owner: HWND, title: &str, summary: &str, list: &[(String, String)], good: bool) {
    let (w, h) = (620.0, 380.0);
    let d = Dialog::new(owner, "Creel", (w, h), owner.is_invalid());
    let icon = if good { (icons::DONE, Tone::Good) } else { (icons::WARNING, Tone::Warn) };
    d.add(Item::Icon(icon.0, r(20.0, 20.0, 24.0, 24.0), icon.1));
    d.text(title, r(54.0, 19.0, w - 74.0, 26.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    d.text(summary, r(20.0, 54.0, w - 40.0, 20.0), BODY, Tone::Dim);
    let shown: String = list.iter().take(2000).map(|(a, b)| format!("{a}\r\n    {b}\r\n")).collect();
    let f = r(20.0, 84.0, w - 40.0, h - 146.0);
    let t = text_box(d.h, 10, &shown, d.font);
    place(t, f.inset(8.0, 6.0), d.scale);
    d.add(Item::Field(t, f));
    let b = d.button(IDOK.0, "Close", None, Kind::Primary, r(w - 112.0, h - 48.0, 92.0, 32.0));
    d.button(IDCANCEL.0, "Copy", Some(icons::COPY), Kind::Standard, r(w - 212.0, h - 48.0, 92.0, 32.0));
    let all: String = format!("{title}\r\n{summary}\r\n\r\n{shown}");
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if code != 0 {
            return;
        }
        if id == IDOK.0 {
            d.close(id);
        }
        if id == IDCANCEL.0 {
            // Esc and the close button arrive as Cancel too.
            if unsafe { GetFocus() } == unsafe { GetDlgItem(Some(d.h), IDCANCEL.0).unwrap_or_default() } && !down(VK_ESCAPE) {
                shell::copy_text(d.h, &all);
            } else {
                d.close(id);
            }
        }
    }));
    d.run(b);
}

/// Text to read and copy, with a scroll bar.
pub fn text_box(parent: HWND, id: i32, text: &str, font: HFONT) -> HWND {
    unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            &hs(text),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            0,
            0,
            10,
            10,
            Some(parent),
            Some(HMENU(id as isize as _)),
            Some(instance()),
            None,
        )
        .expect("text");
        send(h, WM_SETFONT, font.0 as usize, 0);
        super::theme::control(h);
        h
    }
}

pub fn settings(app: &'static App) {
    let (w, h) = (500.0, 426.0);
    let d = Dialog::new(app.h, "Settings", (w, h), false);
    d.text("Settings", r(20.0, 16.0, w - 40.0, 28.0), TITLE, Tone::Normal);
    const MODES: [&str; 7] = ["Same as Windows", "Light", "Dark", "Darkest gray", "Dark gray", "Medium gray", "Light gray"];
    let mode = Rc::new(Cell::new(app.settings.borrow().num("theme", 0).clamp(0, 6) as usize));
    d.text("Colors", r(20.0, 58.0, 200.0, 32.0), BODY, Tone::Normal);
    let m = d.button(10, MODES[mode.get()], None, Kind::Drop, r(w - 210.0, 58.0, 190.0, 32.0));
    let get = |k: &str, def| app.settings.borrow().on(k, def);
    let hidden = d.check(11, "Show hidden files", get("hidden", false), r(20.0, 104.0, w - 40.0, 26.0));
    let tabs = d.check(12, "Open archives from Explorer as tabs in one window", get("one_window", true), r(20.0, 134.0, w - 40.0, 26.0));
    let mark = d.check(13, "Pass the \"downloaded from the internet\" mark on to extracted files", get("mark", true), r(20.0, 164.0, w - 40.0, 26.0));
    d.add(Item::Line(204.0));
    d.text("In Windows", r(20.0, 214.0, 300.0, 22.0), STRONG, Tone::Normal);
    let menu = d.check(14, "Creel in Explorer's right-click and right-drag menus", shell::menu_installed(), r(20.0, 242.0, w - 40.0, 26.0));
    let with = d.check(15, "Creel under \"Open with\" and in the default apps", shell::open_with_installed(), r(20.0, 272.0, w - 40.0, 26.0));
    d.text(
        "These two write to your user's part of the registry, and unticking them takes it all out again. Everything else stays in Creel.ini next to the program.",
        r(48.0, 300.0, w - 68.0, 36.0),
        SMALL.wrap(),
        Tone::Dim,
    );
    let upd = d.check(16, "Look for updates once a day", get("update.auto", true), r(20.0, 342.0, w - 40.0, 26.0));
    ok_cancel(&d, "Save", w, h);
    let mode2 = mode.clone();
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if code != 0 {
            return;
        }
        if id == 10 && let Some(n) = pick(m, &MODES, mode2.get()) {
            mode2.set(n);
            set_text(m, MODES[n]);
            app.try_theme(n);
            super::theme::frame(d.h);
            paint_now(d.h);
        }
        if id == IDCANCEL.0 {
            d.close(id);
        }
        if id == IDOK.0 {
            let on = |h: HWND| send(h, BM_GETCHECK, 0, 0) != 0;
            {
                let mut s = app.settings.borrow_mut();
                s.set("theme", mode2.get());
                s.set_on("hidden", on(hidden));
                s.set_on("one_window", on(tabs));
                s.set_on("mark", on(mark));
                s.set_on("update.auto", on(upd));
                s.save();
            }
            let mut r = Ok(());
            if on(menu) != shell::menu_installed() {
                r = shell::install_menu(on(menu));
            }
            if on(with) != shell::open_with_installed() {
                r = r.and(shell::install_open_with(on(with)));
            }
            if let Err(e) = r {
                problem(d.h, "Windows refused the change", &e.message());
            } else if on(with) && !HAD.replace(on(with)) {
                let a = message(
                    d.h,
                    (icons::INFO, Tone::Accent),
                    "One more click is yours",
                    "Windows only lets you pick the default program yourself. Open its settings for Creel now?",
                    &["Open settings", "Later"],
                );
                if a == Some(0) {
                    shell::launch(d.h, "ms-settings:defaultapps?registeredAppUser=Creel", w!("open"), None);
                }
            }
            d.close(id);
        }
    }));
    thread_local! {
        static HAD: Cell<bool> = const { Cell::new(false) };
    }
    HAD.set(shell::open_with_installed());
    let was = mode.get();
    if d.run(m) == IDOK.0 {
        app.settings_changed();
    } else if mode.get() != was {
        app.try_theme(was);
    }
}

pub fn about(app: &'static App) {
    let (w, h) = (460.0, 354.0);
    let d = Dialog::new(app.h, "About Creel", (w, h), false);
    let size = (44.0 * d.scale).round() as i32;
    let icon = unsafe { LoadImageW(Some(instance()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) };
    if let Ok(icon) = icon {
        if let Some(p) = super::thumbs::painted(HICON(icon.0), size, size) {
            d.add(Item::Picture(p, r(20.0, 16.0, 44.0, 44.0)));
        }
        unsafe {
            let _ = DestroyIcon(HICON(icon.0));
        }
    }
    d.text(&format!("Creel {}", super::update::VERSION), r(76.0, 24.0, w - 96.0, 28.0), TITLE, Tone::Normal);
    d.text(
        "Opens, makes and changes archives.\n\nMade by Claude, directed by MikeLBN. It is provided as it is, without any guarantee, and nobody is liable for what it does.\n\nThe archive formats are read by libraries written in Rust: sevenz-rust2, zip, rars, lzma-rust2, zlib-rs, bzip2, ruzstd, lz4_flex, brotli, tar, delharc and lzxd. The icons are Microsoft's Fluent UI System Icons. The readme lists everything with its license.",
        r(20.0, 78.0, w - 40.0, 200.0),
        BODY.wrap(),
        Tone::Dim,
    );
    let ok = d.button(IDOK.0, "Close", None, Kind::Primary, r(w - 112.0, h - 48.0, 92.0, 32.0));
    d.button(10, "Project page", Some(icons::LINK), Kind::Standard, r(20.0, h - 48.0, 130.0, 32.0));
    *d.on.borrow_mut() = Some(Box::new(|d, id, code| {
        if code == 0 && id == 10 {
            shell::launch(d.h, super::update::PAGE, w!("open"), None);
        } else if code == 0 && id > 0 {
            d.close(id);
        }
    }));
    d.run(ok);
}

/// Name and value pairs, with a button to copy them.
pub fn facts(owner: HWND, title: &str, rows: &[(String, String)]) {
    let w = 600.0;
    let h = 70.0 + rows.len() as f32 * 26.0 + 64.0;
    let d = Dialog::new(owner, title, (w, h), false);
    d.text(title, r(20.0, 16.0, w - 40.0, 28.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    for (i, (k, v)) in rows.iter().enumerate() {
        let y = 56.0 + i as f32 * 26.0;
        d.text(k, r(20.0, y, 110.0, 24.0), BODY, Tone::Dim);
        let mono = v.len() >= 8 && v.bytes().all(|b| b.is_ascii_hexdigit());
        d.text(v, r(130.0, y, w - 150.0, 24.0), Style { mono, size: if mono { 11.5 } else { 13.0 }, ..BODY }, Tone::Normal);
    }
    let ok = d.button(IDOK.0, "Close", None, Kind::Primary, r(w - 112.0, h - 48.0, 92.0, 32.0));
    d.button(10, "Copy", Some(icons::COPY), Kind::Standard, r(w - 212.0, h - 48.0, 92.0, 32.0));
    let all: String = rows.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if code == 0 && id == 10 {
            shell::copy_text(d.h, &all);
        } else if code == 0 && id > 0 {
            d.close(id);
        }
    }));
    d.run(ok);
}

