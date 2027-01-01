//! Work on a thread of its own, with a progress window and questions back to
//! the person.

use super::app::{App, post};
use super::controls::*;
use super::draw::*;
use super::icons::{self, Icon};
use super::win::*;
use creel_engine::extract::{Choice, Conflict, size_text};
use creel_engine::{Ctx, Error, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::sync_channel;
use std::time::Instant;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

/// Given to the work so that it can report and ask.
#[derive(Clone)]
pub struct Worker {
    pub ctx: Arc<Ctx>,
    id: usize,
    route: Arc<Mutex<(String, String)>>,
    /// Waiting for an answer, which doesn't count as time worked.
    asking: Arc<AtomicBool>,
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
        self.asking.store(true, Relaxed);
        let r = rx.recv().ok();
        self.asking.store(false, Relaxed);
        r
    }

    /// Shows where the work reads from and writes to now.
    pub fn route(&self, from: &std::path::Path, to: &std::path::Path) {
        *self.route.lock().unwrap_or_else(|e| e.into_inner()) = (from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned());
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

fn start<T: Send + 'static>(app: &'static App, about: About, work: Work<T>, done: Box<dyn FnOnce(&'static App, Option<T>)>) -> Job<T> {
    thread_local! {
        static NEXT: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
    }
    let id = NEXT.with(|n| n.replace(n.get() + 1));
    let ctx = Arc::new(Ctx::default());
    let visible = unsafe { IsWindowVisible(app.h).as_bool() };
    let owner = if visible { app.h } else { HWND::default() };
    let (route, asking) = (Arc::default(), Arc::default());
    let d = window(owner, about, ctx.clone(), Arc::clone(&route), Arc::clone(&asking));
    WINDOWS.with(|w| w.borrow_mut().push((id, d.clone())));
    unsafe {
        // Quick jobs finish before a window would only flash up.
        SetTimer(Some(d.h), 1, 250, None);
    }
    let result = Rc::new(RefCell::new(None));
    // What goes to the other thread is only a number; the rest stays here.
    PENDING.with(|p| p.borrow_mut().push((id, Box::new(done) as Box<dyn std::any::Any>)));
    let w = Worker { ctx, id, route, asking };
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
    about: impl Into<About>,
    work: impl FnOnce(&Worker) -> T + Send + 'static,
    done: impl FnOnce(&'static App, Option<T>) + 'static,
) {
    start(app, about.into(), Box::new(work), Box::new(done));
}

/// Work that everything else waits for.
pub fn wait<T: Send + 'static>(app: &'static App, about: impl Into<About>, work: impl FnOnce(&Worker) -> T + Send + 'static) -> Option<T> {
    let slot: Rc<RefCell<Option<Option<T>>>> = Rc::default();
    let s2 = slot.clone();
    let j = start(app, about.into(), Box::new(work), Box::new(move |_, r| *s2.borrow_mut() = Some(r)));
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

/// What a progress window tells about its work.
#[derive(Default)]
pub struct About {
    title: String,
    icon: Option<Icon>,
    from: String,
    to: String,
    extra: bool,
}

/// The full window, with speed and time left.
pub fn about(title: impl Into<String>, icon: Icon, from: impl Into<String>, to: impl Into<String>) -> About {
    About { title: title.into(), icon: Some(icon), from: from.into(), to: to.into(), extra: false }
}

impl About {
    /// Has a third line of facts: the size of the archive being made, or
    /// which of several parts it's at.
    pub fn extra(mut self, on: bool) -> About {
        self.extra = on;
        self
    }
}

/// Work that is over soon, in a small window.
impl From<&str> for About {
    fn from(s: &str) -> About {
        About { title: s.into(), ..Default::default() }
    }
}

impl From<&String> for About {
    fn from(s: &String) -> About {
        s.as_str().into()
    }
}

/// Turns what the work has counted into speed and time left.
#[derive(Default)]
struct Meter {
    /// Seconds worked, without the time spent waiting for answers.
    time: f64,
    bytes: u64,
    last: u64,
    recent: VecDeque<(f64, u64)>,
    way: VecDeque<(f64, f64)>,
    speed: f64,
    points: Vec<(f32, f32)>,
    sampled: f64,
}

impl Meter {
    /// `part` is how much of the whole is done, when that is known.
    fn tick(&mut self, dt: f64, done: u64, part: Option<f64>) {
        self.time += dt;
        // The count starts over with each archive.
        self.bytes += if done < self.last { done } else { done - self.last };
        self.last = done;
        self.recent.push_back((self.time, self.bytes));
        while self.recent.len() > 2 && self.time - self.recent[1].0 >= 1.5 {
            self.recent.pop_front();
        }
        let (t, b) = self.recent[0];
        if self.time - t >= 0.25 {
            let now = (self.bytes - b) as f64 / (self.time - t);
            let k = if self.speed == 0.0 { 1.0 } else { 1.0 - (-dt).exp() };
            self.speed += (now - self.speed) * k;
        }
        if let Some(f) = part {
            if self.way.back().is_some_and(|w| f < w.1) {
                self.way.clear();
                self.points.clear();
            }
            self.way.push_back((self.time, f));
            while self.way.len() > 2 && self.time - self.way[1].0 >= 8.0 {
                self.way.pop_front();
            }
        }
        if self.time - self.sampled >= 0.2 && self.speed > 0.0 {
            self.sampled = self.time;
            // Without an end to go by, the last minute is shown.
            let x = part.map_or(self.time as f32, |f| f as f32);
            match self.points.last_mut() {
                Some(p) if part.is_some() && x - p.0 < 0.004 => p.1 = (p.1 + self.speed as f32) / 2.0,
                _ => self.points.push((x, self.speed as f32)),
            }
            if part.is_none() {
                self.points.retain(|p| p.0 >= x - 60.0);
            }
        }
    }

    /// Seconds left, once there is enough to go by.
    fn left(&self) -> Option<f64> {
        let (a, z) = (self.way.front()?, self.way.back()?);
        let (dt, df) = (z.0 - a.0, z.1 - a.1);
        (dt >= 1.5 && df > 0.0).then(|| (1.0 - z.1) / (df / dt))
    }

    fn graph(&self, known: bool) -> Vec<(f32, f32)> {
        if known {
            return self.points.clone();
        }
        let Some(end) = self.points.last().map(|p| p.0) else { return vec![] };
        let wide = (end - self.points[0].0).max(10.0);
        self.points.iter().map(|p| (1.0 - (end - p.0) / wide, p.1)).collect()
    }
}

fn window(owner: HWND, about: About, ctx: Arc<Ctx>, route: Arc<Mutex<(String, String)>>, asking: Arc<AtomicBool>) -> Rc<Dialog> {
    let full = about.icon.is_some();
    let w = if full { 520.0 } else { 480.0 };
    let title = about.title;
    let routes = usize::from(!about.from.is_empty()) + usize::from(!about.to.is_empty());
    let top = if full { 54.0 + routes as f32 * 20.0 + if routes > 0 { 10.0 } else { 0.0 } } else { 56.0 };
    let rows = if about.extra { 3 } else { 2 };
    let h = if full { top + 132.0 + rows as f32 * 22.0 + 64.0 } else { 176.0 };
    let d = Dialog::new(owner, &title, (w, h), true);
    d.add(Item::Icon(about.icon.unwrap_or(icons::ARCHIVE), r(20.0, 20.0, 24.0, 24.0), Tone::Accent));
    d.text(&title, r(56.0, 18.0, w - 156.0, 28.0), Style { size: 15.0, ..STRONG }, Tone::Normal);
    let percent = d.text("", r(w - 100.0, 18.0, 80.0, 28.0), Style { size: 20.0, ..STRONG }.right(), Tone::Normal);
    let wide = w - 40.0;
    let mut ends = [None; 2];
    let mut y = 54.0;
    for (n, (label, s)) in [("From", &about.from), ("To", &about.to)].into_iter().enumerate() {
        if full && !s.is_empty() {
            d.text(label, r(20.0, y, 50.0, 20.0), SMALL, Tone::Dim);
            ends[n] = Some(d.text(s, r(70.0, y, w - 90.0, 20.0), SMALL, Tone::Normal));
            y += 20.0;
        }
    }
    *route.lock().unwrap() = (about.from, about.to);
    let graph = full.then(|| d.add(Item::Speed(r(20.0, top, wide, 88.0), Graph::default())));
    let bar = d.add(Item::Bar(r(20.0, if full { top + 94.0 } else { 86.0 }, wide, 6.0), -1.0));
    let name = d.text("", r(20.0, if full { top + 104.0 } else { 56.0 }, wide, 20.0), if full { SMALL } else { BODY }, Tone::Dim);
    let info = d.text("", r(20.0, 102.0, wide, 20.0), SMALL, Tone::Dim);
    // Facts in two columns, as label and value.
    let mut facts = vec![];
    if full {
        for n in 0..rows * 2 {
            let (x, y) = (20.0 + (n % 2) as f32 * 250.0, top + 132.0 + (n / 2) as f32 * 22.0);
            facts.push((d.text("", r(x, y, 72.0, 20.0), SMALL, Tone::Dim), d.text("", r(x + 72.0, y, 160.0, 20.0), BODY, Tone::Normal)));
        }
    }
    let cancel = d.button(IDCANCEL.0, "Cancel", None, Kind::Standard, r(w - 110.0, h - 48.0, 90.0, 32.0));
    let t0 = Instant::now();
    let shown = Cell::new(false);
    let last = Cell::new(t0);
    let meter = RefCell::new(Meter::default());
    // The time left is put in words once a second.
    let left = RefCell::new((-1.0f64, String::new()));
    let taskbar: Option<ITaskbarList3> = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_ALL).ok() };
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
        let dt = last.replace(Instant::now()).elapsed().as_secs_f64();
        if asking.load(Relaxed) {
            return;
        }
        let part = *ctx.part.lock().unwrap_or_else(|e| e.into_inner());
        let (done, total) = (ctx.done.load(Relaxed), ctx.total.load(Relaxed));
        let (items, of) = (ctx.files_done.load(Relaxed), ctx.files_total.load(Relaxed));
        let own = (total > 0).then(|| (done as f64 / total as f64).min(1.0));
        let whole = if part.of > 1 { Some(part.before + part.share * own.unwrap_or(0.0)) } else { own };
        let mut m = meter.borrow_mut();
        m.tick(dt, done, whole);
        d.set_text(name, &ctx.current.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(Item::Bar(_, x)) = d.items.borrow_mut().get_mut(bar) {
            *x = whole.map_or(-1.0, |f| f as f32);
        }
        let speed = if m.speed >= 1.0 { format!("{}/s", size_text(m.speed as u64)) } else { String::new() };
        let amount = match (done, total) {
            (0, _) => String::new(),
            (d, t) if t >= d => format!("{} of {}", size_text(d), size_text(t)),
            (d, _) => size_text(d),
        };
        let Some(graph) = graph else {
            let gap = if speed.is_empty() || amount.is_empty() { "" } else { "    " };
            d.set_text(info, &format!("{amount}{gap}{speed}"));
            redraw(d.h);
            return;
        };
        if let Some(f) = whole {
            let s = format!("{}%", (f * 100.0) as u32);
            let changed = !matches!(d.items.borrow().get(percent), Some(Item::Text(t, ..)) if *t == s);
            if changed {
                d.set_text(percent, &s);
                set_text(d.h, &format!("{s} {title}"));
                if let Some(t) = &taskbar {
                    unsafe {
                        let _ = t.SetProgressValue(d.h, (f * 1000.0) as u64, 1000);
                    }
                }
            }
        }
        {
            let g = route.lock().unwrap_or_else(|e| e.into_inner());
            for (n, s) in [(ends[0], &g.0), (ends[1], &g.1)] {
                if let Some(n) = n {
                    d.set_text(n, s);
                }
            }
        }
        let mut l = left.borrow_mut();
        if m.time - l.0 >= 1.0 || l.0 < 0.0 {
            *l = (m.time, match m.left() {
                _ if own == Some(1.0) && whole >= Some(0.999) => "Finishing".into(),
                Some(s) => time_left(s),
                None => String::new(),
            });
        }
        let count = |n: u64, of: u64| if of > 0 { format!("{} of {}", grouped(n.min(of)), grouped(of)) } else { String::new() };
        let written = ctx.written.load(Relaxed);
        let mut all = vec![("Time left", l.1.clone()), ("Elapsed", clock(m.time)), ("Done", amount), ("Items", count(items, of))];
        if written > 0 {
            all.push(("New size", size_text(written)));
        }
        if part.of > 1 {
            all.push((if part.share == 1.0 { "Step" } else { "Archive" }, count(part.number as u64, part.of as u64)));
        }
        all.retain(|f| !f.1.is_empty() || f.0 == "Time left");
        for (n, (a, b)) in facts.iter().enumerate() {
            let (label, value) = all.get(n).map_or(("", ""), |f| (f.0, f.1.as_str()));
            d.set_text(*a, label);
            d.set_text(*b, if value.is_empty() && !label.is_empty() { "..." } else { value });
        }
        if let Some(Item::Speed(_, g)) = d.items.borrow_mut().get_mut(graph) {
            g.points = m.graph(whole.is_some());
            let most = g.points.iter().map(|p| p.1).fold(0.0, f32::max) * 1.15;
            g.top = if g.top == 0.0 { most } else { g.top + (most - g.top) * 0.3 };
            g.label = speed;
            g.rolls = whole.is_none();
        }
        redraw(d.h);
    }));
    d
}

fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn clock(s: f64) -> String {
    let s = s as u64;
    if s < 3600 { format!("{}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) }
}

/// Rounded more the further off it is, so that it doesn't flicker.
fn time_left(s: f64) -> String {
    let to = |n: u64| (s / n as f64).ceil() as u64 * n;
    match s {
        s if s < 10.0 => format!("{} s", to(1).max(1)),
        s if s < 55.0 => format!("{} s", to(5)),
        s if s < 600.0 => match to(10) {
            n if n % 60 == 0 => format!("{} min", n / 60),
            n => format!("{} min {} s", n / 60, n % 60).replace("0 min ", ""),
        },
        s if s < 3570.0 => format!("{} min", to(60) / 60),
        s if s < 360_000.0 => format!("{} h {} min", to(300) / 3600, to(300) % 3600 / 60),
        _ => "Days".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_tells_the_truth() {
        let mut m = Meter::default();
        // 10 MB a second toward 200 MB.
        for i in 1..=100u64 {
            m.tick(0.1, i * 1_000_000, Some(i as f64 / 200.0));
        }
        assert!((m.speed - 1e7).abs() < 2e5, "{}", m.speed);
        assert!((m.left().unwrap() - 10.0).abs() < 0.3, "{:?}", m.left());
        assert!(m.points.windows(2).all(|p| p[0].0 < p[1].0) && m.points.len() > 30);
        // The next archive starts its own count; the whole goes on.
        m.tick(0.1, 1_000_000, Some(0.505));
        assert_eq!(m.bytes, 101_000_000);
        // A second step starts over, and doesn't guess at once.
        m.tick(0.1, 0, Some(0.0));
        assert_eq!(m.left(), None);
        assert!(m.graph(true).len() <= 1);
        let mut m = Meter::default();
        for i in 1..=900u64 {
            m.tick(0.1, i * 1000, None);
        }
        assert!(m.left().is_none() && m.graph(false).iter().all(|p| (0.0..=1.0).contains(&p.0)));
        for (s, t) in [(0.2, "1 s"), (12.0, "15 s"), (58.0, "1 min"), (95.0, "1 min 40 s"), (1500.0, "25 min"), (7300.0, "2 h 5 min")] {
            assert_eq!(time_left(s), t);
        }
        assert_eq!((grouped(1234567), grouped(12), clock(3671.0)), ("1,234,567".into(), "12".into(), "1:01:11".into()));
    }
}
