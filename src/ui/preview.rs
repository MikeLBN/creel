//! The pane on the right: the picture or text in a file, read straight from
//! the archive into memory, and what is known about it.

use super::app::{App, post};
use super::controls::{Tone, field_color};
use super::draw::{self, *};
use super::model::{Row, What};
use super::win::*;
use super::{dialogs, icons, shell, theme, thumbs};
use creel_engine::extract::size_text;
use creel_engine::{Archive, Ctx, Error, extension, preview, source};
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

const CLASS: PCWSTR = w!("CreelPreview");
const TEXT_MAX: usize = 256 * 1024;
const PICTURE_MAX: usize = 96 << 20;
const PICTURES: &[&str] = &["png", "jpg", "jpeg", "jfif", "gif", "bmp", "ico", "webp", "tif", "tiff"];

enum Body {
    None,
    Wait,
    Picture(Picture, u32, u32),
    Text,
    Say(String),
}

#[derive(Default)]
struct Shown {
    title: String,
    facts: Vec<(&'static str, String)>,
}

pub struct Preview {
    pub h: HWND,
    text: HWND,
    font: Cell<HFONT>,
    shown: RefCell<Shown>,
    body: RefCell<Body>,
    ctx: RefCell<Arc<Ctx>>,
    turn: Cell<u64>,
}

pub fn register() {
    unsafe {
        let c = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: instance(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&c);
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT | WM_PRINTCLIENT => {
                let p = GetWindowLongPtrW(GetParent(h).unwrap_or_default(), GWLP_USERDATA) as *const App;
                match p.as_ref() {
                    Some(app) if m == WM_PRINTCLIENT => draw::elsewhere(HDC(a.0 as _), || app.preview.paint()),
                    Some(app) => app.preview.paint(),
                    None => return DefWindowProcW(h, m, a, b),
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => field_color(HDC(a.0 as _), theme::get().list),
            _ => DefWindowProcW(h, m, a, b),
        }
    }
}

fn mono() -> Style {
    Style { size: 12.0, mono: true, ..BODY }
}

impl Preview {
    pub fn new(parent: HWND) -> Preview {
        unsafe {
            let h = CreateWindowExW(
                WS_EX_CONTROLPARENT,
                CLASS,
                w!("Preview"),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
                0,
                0,
                10,
                10,
                Some(parent),
                None,
                Some(instance()),
                None,
            )
            .expect("preview");
            let font = draw::gdi_font(mono(), scale(parent));
            let text = dialogs::text_box(h, 1, "", font);
            let _ = ShowWindow(text, SW_HIDE);
            Preview {
                h,
                text,
                font: Cell::new(font),
                shown: RefCell::default(),
                body: RefCell::new(Body::None),
                ctx: RefCell::default(),
                turn: Cell::new(0),
            }
        }
    }

    pub fn place(&self, a: R, s: f32) {
        unsafe {
            let _ = ShowWindow(self.h, if a.w > 0.0 { SW_SHOWNA } else { SW_HIDE });
        }
        if a.w > 0.0 {
            place(self.h, a, s);
            place(self.text, self.stage(), s);
            redraw(self.h);
        }
    }

    /// Its window, when it shows.
    pub fn shown(&self) -> Option<HWND> {
        unsafe { IsWindowVisible(self.h).as_bool().then_some(self.h) }
    }

    pub fn rescale(&self) {
        let f = draw::gdi_font(mono(), scale(self.h));
        send(self.text, WM_SETFONT, f.0 as usize, 1);
        unsafe {
            let _ = DeleteObject(self.font.replace(f).into());
        }
    }

    pub fn theme(&self) {
        theme::control(self.text);
    }

    pub fn has(&self, h: HWND) -> bool {
        h == self.text
    }

    pub fn focusable(&self) -> Option<HWND> {
        unsafe { IsWindowVisible(self.text).as_bool().then_some(self.text) }
    }

    fn facts_height(&self) -> f32 {
        let n = self.shown.borrow().facts.len() as f32;
        if n == 0.0 { 0.0 } else { n * 22.0 + 20.0 }
    }

    /// Where the picture or text goes.
    fn stage(&self) -> R {
        let a = area(self.h);
        let top = 56.0;
        r(12.0, top, (a.w - 24.0).max(0.0), (a.h - top - self.facts_height() - 12.0).max(0.0))
    }

    fn paint(&self) {
        let t = theme::get();
        let shown = self.shown.borrow();
        let body = self.body.borrow();
        draw::window(self.h, |p, a| {
            p.fill(a, t.list);
            if shown.title.is_empty() {
                p.icon(icons::PREVIEW, a.w / 2.0 - 16.0, a.h / 2.0 - 40.0, 32.0, t.edge);
                p.text("Select a file to see it here", r(0.0, a.h / 2.0, a.w, 24.0), BODY.center(), t.faint);
                return;
            }
            p.text(&shown.title, r(14.0, 14.0, a.w - 28.0, 28.0), Style { size: 15.0, ..STRONG }, t.text);
            let q = self.stage();
            match &*body {
                Body::Picture(pic, ..) => {
                    let k = (q.w / pic.w as f32).min(q.h / pic.h as f32).min(1.0);
                    let (w, h) = (pic.w as f32 * k, pic.h as f32 * k);
                    if w >= 1.0 && h >= 1.0 {
                        // Shows what is see-through.
                        let f = r(q.x + (q.w - w) / 2.0, q.y + (q.h - h) / 2.0, w, h);
                        p.fill(f, t.hover);
                        p.picture(pic, f);
                    }
                }
                Body::Wait => p.text("Reading...", r(q.x, q.y + q.h / 2.0 - 12.0, q.w, 24.0), BODY.center(), t.faint),
                Body::Say(s) => p.text(s, r(q.x + 10.0, q.y + q.h / 2.0 - 30.0, q.w - 20.0, 60.0), BODY.center().wrap(), t.faint),
                _ => {}
            }
            let y = a.h - self.facts_height();
            if !shown.facts.is_empty() {
                p.fill(r(12.0, y, a.w - 24.0, 1.0), t.line);
            }
            for (i, (k, v)) in shown.facts.iter().enumerate() {
                let y = y + 10.0 + i as f32 * 22.0;
                p.text(k, r(14.0, y, 80.0, 22.0), SMALL, Tone::Dim.color());
                p.text(v, r(96.0, y, a.w - 108.0, 22.0), SMALL, t.text);
            }
        });
    }

    fn set(&self, b: Body) {
        let text = matches!(b, Body::Text);
        *self.body.borrow_mut() = b;
        unsafe {
            let _ = ShowWindow(self.text, if text { SW_SHOWNA } else { SW_HIDE });
        }
        place(self.text, self.stage(), scale(self.h));
        redraw(self.h);
    }

    /// Follows the selection.
    pub fn show(&self, app: &'static App) {
        self.ctx.borrow().cancel.store(true, Relaxed);
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        if unsafe { !IsWindowVisible(self.h).as_bool() } {
            return;
        }
        let rows = app.picked();
        let loc = app.loc();
        let row = match &rows[..] {
            [] => {
                *self.shown.borrow_mut() = match &loc.archive {
                    Some(a) => {
                        let mut f = vec![("Format", a.info.format.clone())];
                        let n = a.tree.nodes[0].files;
                        f.push(("Files", n.to_string()));
                        f.push(("Unpacked", size_text(a.tree.nodes[0].size)));
                        f.push(("Packed", size_text(a.size)));
                        Shown { title: a.name.clone(), facts: f }
                    }
                    None => Shown::default(),
                };
                let say = loc.archive.as_ref().map(|a| {
                    let mut s = a.info.warnings.join("\n");
                    if s.is_empty() {
                        s = a.info.comment.clone();
                    }
                    s
                });
                return self.set(match say {
                    Some(s) if !s.is_empty() => Body::Say(s),
                    _ => Body::None,
                });
            }
            [r] => r.clone(),
            many => {
                let size: u64 = many.iter().filter_map(|r| r.size).sum();
                *self.shown.borrow_mut() =
                    Shown { title: format!("{} items", many.len()), facts: vec![("Size", size_text(size))] };
                return self.set(Body::None);
            }
        };
        *self.shown.borrow_mut() = Shown { title: row.name.clone(), facts: facts(&row) };
        if row.is_dir() {
            return self.set(Body::None);
        }
        let ctx = Arc::new(Ctx::default());
        *self.ctx.borrow_mut() = ctx.clone();
        let from = match &loc.archive {
            Some(a) => {
                let Some(entry) = a.tree.nodes[row.node].entry else { return self.set(Body::None) };
                if row.encrypted && a.password.is_none() {
                    return self.set(Body::Say("Locked. Open or extract it to type the password.".into()));
                }
                From::Archive(a.archive.clone(), entry)
            }
            None => From::Disk(PathBuf::from(&loc.path).join(&row.name)),
        };
        if row.size == Some(0) {
            return self.set(Body::Say("This file is empty.".into()));
        }
        self.set(Body::Wait);
        let name = row.name.clone();
        std::thread::spawn(move || {
            draw::gentle_thread();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| look(&from, &name, &ctx)));
            let r = r.unwrap_or_else(|_| Found::Say("This file can't be shown.".into()));
            post(move |app| {
                let me = &app.preview;
                if me.turn.get() != turn {
                    return;
                }
                me.set(match r {
                    Found::Picture(p, w, h) => {
                        me.shown.borrow_mut().facts.insert(1, ("Picture", format!("{w} x {h}")));
                        Body::Picture(p, w, h)
                    }
                    Found::Text(s) => {
                        set_text(me.text, &s);
                        Body::Text
                    }
                    Found::Say(s) => Body::Say(s),
                });
            });
        });
    }
}

