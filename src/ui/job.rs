//! Work on a thread of its own, with a progress window and questions back to
//! the person.

use super::app::{App, post};
use super::controls::*;
use super::draw::*;
use super::icons;
use super::win::*;
use creel_engine::extract::{Choice, Conflict, size_text};
use creel_engine::{Ctx, Error, Result};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

/// Given to the work so that it can report and ask.
#[derive(Clone)]
pub struct Worker {
    pub ctx: Arc<Ctx>,
    id: usize,
}

thread_local! {
    static WINDOWS: RefCell<Vec<(usize, Rc<Dialog>)>> = const { RefCell::new(vec![]) };
}

fn window_of(id: usize) -> Option<Rc<Dialog>> {
    WINDOWS.with(|w| w.borrow().iter().find(|(i, _)| *i == id).map(|(_, d)| d.clone()))
}

impl Worker {
    /// Runs `f` on the window's thread and waits for the answer.
    pub fn ask<T: Send + 'static>(&self, f: impl FnOnce(&'static App, HWND) -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = sync_channel(1);
        let id = self.id;
        post(move |app| {
            let owner = match window_of(id) {
                Some(d) => {
                    d.show();
                    d.h
                }
                None => app.h,
            };
            let _ = tx.send(f(app, owner));
        });
        rx.recv().ok()
    }

    pub fn conflict(&self, c: &Conflict) -> Choice {
        let (old, e) = (c.existing.to_path_buf(), c.entry.clone());
        self.ask(move |_, owner| super::dialogs::conflict(owner, &old, &e)).unwrap_or(Choice::Cancel)
    }

    /// Runs `f` again with a new password for as long as one is needed.
    pub fn with_password<T>(&self, name: &str, mut f: impl FnMut(Option<&str>) -> Result<T>) -> Result<T> {
        let mut pw: Option<String> = None;
        loop {
            match f(pw.as_deref()) {
                Err(e @ (Error::Password | Error::WrongPassword)) => {
                    let wrong = matches!(e, Error::WrongPassword);
                    let name = name.to_string();
                    pw = self.ask(move |_, o| super::dialogs::password(o, &name, wrong)).flatten();
                    if pw.is_none() {
                        return Err(Error::Cancelled);
                    }
                }
                r => return r,
            }
        }
    }
}

pub struct Job<T> {
    result: Rc<RefCell<Option<T>>>,
    dialog: Rc<Dialog>,
    id: usize,
}

type Work<T> = Box<dyn FnOnce(&Worker) -> T + Send>;

