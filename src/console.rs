//! The command line side. The program belongs to the desktop, so it never
//! opens a console of its own: it writes to the one it was started from, or
//! to wherever its output was sent.

use crate::settings::Settings;
use crate::ui::win::*;
use creel_engine::cli::{self, Command, Outcome, Talk, Verb};
use creel_engine::extract::{Choice, Conflict, size_text};
use creel_engine::Ctx;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use windows::Win32::Globalization::{CP_UTF8, WideCharToMultiByte};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Console::*;

/// Set by creelc.exe, which waits for the end: only then can questions be
/// asked, since a terminal doesn't wait for the program itself.
const WAITS: &str = "CREELC";

static CTX: OnceLock<Arc<Ctx>> = OnceLock::new();

unsafe extern "system" fn stopped(_: u32) -> windows::core::BOOL {
    if let Some(c) = CTX.get() {
        c.cancel.store(true, Relaxed);
    }
    true.into()
}

fn attach() {
    unsafe {
        let all = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
        let had = all.map(|n| GetStdHandle(n).unwrap_or_default());
        let attached = AttachConsole(ATTACH_PARENT_PROCESS).is_ok();
        for (n, h) in all.into_iter().zip(had) {
            if !h.is_invalid() && GetFileType(h) != FILE_TYPE_UNKNOWN {
                let _ = SetStdHandle(n, h);
            } else if attached {
                let name = if n == STD_INPUT_HANDLE { w!("CONIN$") } else { w!("CONOUT$") };
                let access = GENERIC_READ.0 | GENERIC_WRITE.0;
                if let Ok(h) = CreateFileW(name, access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) {
                    let _ = SetStdHandle(n, h);
                }
            }
        }
        let _ = SetConsoleCtrlHandler(Some(stopped), true);
    }
}

fn is_console(n: STD_HANDLE) -> bool {
    let mut m = CONSOLE_MODE(0);
    unsafe { GetStdHandle(n).is_ok_and(|h| GetConsoleMode(h, &mut m).is_ok()) }
}

struct Terminal {
    quiet: bool,
    utf8: bool,
    asks: bool,
    /// Whether output shows on screen, and the length of the progress line.
    screen: bool,
    line: Mutex<usize>,
}

impl Terminal {
    fn write(&self, to: STD_HANDLE, s: &str) {
        let s = s.replace('\n', "\r\n");
        // A console takes any letter. Programs reading along expect the
        // code page of the console.
        let bytes = if self.utf8 || is_console(to) { s.into_bytes() } else { encoded(&s) };
        let _ = if to == STD_ERROR_HANDLE { std::io::stderr().write_all(&bytes) } else { std::io::stdout().write_all(&bytes).and_then(|_| std::io::stdout().flush()) };
    }

    fn clear(&self, n: &mut usize) {
        if *n > 0 {
            self.write(STD_OUTPUT_HANDLE, &format!("\r{:1$}\r", "", *n));
            *n = 0;
        }
    }

    fn say(&self, to: STD_HANDLE, s: &str) {
        if !self.quiet {
            let mut n = self.line.lock().unwrap();
            self.clear(&mut n);
            self.write(to, &format!("{s}\n"));
        }
    }

    fn progress(&self, c: &Ctx) {
        let (done, total) = (c.done.load(Relaxed) as f64, c.total.load(Relaxed) as f64);
        if total == 0.0 {
            return;
        }
        let part = *c.part.lock().unwrap_or_else(|e| e.into_inner());
        let share = if part.share > 0.0 { part.share } else { 1.0 };
        let name = c.current.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let s = format!("{:3.0}%  {}", (part.before + share * (done / total).min(1.0)) * 100.0, name);
        let s: String = s.chars().take(76).collect();
        let mut n = self.line.lock().unwrap();
        let now = s.chars().count();
        self.write(STD_OUTPUT_HANDLE, &format!("\r{s:0$}", *n));
        *n = now;
    }

