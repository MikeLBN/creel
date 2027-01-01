//! Talking to Explorer: file icons and types, copy and delete with Windows'
//! own progress window, the clipboard, drag and drop, the right-click menu.

use super::model::{Row, What};
use super::win::*;
use creel_engine::{extension, platform};
use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemServices::*;
use windows::core::{Ref, Result, implement};

/// Icon number in Windows' own icon list, and the type as Explorer names it.
fn lookup(name: &str, attrs: u32, by_attrs: bool) -> (i32, String) {
    let mut i = SHFILEINFOW::default();
    let f = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_TYPENAME | if by_attrs { SHGFI_USEFILEATTRIBUTES } else { SHGFI_FLAGS(0) };
    unsafe {
        SHGetFileInfoW(&hs(name), FILE_FLAGS_AND_ATTRIBUTES(attrs), Some(&mut i), size_of::<SHFILEINFOW>() as u32, f);
    }
    (i.iIcon, from_wide(&i.szTypeName))
}

thread_local! {
    static TYPES: RefCell<HashMap<String, (i32, String)>> = RefCell::new(HashMap::new());
}

/// Icon and type by extension alone, without touching any file.
pub fn type_of(name: &str, dir: bool) -> (i32, String) {
    let key = if dir { "/".to_string() } else { extension(name) };
    TYPES.with(|t| {
        t.borrow_mut()
            .entry(key.clone())
            .or_insert_with(|| {
                if dir {
                    lookup("folder", 0x10, true)
                } else {
                    let ext = if key.is_empty() { "file".into() } else { format!("file.{key}") };
                    let (i, mut s) = lookup(&ext, 0x80, true);
                    if s.is_empty() {
                        s = if key.is_empty() { "File".into() } else { format!("{} file", key.to_uppercase()) };
                    }
                    (i, s)
                }
            })
            .clone()
    })
}

/// Programs and shortcuts have icons of their own.
pub fn own_icon(path: &Path) -> i32 {
    lookup(&path.to_string_lossy(), 0, false).0
}

/// The list the icon numbers point into.
pub fn icon_list() -> HIMAGELIST {
    let mut i = SHFILEINFOW::default();
    unsafe {
        HIMAGELIST(SHGetFileInfoW(
            w!("x"),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut i),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        ) as isize)
    }
}

/// Lists a folder. Runs on a worker thread.
pub fn list_folder(p: &Path) -> std::io::Result<Vec<Row>> {
    use std::os::windows::fs::MetadataExt;
    let mut out = vec![];
    for e in std::fs::read_dir(p)?.flatten() {
        let Ok(m) = e.metadata() else { continue };
        let a = m.file_attributes();
        let dir = a & 0x10 != 0;
        out.push(Row {
            name: e.file_name().to_string_lossy().into_owned(),
            what: if dir { What::Folder } else { What::File },
            size: (!dir).then(|| m.file_size()),
            packed: None,
            mtime: m.last_write_time(),
            attrs: a,
            kind: String::new(),
            crc: None,
            method: String::new(),
            encrypted: false,
            link: a & 0x400 != 0,
            node: 0,
            place: String::new(),
            icon: 0,
        });
    }
    Ok(out)
}

pub fn list_drives() -> Vec<Row> {
    let mut out = vec![];
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u8 {
        if mask & 1 << i == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i) as char);
        let (icon, kind) = lookup(&root, 0, false);
        let mut label = [0u16; 64];
        let (mut total, mut free) = (0u64, 0u64);
        unsafe {
            // An empty card reader mustn't bring up a "no disk" message.
            let kind = GetDriveTypeW(&hs(&root));
            if kind != 2 && kind != 5 || GetFileAttributesW(&hs(&root)) != u32::MAX {
                let _ = GetVolumeInformationW(&hs(&root), Some(&mut label), None, None, None, None);
                let _ = GetDiskFreeSpaceExW(&hs(&root), None, Some(&mut total), Some(&mut free));
            }
        }
        out.push(Row {
            name: root,
            what: What::Drive,
            size: (total > 0).then_some(total),
            packed: (total > 0).then_some(free),
            mtime: 0,
            attrs: 0,
            kind: if kind.is_empty() { "Drive".into() } else { kind },
            crc: None,
            method: from_wide(&label),
            encrypted: false,
            link: false,
            node: 0,
            place: String::new(),
            icon,
        });
    }
    out
}

