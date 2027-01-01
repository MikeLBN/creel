//! Native buttons, check boxes and text fields with our own paint, and the
//! dialog window that holds them.

use super::draw::{self, *};
use super::icons::{self, Icon};
use super::theme;
use super::win::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Standard,
    Primary,
    /// No frame until the mouse is over it.
    Flat,
    Check,
    /// Shows a value and opens a menu.
    Drop,
    /// An icon out of several, of which one is chosen.
    Pick,
}

struct Button {
    kind: Kind,
    icon: Option<Icon>,
    hot: Cell<bool>,
    checked: Cell<bool>,
    font: Cell<HFONT>,
}

unsafe extern "system" fn button_proc(h: HWND, m: u32, a: WPARAM, b: LPARAM, _: usize, data: usize) -> LRESULT {
    let d = unsafe { &*(data as *const Button) };
    match m {
        WM_PAINT => {
            paint_button(h, d);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE if !d.hot.get() => {
            d.hot.set(true);
            track_leave(h);
            redraw(h);
        }
        WM_MOUSELEAVE => {
            d.hot.set(false);
            redraw(h);
        }
        BM_SETCHECK if d.kind == Kind::Check => {
            d.checked.set(a.0 != 0);
            redraw(h);
            return LRESULT(0);
        }
        WM_SETTEXT | WM_ENABLE | BM_SETSTATE | WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE | BM_SETCHECK => {
            // Windows paints directly on some of these; ours goes on top.
            let r = unsafe { DefSubclassProc(h, m, a, b) };
            redraw(h);
            return r;
        }
        BM_GETCHECK if d.kind == Kind::Check => return LRESULT(d.checked.get() as isize),
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(h, Some(button_proc), 1);
            drop(Box::from_raw(data as *mut Button));
        },
        _ => {}
    }
    unsafe { DefSubclassProc(h, m, a, b) }
}

fn paint_button(h: HWND, d: &Button) {
    let t = theme::get();
    let state = send(h, BM_GETSTATE, 0, 0) as u32;
    let pushed = state & BST_PUSHED != 0;
    let enabled = unsafe { IsWindowEnabled(h).as_bool() };
    let focus = unsafe { GetFocus() == h } && send(h, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
    let text = text_of(h).replace('&', "");
    let hot = d.hot.get() && enabled;
    draw::window(h, |p, a| {
        p.fill(a, t.surface);
        let ink = if enabled { t.text } else { t.faint };
        match d.kind {
            Kind::Check => {
                let y = (a.h - 18.0) / 2.0;
                let q = r(1.0, y, 18.0, 18.0);
                if d.checked.get() {
                    let c = if !enabled { t.faint } else if hot { t.accent.mix(t.surface, 0.12) } else { t.accent };
                    p.round(q, 4.0, c);
                    p.icon(icons::CHECK, 2.0, y + 1.0, 16.0, t.on_accent);
                } else {
                    p.round(q, 4.0, if hot { t.hover } else { t.field });
                    p.outline(q, 4.0, t.faint);
                }
                p.text(&text, r(28.0, 0.0, a.w - 28.0, a.h), BODY, ink);
                if focus {
                    p.outline(a, 4.0, t.text);
                }
                return;
            }
            Kind::Primary if enabled => {
                let c = if pushed { t.accent.mix(t.surface, 0.25) } else if hot { t.accent.mix(t.surface, 0.12) } else { t.accent };
                p.round(a, 4.0, c);
            }
            Kind::Pick => {
                let on = send(h, BM_GETCHECK, 0, 0) != 0;
                if on || pushed || hot {
                    p.round(a, 4.0, if pushed || on { t.press } else { t.hover });
                }
                if on {
                    p.outline(a, 4.0, t.accent);
                }
            }
            Kind::Flat => {
                if pushed || hot {
                    p.round(a, 4.0, if pushed { t.press } else { t.hover });
                }
            }
            _ => {
                let base = if t.dark { t.field } else { t.list };
                p.round(a, 4.0, if pushed { t.press } else if hot { base.mix(t.hover, 0.7) } else { base });
                p.outline(a, 4.0, t.edge);
            }
        }
        let ink = if d.kind == Kind::Primary && enabled { t.on_accent } else { ink };
        match (d.kind, d.icon) {
            (Kind::Drop, _) => {
                p.text(&text, r(11.0, 0.0, a.w - 40.0, a.h), BODY, ink);
                p.icon(icons::CHEVRON_DOWN, a.w - 26.0, (a.h - 14.0) / 2.0, 14.0, t.dim);
            }
            (_, Some(i)) if text.is_empty() || a.w < 40.0 => {
                p.icon(i, (a.w - 18.0) / 2.0, (a.h - 18.0) / 2.0, 18.0, ink);
            }
            (_, Some(i)) => {
                p.icon(i, 10.0, (a.h - 18.0) / 2.0, 18.0, ink);
                p.text(&text, r(34.0, 0.0, a.w - 40.0, a.h), BODY, ink);
            }
            _ => p.text(&text, a, BODY.center(), ink),
        }
        if focus {
            p.outline(a, 4.0, t.text);
        }
    });
}

pub fn button(parent: HWND, id: i32, text: &str, icon: Option<Icon>, kind: Kind) -> HWND {
    let style = match kind {
        Kind::Check => BS_CHECKBOX,
        Kind::Pick => BS_AUTORADIOBUTTON | BS_PUSHLIKE,
        _ => BS_PUSHBUTTON,
    };
    unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            &hs(text),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style as u32),
            0,
            0,
            10,
            10,
            Some(parent),
            Some(HMENU(id as isize as _)),
            Some(instance()),
            None,
        )
        .expect("button");
        let d = Box::new(Button { kind, icon, hot: Cell::new(false), checked: Cell::new(false), font: Cell::new(HFONT::default()) });
        let _ = d.font.get();
        let _ = SetWindowSubclass(h, Some(button_proc), 1, Box::into_raw(d) as usize);
        h
    }
}

