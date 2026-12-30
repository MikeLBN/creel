//! What a tab shows: a folder on disk or a folder inside an archive.

use creel_engine::{Archive, Entry, Info, Source};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// The folders of an archive, including ones it only implies.
pub struct Tree {
    pub nodes: Vec<Node>,
}

#[derive(Default)]
pub struct Node {
    pub name: String,
    pub entry: Option<usize>,
    pub parent: usize,
    pub dir: bool,
    pub children: Vec<usize>,
    /// Totals of everything inside, for folders.
    pub size: u64,
    pub packed: u64,
    pub files: usize,
}

impl Tree {
    pub fn new(entries: &[Entry]) -> Tree {
        let mut nodes = vec![Node { dir: true, ..Default::default() }];
        let mut dirs: HashMap<String, usize> = HashMap::new();
        dirs.insert(String::new(), 0);
        fn folder(path: &str, nodes: &mut Vec<Node>, dirs: &mut HashMap<String, usize>) -> usize {
            // Walks up to the nearest known folder, then builds back down.
            let mut known = path;
            let mut missing = vec![];
            while !dirs.contains_key(known) {
                missing.push(known);
                known = known.rsplit_once('/').map_or("", |(p, _)| p);
            }
            let mut at = dirs[known];
            for p in missing.into_iter().rev() {
                let name = p.rsplit('/').next().unwrap_or(p).to_string();
                nodes.push(Node { name, parent: at, dir: true, ..Default::default() });
                let n = nodes.len() - 1;
                nodes[at].children.push(n);
                dirs.insert(p.to_string(), n);
                at = n;
            }
            at
        }
        for (i, e) in entries.iter().enumerate() {
            if e.path.is_empty() {
                continue;
            }
            if e.dir {
                let n = folder(&e.path, &mut nodes, &mut dirs);
                nodes[n].entry = Some(i);
                continue;
            }
            let (parent, name) = e.path.rsplit_once('/').unwrap_or(("", &e.path));
            let p = folder(parent, &mut nodes, &mut dirs);
            nodes.push(Node { name: name.into(), entry: Some(i), parent: p, ..Default::default() });
            let n = nodes.len() - 1;
            nodes[p].children.push(n);
            let (size, packed) = (e.size.unwrap_or(0), e.packed.unwrap_or(0));
            let mut up = p;
            loop {
                nodes[up].size = nodes[up].size.saturating_add(size);
                nodes[up].packed = nodes[up].packed.saturating_add(packed);
                nodes[up].files += 1;
                if up == 0 {
                    break;
                }
                up = nodes[up].parent;
            }
        }
        Tree { nodes }
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        let mut at = 0;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = *self.nodes[at].children.iter().find(|&&c| self.nodes[c].dir && self.nodes[c].name == part)?;
        }
        Some(at)
    }

    pub fn path(&self, mut n: usize) -> String {
        let mut parts = vec![];
        while n != 0 {
            parts.push(self.nodes[n].name.as_str());
            n = self.nodes[n].parent;
        }
        parts.reverse();
        parts.join("/")
    }

    /// Marks the entries of these nodes and all below them.
    pub fn mark(&self, picked: &[usize], want: &mut [bool]) {
        let mut stack = picked.to_vec();
        while let Some(n) = stack.pop() {
            if let Some(e) = self.nodes[n].entry {
                want[e] = true;
            }
            stack.extend(&self.nodes[n].children);
        }
    }

    pub fn below(&self, n: usize) -> Vec<usize> {
        let mut out = vec![];
        let mut stack = vec![n];
        while let Some(n) = stack.pop() {
            for &c in &self.nodes[n].children {
                out.push(c);
                if self.nodes[c].dir {
                    stack.push(c);
                }
            }
        }
        out
    }
}

/// An archive that is open in one or more tabs.
pub struct Opened {
    pub source: Source,
    pub name: String,
    pub archive: Arc<Mutex<Box<dyn Archive>>>,
    pub entries: Arc<Vec<Entry>>,
    pub tree: Tree,
    pub info: Info,
    pub password: Option<String>,
    pub size: u64,
    /// Where it lies: a folder on disk, or a folder of another archive.
    pub parent: Loc,
    /// The "downloaded from the internet" mark of the outermost file.
    pub mark: Option<Vec<u8>>,
}

/// A place a tab can be at.
#[derive(Clone)]
pub struct Loc {
    pub archive: Option<Rc<Opened>>,
    /// On disk a full path, or empty for the list of drives. In an archive
    /// the folder with forward slashes, or empty for its top.
    pub path: String,
}

