//! Colors: light and dark, following the Windows setting, four grays, and the calls
//! that make native controls and menus go dark.

use super::win::*;
use std::cell::Cell;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Registry::*;
use windows::core::PCSTR;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Color(pub u32);

impl Color {
    pub fn gdi(self) -> COLORREF {
        COLORREF((self.0 & 0xff) << 16 | self.0 & 0xff00 | self.0 >> 16 & 0xff)
    }
    /// This color with `a` of `other` mixed in.
    pub fn mix(self, other: Color, a: f32) -> Color {
        let ch = |s: u32| {
            let (x, y) = ((self.0 >> s & 255) as f32, (other.0 >> s & 255) as f32);
            ((x + (y - x) * a).round() as u32) << s
        };
        Color(ch(16) | ch(8) | ch(0))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Theme {
    pub dark: bool,
    /// Title bar and tabs in the back.
    pub frame: Color,
    /// Active tab, address row, command row, dialogs.
    pub surface: Color,
    /// The file list.
    pub list: Color,
    pub field: Color,
    pub line: Color,
    pub edge: Color,
    pub text: Color,
    pub dim: Color,
    pub faint: Color,
    pub hover: Color,
    pub press: Color,
    pub select: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub good: Color,
    pub bad: Color,
    pub warn: Color,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
    /// Neutral gray, from 0, the darkest, to 3.
    Gray(usize),
}

fn light(accent: Color) -> Theme {
    Theme {
        dark: false,
        frame: Color(0xD9DDE1),
        surface: Color(0xF8F9FA),
        list: Color(0xFFFFFF),
        field: Color(0xFFFFFF),
        line: Color(0xE3E6E8),
        edge: Color(0xD0D4D8),
        text: Color(0x1B1B1B),
        dim: Color(0x5C6166),
        faint: Color(0x90969B),
        hover: Color(0xEDEFF1),
        press: Color(0xE2E5E8),
        select: Color(0xFFFFFF).mix(accent, 0.16),
        accent,
        on_accent: Color(0xFFFFFF),
        good: Color(0x0F7B0F),
        bad: Color(0xC42B1C),
        warn: Color(0x9D5D00),
    }
}

fn dark(accent: Color) -> Theme {
    Theme {
        dark: true,
        frame: Color(0x1A1B1C),
        surface: Color(0x2A2B2D),
        list: Color(0x1F2021),
        field: Color(0x343638),
        line: Color(0x37393B),
        edge: Color(0x4A4D50),
        text: Color(0xF3F3F3),
        dim: Color(0xB4B8BC),
        faint: Color(0x84888C),
        hover: Color(0x353739),
        press: Color(0x3D4042),
        select: Color(0x1F2021).mix(accent, 0.30),
        accent,
        on_accent: Color(0x101112),
        good: Color(0x6CCB5F),
        bad: Color(0xFF99A4),
        warn: Color(0xFCE100),
    }
}

/// Four grays like those of photo editors. Nothing in the darker ones is
/// bright, and the text on the middle ones is strong enough to read.
fn gray(level: usize, accent: Color) -> Theme {
    let c = |n: u32| Color(n << 16 | n << 8 | n);
    // frame, surface, list, field, line, edge, text, dim, faint, hover, press
    let g = [
        [0x22, 0x32, 0x29, 0x3C, 0x3E, 0x52, 0xD6, 0xA6, 0x80, 0x3E, 0x48],
        [0x3A, 0x53, 0x48, 0x5E, 0x60, 0x74, 0xEA, 0xC6, 0xA0, 0x60, 0x6B],
        [0x98, 0xB8, 0xC6, 0xCE, 0xA8, 0x90, 0x14, 0x36, 0x5A, 0xAC, 0xA0],
        [0xD2, 0xF0, 0xFA, 0xFC, 0xDC, 0xC6, 0x1C, 0x58, 0x86, 0xE4, 0xD8],
    ][level]
        .map(c);
    let dark = level < 2;
    Theme {
        dark,
        frame: g[0],
        surface: g[1],
        list: g[2],
        field: g[3],
        line: g[4],
        edge: g[5],
        text: g[6],
        dim: g[7],
        faint: g[8],
        hover: g[9],
        press: g[10],
        select: g[2].mix(accent, if level == 3 { 0.18 } else { 0.32 }),
        accent,
        on_accent: if dark { Color(0x101010) } else { Color(0xFFFFFF) },
        good: Color([0x6CB860, 0x9BE08F, 0x0B4F0B, 0x0F6E0F][level]),
        bad: Color([0xE88A92, 0xFFBCC2, 0x8A1409, 0xB8281A][level]),
        warn: Color([0xD8C040, 0xF6E27A, 0x573300, 0x8A5200][level]),
    }
}

/// How bright the accent may be at the least, or at the most, to show well.
const ACCENT: [u32; 4] = [140, 180, 70, 115];

thread_local! {
    static CURRENT: Cell<Theme> = Cell::new(light(Color(0x005FB8)));
}

pub fn get() -> Theme {
    CURRENT.with(Cell::get)
}

pub fn read_dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut v = 0u32;
    let mut n = 4u32;
    let e = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) };
    e.is_ok().then_some(v)
}