    fn answer(&self, question: &str) -> Option<String> {
        let mut n = self.line.lock().unwrap();
        self.clear(&mut n);
        self.write(STD_OUTPUT_HANDLE, question);
        let mut s = String::new();
        // Nothing at all means the input has ended.
        (std::io::stdin().lock().read_line(&mut s).ok()? > 0).then(|| s.trim_end_matches(['\r', '\n']).to_string())
    }
}

fn encoded(s: &str) -> Vec<u8> {
    let page = match unsafe { GetConsoleOutputCP() } {
        0 => CP_UTF8,
        p => p,
    };
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut out = vec![0u8; w.len() * 4 + 4];
    let n = unsafe { WideCharToMultiByte(page, 0, &w, Some(&mut out), None, None) };
    out.truncate(n.max(0) as usize);
    out
}

impl Talk for Terminal {
    fn can_ask(&self) -> bool {
        self.asks
    }
    fn conflict(&self, c: &Conflict) -> Choice {
        let old = std::fs::metadata(c.existing).map_or(0, |m| m.len());
        let q = format!(
            "{} is there already: {}, and {} in the archive.\nReplace it? (Y)es, (N)o, (A)ll, (S)kip all, (K)eep both, (Q)uit: ",
            c.existing.display(),
            size_text(old),
            size_text(c.entry.size.unwrap_or(0))
        );
        loop {
            match self.answer(&q).map(|a| a.to_lowercase()).as_deref() {
                Some("y") => return Choice::Replace,
                Some("n") => return Choice::Skip,
                Some("a") => return Choice::ReplaceAll,
                Some("s") => return Choice::SkipAll,
                Some("k") => return Choice::Rename,
                Some("q") | None => return Choice::Cancel,
                _ => {}
            }
        }
    }
    fn password(&self, name: &str, wrong: bool) -> Option<String> {
        if !self.asks {
            return None;
        }
        unsafe {
            let h = GetStdHandle(STD_INPUT_HANDLE).ok()?;
            let mut m = CONSOLE_MODE(0);
            let _ = GetConsoleMode(h, &mut m);
            let _ = SetConsoleMode(h, m & !ENABLE_ECHO_INPUT);
            let a = self.answer(&format!("{}Password for {name}: ", if wrong { "That's not it. " } else { "" }));
            let _ = SetConsoleMode(h, m);
            self.write(STD_OUTPUT_HANDLE, "\n");
            a.filter(|a| !a.is_empty())
        }
    }
    fn sure(&self, question: &str) -> bool {
        self.answer(&format!("{question} Go on (y/n)? ")).is_some_and(|a| a.eq_ignore_ascii_case("y"))
    }
    fn print(&self, line: &str) {
        self.say(STD_OUTPUT_HANDLE, line);
    }
    fn route(&self, _: &Path, _: &Path) {}
}

/// Runs a command line and returns the exit code.
pub fn main(args: &[String]) -> i32 {
    attach();
    std::panic::set_hook(Box::new(|_| {}));
    let asks = std::env::var_os(WAITS).is_some();
    let quiet = args.iter().any(|a| a == "--quiet" || a == "-bso0");
    let utf8 = args.iter().any(|a| a.eq_ignore_ascii_case("-sccutf-8"));
    let screen = asks && is_console(STD_OUTPUT_HANDLE);
    let t = Arc::new(Terminal { quiet, utf8, asks: asks && is_console(STD_INPUT_HANDLE), screen, line: Mutex::new(0) });
    if args[0].starts_with(['-', '/']) {
        t.write(STD_OUTPUT_HANDLE, cli::HELP);
        return 0;
    }
    let mut c = match cli::parse(args) {
        Ok(c) => c,
        Err(e) => {
            t.say(STD_ERROR_HANDLE, &format!("{e}\n--help lists the commands and switches."));
            if args.iter().any(|a| a == "--window") {
                crate::ui::controls::problem(HWND::default(), "This command line doesn't work", &e);
            }
            return 7;
        }
    };
    c.mark = Settings::load().on("mark", true);
    let out = if c.window { window::run(c) } else { work(c, &t) };
    for (n, why) in &out.notes {
        t.say(STD_ERROR_HANDLE, &format!("{n}: {why}"));
    }
    if !out.text.is_empty() {
        t.say(if out.code > 1 { STD_ERROR_HANDLE } else { STD_OUTPUT_HANDLE }, &out.text);
    }
    out.code
}

