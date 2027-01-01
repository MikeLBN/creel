//! Creel for terminals: starts Creel.exe next to it, waits for it, and passes
//! its exit code on. A terminal doesn't wait for Creel.exe itself, which is
//! what keeps console windows from flashing up everywhere else.

use std::process::{Command, exit};

#[cfg(windows)]
mod sys {
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(f: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }
    unsafe extern "system" fn stay(_: u32) -> i32 {
        1
    }
    /// Creel stops on Ctrl+C and tidies up. Until then, this waits.
    pub fn stay_on_ctrl_c() {
        unsafe { SetConsoleCtrlHandler(Some(stay), 1) };
    }
}

fn main() {
    #[cfg(windows)]
    sys::stay_on_ctrl_c();
    let creel = std::env::current_exe().unwrap_or_default().with_file_name("Creel.exe");
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        args.push("--help".into());
    }
    match Command::new(&creel).args(args).env("CREELC", "1").status() {
        Ok(s) => exit(s.code().unwrap_or(2)),
        Err(e) => {
            eprintln!("{}: {e}\ncreelc.exe needs Creel.exe next to it.", creel.display());
            exit(2)
        }
    }
}