/// Works out the theme again; true when it changed.
pub fn refresh(mode: Mode) -> bool {
    let is_dark = match mode {
        Mode::Dark => true,
        Mode::Light => false,
        Mode::Gray(n) => n < 2,
        Mode::System => {
            read_dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme")) == Some(0)
        }
    };
    // Stored as 0xAABBGGRR.
    let c = read_dword(w!(r"Software\Microsoft\Windows\DWM"), w!("AccentColor")).unwrap_or(0xFFB85F00);
    let accent = Color((c & 0xff) << 16 | c & 0xff00 | c >> 16 & 0xff);
    let lum = |c: Color| ((c.0 >> 16 & 255) * 299 + (c.0 >> 8 & 255) * 587 + (c.0 & 255) * 114) / 1000;
    let limit = match mode {
        Mode::Gray(n) => ACCENT[n],
        _ if is_dark => 150,
        _ => 125,
    };
    let mut a = accent;
    if is_dark {
        while lum(a) < limit {
            a = a.mix(Color(0xFFFFFF), 0.12);
        }
    } else {
        while lum(a) > limit {
            a = a.mix(Color(0), 0.12);
        }
    }
    let t = match mode {
        Mode::Gray(n) => gray(n, a),
        _ if is_dark => dark(a),
        _ => light(a),
    };
    let changed = CURRENT.with(|c| c.replace(t)) != t;
    app_mode(is_dark);
    changed
}

fn uxtheme(ordinal: usize) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let m = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        GetProcAddress(m, PCSTR(ordinal as *const u8))
    }
}

fn build() -> u32 {
    use windows::Win32::System::SystemInformation::*;
    let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(v: *mut OSVERSIONINFOW) -> i32;
    }
    unsafe { RtlGetVersion(&mut v) };
    v.dwBuildNumber
}

/// Popup menus only turn dark through functions Windows doesn't document.
/// They have kept their numbers since version 1903.
fn app_mode(dark: bool) {
    if build() < 18362 {
        return;
    }
    unsafe {
        if let Some(f) = uxtheme(135) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(if dark { 2 } else { 3 });
        }
        if let Some(f) = uxtheme(136) {
            let f: unsafe extern "system" fn() = std::mem::transmute(f);
            f();
        }
    }
}

/// Dark frame and scroll bars for a window of ours or a native control.
pub fn frame(h: HWND) {
    let t = get();
    unsafe {
        let on = i32::from(t.dark);
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, 4);
        let c = t.surface.gdi();
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &c as *const _ as _, 4);
    }
}

pub fn control(h: HWND) {
    let name = if get().dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
    unsafe {
        let _ = SetWindowTheme(h, name, None);
    }
}