pub fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

/// Opens a file with its program, or a web page.
pub fn launch(owner: HWND, target: &str, verb: PCWSTR, folder: Option<&Path>) -> bool {
    let dir = folder.map(hp).unwrap_or_default();
    unsafe {
        let r = ShellExecuteW(Some(owner), verb, &hs(target), None, if folder.is_some() { PCWSTR(dir.as_ptr()) } else { PCWSTR::null() }, SW_SHOWNORMAL);
        r.0 as isize > 32
    }
}

/// Shows the file marked in an Explorer window.
pub fn reveal(p: &Path) {
    unsafe {
        let mut id = std::ptr::null_mut();
        if SHParseDisplayName(&hp(p), None, &mut id, 0, None).is_ok() {
            let _ = SHOpenFolderAndSelectItems(id, None, 0);
            CoTaskMemFree(Some(id as _));
        }
    }
}

pub fn properties(owner: HWND, p: &Path) {
    let file = hp(p);
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd: owner,
        lpVerb: w!("properties"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut i);
    }
}

pub enum FileOp<'a> {
    Copy(&'a [PathBuf], &'a Path),
    Move(&'a [PathBuf], &'a Path),
    /// To the recycle bin, or for good.
    Delete(&'a [PathBuf], bool),
    Rename(&'a Path, &'a str),
    NewFolder(&'a Path, &'a str),
}

/// Lets Windows do it, with its own questions, progress and undo.
pub fn file_op(owner: HWND, op: FileOp) -> Result<bool> {
    unsafe {
        let f: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        f.SetOwnerWindow(owner)?;
        let mut flags = FOF_NOCONFIRMMKDIR | FOF_ALLOWUNDO;
        let item = |p: &Path| -> Result<IShellItem> { SHCreateItemFromParsingName(&hp(p), None) };
        match op {
            FileOp::Copy(list, to) => {
                let to_item = item(to)?;
                for p in list {
                    if p.parent() == Some(to) {
                        flags |= FOF_RENAMEONCOLLISION;
                    }
                    f.CopyItem(&item(p)?, &to_item, None, None)?;
                }
            }
            FileOp::Move(list, to) => {
                let to = item(to)?;
                for p in list {
                    f.MoveItem(&item(p)?, &to, None, None)?;
                }
            }
            FileOp::Delete(list, forever) => {
                if forever {
                    flags &= !FOF_ALLOWUNDO;
                } else {
                    flags |= FOF_WANTNUKEWARNING | FILEOPERATION_FLAGS(FOFX_RECYCLEONDELETE.0);
                }
                for p in list {
                    f.DeleteItem(&item(p)?, None)?;
                }
            }
            FileOp::Rename(p, name) => f.RenameItem(&item(p)?, &hs(name), None)?,
            FileOp::NewFolder(p, name) => f.NewItem(&item(p)?, 0x10, &hs(name), None, None)?,
        }
        if cfg!(test) {
            flags |= FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI;
        }
        f.SetOperationFlags(flags)?;
        f.PerformOperations()?;
        Ok(!f.GetAnyOperationsAborted()?.as_bool())
    }
}

