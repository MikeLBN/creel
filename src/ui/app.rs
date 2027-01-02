//! The main window: tabs, address row, commands, the list and the preview.

use super::controls::*;
use super::draw::{self, *};
use super::icons::{self, Icon};
use super::model::{self, Col, Loc, Opened, Row, What};
use super::preview::Preview;
use super::thumbs::Thumbs;
use super::win::*;
use super::{actions, net, shell, theme};
use crate::settings::Settings;
use creel_engine::extract::size_text;
use creel_engine::{Archive, Ctx, Entry, Source, extension};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE};

const CLASS: PCWSTR = w!("CreelMain");
const WM_CALL: u32 = WM_APP + 1;
const TABS_H: f32 = 40.0;
const NAV_H: f32 = 46.0;
const CMD_H: f32 = 44.0;
const STATUS_H: f32 = 28.0;
const ROW_H: f32 = 28.0;
const SIDE_W: f32 = 184.0;
/// The line over each half of a split window.
const CAPTION_H: f32 = 28.0;
/// One thumbnail with its name, and the picture in it.
const CELL: (f32, f32) = (124.0, 146.0);
const THUMB: f32 = 96.0;
const TOP: f32 = TABS_H + NAV_H + CMD_H;

/// Narrower windows leave the bar out.
const SIDE_FROM: f32 = 640.0;
/// The names of the settings for how each half shows its files.
const VIEW: [&str; 2] = ["thumbs", "thumbs2"];

const ID_LIST: i32 = 1000;
const ID_LIST2: i32 = 1003;
const ID_SEARCH: i32 = 1001;
const ID_ADDRESS: i32 = 1002;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    Extract,
    Compress,
    Test,
    NewFolder,
    Copy,
    Cut,
    Paste,
    Rename,
    Delete,
    Split,
    Preview,
    More,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Tab(usize),
    CloseTab(usize),
    NewTab,
    Min,
    Max,
    Close,
    Back,
    Forward,
    Up,
    Refresh,
    Crumb(usize),
    Address,
    ClearSearch,
    Cmd(Cmd),
    Splitter,
    /// The line between the halves of a split window.
    Middle,
    Caption(usize),
    Star,
    Side(usize),
    /// Shows or hides the bar on the left.
    Panel,
    /// Details, or thumbnails.
    View(bool),
}

/// Where something dragged is over.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    /// Nowhere in particular: opens it.
    Window,
    /// A folder in a list, or the list's own folder at -1.
    List(usize, i32),
    Tab(usize),
    Side(usize),
    /// Becomes a favorite.
    Pin,
}