const PANIC: &str = "The archive's data confused the program badly. It is probably damaged.";

fn work(c: Command, t: &Arc<Terminal>) -> Outcome {
    let ctx = CTX.get_or_init(Arc::default).clone();
    let shows = t.screen && !t.quiet && c.progress && c.verb != Verb::List;
    let (t2, ctx2) = (t.clone(), ctx.clone());
    let j = std::thread::Builder::new().stack_size(16 << 20).spawn(move || cli::run(&c, &ctx2, &*t2));
    let Ok(j) = j else { return failed("There isn't enough memory.") };
    let mut n = 0;
    while !j.is_finished() {
        std::thread::sleep(Duration::from_millis(if n < 20 { 5 } else { 100 }));
        n += 1;
        // Short jobs end before there is anything to tell.
        if shows && n > 23 {
            t.progress(&ctx);
        }
    }
    t.clear(&mut t.line.lock().unwrap());
    j.join().unwrap_or_else(|_| failed(PANIC))
}

fn failed(s: &str) -> Outcome {
    Outcome { code: 2, text: s.into(), notes: vec![] }
}

/// The same work behind Creel's progress window, with its questions.
mod window {
    use super::*;
    use crate::ui::{app, controls, dialogs, icons, job};
    use std::cell::RefCell;

    struct Asks<'a>(&'a job::Worker);

    impl Talk for Asks<'_> {
        fn can_ask(&self) -> bool {
            true
        }
        fn conflict(&self, c: &Conflict) -> Choice {
            self.0.conflict(c)
        }
        fn password(&self, name: &str, wrong: bool) -> Option<String> {
            let name = name.to_string();
            self.0.ask(move |_, h| dialogs::password(h, &name, wrong)).flatten()
        }
        fn sure(&self, question: &str) -> bool {
            let q = question.to_string();
            self.0.ask(move |_, h| controls::message(h, (icons::WARNING, controls::Tone::Warn), "This could be a trap", &q, &["Stop", "Go on"])).flatten() == Some(1)
        }
        fn print(&self, _: &str) {}
        fn route(&self, from: &Path, to: &Path) {
            self.0.route(from, to);
        }
    }

    thread_local! {
        static RESULT: RefCell<Option<Outcome>> = const { RefCell::new(None) };
    }

    pub fn run(c: Command) -> Outcome {
        crate::start::prepare();
        app::register();
        app::create(Settings::load(), false);
        app::post(move |a| {
            let name = c.archives[0].file_name().unwrap_or_default().to_string_lossy().into_owned();
            let (title, icon) = match c.verb {
                Verb::Add => (format!("Compressing to {name}"), icons::COMPRESS),
                Verb::Test => (format!("Testing {name}"), icons::TEST),
                Verb::Extract | Verb::Flat => (format!("Extracting {name}"), icons::EXTRACT),
                _ => (format!("Changing {name}"), icons::COMPRESS),
            };
            let about = job::about(title, icon, c.archives[0].to_string_lossy(), "").extra(c.verb == Verb::Add || c.archives.len() > 1);
            let test = c.verb == Verb::Test;
            job::run(a, about, move |w| cli::run(&c, &w.ctx, &Asks(w)), move |a, r| {
                let o = r.unwrap_or_else(|| failed(PANIC));
                let h = HWND::default();
                match o.code {
                    255 => {}
                    0 if test => drop(controls::message(h, (icons::DONE, controls::Tone::Good), "No damage found", &o.text, &["OK"])),
                    0 => {}
                    _ if o.notes.is_empty() => controls::problem(h, "That didn't work", &o.text),
                    _ => dialogs::report(h, "Not everything came out right", &o.text, &o.notes, false),
                }
                RESULT.with(|r| *r.borrow_mut() = Some(o));
                a.quit();
            });
        });
        app::pump();
        RESULT.with(|r| r.borrow_mut().take()).unwrap_or_else(|| Outcome { code: 255, text: "Canceled.".into(), notes: vec![] })
    }
}