fn hdrop(paths: &[PathBuf]) -> Result<HGLOBAL> {
    use std::os::windows::ffi::OsStrExt;
    let mut w: Vec<u16> = vec![];
    for p in paths {
        w.extend(p.as_os_str().encode_wide());
        w.push(0);
    }
    w.push(0);
    let head = size_of::<DROPFILES>();
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, head + w.len() * 2)?;
        let p = GlobalLock(g) as *mut u8;
        (p as *mut DROPFILES).write(DROPFILES { pFiles: head as u32, fWide: true.into(), ..Default::default() });
        std::ptr::copy_nonoverlapping(w.as_ptr() as *const u8, p.add(head), w.len() * 2);
        let _ = GlobalUnlock(g);
        Ok(g)
    }
}

fn dword(v: u32) -> Result<HGLOBAL> {
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE, 4)?;
        (GlobalLock(g) as *mut u32).write(v);
        let _ = GlobalUnlock(g);
        Ok(g)
    }
}

fn clip_format(name: PCWSTR) -> u16 {
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

pub fn drop_paths(h: HDROP) -> Vec<PathBuf> {
    unsafe {
        let n = DragQueryFileW(h, u32::MAX, None);
        (0..n)
            .map(|i| {
                let len = DragQueryFileW(h, i, None) as usize;
                let mut b = vec![0u16; len + 1];
                DragQueryFileW(h, i, Some(&mut b));
                PathBuf::from(HSTRING::from_wide(&b[..len]).to_os_string())
            })
            .collect()
    }
}

/// Puts files on the clipboard the way Explorer does.
pub fn copy_files(owner: HWND, paths: &[PathBuf], cut: bool) -> Result<()> {
    unsafe {
        OpenClipboard(Some(owner))?;
        let r = (|| {
            EmptyClipboard()?;
            SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hdrop(paths)?.0)))?;
            let e = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
            SetClipboardData(clip_format(CFSTR_PREFERREDDROPEFFECT) as u32, Some(HANDLE(dword(e.0)?.0)))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        r
    }
}

/// Files on the clipboard, and whether they were cut.
pub fn paste_files(owner: HWND) -> Option<(Vec<PathBuf>, bool)> {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() || OpenClipboard(Some(owner)).is_err() {
            return None;
        }
        let r = GetClipboardData(CF_HDROP.0 as u32).ok().map(|h| {
            let list = drop_paths(HDROP(h.0));
            let cut = GetClipboardData(clip_format(CFSTR_PREFERREDDROPEFFECT) as u32)
                .ok()
                .map(|h| {
                    let g = HGLOBAL(h.0);
                    let p = GlobalLock(g) as *const u32;
                    let v = if p.is_null() { 0 } else { *p };
                    let _ = GlobalUnlock(g);
                    v & DROPEFFECT_MOVE.0 != 0 && v & DROPEFFECT_COPY.0 == 0
                })
                .unwrap_or(false);
            (list, cut)
        });
        let _ = CloseClipboard();
        r.filter(|(l, _)| !l.is_empty())
    }
}

pub fn can_paste() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

pub fn copy_text(owner: HWND, s: &str) {
    let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
            std::ptr::copy_nonoverlapping(w.as_ptr(), GlobalLock(g) as *mut u16, w.len());
            let _ = GlobalUnlock(g);
            let _ = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(g.0)));
        }
        let _ = CloseClipboard();
    }
}

// Dragging out.

/// Carries the paths. For files in an archive these don't exist yet: they
/// are unpacked when the mouse button is let go.
#[implement(IDataObject)]
struct Files {
    paths: Vec<PathBuf>,
}

fn format_hdrop() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

impl IDataObject_Impl for Files_Impl {
    fn GetData(&self, f: *const FORMATETC) -> Result<STGMEDIUM> {
        self.QueryGetData(f).ok()?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hdrop(&self.paths)? },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryGetData(&self, f: *const FORMATETC) -> windows::core::HRESULT {
        let f = unsafe { &*f };
        if f.cfFormat == CF_HDROP.0 && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 { S_OK } else { DV_E_FORMATETC }
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> windows::core::HRESULT {
        unsafe { (*out).ptd = std::ptr::null_mut() };
        E_NOTIMPL
    }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: windows::core::BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumFormatEtc(&self, dir: u32) -> Result<IEnumFORMATETC> {
        if dir != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&[format_hdrop()]) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource)]