fn start<T: Send + 'static>(app: &'static App, title: &str, work: Work<T>, done: Box<dyn FnOnce(&'static App, Option<T>)>) -> Job<T> {
    thread_local! {
        static NEXT: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
    }
    let id = NEXT.with(|n| n.replace(n.get() + 1));
    let ctx = Arc::new(Ctx::default());
    let visible = unsafe { IsWindowVisible(app.h).as_bool() };
    let owner = if visible { app.h } else { HWND::default() };
    let d = window(owner, title, ctx.clone());
    WINDOWS.with(|w| w.borrow_mut().push((id, d.clone())));
    unsafe {
        // Quick jobs finish before a window would only flash up.
        SetTimer(Some(d.h), 1, 250, None);
    }
    let result = Rc::new(RefCell::new(None));
    // What goes to the other thread is only a number; the rest stays here.
    PENDING.with(|p| p.borrow_mut().push((id, Box::new(done) as Box<dyn std::any::Any>)));
    let w = Worker { ctx, id };
    std::thread::Builder::new()
        .name("job".into())
        .stack_size(4 << 20)
        .spawn(move || {
            // A library that trips over a hostile file must not take the
            // program with it.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&w))).ok();
            post(move |app| {
                close(id);
                let f = PENDING.with(|p| {
                    let mut p = p.borrow_mut();
                    p.iter().position(|(i, _)| *i == id).map(|i| p.swap_remove(i).1)
                });
                if let Some(f) = f
                    && let Ok(f) = f.downcast::<Box<dyn FnOnce(&'static App, Option<T>)>>()
                {
                    f(app, r);
                }
            });
        })
        .expect("thread");
    Job { result, dialog: d, id }
}

thread_local! {
    static PENDING: RefCell<Vec<(usize, Box<dyn std::any::Any>)>> = const { RefCell::new(vec![]) };
}

fn close(id: usize) {
    let d = window_of(id);
    WINDOWS.with(|w| w.borrow_mut().retain(|(i, _)| *i != id));
    if let Some(d) = d {
        d.on.borrow_mut().take();
        unsafe {
            let _ = DestroyWindow(d.h);
        }
    }
}

pub fn any_running() -> bool {
    WINDOWS.with(|w| !w.borrow().is_empty())
}

/// Work that goes on next to everything else. `done` gets `None` when the
/// work crashed.
pub fn run<T: Send + 'static>(
    app: &'static App,
    title: &str,
    work: impl FnOnce(&Worker) -> T + Send + 'static,
    done: impl FnOnce(&'static App, Option<T>) + 'static,
) {
    start(app, title, Box::new(work), Box::new(done));
}

/// Work that everything else waits for.
pub fn wait<T: Send + 'static>(app: &'static App, title: &str, work: impl FnOnce(&Worker) -> T + Send + 'static) -> Option<T> {
    let slot: Rc<RefCell<Option<Option<T>>>> = Rc::default();
    let s2 = slot.clone();
    let j = start(app, title, Box::new(work), Box::new(move |_, r| *s2.borrow_mut() = Some(r)));
    let _ = (&j.result, &j.dialog, j.id);
    unsafe {
        let had = IsWindowEnabled(app.h).as_bool();
        let _ = EnableWindow(app.h, false);
        let mut m = MSG::default();
        while slot.borrow().is_none() {
            if !GetMessageW(&mut m, None, 0, 0).as_bool() {
                PostQuitMessage(m.wParam.0 as i32);
                break;
            }
            if !super::app::before(&m) {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        if had {
            let _ = EnableWindow(app.h, true);
        }
    }
    slot.borrow_mut().take().flatten()
}

fn window(owner: HWND, title: &str, ctx: Arc<Ctx>) -> Rc<Dialog> {
    let (w, h) = (480.0, 176.0);
    let d = Dialog::new(owner, title, (w, h), true);
    d.add(Item::Icon(icons::COMPRESS, r(20.0, 20.0, 24.0, 24.0), Tone::Accent));
    d.text(title, r(56.0, 18.0, w - 76.0, 28.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    let name = d.text("", r(20.0, 56.0, w - 40.0, 20.0), BODY, Tone::Dim);
    let bar = d.add(Item::Bar(r(20.0, 86.0, w - 40.0, 6.0), -1.0));
    let info = d.text("", r(20.0, 102.0, w - 40.0, 20.0), SMALL, Tone::Dim);
    let cancel = d.button(IDCANCEL.0, "Cancel", None, Kind::Standard, r(w - 110.0, h - 48.0, 90.0, 32.0));
    let t0 = Instant::now();
    let shown = std::cell::Cell::new(false);
    let speed = std::cell::Cell::new((0u64, Instant::now(), 0f64));
    *d.on.borrow_mut() = Some(Box::new(move |d, id, code| {
        if id == IDCANCEL.0 && code == 0 {
            ctx.cancel.store(true, Relaxed);
            set_text(cancel, "Canceling...");
            unsafe {
                let _ = EnableWindow(cancel, false);
            }
            return;
        }
        if id != -1 {
            return;
        }
        if !shown.get() && t0.elapsed().as_millis() >= 240 {
            shown.set(true);
            super::app::reveal();
            veil(d.h, true);
            unsafe {
                let _ = ShowWindow(d.h, SW_SHOWNOACTIVATE);
                unveil(d.h);
                SetTimer(Some(d.h), 1, 100, None);
            }
        }
        let (done, total) = (ctx.done.load(Relaxed), ctx.total.load(Relaxed));
        // A running average, so that the time left doesn't jump about.
        let (last, at, mut rate) = speed.get();
        let dt = at.elapsed().as_secs_f64();
        if dt >= 0.5 {
            let now = done.saturating_sub(last) as f64 / dt;
            rate = if rate == 0.0 { now } else { rate * 0.75 + now * 0.25 };
            speed.set((done, Instant::now(), rate));
        }
        d.set_text(name, &ctx.current.lock().unwrap());
        let v = if total > 0 { (done as f64 / total as f64) as f32 } else { -1.0 };
        if let Some(Item::Bar(_, x)) = d.items.borrow_mut().get_mut(bar) {
            *x = v;
        }
        let mut s = String::new();
        if done > 0 {
            s = size_text(done);
            if total > done {
                s += &format!(" of {}", size_text(total));
            }
        }
        if rate > 0.0 {
            s += &format!(", {} per second", size_text(rate as u64));
            if total > done && t0.elapsed().as_secs() >= 2 {
                s += &format!(", {} left", time_text((total - done) as f64 / rate));
            }
        }
        d.set_text(info, &s);
        redraw(d.h);
    }));
    d
}

fn time_text(s: f64) -> String {
    let s = s.ceil() as u64;
    match s {
        0..=1 => "1 second".into(),
        2..=59 => format!("{s} seconds"),
        60..=119 => "1 minute".into(),
        120..=3599 => format!("{} minutes", s.div_ceil(60)),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}