/// One line of the bar on the left.
enum Side {
    Head(&'static str),
    Hint(&'static str),
    Go { icon: Icon, name: String, path: String, favorite: Option<usize> },
}

/// A folder, share or archive at hand on the left.
pub struct Favorite {
    pub path: String,
    /// One of `icons::PICK`, or empty for the usual one.
    pub icon: String,
    /// Empty for the name of the folder itself.
    pub name: String,
}

impl Favorite {
    /// `path>icon>name`, the last two only if they were chosen. Paths can't
    /// have that sign in them either.
    fn read(s: &str) -> Favorite {
        let mut p = s.splitn(3, '>').map(String::from);
        let mut next = || p.next().unwrap_or_default();
        Favorite { path: next(), icon: next(), name: next() }
    }

    fn line(&self) -> String {
        if self.icon.is_empty() && self.name.is_empty() {
            return self.path.clone();
        }
        let name: String = self.name.chars().filter(|c| *c != '|' && !c.is_control()).collect();
        format!("{}>{}>{}", self.path, self.icon, name.trim())
    }

    pub fn own_name(&self) -> String {
        Loc { archive: None, path: self.path.clone() }.title()
    }

    pub fn own_icon(&self) -> Icon {
        match model::unc(&self.path) {
            _ if creel_engine::opens_as_archive(&self.path) => icons::ARCHIVE,
            Some(p) if p.len() < 3 => icons::NETWORK,
            _ => icons::FOLDER,
        }
    }

    pub fn shown_name(&self) -> String {
        if self.name.is_empty() { self.own_name() } else { self.name.clone() }
    }

    fn shown_icon(&self) -> Icon {
        icons::PICK.iter().find(|i| i.0 == self.icon).map_or_else(|| self.own_icon(), |i| i.1)
    }
}

/// A list and the tab it shows. The second one is only seen in a split window.
struct Pane {
    list: HWND,
    tab: Cell<usize>,
    hot_row: Cell<i32>,
    drop_row: Cell<i32>,
    /// Which columns the list has now.
    shape: Cell<u32>,
    /// Shows thumbnails instead of lines.
    thumbs: Cell<bool>,
    /// An empty picture that gives the list the size of a thumbnail.
    blank: Cell<HIMAGELIST>,
    /// The list's own tips, which would repeat every name under the mouse.
    tips: Cell<isize>,
}

/// What is being dragged out of one of our own lists.
pub struct Dragged {
    pub from: Loc,
    pub rows: Vec<Row>,
}

pub struct Tab {
    pub id: u64,
    pub loc: Loc,
    /// Everything in the folder; `rows` is what the filter leaves.
    all: Vec<Row>,
    pub rows: Vec<Row>,
    pub sort: (Col, bool),
    pub filter: String,
    back: Vec<Loc>,
    forward: Vec<Loc>,
    /// Name to select once the folder is listed.
    select: Vec<String>,
    pub loading: bool,
    pub error: Option<String>,
}

pub struct App {
    pub h: HWND,
    panes: [Pane; 2],
    /// The half in use, to which all commands go.
    pane: Cell<usize>,
    split: Cell<bool>,
    /// Working on the other half for a moment.
    away: Cell<bool>,
    /// Folders everyone has: name, path.
    places: Vec<(Icon, &'static str, String)>,
    side_scroll: Cell<f32>,
    pub dragged: RefCell<Option<Dragged>>,
    /// What was dropped here straight out of an archive.
    pub dropped: RefCell<Option<Dragged>>,
    /// The mouse is over this window while dragging.
    pub home: Cell<bool>,
    spot: Cell<Option<Spot>>,
    pub search: HWND,
    address: HWND,
    tip: HWND,
    pub preview: Preview,
    pub thumbs: Thumbs,
    pub tabs: RefCell<Vec<Tab>>,
    pub settings: RefCell<Settings>,
    hot: Cell<Hit>,
    press: Cell<Hit>,
    next_id: Cell<u64>,
    filling: Cell<bool>,
    note: RefCell<String>,
    font: Cell<HFONT>,
    pub temp: RefCell<Vec<actions::Lent>>,
    quitting: Cell<bool>,
    /// Not on the screen yet.
    veiled: Cell<bool>,
    /// An archive is about to replace the first folder.
    pub awaits_archive: Cell<bool>,
}

static MAIN: AtomicIsize = AtomicIsize::new(0);
type Call = Box<dyn FnOnce(&'static App) + Send>;

/// Runs `f` on the window's thread, from any thread.
pub fn post(f: impl FnOnce(&'static App) + Send + 'static) {
    let b: Box<Call> = Box::new(Box::new(f));
    unsafe {
        let h = HWND(MAIN.load(Relaxed) as _);
        let p = Box::into_raw(b);
        if PostMessageW(Some(h), WM_CALL, WPARAM(0), LPARAM(p as isize)).is_err() {
            drop(Box::from_raw(p));
        }
    }
}

fn app() -> Option<&'static App> {
    let h = HWND(MAIN.load(Relaxed) as _);
    unsafe { (GetWindowLongPtrW(h, GWLP_USERDATA) as *const App).as_ref() }
}

/// What a worker thread brings back after opening an archive.
pub struct Loaded {
    pub source: Source,
    archive: Box<dyn Archive>,
    entries: Arc<Vec<Entry>>,
    tree: model::Tree,
    password: Option<String>,
    size: u64,
}

pub fn load(source: Source, password: Option<&str>, ctx: &Ctx) -> creel_engine::Result<Loaded> {
    let archive = creel_engine::open(&source, password, ctx)?;
    let entries = Arc::new(archive.entries().to_vec());
    let tree = model::Tree::new(&entries);
    let size = source.len()?;
    Ok(Loaded { source, archive, entries, tree, password: password.map(Into::into), size })
}

impl Loaded {
    pub fn into_opened(self, parent: Loc) -> Rc<Opened> {
        let mark = match &parent.archive {
            Some(a) => a.mark.clone(),
            None => self.source.path.as_deref().and_then(creel_engine::platform::read_mark),
        };
        Rc::new(Opened {
            name: self.source.name.clone(),
            source: self.source,
            info: self.archive.info().clone(),
            archive: Arc::new(Mutex::new(self.archive)),
            entries: self.entries,
            tree: self.tree,
            password: self.password,
            size: self.size,
            parent,
            mark,
        })
    }
}

pub fn register() {
    unsafe {
        let c = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(proc),
            hInstance: instance(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            hIcon: app_icon(SM_CXICON),
            hIconSm: app_icon(SM_CXSMICON),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&c);
    }
    controls::register();
    super::preview::register();
}

use super::controls;

/// A window of this program that is already open.
pub fn other_window() -> Option<HWND> {
    unsafe {
        let h = FindWindowW(CLASS, None).ok()?;
        IsWindowVisible(h).as_bool().then_some(h)
    }
}

/// Hands a path to the window that is already open.
pub fn hand_over(h: HWND, path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = path.as_os_str().encode_wide().collect();
    let c = windows::Win32::System::DataExchange::COPYDATASTRUCT {
        dwData: 0x4352,
        cbData: w.len() as u32 * 2,
        lpData: w.as_ptr() as _,
    };
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        SendMessageW(h, WM_COPYDATA, None, Some(LPARAM(&c as *const _ as isize))).0 == 1
    }
}

/// Shows the main window now, painted, if it isn't on the screen yet.
pub fn reveal() {
    if let Some(a) = app() {
        a.reveal();
    }
}

pub fn create(settings: Settings, visible: bool) -> &'static App {
    theme::refresh(mode(&settings));
    unsafe {
        let s = GetDpiForSystem() as f32 / 96.0;
        let (w, h) = (settings.num("w", 1160) as f32, settings.num("h", 740) as f32);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS,
            w!("Creel"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            (w * s) as i32,
            (h * s) as i32,
            None,
            None,
            Some(instance()),
            None,
        )
        .expect("window");
        let s = scale(hwnd);
        if let (Some(x), Some(y)) = (settings.get("x").and_then(|v| v.parse::<i32>().ok()), settings.get("y").and_then(|v| v.parse::<i32>().ok())) {
            let q = RECT { left: x, top: y, right: x + 200, bottom: y + 100 };
            if !MonitorFromRect(&q, MONITOR_DEFAULTTONULL).is_invalid() {
                let _ = SetWindowPos(hwnd, None, x, y, (w * s) as i32, (h * s) as i32, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        let font = draw::gdi_font(BODY, s);
        let list = |id: i32| CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WC_LISTVIEWW,
            w!("Files"),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WS_CLIPSIBLINGS
                | WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_OWNERDRAWFIXED | LVS_SHOWSELALWAYS | LVS_EDITLABELS | LVS_SHAREIMAGELISTS | LVS_AUTOARRANGE),
            0,
            0,
            10,
            10,
            Some(hwnd),
            Some(HMENU(id as isize as _)),
            Some(instance()),
            None,
        )
        .expect("list");
        let lists = [list(ID_LIST), list(ID_LIST2)];
        for l in lists {
            send(l, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
            send(l, WM_SETFONT, font.0 as usize, 0);
        }
        let _ = ShowWindow(lists[1], SW_HIDE);
        let place = |icon, name, id| shell::known_folder(id).map(|p| (icon, name, p.to_string_lossy().into_owned()));
        let mut places: Vec<_> = [place(icons::DESKTOP, "Desktop", &FOLDERID_Desktop), place(icons::DOWNLOADS, "Downloads", &FOLDERID_Downloads)].into_iter().flatten().collect();
        places.push((icons::COMPUTER, "This PC", String::new()));
        places.push((icons::NETWORK, "Network", model::NETWORK.into()));
        let search = edit(hwnd, ID_SEARCH, "", false, font);
        let address = edit(hwnd, ID_ADDRESS, "", false, font);
        let _ = ShowWindow(address, SW_HIDE);
        let tip = CreateWindowExW(
            WS_EX_TOPMOST,
            w!("tooltips_class32"),
            None,
            WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP),
            0,
            0,
            0,
            0,
            Some(hwnd),
            None,
            Some(instance()),
            None,
        )
        .unwrap_or_default();
        let a: &'static App = Box::leak(Box::new(App {
            h: hwnd,
            panes: lists.map(|list| Pane { list, tab: Cell::new(0), hot_row: Cell::new(-1), drop_row: Cell::new(-1), shape: Cell::new(u32::MAX), thumbs: Cell::new(false), blank: Cell::default(), tips: Cell::new(0) }),
            pane: Cell::new(0),
            split: Cell::new(false),
            away: Cell::new(false),
            places,
            side_scroll: Cell::new(0.0),
            dragged: RefCell::default(),
            dropped: RefCell::default(),
            home: Cell::new(false),
            spot: Cell::new(None),
            search,
            address,
            tip,
            preview: Preview::new(hwnd),
            thumbs: Thumbs::default(),
            tabs: RefCell::new(vec![]),
            settings: RefCell::new(settings),
            hot: Cell::new(Hit::None),
            press: Cell::new(Hit::None),
            next_id: Cell::new(1),
            filling: Cell::new(false),
            note: RefCell::default(),
            font: Cell::new(font),
            temp: RefCell::default(),
            quitting: Cell::new(false),
            veiled: Cell::new(visible),
            awaits_archive: Cell::new(false),
        }));
        MAIN.store(hwnd.0 as isize, Relaxed);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, a as *const _ as isize);
        for l in lists {
            let _ = SetWindowSubclass(l, Some(list_proc), 1, 0);
        }
        a.add_tip();
        a.apply_theme();
        for (n, k) in VIEW.into_iter().enumerate() {
            let on = a.settings.borrow().on(k, false);
            a.on(n, || a.show_as(on));
        }
        // Makes Windows ask again for the frame, now that we answer.
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        shell::accept_drops(hwnd, a);
        a.layout();
        if visible {
            let max = a.settings.borrow().on("max", false);
            // Seen once the first folder is listed and painted, or after a moment at most.
            veil(hwnd, true);
            SetTimer(Some(hwnd), 2, 400, None);
            let _ = ShowWindow(hwnd, if max { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
            let _ = SetFocus(Some(lists[0]));
        }
        a
    }
}

fn mode(s: &Settings) -> theme::Mode {
    mode_of(s.num("theme", 0))
}

/// By the number kept in the settings.
fn mode_of(n: i64) -> theme::Mode {
    match n {
        1 => theme::Mode::Light,
        2 => theme::Mode::Dark,
        3..=6 => theme::Mode::Gray(n as usize - 3),
        _ => theme::Mode::System,
    }
}

/// Keys that work everywhere, before the focused control gets them. True
/// when the message is used up.
pub fn before(m: &MSG) -> bool {
    unsafe {
        let root = GetAncestor(m.hwnd, GA_ROOT);
        let Some(a) = app() else { return false };
        if root != a.h {
            return !root.is_invalid() && IsDialogMessageW(root, m).as_bool();
        }
        if m.message != WM_KEYDOWN && m.message != WM_SYSKEYDOWN {
            return false;
        }
        a.key(m)
    }
}

pub fn pump() {
    unsafe {
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if !before(&m) {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}

/// The last number says how scarce room may get before a column goes.
type Column = (Col, &'static str, i32, u32);
const COLS_DISK: &[Column] = &[(Col::Name, "Name", 380, 9), (Col::Modified, "Modified", 150, 1), (Col::Kind, "Type", 170, 0), (Col::Size, "Size", 90, 9)];
const COLS_ARCHIVE: &[Column] =
    &[(Col::Name, "Name", 260, 9), (Col::Modified, "Modified", 150, 1), (Col::Kind, "Type", 120, 0), (Col::Size, "Size", 84, 9), (Col::Packed, "Packed", 84, 0), (Col::Method, "Method", 90, 0)];
const COLS_FOUND: &[Column] = &[(Col::Name, "Name", 260, 9), (Col::Place, "Folder", 200, 1), (Col::Modified, "Modified", 150, 0), (Col::Size, "Size", 84, 9)];
const COLS_DRIVES: &[Column] = &[(Col::Name, "Name", 260, 9), (Col::Kind, "Type", 200, 0), (Col::Size, "Size", 100, 9), (Col::Free, "Free", 100, 1)];
const COLS_NET: &[Column] = &[(Col::Name, "Name", 380, 9), (Col::Kind, "Type", 200, 1)];
const SHAPES: [(&str, &[Column]); 5] = [("disk", COLS_DISK), ("archive", COLS_ARCHIVE), ("found", COLS_FOUND), ("drives", COLS_DRIVES), ("net", COLS_NET)];

/// The kind of list, and how little room it has: 0, 8 or 16 on top.
fn shape_of(t: &Tab, width: f32) -> u32 {
    let kind = match (&t.loc.archive, t.loc.path.is_empty(), t.filter.is_empty()) {
        (Some(_), _, true) => 1,
        (Some(_), _, false) => 2,
        (None, true, _) => 3,
        _ if t.loc.folder().is_none() => 4,
        _ => 0,
    };
    let full = if kind == 1 { 720.0 } else { 600.0 };
    kind + if width < 420.0 { 16 } else if width < full { 8 } else { 0 }
}

/// The columns of a shape, with their number among all of its kind.
fn columns_of(shape: u32) -> Vec<(usize, Column)> {
    let all = SHAPES.get(shape as usize & 7).map_or(&[][..], |s| s.1);
    all.iter().copied().enumerate().filter(|(_, c)| c.3 >= shape >> 3).collect()
}

fn right_side(c: Col) -> bool {
    matches!(c, Col::Size | Col::Packed | Col::Free)
}

impl App {
    // State.

    fn p(&self) -> &Pane {
        &self.panes[self.pane.get()]
    }

    /// The list in use.
    pub fn list(&self) -> HWND {
        self.p().list
    }

    /// Number of the tab in use.
    pub fn cur(&self) -> usize {
        self.p().tab.get()
    }

    fn shown(&self) -> std::ops::Range<usize> {
        0..if self.split.get() { 2 } else { 1 }
    }

    fn pane_of(&self, h: HWND) -> Option<usize> {
        self.panes.iter().position(|p| p.list == h)
    }

    /// Does something as if that half were in use.
    pub fn on<T>(&self, pane: usize, f: impl FnOnce() -> T) -> T {
        if pane == self.pane.get() {
            return f();
        }
        let old = (self.pane.replace(pane), self.away.replace(true));
        let r = f();
        self.pane.set(old.0);
        self.away.set(old.1);
        r
    }

    /// Puts a half to use: address, search and commands are about it now.
    fn activate(&'static self, pane: usize) {
        if self.away.get() || pane == self.pane.get() || !self.split.get() {
            return;
        }
        self.end_address(false);
        self.pane.set(pane);
        self.titles();
        self.selection_changed();
        for p in &self.panes {
            redraw(p.list);
        }
    }

    /// The folder in the other half, if that's a real one.
    pub fn across(&self) -> Option<PathBuf> {
        let other = self.split.get().then(|| 1 - self.pane.get())?;
        self.on(other, || self.loc().folder())
    }

    pub fn set_split(&'static self, on: bool, second: Option<Loc>) {
        if on == self.split.get() || self.tabs.borrow().is_empty() {
            return;
        }
        self.save_selection();
        if on {
            let n = self.tabs.borrow().len();
            let cur = self.cur();
            let at = if n == 1 || second.is_some() { self.add_tab(second.unwrap_or_else(|| self.loc().outside()), cur + 1) } else { (cur + 1) % n };
            self.panes[1 - self.pane.get()].tab.set(at);
        } else if self.pane.get() == 1 {
            let thumbs = self.p().thumbs.get();
            self.panes[0].tab.set(self.cur());
            self.pane.set(0);
            self.show_as(thumbs);
            self.settings.borrow_mut().set_on(VIEW[0], thumbs);
        }
        self.split.set(on);
        self.settings.borrow_mut().set_on("split", on);
        unsafe {
            let _ = ShowWindow(self.panes[1].list, if on { SW_SHOW } else { SW_HIDE });
        }
        self.layout();
        for p in self.shown() {
            self.on(p, || {
                self.show_tab();
                self.fill();
            });
        }
        self.focus_list();
    }

    // Favorites.

    pub fn favorites(&self) -> Vec<Favorite> {
        self.settings.borrow().text("favorites", "").split('|').filter(|s| !s.is_empty()).map(Favorite::read).collect()
    }

    pub fn set_favorites(&self, list: &[Favorite]) {
        let mut s = self.settings.borrow_mut();
        // No path can have this sign in it.
        s.set("favorites", list.iter().map(Favorite::line).collect::<Vec<_>>().join("|"));
        s.save();
        drop(s);
        redraw(self.h);
    }

    pub fn is_favorite(&self, p: &str) -> bool {
        self.favorites().iter().any(|f| f.path.eq_ignore_ascii_case(p))
    }

    pub fn toggle_favorite(&self, p: &str) {
        let mut l = self.favorites();
        let n = l.len();
        l.retain(|f| !f.path.eq_ignore_ascii_case(p));
        if l.len() == n {
            l.push(Favorite::read(p));
        }
        self.set_favorites(&l);
    }

    /// The lines of the bar on the left, and where they are.
    fn side(&self) -> Vec<(R, Side)> {
        let w = self.side_width();
        if w == 0.0 {
            return vec![];
        }
        let mut v = vec![Side::Head("Favorites")];
        for (i, f) in self.favorites().into_iter().enumerate() {
            v.push(Side::Go { icon: f.shown_icon(), name: f.shown_name(), path: f.path, favorite: Some(i) });
        }
        if v.len() == 1 {
            v.push(Side::Hint("Press the star or drag a folder here"));
        }
        v.push(Side::Head("Places"));
        v.extend(self.places.iter().map(|(icon, name, path)| Side::Go { icon, name: name.to_string(), path: path.clone(), favorite: None }));
        let mut y = TOP + 6.0 - self.side_scroll.get();
        v.into_iter()
            .map(|s| {
                let h = match s {
                    Side::Hint(_) => 40.0,
                    _ => 30.0,
                };
                y += h;
                (r(6.0, y - h, w - 12.0, h), s)
            })
            .collect()
    }

    fn side_width(&self) -> f32 {
        if area(self.h).w >= SIDE_FROM && self.settings.borrow().on("sidebar", true) { SIDE_W } else { 0.0 }
    }

    pub fn toggle_side(&'static self) {
        let on = self.settings.borrow().on("sidebar", true);
        self.settings.borrow_mut().set_on("sidebar", !on);
        self.layout();
    }

    /// Makes the list show thumbnails, or lines with details.
    fn show_as(&self, thumbs: bool) {
        let l = self.list();
        let p = self.p();
        // Thumbnails don't show up in a list that is meant to have its rows
        // painted for it.
        let own_rows = |on: bool| unsafe {
            let s = GetWindowLongW(l, GWL_STYLE) as u32 & !LVS_OWNERDRAWFIXED;
            SetWindowLongW(l, GWL_STYLE, (s | if on { LVS_OWNERDRAWFIXED } else { 0 }) as i32);
        };
        if !thumbs {
            if p.thumbs.replace(false) {
                send(l, LVM_SETTOOLTIPS, p.tips.get() as usize, 0);
                own_rows(true);
                send(l, LVM_SETVIEW, LV_VIEW_DETAILS as usize, 0);
                // Asks again how high the rows are.
                send(l, WM_SETFONT, self.font.get().0 as usize, 0);
                send(l, LVM_SETEXTENDEDLISTVIEWSTYLE, LVS_EX_HIDELABELS as usize, 0);
                self.fit_columns(false);
                self.fit_columns(true);
            }
            return;
        }
        if !p.thumbs.get() {
            self.save_columns();
            p.tips.set(send(l, LVM_SETTOOLTIPS, 0, 0));
        }
        p.thumbs.set(true);
        let s = scale(self.h);
        let (w, h) = ((CELL.0 * s) as i32, (CELL.1 * s) as i32);
        unsafe {
            let blank = ImageList_Create(w, h, ILC_COLOR, 1, 0);
            send(l, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, blank.0);
            let old = p.blank.replace(blank);
            if !old.is_invalid() {
                let _ = ImageList_Destroy(Some(old));
            }
        }
        send(l, LVM_SETEXTENDEDLISTVIEWSTYLE, LVS_EX_HIDELABELS as usize, LVS_EX_HIDELABELS as isize);
        own_rows(false);
        send(l, LVM_SETVIEW, LV_VIEW_ICON as usize, 0);
        let gap = (4.0 * s) as i32;
        send(l, LVM_SETICONSPACING, 0, ((h + gap) << 16 | (w + gap)) as isize);
        send(l, LVM_ARRANGE, LVA_DEFAULT as usize, 0);
    }

    /// Changes how the half in use shows its files.
    fn set_view(&'static self, thumbs: bool) {
        if thumbs == self.p().thumbs.get() {
            return;
        }
        self.show_as(thumbs);
        self.settings.borrow_mut().set_on(VIEW[self.pane.get()], thumbs);
        let i = send(self.list(), LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
        if i >= 0 {
            send(self.list(), LVM_ENSUREVISIBLE, i as usize, 0);
        }
        self.redraw_lists();
        redraw(self.h);
        self.focus_list();
    }

    pub fn redraw_lists(&self) {
        for p in self.shown() {
            redraw(self.panes[p].list);
        }
    }

    /// Where a thumbnail with its name is painted.
    fn cell_rect(&self, i: usize) -> RECT {
        let mut q = RECT { left: LVIR_ICON as i32, ..Default::default() };
        send(self.list(), LVM_GETITEMRECT, i, &mut q as *mut _ as isize);
        let s = scale(self.h);
        q.left += (q.right - q.left - (CELL.0 * s) as i32) / 2;
        q.right = q.left + (CELL.0 * s) as i32;
        q.bottom = q.top + (CELL.1 * s) as i32;
        q
    }

    fn scroll_side(&self, by: f32) {
        let Some(end) = self.side().last().map(|s| s.0.bottom() + self.side_scroll.get()) else { return };
        let most = (end + 6.0 - (area(self.h).h - STATUS_H)).max(0.0);
        self.side_scroll.set((self.side_scroll.get() + by).clamp(0.0, most));
        redraw(self.h);
    }

    /// Opens a line of the bar on the left.
    fn open_side(&'static self, i: usize, new_tab: bool) {
        if let Some((_, Side::Go { path, .. })) = self.side().into_iter().nth(i) {
            self.visit(&path, new_tab);
        }
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut Tab) -> T) -> T {
        let mut t = self.tabs.borrow_mut();
        let i = self.cur().min(t.len() - 1);
        f(&mut t[i])
    }

    pub fn loc(&self) -> Loc {
        self.with(|t| t.loc.clone())
    }

    /// Numbers of the selected rows.
    pub fn selected(&self) -> Vec<usize> {
        let mut out = vec![];
        let mut i = -1isize;
        loop {
            i = send(self.list(), LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
            if i < 0 {
                return out;
            }
            out.push(i as usize);
        }
    }

    pub fn picked(&self) -> Vec<Row> {
        let s = self.selected();
        self.with(|t| s.iter().filter_map(|&i| t.rows.get(i).cloned()).collect())
    }

    /// Full paths of the selected files, when they are on disk.
    pub fn picked_paths(&self) -> Vec<PathBuf> {
        let loc = self.loc();
        if loc.archive.is_some() {
            return vec![];
        }
        self.picked().iter().map(|r| loc.child(&r.name)).collect()
    }

    pub fn say(&self, s: impl Into<String>) {
        *self.note.borrow_mut() = s.into();
        redraw(self.h);
    }

    // Tabs.

    /// Puts a new tab at this place in the row.
    fn add_tab(&self, loc: Loc, at: usize) -> usize {
        let id = self.next_id.replace(self.next_id.get() + 1);
        let mut tabs = self.tabs.borrow_mut();
        let at = at.min(tabs.len());
        if !tabs.is_empty() {
            for p in self.panes.iter().filter(|p| p.tab.get() >= at) {
                p.tab.set(p.tab.get() + 1);
            }
        }
        tabs.insert(
            at,
            Tab {
                id,
                loc,
                all: vec![],
                rows: vec![],
                sort: (Col::Name, false),
                filter: String::new(),
                back: vec![],
                forward: vec![],
                select: vec![],
                loading: false,
                error: None,
            },
        );
        at
    }

    pub fn open_tab(&'static self, loc: Loc, front: bool) {
        self.save_selection();
        let first = self.tabs.borrow().is_empty();
        let at = self.add_tab(loc, if first { 0 } else { self.cur() + 1 });
        if front || first {
            self.p().tab.set(at);
            self.fill_with(!self.veiled.get());
            self.show_tab();
        } else {
            redraw(self.h);
        }
    }

    fn save_selection(&self) {
        if self.tabs.borrow().is_empty() {
            return;
        }
        let names: Vec<String> = self.picked().into_iter().take(1000).map(|r| r.name).collect();
        self.with(|t| t.select = names);
    }

    pub fn switch(&'static self, i: usize) {
        if i == self.cur() || i >= self.tabs.borrow().len() {
            return;
        }
        if self.split.get() && self.panes[1 - self.pane.get()].tab.get() == i {
            self.activate(1 - self.pane.get());
            return self.focus_list();
        }
        self.save_selection();
        self.p().tab.set(i);
        self.show_tab();
        if self.with(|t| t.rows.is_empty()) || self.loc().archive.is_none() {
            self.fill();
        }
    }

    pub fn close_tab(&'static self, i: usize) {
        let n = self.tabs.borrow().len();
        if n == 1 {
            unsafe {
                let _ = PostMessageW(Some(self.h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if n == 2 && self.split.get() {
            self.set_split(false, None);
        }
        let gone = self.tabs.borrow_mut().remove(i);
        let left = n - 1;
        // The tab next to it takes its place, unless the other half has that.
        for (k, p) in self.panes.iter().enumerate() {
            let c = p.tab.get();
            if c != i {
                p.tab.set(c - usize::from(c > i));
                continue;
            }
            let o = self.panes[1 - k].tab.get();
            let taken = self.split.get().then(|| o - usize::from(o > i && k == 0));
            let c = c.min(left - 1);
            p.tab.set((0..left).map(|d| (c + left - d) % left).find(|c| Some(*c) != taken).unwrap_or(0));
        }
        drop(gone);
        for p in self.shown() {
            self.on(p, || {
                self.show_tab();
                if self.with(|t| t.rows.is_empty()) {
                    self.fill();
                }
            });
        }
    }

    // Going places.

    pub fn go(&'static self, loc: Loc, select: Vec<String>) {
        self.end_address(false);
        let changed = self.with(|t| {
            if t.loc.same(&loc) {
                t.select = select.clone();
                return false;
            }
            let old = std::mem::replace(&mut t.loc, loc);
            t.back.push(old);
            t.forward.clear();
            t.select = select;
            t.filter.clear();
            t.rows.clear();
            t.all.clear();
            true
        });
        if changed {
            self.note.borrow_mut().clear();
        }
        self.fill_with(true);
        self.show_tab();
    }

    fn step(&'static self, back: bool) {
        let ok = self.with(|t| {
            let next = if back { t.back.pop() } else { t.forward.pop() };
            let Some(n) = next else { return false };
            let name = match (&t.loc.archive, &n.archive) {
                (Some(a), None) => a.name.clone(),
                _ => t.loc.title(),
            };
            let old = std::mem::replace(&mut t.loc, n);
            if back { t.forward.push(old) } else { t.back.push(old) }
            t.select = vec![name];
            t.filter.clear();
            t.rows.clear();
            t.all.clear();
            true
        });
        if ok {
            self.fill_with(true);
            self.show_tab();
        }
    }

    fn up(&'static self) {
        if let Some((l, n)) = self.loc().up() {
            self.go(l, vec![n]);
        }
    }

    pub fn refresh(&'static self) {
        // What a listing under way is going to select stays.
        if !self.with(|t| t.loading && !t.select.is_empty()) {
            self.save_selection();
        }
        self.fill();
    }

    /// Reads the folders on the screen again.
    pub fn refresh_shown(&'static self) {
        if self.tabs.borrow().is_empty() {
            return;
        }
        for p in self.shown() {
            self.on(p, || {
                if self.loc().archive.is_none() {
                    self.refresh();
                }
            });
        }
    }

    /// Something new is in this folder: shows it where the folder is open.
    pub fn arrived(&'static self, folder: &Path, names: &[String]) {
        for p in self.shown() {
            self.on(p, || match self.loc() {
                l if l.folder().as_deref() == Some(folder) => self.go(l, names.to_vec()),
                l if l.archive.is_none() => self.refresh(),
                _ => {}
            });
        }
    }

    /// Lists the current tab's folder again.
    pub fn fill(&'static self) {
        self.fill_with(false);
    }

    /// With `ask`, a share that wants a password brings up Windows' sign-in.
    fn fill_with(&'static self, ask: bool) {
        let (id, loc, busy) = self.with(|t| (t.id, t.loc.clone(), t.loading));
        if loc.archive.is_some() {
            self.with(|t| {
                t.loading = false;
                t.error = None;
            });
            self.arrange();
            return;
        }
        // A computer that doesn't answer is asked once, not again and again.
        let far = model::unc(&loc.path).is_some();
        if busy && far && !ask {
            return;
        }
        self.with(|t| {
            t.loading = true;
            t.error = None;
        });
        let path = loc.path.clone();
        let ask = ask.then_some(self.h.0 as isize);
        let known = if far { self.computers() } else { vec![] };
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            }
            let r = net::list(&path, ask, &known);
            post(move |a| {
                let mut tabs = a.tabs.borrow_mut();
                let Some(n) = tabs.iter().position(|t| t.id == id) else { return };
                let t = &mut tabs[n];
                if t.loc.archive.is_some() || t.loc.path != path {
                    return;
                }
                t.loading = false;
                match r {
                    Ok(rows) => {
                        t.all = rows;
                        t.error = None;
                    }
                    Err(e) => {
                        t.all.clear();
                        t.error = Some(e.to_string());
                    }
                }
                let unset = t.select.is_empty();
                let fine = t.error.is_none();
                drop(tabs);
                if fine {
                    a.remember(&path);
                }
                for p in a.shown().filter(|p| a.panes[*p].tab.get() == n) {
                    a.on(p, || {
                        if unset {
                            a.save_selection();
                        }
                        a.arrange();
                    });
                }
            });
        });
    }

    /// Computers visited before, for the list of the network.
    fn computers(&self) -> Vec<String> {
        self.settings.borrow().text("computers", "").split('|').filter(|s| !s.is_empty()).map(Into::into).collect()
    }

    fn remember(&self, path: &str) {
        let Some(c) = model::unc(path).and_then(|p| p.first().map(|c| c.to_lowercase())) else { return };
        let mut l = self.computers();
        if l.first() != Some(&c) {
            l.retain(|x| *x != c);
            l.insert(0, c);
            l.truncate(20);
            self.settings.borrow_mut().set("computers", l.join("|"));
        }
    }

    fn reveal(&self) {
        if !self.veiled.replace(false) {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.h), 2);
            unveil(self.h);
            let _ = SetForegroundWindow(self.h);
        }
    }

    /// Filters and sorts what is listed, and shows it.
    fn arrange(&'static self) {
        let hidden = self.settings.borrow().on("hidden", false);
        self.with(|t| {
            let mut rows = match &t.loc.archive {
                Some(a) => model::archive_rows(a, &t.loc.path, &t.filter),
                None => {
                    let f = model::Filter::new(&t.filter);
                    t.all.iter().filter(|r| (hidden || r.attrs & 2 == 0) && f.fits(&r.name)).cloned().collect()
                }
            };
            for r in &mut rows {
                if r.what != What::Drive {
                    let (i, k) = shell::type_of(&r.name, r.is_dir());
                    r.icon = i;
                    r.kind = k;
                }
            }
            if let Some(p) = t.loc.folder().filter(|p| !net::remote(&p.to_string_lossy())) {
                for r in rows.iter_mut().filter(|r| matches!(extension(&r.name).as_str(), "exe" | "lnk" | "ico")).take(200) {
                    r.icon = shell::own_icon(&p.join(&r.name));
                }
            }
            model::sort(&mut rows, t.sort.0, t.sort.1);
            t.rows = rows;
        });
        self.show_rows();
        if !self.awaits_archive.get() || self.loc().archive.is_some() {
            self.reveal();
        }
    }

    fn show_tab(&'static self) {
        if !self.away.get() {
            self.end_address(false);
        }
        self.titles();
        self.show_rows();
        redraw(self.h);
    }

    /// Window title and search field for the tab in use.
    fn titles(&self) {
        if self.away.get() {
            return;
        }
        let (title, filter) = self.with(|t| (t.loc.title(), t.filter.clone()));
        set_text(self.h, &format!("{title} - Creel"));
        self.filling.set(true);
        if text_of(self.search) != filter {
            set_text(self.search, &filter);
        }
        self.filling.set(false);
        redraw(self.h);
    }

    fn columns(&self) -> Vec<Col> {
        columns_of(self.p().shape.get()).into_iter().map(|c| c.1.0).collect()
    }

    fn shape(&self) -> u32 {
        let w = self.pane_area(self.pane.get()).1.w;
        self.with(|t| shape_of(t, w))
    }

    /// Gives the list the columns that fit its width and what it shows. The
    /// first one stays: without any, the list would scroll to its top.
    fn set_columns(&self) {
        let shape = self.shape();
        if shape == self.p().shape.get() {
            return;
        }
        self.save_columns();
        self.p().shape.set(shape);
        send(self.list(), WM_SETREDRAW, 0, 0);
        while send(self.list(), LVM_DELETECOLUMN, 1, 0) != 0 {}
        let head = HWND(send(self.list(), LVM_GETHEADER, 0, 0) as _);
        let first = usize::from(send(head, HDM_GETITEMCOUNT, 0, 0) > 0);
        let s = scale(self.h);
        let name = SHAPES[shape as usize & 7].0;
        for (i, (k, (c, label, w, _))) in columns_of(shape).into_iter().enumerate().skip(first) {
            let w = self.settings.borrow().num(&format!("col.{name}.{k}"), w as i64).clamp(30, 2000) as f32;
            let mut l: Vec<u16> = label.encode_utf16().chain([0]).collect();
            let c = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: if right_side(c) { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: (w * s) as i32,
                pszText: PWSTR(l.as_mut_ptr()),
                ..Default::default()
            };
            send(self.list(), LVM_INSERTCOLUMNW, i, &c as *const _ as isize);
        }
        self.fit_columns(false);
        self.fit_columns(true);
        send(self.list(), WM_SETREDRAW, 1, 0);
    }

    fn show_rows(&'static self) {
        self.thumbs.reset();
        let (n, want) = self.with(|t| (t.rows.len(), if t.loading { vec![] } else { std::mem::take(&mut t.select) }));
        self.filling.set(true);
        self.set_columns();
        self.select_rows(&[]);
        send(self.list(), LVM_SETITEMCOUNT, n, 0);
        let hits: Vec<usize> = self.with(|t| {
            if want.is_empty() {
                return vec![];
            }
            let set: std::collections::HashSet<&str> = want.iter().map(String::as_str).collect();
            t.rows.iter().enumerate().filter(|(_, r)| set.contains(r.name.as_str())).map(|(i, _)| i).collect()
        });
        self.select_rows(&hits);
        if let Some(&f) = hits.first() {
            send(self.list(), LVM_ENSUREVISIBLE, f, 0);
        } else if n > 0 {
            // Something to start from with the arrow keys.
            self.state(0, LVIS_FOCUSED, LVIS_FOCUSED);
            send(self.list(), LVM_ENSUREVISIBLE, 0, 0);
        }
        self.filling.set(false);
        self.selection_changed();
        self.redraw_lists();
        redraw(self.h);
    }

    /// Gives the first column what room there is in a list this wide, when
    /// that makes it wider or narrower, as asked.
    fn fit_columns(&self, wider: bool) {
        if self.p().thumbs.get() {
            return;
        }
        let n = self.columns().len();
        let s = scale(self.h);
        let bar = unsafe { GetSystemMetrics(SM_CXVSCROLL) };
        let rest: i32 = (1..n).map(|i| send(self.list(), LVM_GETCOLUMNWIDTH, i, 0) as i32).sum();
        let w = ((self.pane_area(self.pane.get()).1.w * s) as i32 - bar - rest).max((160.0 * s) as i32);
        let old = send(self.list(), LVM_GETCOLUMNWIDTH, 0, 0) as i32;
        if n > 0 && w != old && (w > old) == wider {
            send(self.list(), LVM_SETCOLUMNWIDTH, 0, w as isize);
        }
    }

    /// Paints the room under the last row plain. Windows' own look for lists
    /// draws lines between the columns there.
    fn clear_rest(&self, dc: Option<HDC>) {
        if self.p().thumbs.get() {
            return;
        }
        let mut q = client(self.list());
        let head = HWND(send(self.list(), LVM_GETHEADER, 0, 0) as _);
        q.top = client(head).bottom;
        let n = send(self.list(), LVM_GETITEMCOUNT, 0, 0);
        if n > 0 {
            let mut last = RECT::default();
            send(self.list(), LVM_GETITEMRECT, n as usize - 1, &mut last as *mut _ as isize);
            q.top = q.top.max(last.bottom);
        }
        if q.top >= q.bottom {
            return;
        }
        unsafe {
            let own = dc.is_none().then(|| GetDC(Some(self.list())));
            let dc = dc.or(own).unwrap_or_default();
            SetDCBrushColor(dc, theme::get().list.gdi());
            FillRect(dc, &q, HBRUSH(GetStockObject(DC_BRUSH).0));
            if let Some(dc) = own {
                ReleaseDC(Some(self.list()), dc);
            }
        }
    }

    fn save_columns(&self) {
        if self.p().thumbs.get() {
            return;
        }
        let shape = self.p().shape.get();
        let s = scale(self.h);
        // The first one only takes what room there is.
        for (i, (k, _)) in columns_of(shape).into_iter().enumerate().skip(1) {
            let w = send(self.list(), LVM_GETCOLUMNWIDTH, i, 0) as f32 / s;
            self.settings.borrow_mut().set(&format!("col.{}.{k}", SHAPES[shape as usize & 7].0), w.round() as i64);
        }
    }

    fn state(&self, i: i32, state: LIST_VIEW_ITEM_STATE_FLAGS, mask: LIST_VIEW_ITEM_STATE_FLAGS) {
        let l = LVITEMW { state, stateMask: mask, ..Default::default() };
        send(self.list(), LVM_SETITEMSTATE, i as usize, &l as *const _ as isize);
    }

    pub fn select_rows(&self, rows: &[usize]) {
        self.state(-1, LIST_VIEW_ITEM_STATE_FLAGS(0), LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0));
        for (n, &i) in rows.iter().enumerate() {
            let s = if n == 0 { LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0) } else { LVIS_SELECTED };
            self.state(i as i32, s, s);
        }
    }

    fn selection_changed(&'static self) {
        redraw(self.h);
        if self.filling.get() || self.away.get() {
            return;
        }
        // Waits a moment, so that holding an arrow key stays smooth.
        unsafe {
            SetTimer(Some(self.h), 1, 120, None);
        }
    }

    // Opening.

    /// Double-click or Enter on a row.
    pub fn open_row(&'static self, new_tab: bool, inside: bool) {
        let rows = self.picked();
        let [row] = &rows[..] else { return };
        let loc = self.loc();
        let to = |l: Loc| if new_tab { self.open_tab(l, true) } else { self.go(l, vec![]) };
        match &loc.archive {
            Some(a) => {
                if row.is_dir() {
                    to(Loc { archive: loc.archive.clone(), path: a.tree.path(row.node) });
                } else if inside || creel_engine::opens_as_archive(&row.name) {
                    actions::open_nested(self, a, row, new_tab, false);
                } else if creel_engine::may_be_archive(&row.name) {
                    actions::open_nested(self, a, row, new_tab, true);
                } else {
                    actions::open_lent(self, a, row);
                }
            }
            None => {
                let p = loc.child(&row.name);
                if row.is_dir() {
                    to(Loc::disk(&p));
                } else if inside || creel_engine::opens_as_archive(&row.name) || creel_engine::may_be_archive(&row.name) {
                    actions::open_archive(self, &p, new_tab, !inside);
                } else if !shell::launch(self.h, &p.to_string_lossy(), PCWSTR::null(), p.parent()) {
                    problem(self.h, "Windows couldn't open the file", &p.to_string_lossy());
                }
            }
        }
    }

    /// Follows a typed address, into archives too.
    pub fn visit(&'static self, text: &str, new_tab: bool) {
        let to = |l: Loc| if new_tab { self.open_tab(l, true) } else { self.go(l, vec![]) };
        let text = model::tidy_address(text);
        if text.is_empty() || text.eq_ignore_ascii_case("this pc") {
            return to(Loc::drives());
        }
        if text == model::NETWORK || text.eq_ignore_ascii_case("network") {
            return to(Loc::network());
        }
        let text = actions::expand(&text);
        if model::unc(&text).is_some_and(|p| p.len() == 1) {
            return to(Loc { archive: None, path: text });
        }
        if net::remote(&text) {
            return self.visit_far(text, new_tab);
        }
        let mut p = PathBuf::from(&text);
        if text.len() == 2 && text.ends_with(':') {
            p = PathBuf::from(format!("{text}\\"));
        }
        if p.is_dir() {
            return to(Loc::disk(&p));
        }
        if p.is_file() {
            return actions::open_archive(self, &p, new_tab, true);
        }
        problem(self.h, "There is nothing at that address", &text);
    }

    /// The same on another computer, which may take its time to answer.
    fn visit_far(&'static self, text: String, new_tab: bool) {
        let (id, from) = self.with(|t| (t.id, t.loc.address()));
        let h = self.h.0 as isize;
        self.say(format!("Looking for {text}"));
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            }
            let found = net::is_folder(&text, Some(h));
            post(move |a| {
                a.say("");
                // Gone somewhere else meanwhile.
                let Some(n) = a.tabs.borrow().iter().position(|t| t.id == id && t.loc.address() == from) else { return };
                let Some(pane) = a.shown().find(|p| a.panes[*p].tab.get() == n) else { return };
                a.activate(pane);
                let l = Loc::disk(Path::new(&text));
                match found {
                    Ok(true) if new_tab => a.open_tab(l, true),
                    Ok(true) => a.go(l, vec![]),
                    Ok(false) => actions::open_archive(a, Path::new(&text), new_tab, true),
                    Err(e) => problem(a.h, "That address can't be reached", &format!("{text}\n{e}")),
                }
            });
        });
    }

    // Layout and paint.

    fn preview_width(&self) -> f32 {
        let s = self.settings.borrow();
        if s.on("preview", true) { (s.num("preview.w", 300) as f32).clamp(180.0, 900.0) } else { 0.0 }
    }

    fn list_area(&self) -> (R, R) {
        let a = area(self.h);
        let left = self.side_width();
        let body = r(left, TOP, a.w - left, (a.h - TOP - STATUS_H).max(0.0));
        let pw = self.preview_width().min((body.w - if self.split.get() { 420.0 } else { 260.0 }).max(0.0));
        if pw <= 0.0 {
            return (body, r(a.w, TOP, 0.0, body.h));
        }
        (r(left, TOP, body.w - pw, body.h), r(a.w - pw + 5.0, TOP, pw - 5.0, body.h))
    }

    /// The caption and the list of one half, or the whole.
    fn pane_area(&self, pane: usize) -> (R, R) {
        let (b, _) = self.list_area();
        if !self.split.get() {
            return (r(b.x, b.y, 0.0, 0.0), b);
        }
        let at = self.settings.borrow().num("split.at", 500).clamp(200, 800) as f32 / 1000.0;
        let w = ((b.w - 5.0) * at).round();
        let (x, w) = if pane == 0 { (b.x, w) } else { (b.x + w + 5.0, b.w - w - 5.0) };
        (r(x, b.y, w, CAPTION_H), r(x, b.y + CAPTION_H, w, (b.h - CAPTION_H).max(0.0)))
    }

    fn search_frame(&self) -> R {
        let a = area(self.h);
        let w = (a.w * 0.24).clamp(150.0, 280.0);
        r(a.w - w - 12.0, TABS_H + 7.0, w, 32.0)
    }

    fn address_frame(&self) -> R {
        let s = self.search_frame();
        r(156.0, TABS_H + 7.0, s.x - 156.0 - 8.0, 32.0)
    }

    pub fn layout(&'static self) {
        let s = scale(self.h);
        let (_, p) = self.list_area();
        for n in self.shown() {
            self.on(n, || {
                // Columns wider than the list, even for a moment, would bring
                // up a scroll bar at its bottom.
                self.fit_columns(false);
                place(self.list(), self.pane_area(n).1, s);
                if !self.tabs.borrow().is_empty() {
                    self.set_columns();
                }
                self.fit_columns(false);
                self.fit_columns(true);
            });
        }
        self.scroll_side(0.0);
        self.preview.place(p, s);
        place_edit(self.search, self.search_frame(), 34.0, 30.0, s);
        place_edit(self.address, self.address_frame(), 12.0, 12.0, s);
        redraw(self.h);
    }

    /// One step of dragging a divider.
    fn drag_layout(&'static self) {
        let s = scale(self.h);
        let b = self.list_area().0;
        let part = r(b.x, b.y, area(self.h).w - b.x, b.h).px(s);
        let change = || {
            self.layout();
            let lists = self.shown().into_iter().map(|n| self.on(n, || self.list()));
            lists.chain(self.preview.shown()).collect()
        };
        at_once(self.h, part, change, || self.paint());
    }

    fn tab_rects(&self) -> Vec<R> {
        let a = area(self.h);
        let n = self.tabs.borrow().len().max(1) as f32;
        let w = ((a.w - 138.0 - 86.0) / n).clamp(60.0, 220.0);
        // Room for the whole curve of the first one.
        (0..n as usize).map(|i| r(22.0 + i as f32 * w, 6.0, w, TABS_H - 6.0)).collect()
    }

    fn caption_rects(&self) -> [R; 3] {
        let a = area(self.h);
        [r(a.w - 138.0, 0.0, 46.0, 34.0), r(a.w - 92.0, 0.0, 46.0, 34.0), r(a.w - 46.0, 0.0, 46.0, 34.0)]
    }

    fn crumb_rects(&self) -> Vec<(R, String, Loc, bool)> {
        let f = self.address_frame();
        let all = self.loc().crumbs();
        let widths: Vec<f32> = all.iter().map(|(n, _)| draw::measure(n, BODY, 2000.0).0.min(220.0) + 14.0).collect();
        // Drops steps from the front until the rest fits.
        let mut from = 0;
        while from + 1 < all.len() && widths[from..].iter().map(|w| w + 16.0).sum::<f32>() > f.w - 62.0 {
            from += 1;
        }
        let mut x = f.x + 28.0;
        let last = all.len() - 1;
        all.into_iter()
            .enumerate()
            .skip(from)
            .map(|(i, (n, l))| {
                let w = widths[i].min((f.right() - x - 36.0).max(20.0));
                let q = r(x, f.y + 3.0, w, 26.0);
                x += w + 16.0;
                (q, n, l, i == last)
            })
            .collect()
    }

    fn star(&self) -> R {
        let f = self.address_frame();
        r(f.right() - 31.0, f.y + 3.0, 28.0, 26.0)
    }

    /// The command row: what, icon, label, and whether it works right now.
    fn commands(&self) -> Vec<(R, Cmd, Icon, &'static str, bool)> {
        if self.tabs.borrow().is_empty() {
            return vec![];
        }
        let a = area(self.h);
        let loc = self.loc();
        let sel = self.picked();
        let some = !sel.is_empty();
        let disk = loc.folder().is_some();
        let edit = loc.archive.as_ref().is_some_and(|a| a.info.editable);
        let archives = disk && some && sel.iter().all(|r| !r.is_dir() && creel_engine::opens_as_archive(&r.name));
        let inside = loc.archive.is_some();
        let mut out = vec![];
        let mut x = 10.0;
        let y = TABS_H + NAV_H + 5.0;
        let wide = a.w > 760.0;
        for (c, i, label, on) in [
            (Cmd::Extract, icons::EXTRACT, "Extract", inside || archives),
            (Cmd::Compress, icons::COMPRESS, if inside { "Add files" } else { "Compress" }, disk && some || edit),
            (Cmd::Test, icons::TEST, "Test", inside || archives),
        ] {
            let w = if wide { draw::measure(label, BODY, 500.0).0 + 46.0 } else { 38.0 };
            out.push((r(x, y, w, 34.0), c, i, if wide { label } else { "" }, on));
            x += w + 4.0;
        }
        x += 13.0;
        for (c, i, on) in [
            (Cmd::NewFolder, icons::NEW_FOLDER, disk || edit),
            (Cmd::Copy, icons::COPY, some && (disk || inside)),
            (Cmd::Paste, icons::PASTE, (disk || edit) && shell::can_paste()),
            (Cmd::Rename, icons::RENAME, sel.len() == 1 && (disk || edit)),
            (Cmd::Delete, icons::DELETE, some && (disk || edit)),
        ] {
            out.push((r(x, y, 38.0, 34.0), c, i, "", on));
            x += 40.0;
        }
        out.push((r(a.w - 128.0, y, 38.0, 34.0), Cmd::Split, icons::SPLIT, "", true));
        out.push((r(a.w - 88.0, y, 38.0, 34.0), Cmd::Preview, icons::PREVIEW, "", true));
        out.push((r(a.w - 48.0, y, 38.0, 34.0), Cmd::More, icons::MORE, "", true));
        out
    }

    fn hit(&self, x: f32, y: f32) -> Hit {
        let a = area(self.h);
        if y < TABS_H {
            for (q, h) in self.caption_rects().iter().zip([Hit::Min, Hit::Max, Hit::Close]) {
                if q.has(x, y) {
                    return h;
                }
            }
            let t = self.tab_rects();
            for (i, q) in t.iter().enumerate() {
                if q.has(x, y) {
                    let close = q.w > 90.0 || i == self.cur();
                    return if close && x > q.right() - 32.0 { Hit::CloseTab(i) } else { Hit::Tab(i) };
                }
            }
            if let Some(l) = t.last()
                && r(l.right() + 18.0, 6.0, 32.0, 30.0).has(x, y)
            {
                return Hit::NewTab;
            }
            return Hit::None;
        }
        if y < TABS_H + NAV_H {
            for (i, h) in [Hit::Back, Hit::Forward, Hit::Up, Hit::Refresh].into_iter().enumerate() {
                if r(10.0 + i as f32 * 36.0, TABS_H + 6.0, 34.0, 34.0).has(x, y) {
                    return h;
                }
            }
            if self.address_frame().has(x, y) {
                if unsafe { IsWindowVisible(self.address).as_bool() } {
                    return Hit::None;
                }
                if self.star().has(x, y) && self.loc().pin().is_some() {
                    return Hit::Star;
                }
                for (i, c) in self.crumb_rects().iter().enumerate() {
                    if c.0.has(x, y) {
                        return Hit::Crumb(i);
                    }
                }
                return Hit::Address;
            }
            let s = self.search_frame();
            if s.has(x, y) && x > s.right() - 30.0 && !text_of(self.search).is_empty() {
                return Hit::ClearSearch;
            }
            return Hit::None;
        }
        if y < TOP {
            return self.commands().iter().find(|c| c.0.has(x, y) && c.4).map_or(Hit::None, |c| Hit::Cmd(c.1));
        }
        if y >= a.h - STATUS_H {
            return self.status_buttons().into_iter().find(|b| b.0.has(x, y)).map_or(Hit::None, |b| b.1);
        }
        let (l, p) = self.list_area();
        if p.w > 0.0 && x >= l.right() && x < p.x {
            return Hit::Splitter;
        }
        if x < l.x {
            let i = self.side().iter().position(|s| matches!(s.1, Side::Go { .. }) && s.0.has(x, y));
            return i.map_or(Hit::None, Hit::Side);
        }
        if self.split.get() {
            for n in self.shown() {
                if self.pane_area(n).0.has(x, y) {
                    return Hit::Caption(n);
                }
            }
            if x >= self.pane_area(0).1.right() && x < self.pane_area(1).1.x {
                return Hit::Middle;
            }
        }
        Hit::None
    }

    fn hint(&self, h: Hit) -> String {
        match h {
            Hit::Tab(i) => self.tabs.borrow().get(i).map_or(String::new(), |t| t.loc.address()),
            Hit::CloseTab(_) => "Close tab (Ctrl+W)".into(),
            Hit::NewTab => "New tab (Ctrl+T)".into(),
            Hit::Back => "Back (Alt+Left)".into(),
            Hit::Forward => "Forward (Alt+Right)".into(),
            Hit::Up => "Up (Alt+Up)".into(),
            Hit::Refresh => "Refresh (F5)".into(),
            Hit::ClearSearch => "Clear the search".into(),
            Hit::Star if self.loc().pin().is_some_and(|p| self.is_favorite(&p)) => "Remove from favorites (Ctrl+D)".into(),
            Hit::Star => "Add to favorites (Ctrl+D)".into(),
            Hit::Panel if self.side_width() > 0.0 => "Hide the navigation panel".into(),
            Hit::Panel => "Show the navigation panel".into(),
            Hit::View(false) => "Details (Ctrl+Shift+6)".into(),
            Hit::View(true) => "Thumbnails (Ctrl+Shift+2)".into(),
            Hit::Side(i) => match self.side().into_iter().nth(i) {
                Some((_, Side::Go { path, .. })) if path.len() > 2 => path,
                _ => String::new(),
            },
            Hit::Cmd(c) => match c {
                Cmd::Extract => "Extract (Ctrl+E)",
                Cmd::Compress if self.loc().archive.is_some() => "Add files to this archive",
                Cmd::Compress => "Compress (Ctrl+K)",
                Cmd::Test => "Check for damage (Ctrl+Shift+T)",
                Cmd::NewFolder => "New folder (Ctrl+Shift+N)",
                Cmd::Copy => "Copy (Ctrl+C)",
                Cmd::Cut => "Cut (Ctrl+X)",
                Cmd::Paste => "Paste (Ctrl+V)",
                Cmd::Rename => "Rename (F2)",
                Cmd::Delete => "Delete (Del)",
                Cmd::Split => "Two folders side by side (F9)",
                Cmd::Preview => "Preview (Alt+P)",
                Cmd::More => "More",
            }
            .into(),
            _ => String::new(),
        }
    }

    fn tool(&self) -> TTTOOLINFOW {
        TTTOOLINFOW { cbSize: size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_SUBCLASS, hwnd: self.h, uId: 1, ..Default::default() }
    }

    fn add_tip(&self) {
        let mut e = [0u16];
        let mut t = self.tool();
        t.lpszText = PWSTR(e.as_mut_ptr());
        send(self.tip, TTM_ADDTOOLW, 0, &t as *const _ as isize);
        send(self.tip, TTM_SETMAXTIPWIDTH, 0, 600);
    }

    fn set_hot(&self, h: Hit) {
        if self.hot.replace(h) == h {
            return;
        }
        redraw(self.h);
        let text = self.hint(h);
        let mut w: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut t = self.tool();
        t.lpszText = PWSTR(w.as_mut_ptr());
        t.rect = if text.is_empty() { RECT::default() } else { client(self.h) };
        send(self.tip, TTM_POP, 0, 0);
        send(self.tip, TTM_UPDATETIPTEXTW, 0, &t as *const _ as isize);
        send(self.tip, TTM_NEWTOOLRECTW, 0, &t as *const _ as isize);
    }

    fn paint(&self) {
        if self.tabs.borrow().is_empty() {
            draw::window(self.h, |p, a| p.fill(a, theme::get().surface));
            return;
        }
        let t = theme::get();
        let hot = self.hot.get();
        let press = self.press.get();
        let focus = unsafe { GetFocus() };
        let active = unsafe { GetForegroundWindow() == self.h };
        let max = unsafe { IsZoomed(self.h).as_bool() };
        draw::window(self.h, |p, a| {
            p.fill(a, t.surface);
            p.fill(r(0.0, 0.0, a.w, TABS_H), t.frame);
            // Tabs.
            let rects = self.tab_rects();
            let cur = self.cur();
            let over = match hot {
                Hit::Tab(n) | Hit::CloseTab(n) if n != cur && n < rects.len() => Some(n),
                _ => None,
            };
            // Thin lines between tabs without a shape. The one in use comes
            // last, so that nothing ever cuts into its curves.
            for (i, q) in rects.iter().enumerate() {
                if ![Some(cur), cur.checked_sub(1), over, over.and_then(|n| n.checked_sub(1))].contains(&Some(i)) {
                    p.fill(r(q.right() - 0.5, q.y + 8.0, 1.0, 18.0), t.frame.mix(t.text, 0.2));
                }
            }
            if let Some(n) = over {
                p.tab(rects[n], t.frame.mix(t.surface, 0.45), None);
            }
            let drop = |i: usize| (self.spot.get() == Some(Spot::Tab(i))).then_some(t.accent);
            for (i, q) in rects.iter().enumerate() {
                if i != cur && drop(i).is_some() {
                    p.tab(*q, t.frame.mix(t.surface, 0.45), drop(i));
                }
            }
            p.tab(rects[cur], t.surface, drop(cur));
            for (i, q) in rects.iter().enumerate() {
                let tabs = self.tabs.borrow();
                let tab = &tabs[i];
                let beside = self.split.get() && i == self.panes[1 - self.pane.get()].tab.get();
                let icon = icon_of(&tab.loc);
                let ink = if i == cur || beside { t.text } else { t.dim };
                if beside {
                    // In the other half of the window.
                    p.round(r(q.x + 14.0, q.bottom() - 5.0, q.w - 28.0, 2.0), 1.0, t.frame.mix(t.accent, 0.6));
                }
                p.icon(icon, q.x + 14.0, q.y + 8.0, 17.0, if i == cur && tab.loc.archive.is_some() { t.accent } else { ink });
                let close = q.w > 90.0 || i == cur;
                let w = q.w - if close { 70.0 } else { 46.0 };
                if w > 0.0 {
                    p.text(&tab.loc.title(), r(q.x + 38.0, q.y, w, q.h - 1.0), SMALL, ink);
                }
                if close {
                    let c = r(q.right() - 30.0, q.y + 6.0, 22.0, 22.0);
                    if hot == Hit::CloseTab(i) {
                        p.round(c, 4.0, t.press);
                    }
                    p.icon(icons::CLOSE, c.x + 4.0, c.y + 4.0, 14.0, ink);
                }
            }
            if let Some(l) = rects.last() {
                let q = r(l.right() + 18.0, 6.0, 32.0, 28.0);
                if hot == Hit::NewTab {
                    p.round(q, 4.0, t.frame.mix(t.surface, 0.7));
                }
                p.icon(icons::ADD, q.x + 8.0, q.y + 6.0, 16.0, t.dim);
            }
            // Window buttons.
            for (q, (h, i)) in self.caption_rects().iter().zip([
                (Hit::Min, icons::MINIMIZE),
                (Hit::Max, if max { icons::RESTORE } else { icons::MAXIMIZE }),
                (Hit::Close, icons::CLOSE),
            ]) {
                let on = hot == h;
                let red = h == Hit::Close;
                if on {
                    let c = if red { theme::Color(0xC42B1C) } else { t.frame.mix(t.text, 0.09) };
                    p.fill(*q, if press == h { c.mix(t.frame, 0.2) } else { c });
                }
                let ink = if on && red { theme::Color(0xFFFFFF) } else if active { t.text } else { t.faint };
                p.icon(i, q.x + 15.5, q.y + 9.5, 15.0, ink);
            }
            // Navigation.
            let (back, fwd) = self.with(|t| (!t.back.is_empty(), !t.forward.is_empty()));
            let up = self.loc().up().is_some();
            for (i, (h, ic, on)) in [
                (Hit::Back, icons::BACK, back),
                (Hit::Forward, icons::FORWARD, fwd),
                (Hit::Up, icons::UP, up),
                (Hit::Refresh, icons::REFRESH, true),
            ]
            .into_iter()
            .enumerate()
            {
                let q = r(10.0 + i as f32 * 36.0, TABS_H + 6.0, 34.0, 34.0);
                if hot == h && on {
                    p.round(q, 5.0, if press == h { t.press } else { t.hover });
                }
                p.icon(ic, q.x + 8.0, q.y + 8.0, 18.0, if on { t.text } else { t.edge });
            }
            let f = self.address_frame();
            let editing = unsafe { IsWindowVisible(self.address).as_bool() };
            field_frame(p, f, editing && focus == self.address);
            if !editing {
                let loc = self.loc();
                let ic = match icon_of(&loc) {
                    icons::FOLDER => icons::FOLDER_OPEN,
                    i => i,
                };
                p.icon(ic, f.x + 8.0, f.y + 7.5, 17.0, t.dim);
                if let Some(pin) = loc.pin() {
                    let q = self.star();
                    if hot == Hit::Star {
                        p.round(q, 4.0, t.press);
                    }
                    let on = self.is_favorite(&pin);
                    p.icon(if on { icons::STAR_ON } else { icons::STAR }, q.x + 6.0, q.y + 5.0, 16.0, if on { t.accent } else { t.dim });
                }
                p.clip(f.inset(2.0, 2.0), || {
                    for (i, (q, name, _, last)) in self.crumb_rects().into_iter().enumerate() {
                        if hot == Hit::Crumb(i) {
                            p.round(q, 4.0, t.press);
                        }
                        p.text(&name, r(q.x + 7.0, q.y, q.w - 9.0, q.h), BODY, if last { t.text } else { t.dim });
                        if !last {
                            p.icon(icons::CHEVRON_RIGHT, q.right() + 1.0, q.y + 6.0, 14.0, t.faint);
                        }
                    }
                });
            }
            let f = self.search_frame();
            field_frame(p, f, focus == self.search);
            p.icon(icons::SEARCH, f.x + 10.0, f.y + 8.0, 16.0, t.dim);
            if text_of(self.search).is_empty() {
                if focus != self.search {
                    // Drawn over the empty field by the field itself.
                }
            } else {
                let q = r(f.right() - 28.0, f.y + 5.0, 22.0, 22.0);
                if hot == Hit::ClearSearch {
                    p.round(q, 4.0, t.press);
                }
                p.icon(icons::CLOSE, q.x + 4.0, q.y + 4.0, 14.0, t.dim);
            }
            // Commands.
            let y = TABS_H + NAV_H;
            let preview_on = self.settings.borrow().on("preview", true);
            let cmds = self.commands();
            for (q, c, i, label, on) in &cmds {
                let h = Hit::Cmd(*c);
                if hot == h && *on {
                    p.round(*q, 5.0, if press == h { t.press } else { t.hover });
                } else if *c == Cmd::Preview && preview_on || *c == Cmd::Split && self.split.get() {
                    p.round(*q, 5.0, t.press);
                }
                let ink = if *on { t.text } else { t.edge };
                let tint = if *on && matches!(c, Cmd::Extract | Cmd::Compress | Cmd::Test) { t.accent } else { ink };
                p.icon(i, q.x + 9.0, q.y + 7.0, 20.0, tint);
                if !label.is_empty() {
                    p.text(label, r(q.x + 35.0, q.y, q.w - 36.0, q.h), BODY, ink);
                }
            }
            if let Some(q) = cmds.iter().find(|c| c.1 == Cmd::NewFolder) {
                p.fill(r(q.0.x - 9.0, y + 12.0, 1.0, 20.0), t.line);
            }
            p.fill(r(0.0, TOP - 1.0, a.w, 1.0), t.line);
            let (l, pr) = self.list_area();
            if pr.w > 0.0 {
                p.fill(r(l.right(), l.y, 5.0, l.h), t.list);
                let c = if hot == Hit::Splitter || press == Hit::Splitter { t.accent } else { t.line };
                p.fill(r(l.right() + 2.0, l.y, 1.0, l.h), c);
            }
            if l.x > 0.0 {
                p.fill(r(0.0, TOP, l.x, l.h), t.surface);
                p.fill(r(l.x - 1.0, TOP, 1.0, l.h), t.line);
                p.clip(r(0.0, TOP, l.x - 1.0, l.h), || self.paint_side(p, hot, press));
            }
            if self.split.get() {
                for n in self.shown() {
                    let (c, b) = self.pane_area(n);
                    let on = n == self.pane.get();
                    p.fill(c, if self.spot.get() == Some(Spot::List(n, -1)) { t.select } else { t.list });
                    let loc = self.on(n, || self.loc());
                    let ink = if on { t.text } else { t.dim };
                    p.icon(icon_of(&loc), c.x + 14.0, c.y + 6.0, 16.0, if on { t.accent } else { t.dim });
                    p.text(&if loc.pin().is_some() { loc.address() } else { loc.title() }, r(c.x + 38.0, c.y, c.w - 46.0, c.h), SMALL, ink);
                    if on {
                        p.fill(r(c.x, c.y, c.w, 2.0), t.accent);
                    }
                    if n == 0 {
                        p.fill(r(b.right(), c.y, 5.0, l.h), t.list);
                        let c = if hot == Hit::Middle || press == Hit::Middle { t.accent } else { t.line };
                        p.fill(r(b.right() + 2.0, l.y, 1.0, l.h), c);
                    }
                }
            }
            // Status.
            let q = r(0.0, a.h - STATUS_H, a.w, STATUS_H);
            p.fill(r(0.0, q.y, a.w, 1.0), t.line);
            let (left, right) = self.status();
            let say = if right.is_empty() { left } else { format!("{left}    {right}") };
            p.text(&say, r(80.0, q.y + 1.0, (a.w - 160.0).max(0.0), q.h - 1.0), SMALL.center(), t.dim);
            for (q, h, icon, on) in self.status_buttons() {
                if h == hot {
                    p.round(q, 4.0, if h == press { t.press } else { t.hover });
                }
                p.icon(icon, q.x + 7.0, q.y + 4.0, 20.0, if on { t.accent } else { t.dim });
            }
        });
    }

    fn paint_side(&self, p: &Paint, hot: Hit, press: Hit) {
        let t = theme::get();
        let here = self.loc().pin().unwrap_or_else(|| self.loc().address());
        for (i, (q, s)) in self.side().into_iter().enumerate() {
            match s {
                Side::Head(n) => p.text(n, r(q.x + 8.0, q.y + 4.0, q.w - 16.0, q.h - 4.0), SMALL, t.dim),
                Side::Hint(n) => p.text(n, r(q.x + 8.0, q.y + 2.0, q.w - 16.0, q.h - 4.0), SMALL.wrap(), t.faint),
                Side::Go { icon, name, path, .. } => {
                    let bar = q.inset(0.0, 1.0);
                    let on = path.eq_ignore_ascii_case(&here);
                    if hot == Hit::Side(i) {
                        p.round(bar, 4.0, if press == hot { t.press } else { t.hover });
                    } else if on {
                        p.round(bar, 4.0, t.press);
                    }
                    if self.spot.get() == Some(Spot::Side(i)) {
                        p.outline(bar, 4.0, t.accent);
                    }
                    p.icon(icon, q.x + 9.0, q.y + 6.5, 17.0, if on { t.accent } else { t.dim });
                    p.text(&name, r(q.x + 34.0, q.y, q.w - 40.0, q.h), BODY, t.text);
                }
            }
        }
        if self.spot.get() == Some(Spot::Pin) {
            let l = self.side();
            let end = l.iter().rposition(|s| matches!(s.1, Side::Head(_))).unwrap_or(1);
            let q = l[0].0;
            p.outline(r(q.x, q.y, q.w, l[end].0.y - q.y), 6.0, t.accent);
        }
    }

    /// The buttons at both ends of the status bar, and whether each is on.
    fn status_buttons(&self) -> [(R, Hit, Icon, bool); 3] {
        let a = area(self.h);
        let thumbs = self.p().thumbs.get();
        let at = |x: f32| r(x, a.h - STATUS_H + 2.0, 30.0, 24.0);
        [
            (at(6.0), Hit::Panel, icons::PANEL_16, self.side_width() > 0.0),
            (at(a.w - 68.0), Hit::View(false), icons::DETAILS_16, !thumbs),
            (at(a.w - 36.0), Hit::View(true), icons::THUMBS_16, thumbs),
        ]
    }

    fn status(&self) -> (String, String) {
        let sel = self.picked();
        let (n, loc, loading, filter) = self.with(|t| (t.rows.len(), t.loc.clone(), t.loading, t.filter.clone()));
        let items = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        let mut left = if loading { "Reading...".into() } else if filter.is_empty() { items(n) } else { format!("{} found", items(n)) };
        if !sel.is_empty() {
            let size: u64 = sel.iter().filter_map(|r| r.size).sum();
            left += &format!("    {} selected", sel.len());
            if size > 0 && sel.iter().any(|r| r.what != What::Drive) {
                left += &format!(", {}", size_text(size));
            }
        }
        let note = self.note.borrow();
        if !note.is_empty() {
            left += &format!("    {note}");
        }
        let right = match &loc.archive {
            Some(a) => {
                let total = a.tree.nodes[0].size;
                let mut s = a.info.format.clone();
                if a.info.solid {
                    s += ", solid";
                }
                if a.info.names_encrypted || a.entries.iter().any(|e| e.encrypted) {
                    s += ", encrypted";
                }
                s += &format!("    {} packed into {}", size_text(total), size_text(a.size));
                if total > 0 && a.size < total {
                    s += &format!(" ({}%)", (a.size as f64 / total as f64 * 100.0).round());
                }
                s
            }
            None => String::new(),
        };
        (left, right)
    }

    fn paint_row(&self, d: &DRAWITEMSTRUCT) {
        let i = d.itemID as usize;
        let t = theme::get();
        let s = scale(self.h);
        let Some(row) = self.tabs.try_borrow().ok().and_then(|tabs| tabs.get(self.cur()).and_then(|t| t.rows.get(i).cloned())) else { return };
        let mut q = d.rcItem;
        let view = client(self.list());
        let left = q.left as f32 / s;
        q.left = 0;
        q.right = q.right.max(view.right);
        let selected = d.itemState.0 & ODS_SELECTED.0 != 0;
        let focused = d.itemState.0 & ODS_FOCUS.0 != 0;
        let list_focus = unsafe { GetFocus() == self.list() };
        let hot = self.p().hot_row.get() == i as i32 || self.p().drop_row.get() == i as i32;
        let h = (q.bottom - q.top) as f32 / s;
        let columns: isize = (0..self.columns().len()).map(|n| send(self.list(), LVM_GETCOLUMNWIDTH, n, 0)).sum();
        let w = (view.right as f32 / s).min(left + columns as f32 / s + 4.0);
        let back = if selected {
            if list_focus { t.select } else { t.select.mix(t.list, 0.45) }
        } else if hot {
            t.hover.mix(t.list, 0.35)
        } else {
            t.list
        };
        draw::into(d.hDC, q, s, |p| {
            p.fill(r(0.0, 0.0, (q.right as f32) / s, h), t.list);
            let bar = r(4.0, 1.0, w - 8.0, h - 2.0);
            if selected || hot {
                p.round(bar, 4.0, back);
            }
            if self.p().drop_row.get() == i as i32 || focused && list_focus && !selected {
                p.outline(bar, 4.0, t.accent);
            }
            let mut x = left;
            for (n, c) in self.columns().iter().enumerate() {
                let cw = send(self.list(), LVM_GETCOLUMNWIDTH, n, 0) as f32 / s;
                let text = cell(&row, *c);
                let cell = if *c == Col::Name { r(x + 38.0, 0.0, cw - 44.0, h) } else { r(x + 8.0, 0.0, cw - 16.0, h) };
                let ink = if *c == Col::Name { t.text } else { t.dim };
                let ink = if row.attrs & 2 != 0 { t.faint } else { ink };
                if cell.w > 4.0 {
                    let mut cell = cell;
                    if *c == Col::Name && (row.encrypted || row.link) {
                        let tw = draw::measure(&text, BODY, 2000.0).0.min(cell.w - 18.0);
                        p.icon(if row.encrypted { icons::LOCK } else { icons::LINK }, cell.x + tw + 5.0, 7.0, 13.0, t.faint);
                        cell.w -= 18.0;
                    }
                    p.text(&text, cell, if right_side(*c) { BODY.right() } else { BODY }, ink);
                }
                x += cw;
            }
        });
        // The file icon comes from Windows' own list, on top of the row.
        let il = shell::icon_list();
        unsafe {
            let (mut iw, mut ih) = (16, 16);
            let _ = ImageList_GetIconSize(il, Some(&mut iw), Some(&mut ih));
            let x = ((left + 14.0) * s) as i32;
            let y = q.top + (q.bottom - q.top - ih) / 2;
            let first = send(self.list(), LVM_GETCOLUMNWIDTH, 0, 0) as i32 + d.rcItem.left;
            if x + iw < first {
                SetBkMode(d.hDC, TRANSPARENT);
                let style = if row.attrs & 2 != 0 { ILD_TRANSPARENT | ILD_BLEND50 } else { ILD_TRANSPARENT };
                let _ = ImageList_DrawEx(il, row.icon, d.hDC, x, y, 0, 0, COLORREF(CLR_NONE as u32), back.gdi(), style);
            }
        }
    }

    fn paint_cell(&self, dc: HDC, i: usize) {
        let t = theme::get();
        let s = scale(self.h);
        let Some((loc, row)) = self.tabs.try_borrow().ok().and_then(|tabs| {
            let t = tabs.get(self.cur())?;
            Some((t.loc.clone(), t.rows.get(i)?.clone()))
        }) else {
            return;
        };
        let q = self.cell_rect(i);
        let view = client(self.list());
        if q.bottom <= 0 || q.top >= view.bottom {
            return;
        }
        let state = send(self.list(), LVM_GETITEMSTATE, i, (LVIS_SELECTED.0 | LVIS_FOCUSED.0) as isize) as u32;
        let selected = state & LVIS_SELECTED.0 != 0;
        let focused = state & LVIS_FOCUSED.0 != 0;
        let list_focus = unsafe { GetFocus() == self.list() };
        let drop = self.p().drop_row.get() == i as i32;
        let px = (THUMB * s) as u32;
        let found = self.thumbs.get(&loc, &row, px);
        let framed = found.is_some();
        let pic = found.or_else(|| self.thumbs.icon(row.icon, px));
        draw::into(dc, q, s, |p| {
            let (w, h) = CELL;
            p.fill(r(0.0, 0.0, w + 1.0, h + 1.0), t.list);
            let bar = r(1.0, 1.0, w - 2.0, h - 2.0);
            if selected {
                p.round(bar, 4.0, if list_focus { t.select } else { t.select.mix(t.list, 0.45) });
            } else if drop || self.p().hot_row.get() == i as i32 {
                p.round(bar, 4.0, t.hover.mix(t.list, 0.35));
            }
            if drop || focused && list_focus && !selected {
                p.outline(bar, 4.0, t.accent);
            }
            if let Some(pic) = &pic {
                // Whole pixels, so that it stays sharp.
                let k = (px as f32 / pic.w.max(pic.h) as f32).min(1.0);
                let (pw, ph) = ((pic.w as f32 * k).round(), (pic.h as f32 * k).round());
                let x = ((w * s - pw) / 2.0).round();
                // Pictures stand in the middle, as icons do.
                let y = (7.0 * s + (px as f32 - ph) / 2.0).round();
                let a = r(x / s, y / s, pw / s, ph / s);
                p.picture(pic, a);
                if framed {
                    p.outline(a, 0.0, t.line);
                }
            }
            let mut name = r(6.0, 107.0, w - 12.0, 36.0);
            if row.encrypted || row.link {
                p.icon(if row.encrypted { icons::LOCK } else { icons::LINK }, 6.0, 109.0, 13.0, t.faint);
                name = r(20.0, 107.0, w - 40.0, 36.0);
            }
            p.text(&cell(&row, Col::Name), name, SMALL.wrap().center(), if row.attrs & 2 != 0 { t.faint } else { t.text });
        });
    }

    fn paint_header(&self, d: &NMCUSTOMDRAW) -> isize {
        let t = theme::get();
        let s = scale(self.h);
        match d.dwDrawStage {
            CDDS_PREPAINT => {
                draw::into(d.hdc, client(d.hdr.hwndFrom), s, |p| {
                    let a = area(d.hdr.hwndFrom);
                    p.fill(a, t.list);
                    p.fill(r(0.0, a.h - 1.0, a.w, 1.0), t.line);
                });
                (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as isize
            }
            CDDS_POSTPAINT => {
                // Windows fills the room after the last column in its own color.
                let mut q = client(d.hdr.hwndFrom);
                let mut last = RECT::default();
                // There are none yet when the window just opened.
                if let Some(n) = self.columns().len().checked_sub(1) {
                    send(d.hdr.hwndFrom, HDM_GETITEMRECT, n, &mut last as *mut _ as isize);
                }
                q.left = last.right;
                if q.left < q.right {
                    draw::into(d.hdc, q, s, |p| {
                        let (w, h) = ((q.right - q.left) as f32 / s, q.bottom as f32 / s);
                        p.fill(r(0.0, 0.0, w, h), t.list);
                        p.fill(r(0.0, h - 1.0, w, 1.0), t.line);
                    });
                }
                CDRF_DODEFAULT as isize
            }
            CDDS_ITEMPREPAINT => {
                let i = d.dwItemSpec;
                let Some(&(_, (c, label, ..))) = columns_of(self.p().shape.get()).get(i) else { return CDRF_SKIPDEFAULT as isize };
                let sort = self.with(|t| t.sort);
                let hot = d.uItemState.0 & (CDIS_HOT.0 | CDIS_SELECTED.0) != 0;
                draw::into(d.hdc, d.rc, s, |p| {
                    let a = r(0.0, 0.0, (d.rc.right - d.rc.left) as f32 / s, (d.rc.bottom - d.rc.top) as f32 / s);
                    p.fill(a, if hot { t.hover } else { t.list });
                    p.fill(r(0.0, a.h - 1.0, a.w, 1.0), t.line);
                    if hot {
                        p.fill(r(a.w - 1.0, 6.0, 1.0, a.h - 12.0), t.line);
                    }
                    let on = sort.0 == c;
                    let mut q = r(if i == 0 { 14.0 } else { 8.0 }, 0.0, a.w - if i == 0 { 22.0 } else { 16.0 }, a.h - 1.0);
                    if on {
                        q.w -= 16.0;
                        let tw = draw::measure(label, SMALL, 500.0).0;
                        let x = if right_side(c) { a.w - 20.0 } else { q.x + tw.min(q.w) + 4.0 };
                        p.icon(if sort.1 { icons::CHEVRON_DOWN } else { icons::CHEVRON_UP }, x, (a.h - 13.0) / 2.0, 12.0, t.accent);
                    }
                    p.text(label, q, if right_side(c) { SMALL.right() } else { SMALL }, if on { t.text } else { t.dim });
                });
                CDRF_SKIPDEFAULT as isize
            }
            _ => CDRF_DODEFAULT as isize,
        }
    }

    pub fn apply_theme(&self) {
        theme::frame(self.h);
        let t = theme::get();
        theme::control(self.tip);
        for Pane { list, .. } in &self.panes {
            theme::control(*list);
            send(*list, LVM_SETBKCOLOR, 0, t.list.gdi().0 as isize);
            send(*list, LVM_SETTEXTBKCOLOR, 0, t.list.gdi().0 as isize);
            send(*list, LVM_SETTEXTCOLOR, 0, t.text.gdi().0 as isize);
        }
        self.preview.theme();
        unsafe {
            let _ = RedrawWindow(Some(self.h), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_ERASE);
        }
    }

    /// Shows colors before they are saved.
    pub fn try_theme(&'static self, n: usize) {
        theme::refresh(mode_of(n as i64));
        self.apply_theme();
    }

    pub fn settings_changed(&'static self) {
        theme::refresh(mode(&self.settings.borrow()));
        self.apply_theme();
        self.layout();
        for p in self.shown() {
            self.on(p, || self.refresh());
        }
    }

    // Input.

    fn key(&'static self, m: &MSG) -> bool {
        let k = VIRTUAL_KEY(m.wParam.0 as u16);
        let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let focus = unsafe { GetFocus() };
        if focus == self.address {
            match k {
                VK_RETURN => {
                    let t = text_of(self.address);
                    self.end_address(true);
                    self.visit(&t, alt);
                }
                VK_ESCAPE => self.end_address(true),
                VK_TAB => self.end_address(true),
                _ => return false,
            }
            return true;
        }
        if focus == self.search {
            match k {
                VK_ESCAPE => {
                    set_text(self.search, "");
                    self.focus_list();
                }
                VK_RETURN | VK_DOWN | VK_TAB => self.focus_list(),
                _ if ctrl && matches!(k.0 as u8, b'A' | b'C' | b'V' | b'X' | b'Z') => return false,
                _ if ctrl || alt || matches!(k, VK_F5 | VK_F6) => return self.shortcut(k, ctrl, shift, alt),
                _ => return false,
            }
            return true;
        }
        if focus != self.list() {
            // The rename field and the preview text.
            if k == VK_TAB && self.preview.has(focus) {
                self.focus_list();
                return true;
            }
            if self.preview.has(focus) && !(ctrl && matches!(k.0 as u8, b'A' | b'C')) {
                return self.shortcut(k, ctrl, shift, alt);
            }
            return false;
        }
        match k {
            VK_RETURN if alt => actions::properties(self),
            VK_RETURN if self.selected().len() > 1 => actions::open_many(self),
            VK_RETURN => self.open_row(ctrl, shift),
            VK_BACK => self.up(),
            VK_DELETE => actions::delete(self, shift),
            VK_F2 => actions::rename(self),
            VK_ESCAPE => {
                if text_of(self.search).is_empty() {
                    self.select_rows(&[]);
                } else {
                    set_text(self.search, "");
                }
            }
            VK_TAB if self.split.get() && !shift => {
                self.activate(1 - self.pane.get());
                self.focus_list();
            }
            VK_TAB => {
                if let Some(h) = self.preview.focusable() {
                    unsafe {
                        let _ = SetFocus(Some(h));
                    }
                }
            }
            _ => return self.shortcut(k, ctrl, shift, alt),
        }
        true
    }

    fn shortcut(&'static self, k: VIRTUAL_KEY, ctrl: bool, shift: bool, alt: bool) -> bool {
        match (k, ctrl, shift, alt) {
            (VK_F5, ..) => self.click(Hit::Refresh),
            (VK_F9, ..) => self.command(Cmd::Split),
            (VK_F6, ..) => self.edit_address(),
            (VK_LEFT, _, _, true) => self.step(true),
            (VK_RIGHT, _, _, true) => self.step(false),
            (VK_UP, _, _, true) => self.up(),
            (VK_TAB, true, back, _) => {
                let n = self.tabs.borrow().len();
                self.switch((self.cur() + if back { n - 1 } else { 1 }) % n);
            }
            _ => match (k.0 as u8, ctrl, shift, alt) {
                (b'P', false, _, true) => self.command(Cmd::Preview),
                (b'D', true, _, _) => self.click(Hit::Star),
                (b'D', false, _, true) | (b'L', true, _, _) => self.edit_address(),
                (b'T', true, false, _) => self.new_tab(),
                (b'T', true, true, _) => self.command(Cmd::Test),
                (b'W', true, _, _) => self.close_tab(self.cur()),
                (b'E', true, _, _) => self.command(Cmd::Extract),
                (b'K', true, _, _) => self.command(Cmd::Compress),
                (b'N', true, true, _) => self.command(Cmd::NewFolder),
                (b'C', true, true, _) => actions::copy_path(self),
                (b'C', true, _, _) => self.command(Cmd::Copy),
                (b'X', true, _, _) => self.command(Cmd::Cut),
                (b'V', true, _, _) => self.command(Cmd::Paste),
                (b'A', true, _, _) => self.state(-1, LVIS_SELECTED, LVIS_SELECTED),
                (b'F', true, _, _) => unsafe {
                    let _ = SetFocus(Some(self.search));
                    send(self.search, EM_SETSEL, 0, -1);
                },
                (b'6', true, true, _) => self.set_view(false),
                (b'2', true, true, _) => self.set_view(true),
                (n @ b'1'..=b'9', true, false, _) => self.switch(if n == b'9' { self.tabs.borrow().len() - 1 } else { (n - b'1') as usize }),
                _ => return false,
            },
        }
        true
    }

    pub fn focus_list(&self) {
        unsafe {
            let _ = SetFocus(Some(self.list()));
        }
    }

    fn new_tab(&'static self) {
        let l = match self.loc() {
            Loc { archive: Some(a), .. } => a.parent.clone(),
            l => l,
        };
        self.open_tab(l, true);
        self.focus_list();
    }

    fn edit_address(&self) {
        set_text(self.address, &self.loc().address());
        unsafe {
            let _ = ShowWindow(self.address, SW_SHOW);
            let _ = SetFocus(Some(self.address));
        }
        send(self.address, EM_SETSEL, 0, -1);
        redraw(self.h);
    }

    fn end_address(&self, focus: bool) {
        unsafe {
            if IsWindowVisible(self.address).as_bool() {
                let _ = ShowWindow(self.address, SW_HIDE);
                redraw(self.h);
            }
        }
        if focus {
            self.focus_list();
        }
    }

    pub fn command(&'static self, c: Cmd) {
        // Shortcuts come here too, whether the button works or not.
        if !matches!(c, Cmd::Cut) && !self.commands().iter().any(|x| x.1 == c && x.4) {
            return;
        }
        match c {
            Cmd::Extract => actions::extract(self),
            Cmd::Compress => actions::compress(self),
            Cmd::Test => actions::test(self),
            Cmd::NewFolder => actions::new_folder(self),
            Cmd::Copy => actions::copy(self, false),
            Cmd::Cut => actions::copy(self, true),
            Cmd::Paste => actions::paste(self),
            Cmd::Rename => actions::rename(self),
            Cmd::Delete => actions::delete(self, down(VK_SHIFT)),
            Cmd::Split => {
                let on = !self.split.get();
                self.set_split(on, None);
            }
            Cmd::Preview => {
                let on = self.settings.borrow().on("preview", true);
                self.settings.borrow_mut().set_on("preview", !on);
                self.layout();
                self.preview.show(self);
            }
            Cmd::More => {
                let q = self.commands().iter().find(|x| x.1 == c).unwrap().0;
                let s = scale(self.h);
                let mut p = POINT { x: (q.x * s) as i32, y: ((q.bottom() + 2.0) * s) as i32 };
                unsafe {
                    let _ = ClientToScreen(self.h, &mut p);
                }
                actions::more_menu(self, p.x, p.y);
            }
        }
    }

    fn click(&'static self, h: Hit) {
        match h {
            Hit::CloseTab(i) => self.close_tab(i),
            Hit::NewTab => self.new_tab(),
            Hit::Back => self.step(true),
            Hit::Forward => self.step(false),
            Hit::Up => self.up(),
            Hit::Refresh => {
                self.save_selection();
                self.fill_with(true);
            }
            Hit::Star => {
                if let Some(p) = self.loc().pin() {
                    self.toggle_favorite(&p);
                }
            }
            Hit::Side(i) => {
                self.open_side(i, down(VK_CONTROL));
                self.focus_list();
            }
            Hit::Caption(n) => {
                self.activate(n);
                self.focus_list();
            }
            Hit::Crumb(i) => {
                let all = self.crumb_rects();
                if let Some((_, _, l, last)) = all.get(i) {
                    if *last {
                        self.edit_address();
                    } else {
                        // Selects the step we came from.
                        let next = all.get(i + 1).map(|n| n.1.clone());
                        self.go(l.clone(), next.into_iter().collect());
                    }
                }
            }
            Hit::ClearSearch => {
                set_text(self.search, "");
                self.focus_list();
            }
            Hit::Cmd(c) => self.command(c),
            Hit::Panel => self.toggle_side(),
            Hit::View(thumbs) => self.set_view(thumbs),
            Hit::Min => unsafe {
                let _ = ShowWindow(self.h, SW_MINIMIZE);
            },
            Hit::Max => unsafe {
                let z = IsZoomed(self.h).as_bool();
                let _ = ShowWindow(self.h, if z { SW_RESTORE } else { SW_MAXIMIZE });
            },
            Hit::Close => unsafe {
                let _ = PostMessageW(Some(self.h), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            _ => {}
        }
    }

    fn save(&self) {
        if self.tabs.borrow().is_empty() || !unsafe { IsWindowVisible(self.h).as_bool() } {
            return;
        }
        self.save_columns();
        let mut w = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        unsafe {
            let _ = GetWindowPlacement(self.h, &mut w);
        }
        let s = scale(self.h);
        let q = w.rcNormalPosition;
        let folders: Vec<String> = self.shown().map(|p| self.on(p, || self.loc().outside().path)).collect();
        let mut st = self.settings.borrow_mut();
        st.set("x", q.left);
        st.set("y", q.top);
        st.set("w", ((q.right - q.left) as f32 / s).round());
        st.set("h", ((q.bottom - q.top) as f32 / s).round());
        st.set_on("max", unsafe { IsZoomed(self.h).as_bool() });
        for (k, f) in ["folder", "folder2"].iter().zip(folders) {
            st.set(k, f);
        }
        st.save();
    }

    pub fn quit(&self) {
        self.quitting.set(true);
        self.save();
        unsafe {
            let _ = DestroyWindow(self.h);
        }
    }

    pub fn update_found(&'static self, r: super::update::Release) {
        self.say(format!("Creel {} is out: More, Check for updates", r.version));
    }

    /// What a point of the screen is on, for dropping.
    fn spot_at(&self, x: i32, y: i32) -> Spot {
        let mut p = POINT { x, y };
        unsafe {
            let _ = ScreenToClient(self.h, &mut p);
        }
        let s = scale(self.h);
        let (fx, fy) = (p.x as f32 / s, p.y as f32 / s);
        if fy < TABS_H {
            return self.tab_rects().iter().position(|q| q.has(fx, fy)).map_or(Spot::Window, Spot::Tab);
        }
        let (body, _) = self.list_area();
        if fy < TOP || fy >= body.bottom() {
            return Spot::Window;
        }
        if fx < body.x {
            let l = self.side();
            let end = l.iter().rposition(|s| matches!(s.1, Side::Head(_))).unwrap_or(0);
            return match l.iter().position(|s| s.0.has(fx, fy)) {
                Some(i) if matches!(l[i].1, Side::Go { .. }) => Spot::Side(i),
                Some(i) if i < end => Spot::Pin,
                _ => Spot::Window,
            };
        }
        for n in self.shown() {
            let (cap, list) = self.pane_area(n);
            if cap.has(fx, fy) {
                return Spot::List(n, -1);
            }
            if !list.has(fx, fy) {
                continue;
            }
            return self.on(n, || {
                let mut p = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(self.list(), &mut p);
                }
                let i = self.row_at(p);
                let dir = i >= 0 && self.with(|t| t.rows.get(i as usize).is_some_and(|r| r.is_dir()));
                Spot::List(n, if dir { i } else { -1 })
            });
        }
        Spot::Window
    }

    /// Marks what a drop would go into. Staying on a tab brings it up.
    fn set_spot(&self, s: Option<Spot>) {
        let old = self.spot.replace(s);
        if old == s {
            return;
        }
        redraw(self.h);
        unsafe {
            match s {
                Some(Spot::Tab(_)) => {
                    SetTimer(Some(self.h), 3, 600, None);
                }
                _ => {
                    let _ = KillTimer(Some(self.h), 3);
                }
            }
        }
        for n in self.shown() {
            let row = match s {
                Some(Spot::List(p, i)) if p == n => i,
                _ => -1,
            };
            self.on(n, || self.set_drop_row(row));
        }
    }

    /// The place a drop on this spot would go to.
    fn spot_loc(&self, s: Spot) -> Option<Loc> {
        match s {
            Spot::Window | Spot::Pin => None,
            Spot::List(n, row) => Some(self.on(n, || self.target(row))),
            Spot::Tab(i) => self.tabs.borrow().get(i).map(|t| t.loc.clone()),
            Spot::Side(i) => match self.side().into_iter().nth(i)?.1 {
                Side::Go { path, .. } if !creel_engine::opens_as_archive(&path) => Some(Loc { archive: None, path }),
                _ => None,
            },
        }
    }

    fn row_at(&self, p: POINT) -> i32 {
        let mut h = LVHITTESTINFO { pt: p, ..Default::default() };
        let ask = if self.p().thumbs.get() { LVM_HITTEST } else { LVM_SUBITEMHITTEST };
        send(self.list(), ask, 0, &mut h as *mut _ as isize) as i32
    }

    fn set_drop_row(&self, i: i32) {
        let old = self.p().drop_row.replace(i);
        if old != i {
            for n in [old, i] {
                if n >= 0 {
                    send(self.list(), LVM_REDRAWITEMS, n as usize, n as isize);
                }
            }
        }
    }

    fn target(&self, row: i32) -> Loc {
        let loc = self.loc();
        let r = (row >= 0).then(|| self.with(|t| t.rows.get(row as usize).cloned())).flatten();
        match (r, &loc.archive) {
            (Some(r), Some(a)) => Loc { archive: loc.archive.clone(), path: a.tree.path(r.node) },
            (Some(r), None) => Loc::disk(&loc.child(&r.name)),
            _ => loc,
        }
    }
}

impl shell::Target for App {
    fn over(&self, x: i32, y: i32, ctrl: bool, shift: bool) -> DROPEFFECT {
        if self.tabs.borrow().is_empty() || !unsafe { IsWindowEnabled(self.h).as_bool() } {
            return DROPEFFECT_NONE;
        }
        self.home.set(true);
        let s = self.spot_at(x, y);
        let own = self.dragged.borrow();
        let effect = (|| {
            let own = own.as_ref();
            let from_archive = own.is_some_and(|d| d.from.archive.is_some());
            let t = match s {
                Spot::Window if own.is_none() => return DROPEFFECT_LINK,
                Spot::Pin if own.is_none_or(|d| !from_archive && d.rows.iter().any(|r| r.is_dir() || creel_engine::opens_as_archive(&r.name))) => return DROPEFFECT_LINK,
                _ => self.spot_loc(s),
            };
            let Some(t) = t else { return DROPEFFECT_NONE };
            if let Some(d) = own {
                let itself = d.rows.iter().any(|r| r.is_dir() && d.from.archive.is_none() && d.from.child(&r.name).to_string_lossy() == t.path);
                let same = match (&d.from.archive, &t.archive) {
                    (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                    // With Ctrl it makes a second copy in the same folder.
                    (None, None) => d.from.path.eq_ignore_ascii_case(&t.path) && !ctrl,
                    _ => false,
                };
                if itself || same {
                    return DROPEFFECT_NONE;
                }
            }
            match &t.archive {
                Some(a) if a.info.editable => DROPEFFECT_COPY,
                Some(_) => DROPEFFECT_NONE,
                None if t.folder().is_none() => DROPEFFECT_NONE,
                None if shift && !ctrl && !from_archive => DROPEFFECT_MOVE,
                None => DROPEFFECT_COPY,
            }
        })();
        // A tab is worth staying on even if nothing can be dropped on it.
        self.set_spot((effect != DROPEFFECT_NONE || matches!(s, Spot::Tab(_))).then_some(s));
        effect
    }
    fn leave(&self) {
        self.home.set(false);
        self.set_spot(None);
    }
    fn drop(&self, x: i32, y: i32, paths: Vec<PathBuf>, effect: DROPEFFECT) {
        let s = self.spot_at(x, y);
        let t = self.spot_loc(s);
        let mv = effect == DROPEFFECT_MOVE;
        let key = t.as_ref().and_then(|t| t.archive.as_ref()).map(|a| Arc::as_ptr(&a.archive) as *const () as usize);
        let path = t.map(|t| t.path);
        let mut own = self.dragged.borrow_mut();
        let from_archive = own.as_ref().is_some_and(|d| d.from.archive.is_some());
        if from_archive {
            *self.dropped.borrow_mut() = own.take();
        }
        drop(own);
        // Lets the program the files came from go on first.
        post(move |a| {
            let Some(path) = path else {
                if s == Spot::Pin {
                    for p in paths.iter().map(|p| p.to_string_lossy()).filter(|p| !a.is_favorite(p)) {
                        a.toggle_favorite(&p);
                    }
                    return;
                }
                for p in paths {
                    a.visit(&p.to_string_lossy(), true);
                }
                return;
            };
            let into = match key.map(|k| a.opened(k)) {
                Some(None) => return,
                Some(o) => o,
                None => None,
            };
            let from = a.dropped.take();
            match (from, into) {
                (Some(d), into) => actions::pass(a, d, into, &path),
                (None, Some(o)) => actions::add_to(a, &o, &path, paths),
                (None, None) => actions::take(a, &paths, Path::new(&path), mv),
            }
        });
    }
}

/// The sign for a place, in tabs and captions.
fn icon_of(l: &Loc) -> Icon {
    match (&l.archive, l.path.as_str()) {
        (Some(_), _) => icons::ARCHIVE,
        (None, "") => icons::COMPUTER,
        (None, p) if p.starts_with(model::NETWORK) => icons::NETWORK,
        _ => icons::FOLDER,
    }
}

impl App {
    /// Finds an open archive by the address of its shared part.
    pub fn opened(&self, key: usize) -> Option<Rc<Opened>> {
        let tabs = self.tabs.borrow();
        tabs.iter().find_map(|t| t.loc.archive.as_ref().filter(|a| Arc::as_ptr(&a.archive) as *const () as usize == key).cloned())
    }

    /// Swaps an archive that was changed on disk for its new version.
    pub fn replace_opened(&'static self, key: usize, new: Loaded, select: Vec<String>) {
        let Some(old) = self.opened(key) else { return };
        let new = new.into_opened(old.parent.clone());
        for t in self.tabs.borrow_mut().iter_mut() {
            let is = |l: &Loc| l.archive.as_ref().is_some_and(|a| Rc::ptr_eq(a, &old));
            for l in t.back.iter_mut().chain(&mut t.forward) {
                if is(l) {
                    l.archive = Some(new.clone());
                }
            }
            if is(&t.loc) {
                t.loc.archive = Some(new.clone());
                // The folder shown may be gone now.
                while new.tree.find(&t.loc.path).is_none() {
                    t.loc.path = t.loc.path.rsplit_once('/').map_or(String::new(), |(p, _)| p.into());
                }
                t.select = select.clone();
            }
        }
        for p in self.shown() {
            self.on(p, || self.fill());
        }
        redraw(self.h);
    }
}

fn cell(r: &Row, c: Col) -> String {
    match c {
        Col::Name if r.what == What::Drive => {
            let d = r.name.trim_end_matches('\\');
            if r.method.is_empty() { d.to_string() } else { format!("{} ({d})", r.method) }
        }
        Col::Name => r.name.clone(),
        Col::Place => r.place.clone(),
        Col::Size => r.size.map_or(String::new(), size_text),
        Col::Packed => match (r.packed, r.size) {
            (Some(0), Some(n)) if n > 0 => String::new(),
            (p, _) => p.map_or(String::new(), size_text),
        },
        Col::Free => r.packed.map_or(String::new(), size_text),
        Col::Kind => r.kind.clone(),
        Col::Modified => shell::date_text(r.mtime),
        Col::Crc => r.crc.map_or(String::new(), |c| format!("{c:08X}")),
        Col::Method => r.method.clone(),
    }
}

/// Keeps the field for a new name beside the icon; the list puts it on top.
unsafe extern "system" fn rename_proc(h: HWND, m: u32, a: WPARAM, b: LPARAM, _: usize, _: usize) -> LRESULT {
    if m == WM_WINDOWPOSCHANGING
        && let Some(app) = app()
    {
        let q = unsafe { &mut *(b.0 as *mut WINDOWPOS) };
        let s = scale(app.list());
        let i = send(app.list(), LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
        let mut row = RECT::default();
        send(app.list(), LVM_GETITEMRECT, i.max(0) as usize, &mut row as *mut _ as isize);
        let height = (22.0 * s) as i32;
        q.x = row.left + (34.0 * s) as i32;
        q.y = row.top + (row.bottom - row.top - height) / 2;
        q.cx = (send(app.list(), LVM_GETCOLUMNWIDTH, 0, 0) as i32 - (40.0 * s) as i32).max((80.0 * s) as i32);
        q.cy = height;
        if app.p().thumbs.get() {
            let c = app.cell_rect(i.max(0) as usize);
            q.x = c.left + (3.0 * s) as i32;
            q.y = c.top + (106.0 * s) as i32;
            q.cx = c.right - c.left - (6.0 * s) as i32;
        }
        q.flags &= !(SWP_NOMOVE | SWP_NOSIZE);
    }
    unsafe { DefSubclassProc(h, m, a, b) }
}

unsafe extern "system" fn list_proc(h: HWND, m: u32, a: WPARAM, b: LPARAM, _: usize, _: usize) -> LRESULT {
    let Some(app) = app() else { return unsafe { DefSubclassProc(h, m, a, b) } };
    let Some(pane) = app.pane_of(h) else { return unsafe { DefSubclassProc(h, m, a, b) } };
    if m == WM_SETFOCUS || m == WM_MBUTTONUP {
        app.activate(pane);
    }
    if m == WM_NOTIFY || m == WM_MOUSEMOVE || m == WM_MOUSELEAVE || m == WM_PAINT || m == WM_PRINTCLIENT {
        return app.on(pane, || list_message(app, h, m, a, b));
    }
    list_message(app, h, m, a, b)
}

fn list_message(app: &'static App, h: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    match m {
        WM_NOTIFY => {
            let n = unsafe { &*(b.0 as *const NMHDR) };
            if n.code == NM_CUSTOMDRAW {
                return LRESULT(app.paint_header(unsafe { &*(b.0 as *const NMCUSTOMDRAW) }));
            }
        }
        WM_MOUSEMOVE => {
            let p = POINT { x: lo(b.0), y: hi(b.0) };
            let i = app.row_at(p);
            let old = app.p().hot_row.replace(i);
            if old != i {
                track_leave(h);
                for n in [old, i] {
                    if n >= 0 {
                        send(h, LVM_REDRAWITEMS, n as usize, n as isize);
                    }
                }
            }
        }
        WM_MOUSELEAVE => {
            let old = app.p().hot_row.replace(-1);
            if old >= 0 {
                send(h, LVM_REDRAWITEMS, old as usize, old as isize);
            }
        }
        WM_MBUTTONUP => {
            let i = app.row_at(POINT { x: lo(b.0), y: hi(b.0) });
            if i >= 0 {
                app.select_rows(&[i as usize]);
                app.open_row(true, false);
            }
            return LRESULT(0);
        }
        WM_XBUTTONUP | WM_APPCOMMAND => return unsafe { SendMessageW(app.h, m, Some(a), Some(b)) },
        WM_SETFOCUS | WM_KILLFOCUS => redraw(h),
        WM_CTLCOLOREDIT => return field_color(HDC(a.0 as _), theme::get().field),
        WM_PAINT | WM_PRINTCLIENT => {
            let res = unsafe { DefSubclassProc(h, m, a, b) };
            let given = (m == WM_PRINTCLIENT).then_some(HDC(a.0 as _));
            app.clear_rest(given);
            let text = app.tabs.try_borrow().ok().and_then(|t| {
                let t = t.get(app.cur())?;
                if !t.rows.is_empty() || t.loading {
                    return None;
                }
                Some(match &t.error {
                    Some(e) => e.clone(),
                    None if t.loc.path == model::NETWORK => "No computers found. Type an address above, such as \\\\server.".into(),
                    None if t.loc.archive.is_none() && t.loc.folder().is_none() => "This computer shares nothing.".into(),
                    None if !t.filter.is_empty() => format!("Nothing here matches \"{}\".", t.filter),
                    None => "This folder is empty.".into(),
                })
            });
            if let Some(s) = text {
                unsafe {
                    let dc = given.unwrap_or_else(|| GetDC(Some(h)));
                    let k = scale(h);
                    let mut q = client(h);
                    q.top = (70.0 * k) as i32;
                    q.bottom = q.top + (60.0 * k) as i32;
                    draw::into(dc, q, k, |p| {
                        let a = r(0.0, 0.0, (q.right - q.left) as f32 / k, 60.0);
                        p.fill(a, theme::get().list);
                        p.text(&s, a.inset(20.0, 0.0), BODY.center(), theme::get().dim);
                    });
                    if given.is_none() {
                        ReleaseDC(Some(h), dc);
                    }
                }
            }
            return res;
        }
        _ => {}
    }
    unsafe { DefSubclassProc(h, m, a, b) }
}

/// Room around a maximized window that lies outside the screen.
fn overhang(h: HWND) -> i32 {
    unsafe {
        let d = GetDpiForWindow(h);
        GetSystemMetricsForDpi(SM_CXSIZEFRAME, d) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, d)
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    unsafe {
        // Asked for while the list is being made, before there is an App.
        if m == WM_MEASUREITEM {
            let i = &mut *(b.0 as *mut MEASUREITEMSTRUCT);
            i.itemHeight = (ROW_H * scale(h)).round() as u32;
            return LRESULT(1);
        }
        let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *const App;
        let Some(app) = p.as_ref() else { return DefWindowProcW(h, m, a, b) };
        let app: &'static App = app;
        match m {
            WM_CALL => {
                let f = Box::from_raw(b.0 as *mut Call);
                f(app);
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGING => {
                let r = DefWindowProcW(h, m, a, b);
                let w = &mut *(b.0 as *mut WINDOWPOS);
                let mut q = RECT::default();
                let _ = GetWindowRect(h, &mut q);
                // Pulled at its left or top: the old content would jump along.
                if !w.flags.contains(SWP_NOSIZE) && !w.flags.contains(SWP_NOMOVE) && (w.x, w.y) != (q.left, q.top) && (w.cx, w.cy) != (q.right - q.left, q.bottom - q.top) {
                    w.flags |= SWP_NOCOPYBITS;
                }
                r
            }
            WM_NCCALCSIZE if a.0 != 0 => {
                let q = &mut (*(b.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
                let n = overhang(h);
                q.left += n;
                q.right -= n;
                q.bottom -= n;
                if IsZoomed(h).as_bool() {
                    q.top += n;
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let d = DefWindowProcW(h, m, a, b);
                if d.0 != HTCLIENT as isize {
                    return d;
                }
                let mut p = POINT { x: lo(b.0), y: hi(b.0) };
                let _ = ScreenToClient(h, &mut p);
                let s = scale(h);
                let (x, y) = (p.x as f32 / s, p.y as f32 / s);
                let hit = app.hit(x, y);
                if y < 5.0 && !IsZoomed(h).as_bool() && !matches!(hit, Hit::Close) {
                    return LRESULT(HTTOP as isize);
                }
                LRESULT(match hit {
                    Hit::Min => HTMINBUTTON,
                    // Windows shows its snap layouts over this one.
                    Hit::Max => HTMAXBUTTON,
                    Hit::Close => HTCLOSE,
                    Hit::None if y < TABS_H => HTCAPTION,
                    _ => HTCLIENT,
                } as isize)
            }
            WM_NCMOUSEMOVE => {
                let hit = match a.0 as u32 {
                    HTMINBUTTON => Hit::Min,
                    HTMAXBUTTON => Hit::Max,
                    HTCLOSE => Hit::Close,
                    _ => Hit::None,
                };
                app.set_hot(hit);
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_NONCLIENT,
                    hwndTrack: h,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
                if hit != Hit::None { LRESULT(0) } else { DefWindowProcW(h, m, a, b) }
            }
            WM_NCMOUSELEAVE => {
                app.set_hot(Hit::None);
                app.press.set(Hit::None);
                DefWindowProcW(h, m, a, b)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if matches!(a.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
                app.press.set(app.hot.get());
                redraw(h);
                LRESULT(0)
            }
            WM_NCLBUTTONUP if matches!(a.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
                let p = app.press.replace(Hit::None);
                redraw(h);
                if p == app.hot.get() {
                    app.click(p);
                }
                LRESULT(0)
            }
            WM_NCACTIVATE => {
                redraw(h);
                DefWindowProcW(h, m, a, LPARAM(-1))
            }
            WM_PAINT => {
                app.paint();
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                app.layout();
                if a.0 as u32 != SIZE_MINIMIZED && IsWindowVisible(h).as_bool() {
                    paint_now(h);
                }
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let i = &mut *(b.0 as *mut MINMAXINFO);
                let s = scale(h);
                i.ptMinTrackSize = POINT { x: (560.0 * s) as i32, y: (320.0 * s) as i32 };
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let q = &*(b.0 as *const RECT);
                let s = scale(h);
                let f = draw::gdi_font(BODY, s);
                for c in [app.panes[0].list, app.panes[1].list, app.search, app.address] {
                    send(c, WM_SETFONT, f.0 as usize, 1);
                }
                let _ = DeleteObject(app.font.replace(f).into());
                let _ = SetWindowPos(h, None, q.left, q.top, q.right - q.left, q.bottom - q.top, SWP_NOZORDER | SWP_NOACTIVATE);
                app.preview.rescale();
                for n in 0..2 {
                    app.on(n, || if app.p().thumbs.get() { app.show_as(true) });
                }
                app.layout();
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                if theme::refresh(mode(&app.settings.borrow())) {
                    app.apply_theme();
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                redraw(h);
                if a.0 as u32 & 0xffff != 0 && !app.tabs.borrow().is_empty() && IsWindowEnabled(h).as_bool() {
                    // Other programs may have changed things meanwhile.
                    let _ = PostMessageW(Some(h), WM_APP + 2, WPARAM(0), LPARAM(0));
                }
                DefWindowProcW(h, m, a, b)
            }
            x if x == WM_APP + 2 => {
                if IsWindowEnabled(h).as_bool() && !app.tabs.borrow().is_empty() {
                    if app.panes.iter().all(|p| send(p.list, LVM_GETEDITCONTROL, 0, 0) == 0) {
                        app.refresh_shown();
                    }
                    actions::check_lent(app);
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                app.focus_list();
                LRESULT(0)
            }
            WM_TIMER => {
                let _ = KillTimer(Some(h), a.0);
                if a.0 == 2 {
                    app.reveal();
                }
                if let (3, Some(Spot::Tab(i))) = (a.0, app.spot.get()) {
                    app.switch(i);
                }
                if a.0 == 1 && !app.tabs.borrow().is_empty() {
                    app.preview.show(app);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let s = scale(h);
                let (x, y) = (lo(b.0) as f32 / s, hi(b.0) as f32 / s);
                if app.press.get() == Hit::Splitter {
                    let w = (area(h).w - x).round().clamp(180.0, 900.0);
                    app.settings.borrow_mut().set("preview.w", w);
                    app.drag_layout();
                    return LRESULT(0);
                }
                if app.press.get() == Hit::Middle {
                    let (b, _) = app.list_area();
                    app.settings.borrow_mut().set("split.at", ((x - b.x) / b.w * 1000.0).round().clamp(200.0, 800.0));
                    app.drag_layout();
                    return LRESULT(0);
                }
                let hit = app.hit(x, y);
                app.set_hot(hit);
                track_leave(h);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                app.set_hot(Hit::None);
                LRESULT(0)
            }
            WM_SETCURSOR if lo(b.0) as u32 == HTCLIENT => {
                let c = match app.hot.get() {
                    Hit::Splitter | Hit::Middle if a.0 as isize == h.0 as isize => IDC_SIZEWE,
                    Hit::Address if a.0 as isize == h.0 as isize => IDC_IBEAM,
                    _ => return DefWindowProcW(h, m, a, b),
                };
                SetCursor(LoadCursorW(None, c).ok());
                LRESULT(1)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let s = scale(h);
                let hit = app.hit(lo(b.0) as f32 / s, hi(b.0) as f32 / s);
                app.set_hot(hit);
                match hit {
                    Hit::Tab(i) => app.switch(i),
                    Hit::Address => app.edit_address(),
                    _ => {
                        app.press.set(hit);
                        SetCapture(h);
                        redraw(h);
                        if hit == Hit::None {
                            app.end_address(false);
                            app.focus_list();
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let p = app.press.replace(Hit::None);
                let _ = ReleaseCapture();
                redraw(h);
                if matches!(p, Hit::Splitter | Hit::Middle) {
                    paint_now(h);
                }
                let s = scale(h);
                if p != Hit::None && p == app.hit(lo(b.0) as f32 / s, hi(b.0) as f32 / s) {
                    app.click(p);
                }
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                let s = scale(h);
                if let Hit::Tab(i) | Hit::CloseTab(i) = app.hit(lo(b.0) as f32 / s, hi(b.0) as f32 / s) {
                    app.close_tab(i);
                } else if let Hit::Side(i) = app.hit(lo(b.0) as f32 / s, hi(b.0) as f32 / s) {
                    app.open_side(i, true);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let s = scale(h);
                if let Hit::Side(i) = app.hit(lo(b.0) as f32 / s, hi(b.0) as f32 / s)
                    && let Some((_, Side::Go { path, favorite, .. })) = app.side().into_iter().nth(i)
                {
                    let mut p = POINT { x: lo(b.0), y: hi(b.0) };
                    let _ = ClientToScreen(h, &mut p);
                    actions::side_menu(app, &path, favorite, p.x, p.y);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                app.scroll_side((a.0 >> 16) as i16 as f32 / -120.0 * 60.0);
                LRESULT(0)
            }
            WM_XBUTTONUP => {
                app.step((a.0 >> 16) & 0xffff == 1);
                LRESULT(1)
            }
            WM_CTLCOLOREDIT => field_color(HDC(a.0 as _), theme::get().field),
            WM_COMMAND => {
                if lo(a.0 as isize) == ID_SEARCH && (a.0 >> 16) as u32 == EN_CHANGE && !app.filling.get() {
                    let s = text_of(app.search);
                    app.with(|t| t.filter = s);
                    app.arrange();
                }
                if lo(a.0 as isize) == ID_ADDRESS && (a.0 >> 16) as u32 == EN_KILLFOCUS {
                    app.end_address(false);
                }
                LRESULT(0)
            }
            WM_DRAWITEM => {
                let d = &*(b.0 as *const DRAWITEMSTRUCT);
                if let Some(pane) = app.pane_of(d.hwndItem) {
                    app.on(pane, || app.paint_row(d));
                }
                LRESULT(1)
            }
            WM_NOTIFY => {
                let from = (*(b.0 as *const NMHDR)).hwndFrom;
                app.pane_of(from).map_or(LRESULT(0), |pane| app.on(pane, || notify(app, b)))
            }
            WM_CONTEXTMENU if app.pane_of(HWND(a.0 as _)).is_some() => {
                app.activate(app.pane_of(HWND(a.0 as _)).unwrap_or(0));
                let (mut x, mut y) = (lo(b.0), hi(b.0));
                if b.0 == -1 {
                    // From the keyboard: next to the selected row.
                    let i = send(app.list(), LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize).max(0);
                    let mut q = RECT::default();
                    send(app.list(), LVM_GETITEMRECT, i as usize, &mut q as *mut _ as isize);
                    let mut p = POINT { x: q.left + 40, y: q.bottom };
                    let _ = ClientToScreen(app.list(), &mut p);
                    (x, y) = (p.x, p.y);
                }
                actions::list_menu(app, x, y);
                LRESULT(0)
            }
            WM_COPYDATA => {
                let c = &*(b.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT);
                if c.dwData != 0x4352 {
                    return LRESULT(0);
                }
                let w = std::slice::from_raw_parts(c.lpData as *const u16, c.cbData as usize / 2);
                let path = String::from_utf16_lossy(w);
                if IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let _ = SetForegroundWindow(h);
                post(move |a| a.visit(&path, true));
                LRESULT(1)
            }
            WM_CLOSE => {
                if super::job::any_running() && !app.quitting.get() {
                    let r = message(
                        h,
                        (icons::WARNING, Tone::Warn),
                        "Something is still running",
                        "Closing now stops it. Files that are finished stay; an archive that isn't is thrown away.",
                        &["Keep going", "Stop and close"],
                    );
                    if r != Some(1) {
                        return LRESULT(0);
                    }
                }
                if actions::check_lent(app) {
                    return LRESULT(0);
                }
                app.quit();
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = windows::Win32::System::Ole::RevokeDragDrop(h);
                actions::clean_lent(app);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, a, b),
        }
    }
}

unsafe fn notify(app: &'static App, b: LPARAM) -> LRESULT {
    let n = unsafe { &*(b.0 as *const NMHDR) };
    if n.hwndFrom != app.list() || app.tabs.try_borrow().map_or(true, |t| t.is_empty()) {
        return LRESULT(0);
    }
    match n.code {
        LVN_GETDISPINFOW => {
            let d = unsafe { &mut *(b.0 as *mut NMLVDISPINFOW) };
            if d.item.mask.contains(LVIF_TEXT) && d.item.cchTextMax > 0 {
                let c = app.columns().get(d.item.iSubItem as usize).copied();
                let s = app
                    .tabs
                    .try_borrow()
                    .ok()
                    .and_then(|t| Some(cell(t.get(app.cur())?.rows.get(d.item.iItem as usize)?, c?)))
                    .unwrap_or_default();
                let w: Vec<u16> = s.encode_utf16().take(d.item.cchTextMax as usize - 1).chain([0]).collect();
                unsafe { std::ptr::copy_nonoverlapping(w.as_ptr(), d.item.pszText.0, w.len()) };
            }
        }
        LVN_ODFINDITEMW => {
            let f = unsafe { &*(b.0 as *const NMLVFINDITEMW) };
            if f.lvfi.flags.0 & (LVFI_STRING.0 | LVFI_PARTIAL.0) == 0 {
                return LRESULT(-1);
            }
            let s = unsafe { f.lvfi.psz.to_string() }.unwrap_or_default().to_lowercase();
            let r = app.with(|t| {
                let n = t.rows.len();
                (0..n).map(|k| (f.iStart.max(0) as usize + k) % n).find(|&i| t.rows[i].name.to_lowercase().starts_with(&s))
            });
            return LRESULT(r.map_or(-1, |i| i as isize));
        }
        LVN_ITEMCHANGED | LVN_ODSTATECHANGED => app.selection_changed(),
        LVN_COLUMNCLICK => {
            let c = unsafe { &*(b.0 as *const NMLISTVIEW) }.iSubItem as usize;
            if let Some(c) = app.columns().get(c) {
                app.save_selection();
                app.with(|t| {
                    let big_first = matches!(c, Col::Size | Col::Packed | Col::Modified | Col::Free);
                    t.sort = if t.sort.0 == *c { (*c, !t.sort.1) } else { (*c, big_first) };
                });
                app.arrange();
            }
        }
        NM_DBLCLK => {
            if unsafe { &*(b.0 as *const NMITEMACTIVATE) }.iItem >= 0 {
                // Not from inside the list's own handler.
                let ctrl = down(VK_CONTROL);
                post(move |a| a.open_row(ctrl, false));
            }
        }
        NM_CUSTOMDRAW => {
            let d = unsafe { &*(b.0 as *const NMCUSTOMDRAW) };
            match d.dwDrawStage {
                // Asked without anything to paint while the list measures.
                CDDS_PREPAINT if app.p().thumbs.get() && d.rc.right <= d.rc.left => {}
                CDDS_PREPAINT if app.p().thumbs.get() => return LRESULT(CDRF_NOTIFYITEMDRAW as isize),
                CDDS_ITEMPREPAINT if app.p().thumbs.get() => {
                    app.paint_cell(d.hdc, d.dwItemSpec);
                    return LRESULT(CDRF_SKIPDEFAULT as isize);
                }
                CDDS_PREPAINT => return LRESULT(CDRF_NOTIFYPOSTPAINT as isize),
                CDDS_POSTPAINT => app.clear_rest(Some(d.hdc)),
                _ => {}
            }
        }
        // Not from inside the list's own handler: tabs may change meanwhile.
        LVN_BEGINDRAG => {
            let pane = app.pane.get();
            post(move |a| {
                a.activate(pane);
                actions::drag(a)
            });
        }
        LVN_BEGINLABELEDITW => {
            let e = HWND(send(app.list(), LVM_GETEDITCONTROL, 0, 0) as _);
            unsafe {
                let _ = SetWindowSubclass(e, Some(rename_proc), 1, 0);
            }
            return LRESULT(isize::from(!actions::begin_rename(app, e)));
        }
        LVN_ENDLABELEDITW => {
            let d = unsafe { &*(b.0 as *const NMLVDISPINFOW) };
            if !d.item.pszText.is_null() {
                let s = unsafe { d.item.pszText.to_string() }.unwrap_or_default();
                let i = d.item.iItem as usize;
                let pane = app.pane.get();
                post(move |a| a.on(pane, || actions::end_rename(a, i, &s)));
            }
            return LRESULT(0);
        }
        _ => {}
    }
    LRESULT(0)
}