struct Hand {
    /// Makes the files real. False calls the drop off.
    ready: Box<dyn Fn() -> bool>,
    done: std::cell::Cell<bool>,
    effect: std::cell::Cell<DROPEFFECT>,
}

impl IDropSource_Impl for Hand_Impl {
    fn QueryContinueDrag(&self, esc: windows::core::BOOL, keys: MODIFIERKEYS_FLAGS) -> windows::core::HRESULT {
        if esc.as_bool() || keys.0 & MK_RBUTTON.0 != 0 {
            return DRAGDROP_S_CANCEL;
        }
        if keys.0 & MK_LBUTTON.0 != 0 {
            return S_OK;
        }
        if self.effect.get() == DROPEFFECT_NONE || self.done.replace(true) {
            return DRAGDROP_S_CANCEL;
        }
        if (self.ready)() { DRAGDROP_S_DROP } else { DRAGDROP_S_CANCEL }
    }
    fn GiveFeedback(&self, e: DROPEFFECT) -> windows::core::HRESULT {
        self.effect.set(e);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Runs a drag until the drop. Returns what became of the files.
pub fn drag(paths: Vec<PathBuf>, allowed: DROPEFFECT, ready: Box<dyn Fn() -> bool>) -> DROPEFFECT {
    let data: IDataObject = Files { paths }.into();
    let hand: IDropSource = Hand { ready, done: Default::default(), effect: std::cell::Cell::new(DROPEFFECT_NONE) }.into();
    let mut e = DROPEFFECT_NONE;
    let r = unsafe { DoDragDrop(&data, &hand, allowed, &mut e) };
    if r == DRAGDROP_S_DROP { e } else { DROPEFFECT_NONE }
}

// Dropping in.

pub trait Target {
    /// What a drop at this point of the screen would do.
    fn over(&self, x: i32, y: i32, ctrl: bool, shift: bool) -> DROPEFFECT;
    fn leave(&self);
    fn drop(&self, x: i32, y: i32, paths: Vec<PathBuf>, effect: DROPEFFECT);
}

#[implement(IDropTarget)]
struct Catcher {
    to: &'static dyn Target,
    files: std::cell::Cell<bool>,
}

fn best(want: DROPEFFECT, allowed: DROPEFFECT) -> DROPEFFECT {
    if allowed.contains(want) {
        want
    } else if want != DROPEFFECT_NONE && allowed.contains(DROPEFFECT_COPY) {
        DROPEFFECT_COPY
    } else if want == DROPEFFECT_COPY && allowed.contains(DROPEFFECT_LINK) {
        DROPEFFECT_LINK
    } else {
        DROPEFFECT_NONE
    }
}

impl IDropTarget_Impl for Catcher_Impl {
    fn DragEnter(&self, d: Ref<IDataObject>, k: MODIFIERKEYS_FLAGS, p: &POINTL, e: *mut DROPEFFECT) -> Result<()> {
        let ok = d.as_ref().is_some_and(|d| unsafe { d.QueryGetData(&format_hdrop()) == S_OK });
        self.files.set(ok);
        self.DragOver(k, p, e)
    }
    fn DragOver(&self, k: MODIFIERKEYS_FLAGS, p: &POINTL, e: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            *e = if self.files.get() {
                best(self.to.over(p.x, p.y, k.0 & MK_CONTROL.0 != 0, k.0 & MK_SHIFT.0 != 0), *e)
            } else {
                DROPEFFECT_NONE
            };
        }
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        self.to.leave();
        Ok(())
    }
    fn Drop(&self, d: Ref<IDataObject>, k: MODIFIERKEYS_FLAGS, p: &POINTL, e: *mut DROPEFFECT) -> Result<()> {
        self.DragOver(k, p, e)?;
        self.to.leave();
        let eff = unsafe { *e };
        if eff == DROPEFFECT_NONE {
            return Ok(());
        }
        if let Some(d) = d.as_ref() {
            unsafe {
                let mut m = d.GetData(&format_hdrop())?;
                let paths = drop_paths(HDROP(m.u.hGlobal.0));
                ReleaseStgMedium(&mut m);
                self.to.drop(p.x, p.y, paths, eff);
            }
        }
        // The files stay with their owner; what was moved is moved already.
        unsafe { *e = if eff == DROPEFFECT_MOVE { DROPEFFECT_NONE } else { eff } };
        Ok(())
    }
}

pub fn accept_drops(h: HWND, to: &'static dyn Target) {
    let t: IDropTarget = Catcher { to, files: Default::default() }.into();
    unsafe {
        let _ = RegisterDragDrop(h, &t);
    }
}

// File dialogs.

pub fn choose_folder(owner: HWND, start: Option<&Path>, title: &str) -> Option<PathBuf> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        d.SetTitle(&hs(title)).ok()?;
        if let Some(i) = start.and_then(|p| SHCreateItemFromParsingName::<_, _, IShellItem>(&hp(p), None).ok()) {
            let _ = d.SetFolder(&i);
        }
        d.Show(Some(owner)).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

// The right-click menu in Explorer. Everything is under the current user and
// one switch takes all of it away again.

const MENU_EXTRACT: &[(&str, &str, &str)] = &[
    ("1open", "Open in Creel", "\"%1\""),
    ("2extract", "Extract...", "--extract-ask \"%1\""),
    ("3here", "Extract here", "--extract-here \"%1\""),
    ("4folder", "Extract to its own folder", "--extract-folder \"%1\""),
];
const MENU_ADD: &[(&str, &str, &str)] = &[
    ("5add", "Compress...", "--add-ask \"%1\""),
    ("6seven", "Compress to 7z", "--add-7z \"%1\""),
    ("7zip", "Compress to ZIP", "--add-zip \"%1\""),
];

/// Extensions the extract entries show up on.
fn menu_extensions() -> impl Iterator<Item = &'static str> {
    creel_engine::FORMATS
        .iter()
        .filter(|(n, _)| !matches!(*n, "AR"))
        .flat_map(|(_, e)| e.iter().copied())
        .filter(|e| creel_engine::opens_as_archive(&format!("x.{e}")))
        .chain(["001", "deb"])
}