unsafe extern "system" fn edit_proc(h: HWND, m: u32, a: WPARAM, b: LPARAM, _: usize, _: usize) -> LRESULT {
    match m {
        WM_SETFOCUS | WM_KILLFOCUS => unsafe {
            let r = DefSubclassProc(h, m, a, b);
            if let Ok(p) = GetParent(h) {
                redraw(p);
            }
            return r;
        },
        // Ctrl+Backspace would type a box character.
        WM_CHAR if a.0 == 127 => {
            send(h, WM_KEYDOWN, VK_LEFT.0 as usize, 0);
            return LRESULT(0);
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(h, Some(edit_proc), 1);
        },
        _ => {}
    }
    unsafe { DefSubclassProc(h, m, a, b) }
}

/// A text field. The frame around it belongs to the parent's paint.
pub fn edit(parent: HWND, id: i32, text: &str, secret: bool, font: HFONT) -> HWND {
    let mut s = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
    if secret {
        s |= WINDOW_STYLE(ES_PASSWORD as u32);
    }
    unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            &hs(text),
            s,
            0,
            0,
            10,
            10,
            Some(parent),
            Some(HMENU(id as isize as _)),
            Some(instance()),
            None,
        )
        .expect("edit");
        send(h, WM_SETFONT, font.0 as usize, 0);
        if secret {
            send(h, EM_SETPASSWORDCHAR, 0x25CF, 0);
        }
        send(h, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
        let _ = SetWindowSubclass(h, Some(edit_proc), 1, 0);
        h
    }
}

/// Puts the field in the middle of its frame.
pub fn place_edit(h: HWND, frame: R, left: f32, right: f32, s: f32) {
    let th = 18.0;
    place(h, r(frame.x + left, frame.y + ((frame.h - th) / 2.0).round(), frame.w - left - right, th), s);
}