impl Loc {
    pub fn disk(p: &Path) -> Loc {
        Loc { archive: None, path: p.to_string_lossy().into_owned() }
    }
    pub fn drives() -> Loc {
        Loc { archive: None, path: String::new() }
    }
    /// The list of computers on the network.
    pub fn network() -> Loc {
        Loc { archive: None, path: NETWORK.into() }
    }
    /// The folder on disk or on a share. The lists of drives, computers and
    /// shares are none.
    pub fn folder(&self) -> Option<PathBuf> {
        let real = !self.path.is_empty() && unc(&self.path).is_none_or(|p| p.len() > 1);
        (self.archive.is_none() && real).then(|| PathBuf::from(&self.path))
    }
    /// Where a row of this list leads.
    pub fn child(&self, name: &str) -> PathBuf {
        if self.path == NETWORK { name.into() } else { Path::new(&self.path).join(name) }
    }
    /// What this is as a favorite: a folder, a computer, or an archive on disk.
    pub fn pin(&self) -> Option<String> {
        match &self.archive {
            Some(a) => a.source.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            None => (!self.path.is_empty() && self.path != NETWORK).then(|| self.path.clone()),
        }
    }
    pub fn same(&self, o: &Loc) -> bool {
        self.path == o.path
            && match (&self.archive, &o.archive) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                _ => false,
            }
    }

    /// The folder or list that this, or the archive around it, is in.
    pub fn outside(&self) -> Loc {
        self.archive.as_ref().map_or_else(|| self.clone(), |a| a.parent.outside())
    }

    /// The folder above, and the name to select there.
    pub fn up(&self) -> Option<(Loc, String)> {
        if let Some(a) = &self.archive {
            if self.path.is_empty() {
                return Some((a.parent.clone(), a.name.clone()));
            }
            let (p, n) = self.path.rsplit_once('/').unwrap_or(("", &self.path));
            return Some((Loc { archive: self.archive.clone(), path: p.into() }, n.into()));
        }
        if self.path.is_empty() {
            return None;
        }
        if let Some(p) = unc(&self.path) {
            return Some(match p[..] {
                [] => (Loc::drives(), String::new()),
                [_] => (Loc::network(), self.path.clone()),
                [ref up @ .., last] => (Loc { archive: None, path: format!("{NETWORK}{}", up.join("\\")) }, last.into()),
            });
        }
        let p = Path::new(&self.path);
        match p.parent() {
            Some(q) if !q.as_os_str().is_empty() => {
                Some((Loc::disk(q), p.file_name().unwrap_or_default().to_string_lossy().into_owned()))
            }
            _ => Some((Loc::drives(), self.path.clone())),
        }
    }

    pub fn title(&self) -> String {
        match &self.archive {
            Some(a) => a.name.clone(),
            None if self.path.is_empty() => "This PC".into(),
            None if self.path.starts_with(NETWORK) => unc(&self.path).and_then(|p| p.last().copied()).unwrap_or("Network").into(),
            None => match Path::new(&self.path).file_name() {
                Some(n) => n.to_string_lossy().into_owned(),
                None => self.path.trim_end_matches('\\').into(),
            },
        }
    }

    /// The steps of the address row: label and where each leads.
    pub fn crumbs(&self) -> Vec<(String, Loc)> {
        let mut out;
        if let Some(a) = &self.archive {
            out = a.parent.crumbs();
            out.push((a.name.clone(), Loc { archive: self.archive.clone(), path: String::new() }));
            let mut p = String::new();
            for part in self.path.split('/').filter(|p| !p.is_empty()) {
                if !p.is_empty() {
                    p.push('/');
                }
                p.push_str(part);
                out.push((part.into(), Loc { archive: self.archive.clone(), path: p.clone() }));
            }
            return out;
        }
        if let Some(p) = unc(&self.path) {
            out = vec![("Network".to_string(), Loc::network())];
            out.extend((1..=p.len()).map(|n| (p[n - 1].to_string(), Loc { archive: None, path: format!("{NETWORK}{}", p[..n].join("\\")) })));
            return out;
        }
        out = vec![("This PC".to_string(), Loc::drives())];
        if !self.path.is_empty() {
            let mut chain: Vec<&Path> = Path::new(&self.path).ancestors().filter(|p| !p.as_os_str().is_empty()).collect();
            chain.reverse();
            for p in chain {
                let label = p.file_name().map_or_else(
                    || p.to_string_lossy().trim_end_matches('\\').to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                out.push((label, Loc::disk(p)));
            }
        }
        out
    }

    /// The whole address as text.
    pub fn address(&self) -> String {
        match &self.archive {
            None => self.path.clone(),
            Some(a) => {
                let mut s = match a.source.path.as_ref() {
                    Some(p) => p.to_string_lossy().into_owned(),
                    None => format!("{}\\{}", a.parent.address(), a.name),
                };
                if !self.path.is_empty() {
                    s.push('\\');
                    s.push_str(&self.path.replace('/', "\\"));
                }
                s
            }
        }
    }
}

