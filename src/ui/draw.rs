//! Drawing with Direct2D into an ordinary window, in layout units.

use super::icons::Icon;
use super::theme::Color;
use super::win::*;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::Threading::*;
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Style {
    pub size: f32,
    pub bold: bool,
    pub align: Align,
    pub wrap: bool,
    pub mono: bool,
}

pub const BODY: Style = Style { size: 13.0, bold: false, align: Align::Left, wrap: false, mono: false };
pub const SMALL: Style = Style { size: 12.0, ..BODY };
pub const STRONG: Style = Style { bold: true, ..BODY };
pub const TITLE: Style = Style { size: 18.0, bold: true, ..BODY };

impl Style {
    pub const fn center(self) -> Style {
        Style { align: Align::Center, ..self }
    }
    pub const fn right(self) -> Style {
        Style { align: Align::Right, ..self }
    }
    pub const fn wrap(self) -> Style {
        Style { wrap: true, ..self }
    }
}

struct Gfx {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    rt: Option<ID2D1DCRenderTarget>,
    /// The last large picture, as the graphics card has it.
    picture: Option<(u32, ID2D1Bitmap)>,
    icons: HashMap<*const u8, ID2D1PathGeometry>,
    fonts: HashMap<(u32, bool, Align, bool, bool), IDWriteTextFormat>,
    family: HSTRING,
}

thread_local! {
    static GFX: RefCell<Option<Gfx>> = const { RefCell::new(None) };
}

fn family(dw: &IDWriteFactory, names: &[PCWSTR]) -> HSTRING {
    unsafe {
        let mut c = None;
        if dw.GetSystemFontCollection(&mut c, false).is_ok()
            && let Some(c) = c
        {
            for n in names {
                let (mut i, mut found) = (0, false.into());
                if c.FindFamilyName(*n, &mut i, &mut found).is_ok() && found.as_bool() {
                    return HSTRING::from_wide(n.as_wide());
                }
            }
        }
    }
    hs("Segoe UI")
}

fn with<T>(f: impl FnOnce(&mut Gfx) -> T) -> T {
    GFX.with(|g| {
        let mut g = g.borrow_mut();
        let g = g.get_or_insert_with(|| unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).expect("DirectWrite");
            let family = family(&dw, &[w!("Segoe UI Variable Text"), w!("Segoe UI"), w!("Open Sans")]);
            Gfx {
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).expect("Direct2D"),
                dw,
                rt: None,
                picture: None,
                icons: HashMap::new(),
                fonts: HashMap::new(),
                family,
            }
        });
        f(g)
    })
}

impl Gfx {
    fn forget(&mut self) {
        self.rt = None;
        self.picture = None;
    }

    fn font(&mut self, s: Style) -> IDWriteTextFormat {
        let key = ((s.size * 10.0) as u32, s.bold, s.align, s.wrap, s.mono);
        if let Some(f) = self.fonts.get(&key) {
            return f.clone();
        }
        unsafe {
            let fam = if s.mono { hs("Consolas") } else { self.family.clone() };
            let weight = if s.bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
            let f = self
                .dw
                .CreateTextFormat(&fam, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, s.size, w!("en-us"))
                .expect("text format");
            let _ = f.SetTextAlignment(match s.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            if s.wrap {
                let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            } else {
                let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            }
            let t = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&f) {
                let _ = f.SetTrimming(&t, &sign);
            }
            self.fonts.insert(key, f.clone());
            f
        }
    }

    fn icon(&mut self, i: Icon) -> ID2D1PathGeometry {
        let d = &self.d2d;
        self.icons.entry(i.as_ptr()).or_insert_with(|| svg_path(d, i).expect("icon")).clone()
    }
}