fn facts(r: &Row) -> Vec<(&'static str, String)> {
    let mut f = vec![("Type", r.kind.clone())];
    if let Some(s) = r.size
        && r.what != What::Drive
    {
        f.push(("Size", size_text(s)));
    }
    if r.what == What::File
        && let Some(p) = r.packed.filter(|p| *p > 0)
    {
        f.push(("Packed", size_text(p)));
    }
    if r.mtime != 0 {
        f.push(("Modified", shell::date_text(r.mtime)));
    }
    if !r.method.is_empty() && r.what == What::File {
        f.push(("Method", r.method.clone()));
    }
    f
}

enum From {
    Disk(PathBuf),
    Archive(Arc<Mutex<Box<dyn Archive>>>, usize),
}

enum Found {
    Picture(Picture, u32, u32),
    Text(String),
    Say(String),
}

fn read(from: &From, max: usize, ctx: &Ctx) -> creel_engine::Result<(Vec<u8>, bool)> {
    match from {
        From::Disk(p) => {
            let mut v = vec![];
            source::open_shared(p)?.take(max as u64 + 1).read_to_end(&mut v)?;
            let all = v.len() <= max;
            v.truncate(max);
            Ok((v, all))
        }
        From::Archive(a, i) => {
            // Taking turns with extraction and other previews.
            let _way = thumbs::make_way();
            let mut g = loop {
                ctx.check()?;
                match a.try_lock() {
                    Ok(g) => break g,
                    Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(30)),
                }
            };
            preview::read_start(&mut **g, *i, max, ctx)
        }
    }
}