pub fn field_frame(p: &Paint, a: R, focused: bool) {
    let t = theme::get();
    p.round(a, 4.0, t.field);
    p.outline(a, 4.0, t.edge);
    if focused {
        p.clip(r(a.x, a.bottom() - 2.0, a.w, 2.0), || p.round(a, 4.0, t.accent));
    }
}

/// Colors for text fields, asked for with WM_CTLCOLOREDIT.
pub fn field_color(dc: HDC, back: theme::Color) -> LRESULT {
    let t = theme::get();
    unsafe {
        SetTextColor(dc, t.text.gdi());
        SetBkColor(dc, back.gdi());
        SetDCBrushColor(dc, back.gdi());
        LRESULT(GetStockObject(DC_BRUSH).0 as isize)
    }
}

/// A native menu. Returns what was picked.
pub struct Menu {
    pub h: HMENU,
    owned: bool,
}

impl Default for Menu {
    fn default() -> Self {
        Self::new()
    }
}

impl Menu {
    pub fn new() -> Menu {
        Menu { h: unsafe { CreatePopupMenu().expect("menu") }, owned: true }
    }
    pub fn item(&self, id: u32, text: &str, enabled: bool) -> &Self {
        let f = MF_STRING | if enabled { MF_ENABLED } else { MF_GRAYED };
        unsafe {
            let _ = AppendMenuW(self.h, f, id as usize, &hs(text));
        }
        self
    }
    pub fn check(&self, id: u32, text: &str, on: bool) -> &Self {
        let f = MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED };
        unsafe {
            let _ = AppendMenuW(self.h, f, id as usize, &hs(text));
        }
        self
    }
    pub fn line(&self) -> &Self {
        unsafe {
            let _ = AppendMenuW(self.h, MF_SEPARATOR, 0, None);
        }
        self
    }
    pub fn default_item(&self, id: u32) -> &Self {
        unsafe {
            let _ = SetMenuDefaultItem(self.h, id, 0);
        }
        self
    }
    /// Shows it at a point on the screen; 0 when nothing was picked.
    pub fn show(self, owner: HWND, x: i32, y: i32) -> u32 {
        unsafe {
            let _ = SetForegroundWindow(owner);
            let r = TrackPopupMenuEx(self.h, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, owner, None);
            let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
            r.0 as u32
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                let _ = DestroyMenu(self.h);
            }
        }
    }
}

/// Opens a menu under a drop button and returns the picked index.
pub fn pick(h: HWND, items: &[&str], current: usize) -> Option<usize> {
    let m = Menu::new();
    for (i, s) in items.iter().enumerate() {
        m.check(i as u32 + 1, s, i == current);
    }
    let mut q = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut q);
    }
    let owner = unsafe { GetParent(h).unwrap_or(h) };
    let n = m.show(owner, q.left, q.bottom + 2);
    (n > 0).then(|| n as usize - 1)
}

pub enum Item {
    Text(String, R, Style, Tone),
    /// The field in it, and whether something sits at its right end.
    Field(HWND, R),
    Icon(Icon, R, Tone),
    Line(f32),
    /// 0 to 1, or below 0 when the end isn't known.
    Bar(R, f32),
    Speed(R, Graph),
    Picture(Picture, R),
}

/// Speed over the work done so far, or over time when its end isn't known.
#[derive(Default)]
pub struct Graph {
    /// How far, 0 to 1, and how fast.
    pub points: Vec<(f32, f32)>,
    /// The speed at the top edge.
    pub top: f32,
    pub label: String,
    /// Shows the last minute instead of everything.
    pub rolls: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Normal,
    Dim,
    Accent,
    Good,
    Bad,
    Warn,
}

impl Tone {
    pub fn color(self) -> theme::Color {
        let t = theme::get();
        match self {
            Tone::Normal => t.text,
            Tone::Dim => t.dim,
            Tone::Accent => t.accent,
            Tone::Good => t.good,
            Tone::Bad => t.bad,
            Tone::Warn => t.warn,
        }
    }
}

type Handler = dyn Fn(&Rc<Dialog>, i32, u32);

