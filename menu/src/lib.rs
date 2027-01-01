//! Creel in the menu Explorer shows after dragging with the right button.
//!
//! This runs inside Explorer, so it only looks at names, builds the menu, and
//! starts Creel, which does the work.
#![cfg(windows)]
#![allow(non_snake_case)]

#[path = "../../src/engine/names.rs"]
#[allow(dead_code)]
mod names;

use names::*;
use std::cell::RefCell;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::SeqCst};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::System::Threading::{CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, HRESULT, Interface, PCWSTR, PSTR, PWSTR, Ref, Result, implement, w};

/// Also in Creel, which registers it: src/ui/shell.rs.
const CLSID: GUID = GUID::from_u128(0x6c1f0a5e_2d0b_4f7e_9a43_c7ee1b9d5a21);
const KEY: PCWSTR = w!(r"Software\Classes\CLSID\{6C1F0A5E-2D0B-4F7E-9A43-C7EE1B9D5A21}");

static MODULE: AtomicIsize = AtomicIsize::new(0);
/// What keeps this from being unloaded.
static USES: AtomicU32 = AtomicU32::new(0);

/// A mistake in here must never take Explorer along.
fn safely<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(E_FAIL.into()))
}

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

struct Use;
impl Use {
    fn new() -> Use {
        USES.fetch_add(1, SeqCst);
        Use
    }
}
impl Drop for Use {
    fn drop(&mut self) {
        USES.fetch_sub(1, SeqCst);
    }
}

#[derive(Default)]
struct State {
    to: PathBuf,
    files: Vec<PathBuf>,
    /// What each entry of the menu does, by its number.
    does: Vec<&'static str>,
    icon: HBITMAP,
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.icon.is_invalid() {
            let _ = unsafe { DeleteObject(self.icon.into()) };
        }
    }
}

#[implement(IShellExtInit, IContextMenu)]
struct Menu {
    state: RefCell<State>,
    _use: Use,
}

impl IShellExtInit_Impl for Menu_Impl {
    fn Initialize(&self, to: *const ITEMIDLIST, data: Ref<IDataObject>, _: HKEY) -> Result<()> {
        safely(|| unsafe {
            let data = data.ok()?;
            let mut b = vec![0u16; 32768];
            SHGetPathFromIDListEx(to, &mut b, GPFIDL_DEFAULT).ok()?;
            let end = b.iter().position(|c| *c == 0).unwrap_or(0);
            let mut s = self.state.borrow_mut();
            s.to = PathBuf::from(OsString::from_wide(&b[..end]));
            let f = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
            let mut m = data.GetData(&f)?;
            let h = HDROP(m.u.hGlobal.0);
            let n = DragQueryFileW(h, u32::MAX, None);
            s.files = (0..n)
                .map(|i| {
                    let mut b = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                    let n = DragQueryFileW(h, i, Some(&mut b)) as usize;
                    PathBuf::from(OsString::from_wide(&b[..n]))
                })
                .collect();
            ReleaseStgMedium(&mut m);
            if s.files.is_empty() || end == 0 { Err(E_INVALIDARG.into()) } else { Ok(()) }
        })
    }
}

/// A long name keeps its start and end.
fn short(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let s = if c.len() > 64 { format!("{}...{}", c[..40].iter().collect::<String>(), c[c.len() - 20..].iter().collect::<String>()) } else { s.into() };
    s.replace('&', "&&")
}

/// The entries of the menu: what Creel does, and what the entry says.
fn entries(files: &[PathBuf], to: &Path) -> Vec<(&'static str, String)> {
    let mut v: Vec<(&str, String)> = vec![];
    // Looking at more files than this could take a while on a slow disk.
    let archives = files.len() <= 64 && files.iter().all(|f| opens_as_archive(&f.to_string_lossy()) && !f.is_dir());
    if archives {
        if files.len() == 1 {
            v.push(("open", "Open archive".into()));
        }
        v.push(("extract-ask", "Extract files...".into()));
        v.push(("extract-here", "Extract here".into()));
        v.push(("extract-to", if let [f] = files { format!("Extract to \"{}\\\"", short(&folder_name(f))) } else { "Extract each to its own folder".into() }));
        v.push(("", String::new()));
    }
    v.push(("add-ask", "Add to archive...".into()));
    for (does, ext) in [("add-7z", ".7z"), ("add-zip", ".zip")] {
        let mut n = base_name(files).file_name().unwrap_or_default().to_os_string();
        n.push(ext);
        let p = free_name(&to.join(n));
        v.push((does, format!("Add to \"{}\"", short(&p.file_name().unwrap_or_default().to_string_lossy()))));
    }
    v
}

