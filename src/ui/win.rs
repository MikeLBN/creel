//! Shorthand for the parts of the Windows API used all over the window code.

pub use windows::Win32::Foundation::*;
pub use windows::Win32::Graphics::Gdi::*;
pub use windows::Win32::System::LibraryLoader::GetModuleHandleW;
pub use windows::Win32::UI::Controls::*;
pub use windows::Win32::UI::HiDpi::*;
pub use windows::Win32::UI::Input::KeyboardAndMouse::*;
pub use windows::Win32::UI::Shell::*;
pub use windows::Win32::UI::WindowsAndMessaging::*;
pub use windows::core::{HSTRING, PCWSTR, PWSTR, w};

pub fn hs(s: &str) -> HSTRING {
    HSTRING::from(s)
}

/// A path for shell functions, which don't take the `\\?\` form.
pub fn hp(p: &std::path::Path) -> HSTRING {
    HSTRING::from(p.as_os_str())
}

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).unwrap().into() }
}

pub fn scale(h: HWND) -> f32 {
    let d = unsafe { GetDpiForWindow(h) };
    if d == 0 { 1.0 } else { d as f32 / 96.0 }
}

/// Device-independent units, 96 to the inch, as all layout here uses.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn r(x: f32, y: f32, w: f32, h: f32) -> R {
    R { x, y, w, h }
}

impl R {
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn inset(&self, dx: f32, dy: f32) -> R {
        r(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }
    pub fn px(&self, s: f32) -> RECT {
        RECT {
            left: (self.x * s).round() as i32,
            top: (self.y * s).round() as i32,
            right: (self.right() * s).round() as i32,
            bottom: (self.bottom() * s).round() as i32,
        }
    }
}

/// Moves a window. Where its corner changes, its old content isn't carried
/// along, since that would show in the wrong place until it's painted again.
pub fn place(h: HWND, a: R, s: f32) {
    let q = a.px(s);
    unsafe {
        let mut old = RECT::default();
        let _ = GetWindowRect(h, &mut old);
        let mut at = [POINT { x: old.left, y: old.top }, POINT { x: old.right, y: old.bottom }];
        MapWindowPoints(None, GetParent(h).ok(), &mut at);
        let old = RECT { left: at[0].x, top: at[0].y, right: at[1].x, bottom: at[1].y };
        if old == q {
            return;
        }
        let moved = if (old.left, old.top) == (q.left, q.top) { SET_WINDOW_POS_FLAGS(0) } else { SWP_NOCOPYBITS };
        let _ = SetWindowPos(h, None, q.left, q.top, q.right - q.left, q.bottom - q.top, SWP_NOZORDER | SWP_NOACTIVATE | moved);
    }
}

/// Paints a window and all in it at once. Left to itself, Windows paints
/// when there is no more input, and a moving mouse is input all the time.
pub fn paint_now(h: HWND) {
    unsafe {
        let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW);
    }
}

/// Waits until the screen has shown what is painted so far, which leaves a
/// whole picture's time for the next step.
pub fn next_frame() {
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
    }
}

pub fn client(h: HWND) -> RECT {
    let mut q = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut q);
    }
    q
}

/// The client area in layout units.
pub fn area(h: HWND) -> R {
    let q = client(h);
    let s = scale(h);
    r(0.0, 0.0, q.right as f32 / s, q.bottom as f32 / s)
}

pub fn redraw(h: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(h), None, false);
    }
}

pub fn text_of(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut v = vec![0u16; n as usize + 1];
        let n = GetWindowTextW(h, &mut v);
        String::from_utf16_lossy(&v[..n as usize])
    }
}

pub fn set_text(h: HWND, s: &str) {
    unsafe {
        let _ = SetWindowTextW(h, &hs(s));
    }
}

pub fn send(h: HWND, m: u32, a: usize, b: isize) -> isize {
    unsafe { SendMessageW(h, m, Some(WPARAM(a)), Some(LPARAM(b))).0 }
}

pub fn lo(v: isize) -> i32 {
    (v & 0xffff) as i16 as i32
}
pub fn hi(v: isize) -> i32 {
    (v >> 16 & 0xffff) as i16 as i32
}

pub fn down(k: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(k.0 as i32) < 0 }
}

pub fn track_leave(h: HWND) {
    let mut t = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: h,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

pub fn from_wide(b: &[u16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..n])
}

/// Hides a window from the screen while Windows treats it as shown, so that
/// it can paint before anyone sees it.
pub fn veil(h: HWND, on: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    let on = i32::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_CLOAK, &on as *const _ as _, 4);
    }
}

/// Paints everything in a veiled window, then lets it be seen.
pub fn unveil(h: HWND) {
    paint_now(h);
    next_frame();
    veil(h, false);
}