/// The font as GDI knows it, for native controls.
pub fn gdi_font(s: Style, scale: f32) -> HFONT {
    let fam = if s.mono { hs("Consolas") } else { with(|g| g.family.clone()) };
    unsafe {
        CreateFontW(
            -(s.size * scale).round() as i32,
            0,
            0,
            0,
            if s.bold { 600 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            &fam,
        )
    }
}

/// Width and height of a text, wrapped at `max` if the style wraps.
pub fn measure(text: &str, s: Style, max: f32) -> (f32, f32) {
    with(|g| unsafe {
        let f = g.font(Style { align: Align::Left, ..s });
        let t: Vec<u16> = text.encode_utf16().collect();
        let Ok(l) = g.dw.CreateTextLayout(&t, &f, max, 10_000.0) else { return (0.0, 0.0) };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = l.GetMetrics(&mut m);
        (m.widthIncludingTrailingWhitespace.ceil(), m.height.ceil())
    })
}

/// A picture ready to be drawn, kept as pixels.
pub struct Picture {
    pub w: u32,
    pub h: u32,
    /// Premultiplied BGRA.
    pub px: Vec<u8>,
    id: u32,
}

impl Picture {
    pub fn new(w: u32, h: u32, px: Vec<u8>) -> Picture {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        Picture { w, h, px, id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) }
    }
}

pub struct Paint {
    rt: ID2D1DCRenderTarget,
}

fn cf(c: Color, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: (c.0 >> 16 & 255) as f32 / 255.0, g: (c.0 >> 8 & 255) as f32 / 255.0, b: (c.0 & 255) as f32 / 255.0, a }
}

fn rf(a: R) -> D2D_RECT_F {
    D2D_RECT_F { left: a.x, top: a.y, right: a.right(), bottom: a.bottom() }
}

/// Draws into `dc`, over the given pixels of it.
pub fn into(dc: HDC, q: RECT, scale: f32, f: impl FnOnce(&Paint)) {
    if q.right <= q.left || q.bottom <= q.top {
        return;
    }
    for _ in 0..2 {
        let rt = with(|g| {
            if g.rt.is_none() {
                let p = D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                    ..Default::default()
                };
                g.rt = unsafe { g.d2d.CreateDCRenderTarget(&p).ok() };
            }
            g.rt.clone()
        });
        let Some(rt) = rt else { return };
        unsafe {
            if rt.BindDC(dc, &q).is_err() {
                with(Gfx::forget);
                continue;
            }
            rt.SetDpi(96.0 * scale, 96.0 * scale);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            rt.BeginDraw();
            f(&Paint { rt: rt.clone() });
            // The graphics driver may have been restarted; the next paint
            // starts over with a new target.
            if rt.EndDraw(None, None).is_err() {
                with(Gfx::forget);
                redraw(WindowFromDC(dc));
            }
        }
        return;
    }
}

/// Where a window is painted before it shows. Kept for the next time.
struct Buffer {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
}