/// A window of ours that asks something. `on` hears of clicks and edits.
pub struct Dialog {
    pub h: HWND,
    pub items: RefCell<Vec<Item>>,
    pub on: RefCell<Option<Box<Handler>>>,
    pub result: Cell<Option<i32>>,
    pub font: HFONT,
    owner: HWND,
    pub scale: f32,
}

const CLASS: PCWSTR = w!("CreelDialog");

unsafe extern "system" fn dialog_proc(h: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    let p = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) } as *const Dialog;
    if p.is_null() {
        return unsafe { DefWindowProcW(h, m, a, b) };
    }
    // Keep it alive while a handler runs, even if that closes the window.
    let d = unsafe {
        Rc::increment_strong_count(p);
        Rc::from_raw(p)
    };
    match m {
        WM_PAINT => {
            let t = theme::get();
            let focus = unsafe { GetFocus() };
            draw::window(h, |p, a| {
                p.fill(a, t.surface);
                for i in d.items.borrow().iter() {
                    match i {
                        Item::Text(s, a, st, tone) => p.text(s, *a, *st, tone.color()),
                        Item::Field(e, a) => field_frame(p, *a, *e == focus),
                        Item::Icon(i, a, tone) => p.icon(i, a.x, a.y, a.w, tone.color()),
                        Item::Line(y) => p.fill(r(0.0, *y, a.w, 1.0), t.line),
                        Item::Picture(i, a) => p.picture(i, *a),
                        Item::Speed(a, g) => {
                            p.round(*a, 4.0, t.list);
                            let q = r(a.x + 1.0, a.y + 26.0, a.w - 2.0, a.h - 27.0);
                            for n in 0..3 {
                                p.fill(r(q.x, (q.y + q.h * n as f32 / 3.0).round(), q.w, 1.0), t.line.mix(t.list, 0.5));
                            }
                            let at = |(x, v): &(f32, f32)| (q.x + q.w * x, q.bottom() - q.h * (v / g.top.max(1.0)).min(1.0));
                            let mut l: Vec<_> = g.points.iter().map(at).collect();
                            if let Some(a) = l.first().copied().filter(|_| !g.rolls) {
                                l.insert(0, (q.x, a.1));
                            }
                            p.hill(&l, q.bottom(), t.accent);
                            p.outline(*a, 4.0, t.line);
                            p.text(&g.label, r(a.x + 10.0, a.y + 3.0, a.w - 20.0, 22.0), STRONG, t.text);
                        }
                        Item::Bar(a, v) => {
                            p.round(*a, a.h / 2.0, t.press);
                            if *v >= 0.0 {
                                let w = (a.w * v.min(1.0)).max(a.h);
                                p.round(r(a.x, a.y, w, a.h), a.h / 2.0, t.accent);
                            } else {
                                // Runs back and forth.
                                let k = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } % 2400;
                                let k = k as f32 / 1200.0;
                                let k = if k > 1.0 { 2.0 - k } else { k };
                                let w = a.w * 0.25;
                                p.round(r(a.x + (a.w - w) * k, a.y, w, a.h), a.h / 2.0, t.accent);
                            }
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT => field_color(HDC(a.0 as _), theme::get().field),
        WM_CTLCOLORSTATIC => field_color(HDC(a.0 as _), theme::get().field),
        WM_COMMAND => {
            let id = lo(a.0 as isize);
            let code = (a.0 >> 16) as u32 & 0xffff;
            if code == BN_CLICKED && b.0 != 0 && is_check(HWND(b.0 as _)) {
                let c = HWND(b.0 as _);
                let on = send(c, BM_GETCHECK, 0, 0) != 0;
                send(c, BM_SETCHECK, usize::from(!on), 0);
            }
            let f = d.on.borrow();
            if let Some(f) = &*f {
                f(&d, id, code);
            } else if id == IDCANCEL.0 {
                d.close(id);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(f) = &*d.on.borrow() {
                f(&d, -1, 0);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(IDCANCEL.0 as usize), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(h, GWLP_USERDATA, 0);
                let _ = DeleteObject(d.font.into());
                Rc::decrement_strong_count(p);
                DefWindowProcW(h, m, a, b)
            }
        }
        _ => unsafe { DefWindowProcW(h, m, a, b) },
    }
}

fn is_check(h: HWND) -> bool {
    let s = unsafe { GetWindowLongW(h, GWL_STYLE) } & 0xf;
    s == BS_CHECKBOX
}

pub fn register() {
    unsafe {
        let c = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dialog_proc),
            hInstance: instance(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            hIcon: app_icon(SM_CXICON),
            hIconSm: app_icon(SM_CXSMICON),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&c);
    }
}

/// The program's icon, drawn for the size that Windows uses with the screen's scaling.
pub fn app_icon(size: SYSTEM_METRICS_INDEX) -> HICON {
    unsafe {
        let size = GetSystemMetricsForDpi(size, GetDpiForSystem());
        LoadImageW(Some(instance()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR | LR_SHARED)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

impl Dialog {
    /// `size` is the inside, in layout units.
    pub fn new(owner: HWND, title: &str, size: (f32, f32), own_taskbar: bool) -> Rc<Dialog> {
        let s = if owner.is_invalid() { unsafe { GetDpiForSystem() as f32 / 96.0 } } else { scale(owner) };
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN | if own_taskbar { WS_MINIMIZEBOX } else { WINDOW_STYLE(0) };
        let ex = WS_EX_CONTROLPARENT | if own_taskbar { WS_EX_APPWINDOW } else { WS_EX_DLGMODALFRAME };
        unsafe {
            let mut q = r(0.0, 0.0, size.0, size.1).px(s);
            let _ = AdjustWindowRectExForDpi(&mut q, style, false, ex, (s * 96.0) as u32);
            let (w, h) = (q.right - q.left, q.bottom - q.top);
            let (x, y) = center_on(owner, w, h);
            let hwnd = CreateWindowExW(
                ex,
                CLASS,
                &hs(title),
                style,
                x,
                y,
                w,
                h,
                (!owner.is_invalid()).then_some(owner),
                None,
                Some(instance()),
                None,
            )
            .expect("dialog");
            let d = Rc::new(Dialog {
                h: hwnd,
                items: RefCell::new(vec![]),
                on: RefCell::new(None),
                result: Cell::new(None),
                font: draw::gdi_font(BODY, s),
                owner,
                scale: s,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(d.clone()) as isize);
            theme::frame(hwnd);
            d
        }
    }

    pub fn text(&self, s: &str, a: R, st: Style, tone: Tone) -> usize {
        self.add(Item::Text(s.into(), a, st, tone))
    }
    pub fn add(&self, i: Item) -> usize {
        self.items.borrow_mut().push(i);
        self.items.borrow().len() - 1
    }
    pub fn set_text(&self, n: usize, s: &str) {
        if let Some(Item::Text(t, ..)) = self.items.borrow_mut().get_mut(n)
            && t != s
        {
            *t = s.into();
            redraw(self.h);
        }
    }
    pub fn button(&self, id: i32, text: &str, icon: Option<Icon>, kind: Kind, a: R) -> HWND {
        let h = button(self.h, id, text, icon, kind);
        place(h, a, self.scale);
        h
    }
    pub fn check(&self, id: i32, text: &str, on: bool, a: R) -> HWND {
        let h = self.button(id, text, None, Kind::Check, a);
        send(h, BM_SETCHECK, usize::from(on), 0);
        h
    }
    /// A labelled field.
    pub fn field(&self, id: i32, label: &str, text: &str, secret: bool, a: R, right: f32) -> HWND {
        if !label.is_empty() {
            self.text(label, r(a.x, a.y - 22.0, a.w, 18.0), BODY, Tone::Normal);
        }
        let h = edit(self.h, id, text, secret, self.font);
        place_edit(h, a, 10.0, 10.0 + right, self.scale);
        self.add(Item::Field(h, a));
        h
    }
    pub fn close(&self, result: i32) {
        self.result.set(Some(result));
    }

    pub fn show(&self) {
        super::app::reveal();
        veil(self.h, true);
        unsafe {
            let _ = ShowWindow(self.h, SW_SHOWNORMAL);
            unveil(self.h);
            let _ = SetForegroundWindow(self.h);
        }
    }

    /// Shows it and waits; the window behind doesn't answer until then.
    pub fn run(self: &Rc<Self>, focus: HWND) -> i32 {
        unsafe {
            let had = !self.owner.is_invalid() && IsWindowEnabled(self.owner).as_bool();
            if had {
                let _ = EnableWindow(self.owner, false);
            }
            self.show();
            if !focus.is_invalid() {
                let _ = SetFocus(Some(focus));
                send(focus, EM_SETSEL, 0, -1);
            }
            let mut m = MSG::default();
            while self.result.get().is_none() && IsWindow(Some(self.h)).as_bool() {
                if !GetMessageW(&mut m, None, 0, 0).as_bool() {
                    // The program is quitting: pass it on.
                    PostQuitMessage(m.wParam.0 as i32);
                    break;
                }
                if !super::app::before(&m) {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            if had {
                let _ = EnableWindow(self.owner, true);
                let _ = SetForegroundWindow(self.owner);
            }
            self.on.borrow_mut().take();
            let _ = DestroyWindow(self.h);
        }
        self.result.get().unwrap_or(IDCANCEL.0)
    }
}

fn center_on(owner: HWND, w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let mon = if owner.is_invalid() {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST)
        };
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut i);
        let mut q = i.rcWork;
        if !owner.is_invalid() && !IsIconic(owner).as_bool() {
            let _ = GetWindowRect(owner, &mut q);
        }
        let x = q.left + (q.right - q.left - w) / 2;
        let y = q.top + (q.bottom - q.top - h) / 2;
        let k = i.rcWork;
        (x.clamp(k.left, (k.right - w).max(k.left)), y.clamp(k.top, (k.bottom - h).max(k.top)))
    }
}

/// A message with up to three buttons. Returns the number of the one pressed,
/// or `None` when it was closed.
pub fn message(owner: HWND, icon: (Icon, Tone), title: &str, text: &str, buttons: &[&str]) -> Option<usize> {
    let w = 460.0;
    let (_, th) = draw::measure(text, BODY.wrap(), w - 76.0);
    let h = 58.0 + th + 72.0;
    let d = Dialog::new(owner, "Creel", (w, h), false);
    d.add(Item::Icon(icon.0, r(20.0, 20.0, 26.0, 26.0), icon.1));
    d.text(title, r(58.0, 18.0, w - 76.0, 26.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    d.text(text, r(58.0, 50.0, w - 76.0, th + 4.0), BODY.wrap(), Tone::Normal);
    let mut x = w - 20.0;
    let mut first = HWND::default();
    for (i, b) in buttons.iter().enumerate().rev() {
        let bw = (draw::measure(b, BODY, 1000.0).0 + 32.0).max(90.0);
        x -= bw;
        // The first button is what Enter presses.
        let id = if i == 0 { IDOK.0 } else { 100 + i as i32 };
        let k = if i == 0 { Kind::Primary } else { Kind::Standard };
        first = d.button(id, b, None, k, r(x, h - 48.0, bw, 32.0));
        x -= 8.0;
    }
    *d.on.borrow_mut() = Some(Box::new(|d, id, code| {
        if code == 0 && id >= 0 {
            d.close(id);
        }
    }));
    match d.run(first) {
        x if x == IDOK.0 => Some(0),
        x if x > 100 => Some(x as usize - 100),
        _ => None,
    }
}

pub fn problem(owner: HWND, title: &str, text: &str) {
    message(owner, (icons::ERROR, Tone::Bad), title, text, &["OK"]);
}