fn menu_keys() -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = menu_extensions()
        .map(|e| (format!(r"Software\Classes\SystemFileAssociations\.{e}\shell\Creel"), true))
        .collect();
    v.push((r"Software\Classes\*\shell\Creel".into(), false));
    v.push((r"Software\Classes\Directory\shell\Creel".into(), false));
    v
}

fn set_reg(key: &str, name: &str, value: &str) -> Result<()> {
    let v: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let n = hs(name);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &hs(key),
            if name.is_empty() { PCWSTR::null() } else { PCWSTR(n.as_ptr()) },
            REG_SZ.0,
            Some(v.as_ptr() as _),
            v.len() as u32 * 2,
        )
        .ok()
    }
}

/// Deletes a key and the ones above it that are empty now.
fn remove_key(key: &str) {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &hs(key));
        let mut k = key;
        while let Some((up, _)) = k.rsplit_once('\\')
            && up != r"Software\Classes"
            && up.len() > 16
        {
            let _ = SHDeleteEmptyKeyW(HKEY_CURRENT_USER, &hs(up));
            k = up;
        }
    }
}

fn refresh_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// Makes Explorer and the taskbar read the program's icon again, which they
/// otherwise remember from the version before.
pub fn icon_changed() {
    if let Ok(exe) = std::env::current_exe() {
        unsafe { SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW, Some(hp(&exe).as_ptr() as _), None) };
    }
    refresh_shell();
}

pub fn menu_installed() -> bool {
    let mut n = 0;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Classes\*\shell\Creel"), w!("MUIVerb"), RRF_RT_REG_SZ, None, None, Some(&mut n)).is_ok()
    }
}