impl Buffer {
    fn new(dc: HDC, w: i32, h: i32) -> Buffer {
        // Some room to grow, so that not every step of resizing needs a new one.
        let (w, h) = (w + 200, h + 200);
        unsafe {
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, w, h);
            Buffer { dc: mem, bmp, old: SelectObject(mem, bmp.into()), w, h }
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

thread_local! {
    static BUFFER: std::cell::Cell<Option<Buffer>> = const { std::cell::Cell::new(None) };
    static PART: std::cell::Cell<Option<Buffer>> = const { std::cell::Cell::new(None) };
    /// Where `window` paints instead of on the screen.
    static ELSEWHERE: std::cell::Cell<Option<HDC>> = const { std::cell::Cell::new(None) };
}

impl Buffer {
    fn take(from: &'static std::thread::LocalKey<std::cell::Cell<Option<Buffer>>>, dc: HDC, q: RECT) -> Buffer {
        from.take().filter(|b| b.w >= q.right && b.h >= q.bottom).unwrap_or_else(|| Buffer::new(dc, q.right, q.bottom))
    }
}

/// What a window paints with `f` lands in `dc`, for WM_PRINTCLIENT.
pub fn elsewhere(dc: HDC, f: impl FnOnce()) {
    let old = ELSEWHERE.replace(Some(dc));
    f();
    ELSEWHERE.set(old);
}

/// Changes windows inside a window, and shows a part of it in one go.
/// Painted one by one, the screen would catch some of them at their new place
/// and others still at the old one. `change` answers which ones to show, and
/// `f` paints the window itself.
pub fn at_once(h: HWND, part: RECT, change: impl FnOnce() -> Vec<HWND>, f: impl FnOnce()) {
    unsafe {
        // Lists and scroll bars paint some of it as soon as they change.
        let _ = LockWindowUpdate(Some(h));
        let children = change();
        let dc = GetDCEx(Some(h), None, DCX_CACHE | DCX_LOCKWINDOWUPDATE);
        let all = Buffer::take(&BUFFER, dc, client(h));
        elsewhere(all.dc, f);
        for c in children {
            let mut q = RECT::default();
            let _ = GetWindowRect(c, &mut q);
            let mut at = [POINT { x: q.left, y: q.top }];
            MapWindowPoints(None, Some(h), &mut at);
            let size = RECT { left: 0, top: 0, right: q.right - q.left, bottom: q.bottom - q.top };
            if size.right <= 0 || size.bottom <= 0 {
                continue;
            }
            let b = Buffer::take(&PART, dc, size);
            send(c, WM_PRINT, b.dc.0 as usize, (PRF_CLIENT | PRF_NONCLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize);
            let _ = BitBlt(all.dc, at[0].x, at[0].y, size.right, size.bottom, Some(b.dc), 0, 0, SRCCOPY);
            PART.set(Some(b));
        }
        let _ = GdiFlush();
        let _ = BitBlt(dc, part.left, part.top, part.right - part.left, part.bottom - part.top, Some(all.dc), part.left, part.top, SRCCOPY);
        BUFFER.set(Some(all));
        ReleaseDC(Some(h), dc);
        let _ = LockWindowUpdate(None);
        let _ = RedrawWindow(Some(h), None, None, RDW_VALIDATE | RDW_NOINTERNALPAINT | RDW_NOFRAME | RDW_ALLCHILDREN);
    }
}

/// Answers WM_PAINT without flicker.
pub fn window(h: HWND, f: impl FnOnce(&Paint, R)) {
    if let Some(dc) = ELSEWHERE.take() {
        return into(dc, client(h), scale(h), |p| f(p, area(h)));
    }
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let q = client(h);
        if q.right > 0 && q.bottom > 0 {
            let b = Buffer::take(&BUFFER, dc, q);
            into(b.dc, q, scale(h), |p| f(p, area(h)));
            let _ = BitBlt(dc, 0, 0, q.right, q.bottom, Some(b.dc), 0, 0, SRCCOPY);
            BUFFER.set(Some(b));
        }
        let _ = EndPaint(h, &ps);
    }
}

/// Width of the curve at the side of a tab.
pub const TAB_CURVE: f32 = 36.0;

impl Paint {
    fn brush(&self, c: Color, a: f32) -> ID2D1SolidColorBrush {
        unsafe { self.rt.CreateSolidColorBrush(&cf(c, a), None).expect("brush") }
    }
    pub fn fill(&self, a: R, c: Color) {
        unsafe { self.rt.FillRectangle(&rf(a), &self.brush(c, 1.0)) }
    }
    pub fn round(&self, a: R, radius: f32, c: Color) {
        let q = D2D1_ROUNDED_RECT { rect: rf(a), radiusX: radius, radiusY: radius };
        unsafe { self.rt.FillRoundedRectangle(&q, &self.brush(c, 1.0)) }
    }
    pub fn outline(&self, a: R, radius: f32, c: Color) {
        let q = D2D1_ROUNDED_RECT { rect: rf(a.inset(0.5, 0.5)), radiusX: radius, radiusY: radius };
        unsafe { self.rt.DrawRoundedRectangle(&q, &self.brush(c, 1.0), 1.0, None) }
    }
    pub fn circle(&self, x: f32, y: f32, radius: f32, c: Color) {
        let e = D2D1_ELLIPSE { point: Vector2 { X: x, Y: y }, radiusX: radius, radiusY: radius };
        unsafe { self.rt.FillEllipse(&e, &self.brush(c, 1.0)) }
    }
    pub fn text(&self, s: &str, a: R, st: Style, c: Color) {
        let f = with(|g| g.font(st));
        let t: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.rt.DrawText(&t, &f, &rf(a), &self.brush(c, 1.0), D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }
    /// An icon drawn `size` wide with its top left corner at the point.
    pub fn icon(&self, i: Icon, x: f32, y: f32, size: f32, c: Color) {
        let g = with(|g| g.icon(i));
        let k = size / 20.0;
        unsafe {
            self.rt.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y });
            self.rt.FillGeometry(&g, &self.brush(c, 1.0), None);
            self.rt.SetTransform(&Matrix3x2::identity());
        }
    }
    /// A line through the points, and the room between it and `floor`, tinted.
    pub fn hill(&self, l: &[(f32, f32)], floor: f32, c: Color) {
        let (Some(a), Some(z)) = (l.first(), l.last()) else { return };
        let mut d = format!("M{} {floor}", a.0);
        for (x, y) in l {
            d += &format!("L{x:.1} {y:.1}");
        }
        d += &format!("L{} {floor}Z", z.0);
        if let Ok(g) = with(|g| svg_path(&g.d2d, &d)) {
            unsafe { self.rt.FillGeometry(&g, &self.brush(c, 0.22), None) }
        }
        let b = self.brush(c, 1.0);
        for w in l.windows(2) {
            unsafe { self.rt.DrawLine(Vector2 { X: w[0].0, Y: w[0].1 }, Vector2 { X: w[1].0, Y: w[1].1 }, &b, 1.5, None) }
        }
    }
    /// A tab shape: an S-curve on either side that flows into what is below.
    /// The curves cross the sides of `a` halfway up and reach beyond them.
    pub fn tab(&self, a: R, c: Color, line: Option<Color>) {
        let (mut dx, mut dy) = (96.0, 96.0);
        unsafe { self.rt.GetDpi(&mut dx, &mut dy) };
        // A sharp top edge with any scaling.
        let t = (a.y * dy / 96.0).round() / (dy / 96.0);
        let (h, b) = (a.bottom() - t, a.bottom());
        let side = |x: f32, k: f32, up: bool| {
            let at = |u: f32, v: f32| format!("{:.2} {:.2} ", x + k * (u - 0.5) * TAB_CURVE, t + v * h);
            if up {
                format!("C{}{}{}C{}{}{}", at(0.28, 1.0), at(0.42, 0.86), at(0.5, 0.53), at(0.56, 0.24), at(0.62, 0.0), at(1.0, 0.0))
            } else {
                format!("C{}{}{}C{}{}{}", at(0.62, 0.0), at(0.56, 0.24), at(0.5, 0.53), at(0.42, 0.86), at(0.28, 1.0), at(0.0, 1.0))
            }
        };
        let (l, r) = (a.x, a.right());
        let d = format!("M{} {b}{}H{}{}", l - TAB_CURVE / 2.0, side(l, 1.0, true), r - TAB_CURVE / 2.0, side(r, -1.0, false));
        if let Ok(g) = with(|g| svg_path(&g.d2d, &(d + "Z"))) {
            unsafe {
                self.rt.FillGeometry(&g, &self.brush(c, 1.0), None);
                if let Some(l) = line {
                    self.rt.DrawGeometry(&g, &self.brush(l, 1.0), 1.5, None);
                }
            }
        }
    }
    pub fn clip(&self, a: R, f: impl FnOnce()) {
        unsafe {
            self.rt.PushAxisAlignedClip(&rf(a), D2D1_ANTIALIAS_MODE_ALIASED);
            f();
            self.rt.PopAxisAlignedClip();
        }
    }
    pub fn picture(&self, p: &Picture, a: R) {
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        unsafe {
            // Painting the same large picture over and over is what happens
            // while a window is resized.
            let kept = with(|g| g.picture.as_ref().filter(|k| k.0 == p.id).map(|k| k.1.clone()));
            if let Some(b) = kept {
                self.rt.DrawBitmap(&b, Some(&rf(a)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            } else if let Ok(b) = self.rt.CreateBitmap(D2D_SIZE_U { width: p.w, height: p.h }, Some(p.px.as_ptr() as _), p.w * 4, &props) {
                self.rt.DrawBitmap(&b, Some(&rf(a)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                if p.w > 256 || p.h > 256 {
                    with(|g| g.picture = Some((p.id, b)));
                }
            }
        }
    }
}

/// Turns the path data of an SVG into a shape.
/// An SVG arc as Bezier curves, by the endpoint formulas in the SVG standard.
fn arc(from: (f32, f32), to: (f32, f32), radii: (f32, f32), rot: f32, large: bool, sweep: bool) -> Vec<[(f32, f32); 3]> {
    use std::f32::consts::{FRAC_PI_2, TAU};
    let (mut rx, mut ry) = (radii.0.abs(), radii.1.abs());
    if from == to {
        return vec![];
    }
    if rx < 1e-6 || ry < 1e-6 {
        return vec![[from, to, to]];
    }
    let (sin, cos) = rot.to_radians().sin_cos();
    let (dx, dy) = ((from.0 - to.0) / 2.0, (from.1 - to.1) / 2.0);
    let (px, py) = (cos * dx + sin * dy, cos * dy - sin * dx);
    let grow = (px / rx).powi(2) + (py / ry).powi(2);
    if grow > 1.0 {
        rx *= grow.sqrt();
        ry *= grow.sqrt();
    }
    let below = (rx * py).powi(2) + (ry * px).powi(2);
    let mut k = (((rx * ry).powi(2) - below) / below).max(0.0).sqrt();
    if large == sweep {
        k = -k;
    }
    let (qx, qy) = (k * rx * py / ry, -k * ry * px / rx);
    let (cx, cy) = (cos * qx - sin * qy + (from.0 + to.0) / 2.0, sin * qx + cos * qy + (from.1 + to.1) / 2.0);
    let start = ((py - qy) / ry).atan2((px - qx) / rx);
    let mut turn = ((-py - qy) / ry).atan2((-px - qx) / rx) - start;
    if sweep && turn < 0.0 {
        turn += TAU;
    } else if !sweep && turn > 0.0 {
        turn -= TAU;
    }
    let n = (turn.abs() / FRAC_PI_2 - 1e-3).ceil().max(1.0);
    let step = turn / n;
    let h = 4.0 / 3.0 * (step / 4.0).tan();
    let at = |x: f32, y: f32| (cx + cos * rx * x - sin * ry * y, cy + sin * rx * x + cos * ry * y);
    (0..n as i32)
        .map(|i| {
            let (s0, c0) = (start + step * i as f32).sin_cos();
            let (s1, c1) = (start + step * (i + 1) as f32).sin_cos();
            [at(c0 - h * s0, s0 + h * c0), at(c1 + h * s1, s1 - h * c1), at(c1, s1)]
        })
        .collect()
}

fn svg_path(d2d: &ID2D1Factory, d: &str) -> windows::core::Result<ID2D1PathGeometry> {
    struct Read<'a> {
        b: &'a [u8],
        i: usize,
    }
    impl Read<'_> {
        fn skip(&mut self) {
            while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b',' | b'\n') {
                self.i += 1;
            }
        }
        fn command(&mut self) -> Option<u8> {
            self.skip();
            let c = *self.b.get(self.i)?;
            c.is_ascii_alphabetic().then(|| {
                self.i += 1;
                c
            })
        }
        fn more(&mut self) -> bool {
            self.skip();
            self.b.get(self.i).is_some_and(|c| !c.is_ascii_alphabetic())
        }
        fn num(&mut self) -> f32 {
            self.skip();
            let s = self.i;
            let (mut dot, mut exp) = (false, false);
            while let Some(&c) = self.b.get(self.i) {
                let ok = match c {
                    b'0'..=b'9' => true,
                    b'-' | b'+' => self.i == s || matches!(self.b[self.i - 1], b'e' | b'E'),
                    b'.' if !dot && !exp => {
                        dot = true;
                        true
                    }
                    b'e' | b'E' if !exp => {
                        exp = true;
                        true
                    }
                    _ => false,
                };
                if !ok {
                    break;
                }
                self.i += 1;
            }
            std::str::from_utf8(&self.b[s..self.i]).ok().and_then(|t| t.parse().ok()).unwrap_or(0.0)
        }
        fn flag(&mut self) -> bool {
            self.skip();
            let v = self.b.get(self.i) == Some(&b'1');
            self.i += 1;
            v
        }
    }
    unsafe {
        let g = d2d.CreatePathGeometry()?;
        let s = g.Open()?;
        s.SetFillMode(D2D1_FILL_MODE_WINDING);
        let v = |x: f32, y: f32| Vector2 { X: x, Y: y };
        let mut p = Read { b: d.as_bytes(), i: 0 };
        let (mut x, mut y, mut sx, mut sy) = (0f32, 0f32, 0f32, 0f32);
        let mut ctrl = None;
        let mut quad: Option<(f32, f32)> = None;
        let mut open = false;
        let mut cmd = b'M';
        while p.i < p.b.len() {
            if let Some(c) = p.command() {
                cmd = c;
            } else if !p.more() {
                break;
            }
            let rel = cmd.is_ascii_lowercase();
            let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
            let up = cmd.to_ascii_uppercase();
            if up == b'Z' {
                if open {
                    s.EndFigure(D2D1_FIGURE_END_CLOSED);
                    open = false;
                }
                (x, y) = (sx, sy);
                ctrl = None;
                continue;
            }
            if up == b'M' {
                if open {
                    s.EndFigure(D2D1_FIGURE_END_CLOSED);
                }
                (x, y) = (ox + p.num(), oy + p.num());
                (sx, sy) = (x, y);
                s.BeginFigure(v(x, y), D2D1_FIGURE_BEGIN_FILLED);
                open = true;
                ctrl = None;
                cmd = if rel { b'l' } else { b'L' };
                continue;
            }
            if !open {
                s.BeginFigure(v(x, y), D2D1_FIGURE_BEGIN_FILLED);
                open = true;
            }
            let mut next = None;
            match up {
                b'L' => {
                    (x, y) = (ox + p.num(), oy + p.num());
                    s.AddLine(v(x, y));
                }
                b'H' => {
                    x = ox + p.num();
                    s.AddLine(v(x, y));
                }
                b'V' => {
                    y = oy + p.num();
                    s.AddLine(v(x, y));
                }
                b'C' | b'S' => {
                    let (ax, ay) = if up == b'C' {
                        (ox + p.num(), oy + p.num())
                    } else {
                        ctrl.map_or((x, y), |(cx, cy)| (2.0 * x - cx, 2.0 * y - cy))
                    };
                    let (bx, by) = (ox + p.num(), oy + p.num());
                    (x, y) = (ox + p.num(), oy + p.num());
                    s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v(ax, ay), point2: v(bx, by), point3: v(x, y) });
                    next = Some((bx, by));
                }
                b'Q' | b'T' => {
                    let (ax, ay) = if up == b'Q' {
                        (ox + p.num(), oy + p.num())
                    } else {
                        quad.map_or((x, y), |(cx, cy)| (2.0 * x - cx, 2.0 * y - cy))
                    };
                    (x, y) = (ox + p.num(), oy + p.num());
                    s.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: v(ax, ay), point2: v(x, y) });
                    quad = Some((ax, ay));
                    ctrl = None;
                    continue;
                }
                b'A' => {
                    let (rx, ry, rot) = (p.num(), p.num(), p.num());
                    let (large, sweep) = (p.flag(), p.flag());
                    let to = (ox + p.num(), oy + p.num());
                    for [a, b, c] in arc((x, y), to, (rx, ry), rot, large, sweep) {
                        s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v(a.0, a.1), point2: v(b.0, b.1), point3: v(c.0, c.1) });
                    }
                    (x, y) = to;
                }
                _ => break,
            }
            ctrl = next;
            quad = None;
        }
        if open {
            s.EndFigure(D2D1_FIGURE_END_CLOSED);
        }
        s.Close()?;
        Ok(g)
    }
}

/// Asks for normal priority work without slowing down the rest of the PC.
pub fn gentle_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}
