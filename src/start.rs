//! The command line, which Explorer's right-click menu uses.

use crate::settings::Settings;
use crate::ui::actions::{self, Into};
use crate::ui::{app, model::Loc, net, shell, update, win::*};
use creel_engine::create::{Format, Options};
use creel_engine::extract::{Overwrite, free_name};
use std::path::PathBuf;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::*;

pub fn main() {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if creel_engine::cli::is_command(&args) {
        std::process::exit(crate::console::main(&args));
    }
    prepare();
    let (verb, rest) = match args.split_first() {
        Some((v, rest)) if v.starts_with("--") => (v.as_str(), rest),
        _ => ("", &args[..]),
    };
    let full = |s: &String| std::path::absolute(s).unwrap_or_else(|_| PathBuf::from(s));
    let mut paths: Vec<PathBuf> = rest.iter().map(full).collect();
    let settings = Settings::load();

    if matches!(verb, "--extract-ask" | "--extract-here" | "--extract-folder" | "--add-ask" | "--add-7z" | "--add-zip") && !paths.is_empty() {
        let Some(all) = collect(verb, paths) else { return };
        app::register();
        app::create(settings, false);
        let v = verb.to_string();
        app::post(move |a| job(a, &v, all));
        return app::pump();
    }

    if verb.is_empty() && settings.on("one_window", true) && !paths.is_empty() {
        if let Some(h) = app::other_window() {
            paths.retain(|p| !app::hand_over(h, p));
            if paths.is_empty() {
                return;
            }
        }
    }
    update::tidy();
    actions::tidy();
    // The program may have been moved since the menu was set up.
    let me = std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned();
    if shell::menu_target().is_some_and(|t| !t.eq_ignore_ascii_case(&me)) {
        let _ = shell::install_menu(true);
        if shell::open_with_installed() {
            let _ = shell::install_open_with(true);
        }
    }
    app::register();
    let folder = settings.text("folder", "");
    let second = settings.on("split", false).then(|| settings.text("folder2", ""));
    // Another computer isn't asked before the window is there.
    let there = |f: &str| !f.is_empty() && (net::remote(f) || PathBuf::from(f).is_dir());
    let a = app::create(settings, true);
    let start = match PathBuf::from(&folder) {
        p if there(&folder) => Loc::disk(&p),
        _ => shell::known_folder(&FOLDERID_Downloads).filter(|p| p.is_dir()).map_or(Loc::drives(), |p| Loc::disk(&p)),
    };
    let first = paths.first().cloned();
    let start = match &first {
        Some(p) if p.is_dir() => Loc::disk(p),
        Some(p) => p.parent().map_or(start, Loc::disk),
        None => start,
    };
    a.awaits_archive.set(first.as_ref().is_some_and(|p| !p.is_dir()));
    a.open_tab(start, true);
    if let Some(f) = second {
        a.set_split(true, Some(if there(&f) { Loc::disk(&PathBuf::from(f)) } else { Loc::drives() }));
    }
    for (i, p) in paths.iter().enumerate() {
        if i > 0 || !p.is_dir() {
            a.visit(&p.to_string_lossy(), i > 0);
        }
    }
    if verb == "--updated" {
        a.say(format!("Updated to {}", update::VERSION));
    }
    if a.settings.borrow().text("seen", "") != update::VERSION {
        a.settings.borrow_mut().set("seen", update::VERSION);
        shell::icon_changed();
    }
    update::daily(a);
    app::pump();
}

/// What windows need before the first one opens.
pub fn prepare() {
    unsafe {
        let _ = OleInitialize(None);
        let c = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES | ICC_BAR_CLASSES };
        let _ = InitCommonControlsEx(&c);
    }
}

fn job(a: &'static app::App, verb: &str, list: Vec<PathBuf>) {
    let dir = list[0].parent().map(PathBuf::from).unwrap_or_default();
    match verb {
        "--extract-ask" => actions::extract_files(a, list, &dir),
        "--extract-here" => actions::extract_to(a, list, Into::Beside, Overwrite::Ask, false, false),
        "--extract-folder" => actions::extract_to(a, list, Into::BesideOwn, Overwrite::Ask, false, false),
        "--add-ask" => actions::compress_files(a, list),
        v => {
            let (format, ext) = if v == "--add-7z" { (Format::SevenZ, ".7z") } else { (Format::Zip, ".zip") };
            let mut n = actions::base_name(&list).into_os_string();
            n.push(ext);
            actions::compress_to(a, list, free_name(&PathBuf::from(n)), Options { format, ..Default::default() }, false);
        }
    }
}

const GATHER: PCWSTR = w!("CreelGather");

thread_local! {
    static GOT: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(vec![]) };
}

unsafe extern "system" fn gather_proc(h: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    match m {
        WM_COPYDATA => {
            let c = unsafe { &*(b.0 as *const COPYDATASTRUCT) };
            let w = unsafe { std::slice::from_raw_parts(c.lpData as *const u16, c.cbData as usize / 2) };
            GOT.with(|g| g.borrow_mut().push(PathBuf::from(String::from_utf16_lossy(w))));
            unsafe { SetTimer(Some(h), 1, 400, None) };
            LRESULT(1)
        }
        WM_TIMER => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, a, b) },
    }
}

/// Explorer starts the program once for every selected file. The first one
/// collects the files of all the others, so that they end up in one job.
/// Returns `None` in the others.
fn collect(verb: &str, paths: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStrExt;
    let title = hs(verb);
    unsafe {
        let _m = CreateMutexW(None, true, &hs(&format!("Creel{verb}"))).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            for _ in 0..60 {
                if let Ok(h) = FindWindowExW(Some(HWND_MESSAGE), None, GATHER, &title) {
                    for p in &paths {
                        let w: Vec<u16> = p.as_os_str().encode_wide().collect();
                        let c = COPYDATASTRUCT { dwData: 1, cbData: w.len() as u32 * 2, lpData: w.as_ptr() as _ };
                        SendMessageW(h, WM_COPYDATA, None, Some(LPARAM(&c as *const _ as isize)));
                    }
                    return None;
                }
                Sleep(25);
            }
            // The first one is past collecting: this is a new job.
            return Some(paths);
        }
        let c = WNDCLASSW { lpfnWndProc: Some(gather_proc), hInstance: instance(), lpszClassName: GATHER, ..Default::default() };
        RegisterClassW(&c);
        GOT.with(|g| *g.borrow_mut() = paths);
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), GATHER, &title, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(instance()), None).ok()?;
        SetTimer(Some(h), 1, 400, None);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
        let _ = DestroyWindow(h);
        let _ = CloseHandle(_m);
        let mut v = GOT.with(|g| std::mem::take(&mut *g.borrow_mut()));
        v.sort_by(|a, b| crate::ui::model::natural(&a.to_string_lossy(), &b.to_string_lossy()));
        v.dedup();
        Some(v)
    }
}