impl IContextMenu_Impl for Menu_Impl {
    fn QueryContextMenu(&self, menu: HMENU, at: u32, first: u32, last: u32, flags: u32) -> HRESULT {
        let r = safely(|| unsafe {
            let mut s = self.state.borrow_mut();
            if flags & CMF_DEFAULTONLY != 0 || s.files.is_empty() || program().is_none() {
                return Ok(0);
            }
            let list = entries(&s.files, &s.to);
            if last < first || (last - first) < list.len() as u32 {
                return Ok(0);
            }
            let sub = CreatePopupMenu()?;
            s.does.clear();
            for (does, text) in list {
                if does.is_empty() {
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                    continue;
                }
                let t = wide(text);
                let _ = AppendMenuW(sub, MF_STRING, first as usize + s.does.len(), PCWSTR(t.as_ptr()));
                s.does.push(does);
            }
            if s.icon.is_invalid() {
                s.icon = picture().unwrap_or_default();
            }
            let mut name = wide("Creel");
            let i = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING | MIIM_SUBMENU | MIIM_BITMAP,
                hSubMenu: sub,
                dwTypeData: PWSTR(name.as_mut_ptr()),
                hbmpItem: s.icon,
                ..Default::default()
            };
            if let Err(e) = InsertMenuItemW(menu, at, true, &i) {
                let _ = DestroyMenu(sub);
                return Err(e);
            }
            Ok(s.does.len() as i32)
        });
        // The count of numbers used is a success code.
        HRESULT(r.unwrap_or(0))
    }

    fn InvokeCommand(&self, c: *const CMINVOKECOMMANDINFO) -> Result<()> {
        safely(|| {
            let n = unsafe { (*c).lpVerb.0 as usize };
            let s = self.state.borrow();
            // Above this it's a name, and none of Creel's.
            let does = (n < 0x10000).then(|| s.does.get(n)).flatten().ok_or(E_INVALIDARG)?;
            start(does, &s)
        })
    }

    fn GetCommandString(&self, _: usize, _: u32, _: *const u32, _: PSTR, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

/// Creel, wherever it was when the menu was switched on.
fn program() -> Option<PathBuf> {
    let mut b = vec![0u16; 32768];
    let mut n = b.len() as u32 * 2;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, KEY, w!("Program"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)) }.ok().ok()?;
    let end = b.iter().position(|c| *c == 0)?;
    Some(PathBuf::from(OsString::from_wide(&b[..end]))).filter(|p| p.is_file())
}

/// Hands the folder and the files over in a file of their own, since a
/// command line is too short for many of them. Creel deletes it.
fn start(does: &str, s: &State) -> Result<()> {
    static N: AtomicU32 = AtomicU32::new(0);
    let exe = program().ok_or(ERROR_FILE_NOT_FOUND.to_hresult())?;
    let list = std::env::temp_dir().join(format!("creel-drop-{}-{}.txt", std::process::id(), N.fetch_add(1, SeqCst)));
    let mut b: Vec<u8> = vec![];
    for p in [&s.to].into_iter().chain(&s.files) {
        b.extend(p.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
    }
    std::fs::write(&list, b).map_err(|_| E_FAIL)?;
    let mut line = wide(format!("\"{}\" --drop {does} \"{}\"", exe.display(), list.display()));
    let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    let dir = wide(exe.parent().unwrap_or(Path::new("C:\\")));
    unsafe {
        let r = CreateProcessW(PCWSTR(wide(&exe).as_ptr()), Some(PWSTR(line.as_mut_ptr())), None, None, false, Default::default(), None, PCWSTR(dir.as_ptr()), &si, &mut pi);
        if r.is_err() {
            let _ = std::fs::remove_file(&list);
            return r;
        }
        let _ = AllowSetForegroundWindow(pi.dwProcessId);
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

/// The icon as menus take it: with its see-through edges blended in already.
unsafe fn picture() -> Result<HBITMAP> {
    unsafe {
        let n = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem());
        let icon = HICON(LoadImageW(Some(HINSTANCE(MODULE.load(SeqCst) as _)), PCWSTR(1 as _), IMAGE_ICON, n, n, LR_DEFAULTCOLOR)?.0);
        let mut i = ICONINFO::default();
        let r = GetIconInfo(icon, &mut i);
        let _ = DestroyIcon(icon);
        r?;
        let h = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: n, biHeight: -n, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
        let mut px = vec![0u8; (n * n * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let got = GetDIBits(dc, i.hbmColor, 0, n as u32, Some(px.as_mut_ptr() as _), &mut h.clone(), DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(i.hbmColor.into());
        let _ = DeleteObject(i.hbmMask.into());
        if got == 0 {
            return Err(E_FAIL.into());
        }
        let mut at: *mut c_void = std::ptr::null_mut();
        let b = CreateDIBSection(None, &h, DIB_RGB_COLORS, &mut at, None, 0)?;
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = (*c as u32 * a / 255) as u8;
            }
        }
        std::ptr::copy_nonoverlapping(px.as_ptr(), at as *mut u8, px.len());
        Ok(b)
    }
}

#[implement(IClassFactory)]
struct Factory(#[allow(dead_code)] Use);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<windows::core::IUnknown>, id: *const GUID, out: *mut *mut c_void) -> Result<()> {
        safely(|| unsafe {
            *out = std::ptr::null_mut();
            if outer.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let m: IContextMenu = Menu { state: RefCell::default(), _use: Use::new() }.into();
            m.query(id, out).ok()
        })
    }
    fn LockServer(&self, on: windows::core::BOOL) -> Result<()> {
        if on.as_bool() { USES.fetch_add(1, SeqCst) } else { USES.fetch_sub(1, SeqCst) };
        Ok(())
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllMain(h: HINSTANCE, why: u32, _: *mut c_void) -> i32 {
    if why == DLL_PROCESS_ATTACH {
        MODULE.store(h.0 as isize, SeqCst);
        // Nothing ends up on someone's screen if something goes wrong.
        std::panic::set_hook(Box::new(|_| {}));
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(class: *const GUID, id: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let r = safely(|| unsafe {
        *out = std::ptr::null_mut();
        if *class != CLSID {
            return Err(CLASS_E_CLASSNOTAVAILABLE.into());
        }
        let f: IClassFactory = Factory(Use::new()).into();
        f.query(id, out).ok()
    });
    r.map_or_else(|e| e.code(), |_| S_OK)
}

#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if USES.load(SeqCst) == 0 { S_OK } else { S_FALSE }
}
