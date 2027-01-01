#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod console;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod start;
#[cfg(windows)]
mod ui;

// The parts of the window code that don't need Windows get tested anywhere.
#[cfg(all(test, not(windows)))]
#[path = "ui/model.rs"]
#[allow(dead_code)]
mod model;

#[cfg(windows)]
fn main() {
    start::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Creel runs on Windows.");
}