fn look(from: &From, name: &str, ctx: &Ctx) -> Found {
    let say = |e: Error| match e {
        Error::Cancelled => Found::Say(String::new()),
        e => Found::Say(e.to_string()),
    };
    if is_picture(name) {
        return match read(from, PICTURE_MAX, ctx) {
            Ok((_, false)) => Found::Say("This picture is too big to show here.".into()),
            Ok((d, _)) => picture(&d).unwrap_or_else(|| Found::Say("This picture can't be shown.".into())),
            Err(e) => say(e),
        };
    }
    match read(from, TEXT_MAX, ctx) {
        Ok((d, all)) => match text(&d) {
            Some(mut s) => {
                if !all {
                    s.push_str("\r\n\r\n(The rest isn't shown.)");
                }
                Found::Text(s)
            }
            None => Found::Say("No preview for this kind of file.".into()),
        },
        Err(e) => say(e),
    }
}

/// Text in the usual encodings, or `None` for anything else.
fn text(d: &[u8]) -> Option<String> {
    let wide = |le: bool| {
        let w: Vec<u16> = d[2..].chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&w)
    };
    let s = match d {
        [0xFF, 0xFE, ..] => wide(true),
        [0xFE, 0xFF, ..] => wide(false),
        _ => {
            let d = d.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(d);
            let odd = d.iter().filter(|&&b| b < 32 && !matches!(b, 9 | 10 | 12 | 13 | 27)).count();
            if d.contains(&0) || odd * 50 > d.len() {
                return None;
            }
            match std::str::from_utf8(d) {
                Ok(s) => s.to_string(),
                // A character cut in half at the end of what was read.
                Err(e) if e.valid_up_to() + 4 > d.len() => String::from_utf8_lossy(&d[..e.valid_up_to()]).into_owned(),
                Err(_) => ansi(d),
            }
        }
    };
    Some(s.replace("\r\n", "\n").replace('\r', "\n").replace('\0', " ").replace('\n', "\r\n"))
}

fn ansi(d: &[u8]) -> String {
    use windows::Win32::Globalization::*;
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), d, None);
        let mut w = vec![0u16; n.max(0) as usize];
        MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), d, Some(&mut w));
        String::from_utf16_lossy(&w)
    }
}

pub fn is_picture(name: &str) -> bool {
    PICTURES.contains(&extension(name).as_str())
}

fn picture(d: &[u8]) -> Option<Found> {
    decode(d, 1600, 700 << 20).map(|(p, w, h)| Found::Picture(p, w, h))
}

/// A picture made to fit `max` pixels each way, and how big it was.
pub fn decode(d: &[u8], max: u32, memory: u64) -> Option<(Picture, u32, u32)> {
    use image::ImageDecoder;
    let mut rd = image::ImageReader::new(std::io::Cursor::new(d)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(memory);
    rd.limits(limits);
    let mut dec = rd.into_decoder().ok()?;
    let turn = dec.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(dec).ok()?;
    if let Some(t) = turn {
        img.apply_orientation(t);
    }
    let (w, h) = (img.width(), img.height());
    if w > max || h > max {
        img = img.thumbnail(max, max);
    }
    let b = img.into_rgba8();
    let (pw, ph) = b.dimensions();
    let mut px = b.into_raw();
    for c in px.chunks_exact_mut(4) {
        let a = c[3] as u32;
        let m = |v: u8| ((v as u32 * a + 127) / 255) as u8;
        (c[0], c[1], c[2]) = (m(c[2]), m(c[1]), m(c[0]));
    }
    Some((Picture::new(pw, ph, px), w, h))
}