/// Where the menu's entries lead, to notice when the program was moved.
pub fn menu_target() -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = 2048;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Classes\*\shell\Creel"),
            w!("Icon"),
            RRF_RT_REG_SZ,
            None,
            Some(b.as_mut_ptr() as _),
            Some(&mut n),
        )
        .is_ok()
        .then(|| from_wide(&b).trim_matches('"').to_string())
    }
}

/// The part that runs in Explorer, for the menu after dragging with the right
/// button. It lies next to the program while the menu is switched on.
const MENU_DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/menu.dll"));
/// Also in menu/src/lib.rs.
const MENU_CLASS: &str = "{6C1F0A5E-2D0B-4F7E-9A43-C7EE1B9D5A21}";
const DROP_KEYS: [&str; 2] = [r"Software\Classes\Directory\shellex\DragDropHandlers\Creel", r"Software\Classes\Drive\shellex\DragDropHandlers\Creel"];

fn menu_dll() -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name("CreelMenu.dll")
}

/// Takes the file away. While Explorer uses it, it can only be renamed; then
/// a later start deletes it.
fn drop_menu_dll() {
    let p = menu_dll();
    if std::fs::remove_file(&p).is_err() && p.exists() {
        let n = (1..100).map(|n| p.with_extension(format!("old{n}"))).find(|o| std::fs::remove_file(o).is_ok() || !o.exists());
        if let Some(n) = n {
            let _ = std::fs::rename(&p, n);
        }
    }
}

/// Deletes the ones Explorer has let go of.
pub fn tidy_menu() {
    let dir = menu_dll();
    for e in std::fs::read_dir(dir.parent().unwrap_or(Path::new("."))).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.strip_prefix("CreelMenu.old").is_some_and(|r| r.bytes().all(|b| b.is_ascii_digit())) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Whether Explorer's menus are as this version makes them.
pub fn menu_current() -> bool {
    MENU_DLL.is_empty() || std::fs::read(menu_dll()).is_ok_and(|b| b == MENU_DLL)
}

fn install_drop_menu(on: bool) -> Result<()> {
    let class = format!(r"Software\Classes\CLSID\{MENU_CLASS}");
    for k in DROP_KEYS.iter().copied().chain([class.as_str()]) {
        remove_key(k);
    }
    if !on {
        drop_menu_dll();
        return Ok(());
    }
    if MENU_DLL.is_empty() {
        return Ok(());
    }
    if !menu_current() {
        drop_menu_dll();
        std::fs::write(menu_dll(), MENU_DLL).map_err(|e| windows::core::Error::new(E_ACCESSDENIED, e.to_string()))?;
    }
    set_reg(&class, "", "Creel")?;
    set_reg(&class, "Program", &std::env::current_exe().unwrap_or_default().to_string_lossy())?;
    set_reg(&format!(r"{class}\InprocServer32"), "", &menu_dll().to_string_lossy())?;
    set_reg(&format!(r"{class}\InprocServer32"), "ThreadingModel", "Apartment")?;
    for k in DROP_KEYS {
        set_reg(k, "", MENU_CLASS)?;
    }
    Ok(())
}

pub fn install_menu(on: bool) -> Result<()> {
    let exe = std::env::current_exe().unwrap_or_default();
    let exe = exe.to_string_lossy();
    for (key, archive) in menu_keys() {
        remove_key(&key);
        if !on {
            continue;
        }
        set_reg(&key, "MUIVerb", "Creel")?;
        set_reg(&key, "Icon", &format!("\"{exe}\""))?;
        set_reg(&key, "SubCommands", "")?;
        // Lets it stay for more than 15 files at once.
        set_reg(&key, "MultiSelectModel", "Player")?;
        let mut items: Vec<_> = MENU_ADD.to_vec();
        if archive {
            items.splice(0..0, MENU_EXTRACT.iter().copied());
        }
        for (id, label, args) in items {
            let k = format!(r"{key}\shell\{id}");
            set_reg(&k, "MUIVerb", label)?;
            set_reg(&k, "MultiSelectModel", "Player")?;
            set_reg(&format!(r"{k}\command"), "", &format!("\"{exe}\" {args}"))?;
        }
    }
    let r = install_drop_menu(on);
    refresh_shell();
    r
}

/// Lists Creel under "Open with" and in Windows' default apps.
pub fn install_open_with(on: bool) -> Result<()> {
    const APP: &str = r"Software\Classes\Creel.Archive";
    const CAP: &str = r"Software\Creel\Capabilities";
    let exe = std::env::current_exe().unwrap_or_default();
    let exe = exe.to_string_lossy();
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &hs(APP));
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, w!(r"Software\Creel"));
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, w!(r"Software\RegisteredApplications"), w!("Creel"));
    }
    if on {
        set_reg(APP, "", "Archive")?;
        set_reg(&format!(r"{APP}\DefaultIcon"), "", &format!("\"{exe}\",0"))?;
        set_reg(&format!(r"{APP}\shell\open\command"), "", &format!("\"{exe}\" \"%1\""))?;
        set_reg(CAP, "ApplicationName", "Creel")?;
        set_reg(CAP, "ApplicationDescription", "Opens and makes archives")?;
        set_reg(r"Software\RegisteredApplications", "Creel", CAP)?;
    }
    for e in menu_extensions() {
        let k = format!(r"Software\Classes\.{e}\OpenWithProgids");
        if on {
            set_reg(&k, "Creel.Archive", "")?;
            set_reg(&format!(r"{CAP}\FileAssociations"), &format!(".{e}"), "Creel.Archive")?;
        } else {
            unsafe {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &hs(&k), w!("Creel.Archive"));
            }
        }
    }
    refresh_shell();
    Ok(())
}