pub const NETWORK: &str = "\\\\";

/// The steps of a network address: computer, share, folders.
pub fn unc(path: &str) -> Option<Vec<&str>> {
    let p = path.strip_prefix(NETWORK).filter(|p| !p.starts_with(['?', '.']))?;
    Some(p.split('\\').filter(|s| !s.is_empty()).collect())
}

/// An address as it may be typed or pasted, in the form Windows takes.
pub fn tidy_address(s: &str) -> String {
    let s = s.trim().trim_matches('"');
    let low = s.to_ascii_lowercase();
    let net = ["smb://", "file://", "//"].iter().find(|p| low.starts_with(**p) && !low.starts_with("file:///"));
    let s = match net {
        Some(p) => format!("{NETWORK}{}", s[p.len()..].replace('/', "\\")),
        None => s.to_string(),
    };
    if unc(&s).is_some_and(|p| !p.is_empty()) { s.trim_end_matches('\\').into() } else { s }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum What {
    Drive,
    Folder,
    File,
}

/// One line of the list.
#[derive(Clone, Debug)]
pub struct Row {
    pub name: String,
    pub what: What,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    pub mtime: u64,
    pub attrs: u32,
    pub kind: String,
    pub crc: Option<u32>,
    pub method: String,
    pub encrypted: bool,
    pub link: bool,
    /// Node in the archive's tree.
    pub node: usize,
    /// Folder it's in, when the list spans several.
    pub place: String,
    pub icon: i32,
}

impl Row {
    pub fn is_dir(&self) -> bool {
        self.what != What::File
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Col {
    Name,
    Place,
    Size,
    Packed,
    Kind,
    Modified,
    Crc,
    Method,
    Free,
}

/// Rows of an archive's folder, or of everything below it when searching.
pub fn archive_rows(a: &Opened, path: &str, filter: &str) -> Vec<Row> {
    let Some(at) = a.tree.find(path) else { return vec![] };
    let nodes = if filter.is_empty() { a.tree.nodes[at].children.clone() } else { a.tree.below(at) };
    let f = Filter::new(filter);
    nodes
        .into_iter()
        .filter(|&n| f.fits(&a.tree.nodes[n].name))
        .map(|n| {
            let d = &a.tree.nodes[n];
            let e = d.entry.map(|e| &a.entries[e]);
            Row {
                name: d.name.clone(),
                what: if d.dir { What::Folder } else { What::File },
                size: if d.dir { Some(d.size) } else { e.and_then(|e| e.size) },
                packed: if d.dir { Some(d.packed) } else { e.and_then(|e| e.packed) },
                mtime: e.map_or(0, |e| e.mtime),
                attrs: e.map_or(0, |e| e.attrs),
                kind: String::new(),
                crc: e.and_then(|e| e.crc),
                method: e.map_or(String::new(), |e| e.method.clone()),
                encrypted: e.is_some_and(|e| e.encrypted),
                link: e.is_some_and(|e| e.link.is_some()),
                node: n,
                place: if filter.is_empty() { String::new() } else { a.tree.path(d.parent) },
                icon: 0,
            }
        })
        .collect()
}

/// Name search: words that all have to appear, or a pattern with * and ?.
pub struct Filter {
    words: Vec<String>,
    pattern: Option<Vec<char>>,
}

impl Filter {
    pub fn new(s: &str) -> Filter {
        let s = s.trim().to_lowercase();
        if s.contains(['*', '?']) {
            return Filter { words: vec![], pattern: Some(s.chars().collect()) };
        }
        Filter { words: s.split_whitespace().map(Into::into).collect(), pattern: None }
    }

    pub fn fits(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        let Some(p) = &self.pattern else { return self.words.iter().all(|w| name.contains(w.as_str())) };
        let n: Vec<char> = name.chars().collect();
        let (mut i, mut j) = (0, 0);
        let mut star = None;
        while j < n.len() {
            if i < p.len() && (p[i] == '?' || p[i] == n[j]) && p[i] != '*' {
                i += 1;
                j += 1;
            } else if i < p.len() && p[i] == '*' {
                star = Some((i, j));
                i += 1;
            } else if let Some((si, sj)) = star {
                i = si + 1;
                j = sj + 1;
                star = Some((si, sj + 1));
            } else {
                return false;
            }
        }
        p[i..].iter().all(|&c| c == '*')
    }
}

/// Compares names the way Explorer does: `file2` before `file10`.
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let (mut x, mut y) = (a.chars().flat_map(char::to_lowercase).peekable(), b.chars().flat_map(char::to_lowercase).peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Less,
            (_, None) => return Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let num = |it: &mut dyn Iterator<Item = char>| -> String { it.collect::<String>().trim_start_matches('0').to_string() };
                let m = num(&mut std::iter::from_fn(|| x.next_if(char::is_ascii_digit)));
                let n = num(&mut std::iter::from_fn(|| y.next_if(char::is_ascii_digit)));
                let o = m.len().cmp(&n.len()).then_with(|| m.cmp(&n));
                if o != Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

pub fn sort(rows: &mut [Row], col: Col, down: bool) {
    rows.sort_by(|a, b| {
        // Folders stay on top either way.
        let dirs = b.is_dir().cmp(&a.is_dir());
        let o = match col {
            Col::Name => natural(&a.name, &b.name),
            Col::Place => natural(&a.place, &b.place),
            Col::Size => a.size.cmp(&b.size),
            Col::Packed | Col::Free => a.packed.cmp(&b.packed),
            Col::Kind => a.kind.to_lowercase().cmp(&b.kind.to_lowercase()),
            Col::Modified => a.mtime.cmp(&b.mtime),
            Col::Crc => a.crc.cmp(&b.crc),
            Col::Method => a.method.cmp(&b.method),
        };
        let o = if down { o.reverse() } else { o };
        dirs.then(o).then_with(|| natural(&a.name, &b.name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(p: &str, dir: bool, size: u64) -> Entry {
        Entry { path: p.into(), dir, size: Some(size), ..Default::default() }
    }

    #[test]
    fn tree_builds_missing_folders() {
        let t = Tree::new(&[e("a/b/c.txt", false, 5), e("a", true, 0), e("d.txt", false, 2), e("a/x.txt", false, 1)]);
        let a = t.find("a").unwrap();
        assert_eq!(t.nodes[a].entry, Some(1));
        assert_eq!((t.nodes[a].size, t.nodes[a].files), (6, 2));
        assert_eq!(t.nodes[0].size, 8);
        let mut w = vec![false; 4];
        t.mark(&[t.find("a/b").unwrap()], &mut w);
        assert_eq!(w, [true, false, false, false]);
        assert_eq!(t.path(t.find("a/b").unwrap()), "a/b");
        assert!(t.find("nope").is_none());
    }

    #[test]
    fn names_sort_like_explorer() {
        let mut v = vec!["file10", "File2", "file1", "a", "file02"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["a", "file1", "File2", "file02", "file10"]);
    }

    #[test]
    fn network_addresses() {
        assert_eq!(tidy_address(" smb://nas/Media/Films/ "), r"\\nas\Media\Films");
        assert_eq!(tidy_address("//nas"), r"\\nas");
        assert_eq!(tidy_address(r"C:\Files"), r"C:\Files");
        assert!(unc(r"\\?\C:\x").is_none() && unc(r"C:\x").is_none());
        let mut l = Loc { archive: None, path: r"\\nas\Media\Films".into() };
        assert_eq!(l.crumbs().iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["Network", "nas", "Media", "Films"]);
        let mut seen = vec![];
        while let Some((up, name)) = l.up() {
            seen.push(format!("{} {} {}", up.title(), name, up.folder().is_some()));
            l = up;
        }
        assert_eq!(seen, ["Media Films true", "nas Media false", r"Network \\nas false", "This PC  false"]);
    }

    #[test]
    fn filters() {
        for (f, n, ok) in [
            ("*.txt", "Read.TXT", true),
            ("*.txt", "a.txt.bak", false),
            ("a?c", "abc", true),
            ("*a*b*", "xaxbx", true),
            ("foo bar", "Bar of foo", true),
            ("foo bar", "foo", false),
            ("**", "", true),
        ] {
            assert_eq!(Filter::new(f).fits(n), ok, "{f} {n}");
        }
    }
}
