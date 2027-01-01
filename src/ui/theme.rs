//! Colors for light and dark, following the Windows setting, and the calls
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
        Mode::System => {
            read_dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme")) == Some(0)
        }
    };
    // Stored as 0xAABBGGRR.
    let c = read_dword(w!(r"Software\Microsoft\Windows\DWM"), w!("AccentColor")).unwrap_or(0xFFB85F00);
    let accent = Color((c & 0xff) << 16 | c & 0xff00 | c >> 16 & 0xff);
    let lum = |c: Color| ((c.0 >> 16 & 255) * 299 + (c.0 >> 8 & 255) * 587 + (c.0 & 255) * 114) / 1000;
    let t = if is_dark {
        let mut a = accent;
        while lum(a) < 150 {
            a = a.mix(Color(0xFFFFFF), 0.12);
        }
        dark(a)
    } else {
        let mut a = accent;
        while lum(a) > 125 {
            a = a.mix(Color(0), 0.12);
        }
        light(a)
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