pub fn open_with_installed() -> bool {
    let mut n = 0;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\RegisteredApplications"), w!("Creel"), RRF_RT_REG_SZ, None, None, Some(&mut n)).is_ok()
    }
}

/// Date and time the way this PC is set to write them.
pub fn date_text(ticks: u64) -> String {
    use windows::Win32::Globalization::*;
    if ticks == 0 {
        return String::new();
    }
    let (y, mo, d, h, mi, s) = platform::civil_from_ticks(platform::utc_to_local(ticks));
    let t = SYSTEMTIME { wYear: y.clamp(1601, 9999) as u16, wMonth: mo as u16, wDay: d as u16, wHour: h as u16, wMinute: mi as u16, wSecond: s as u16, ..Default::default() };
    let mut a = [0u16; 64];
    let mut b = [0u16; 64];
    unsafe {
        GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&t), None, Some(&mut a), None);
        GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&t), None, Some(&mut b));
    }
    format!("{} {}", from_wide(&a), from_wide(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The jobs handed to Windows: new folder, copy, rename, move, recycle, delete.
    #[test]
    fn file_ops() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let d = std::env::temp_dir().join(format!("creel-ops-{}", std::process::id()));
        let to = d.join("to");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "a").unwrap();
        macro_rules! run {
            ($op:expr) => {
                assert!(file_op(HWND::default(), $op).unwrap())
            };
        }
        run!(FileOp::NewFolder(&d, "to"));
        run!(FileOp::Copy(&[d.join("a.txt")], &to));
        run!(FileOp::Rename(&to.join("a.txt"), "b.txt"));
        assert!(to.join("b.txt").is_file() && d.join("a.txt").is_file());
        run!(FileOp::Move(&[to.join("b.txt")], &d));
        assert!(d.join("b.txt").is_file() && !to.join("b.txt").exists());
        run!(FileOp::Delete(&[d.join("a.txt")], false));
        run!(FileOp::Delete(&[d.join("b.txt")], true));
        assert!(!d.join("a.txt").exists() && !d.join("b.txt").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
