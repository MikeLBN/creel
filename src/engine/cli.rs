//! Commands and switches in 7-Zip's style. What is shown, asked and printed
//! goes through [`Talk`], so a terminal and a window can use the same work.

use super::create::{self, Format, Method};
use super::extract::{self, BOMB, Choice, Conflict, Overwrite};
use super::update::{self, Changes};
use super::*;
use std::path::PathBuf;

pub const HELP: &str = r#"Creel <command> [switches] <archive> [files...]

Commands
  a    Add files to an archive, or make a new one
  d    Delete files from an archive
  e    Extract without folders
  l    List what is in an archive
  rn   Rename in an archive: rn archive old new [old new...]
  t    Test archives
  x    Extract with folders
  <path>...        Open folders and archives in the window
  --menu on|off    Creel in Explorer's menus, as in Settings

Switches
  -o{folder}      Extract to here. * stands for the archive's name
  -p{password}    Password. -p alone asks for it
  -y              Yes to every question; replaces files that are there
  -aoa -aos -aou  Files that are there: replace, skip, keep both
  -x!{name}       Leave these out
  -r              Look for file names in subfolders too, when adding
  -t{type}        7z, zip, tar, tgz, tbz2, txz, gzip, bzip2, xz
  -mx={0...9}     0 stores, 1 is fastest, 9 is smallest
  -mm={method}    LZMA2, LZMA, PPMd, BZip2, Deflate, Copy
  -mhe            Hide the file names too (7z)
  -ms=off         Compress every file on its own (7z)
  -v{size}        Pieces of this size: 100m, 2g
  -slt -ba        List: every detail, only the files
  --window        Show a progress window
  --quiet         Print nothing. The exit code tells
  -bd             No progress
  -sccUTF-8       Print UTF-8

Names may have * and ?. @list.txt reads names from a file.

Exit codes: 0 fine, 1 some files were left out, 2 error, 7 wrong command line, 255 canceled
"#;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Verb {
    Add,
    Delete,
    Extract,
    Flat,
    List,
    Rename,
    Test,
}

#[derive(Debug)]
pub struct Command {
    pub verb: Verb,
    pub archives: Vec<PathBuf>,
    /// Files on disk when adding, otherwise names in the archive.
    pub names: Vec<String>,
    pub out: Option<String>,
    pub password: Option<String>,
    pub ask_password: bool,
    pub yes: bool,
    pub overwrite: Option<Overwrite>,
    pub exclude: Vec<String>,
    pub deep: bool,
    pub options: create::Options,
    pub details: bool,
    pub bare: bool,
    pub window: bool,
    pub quiet: bool,
    pub progress: bool,
    pub utf8: bool,
    /// Passes the "downloaded from the internet" mark on to files.
    pub mark: bool,
}

/// How a command ended.
#[derive(Debug, Default)]
pub struct Outcome {
    pub code: i32,
    pub text: String,
    /// Path and reason.
    pub notes: Vec<(String, String)>,
}

pub trait Talk {
    /// Whether someone is there to answer.
    fn can_ask(&self) -> bool;
    fn conflict(&self, c: &Conflict) -> Choice;
    fn password(&self, name: &str, wrong: bool) -> Option<String>;
    fn sure(&self, question: &str) -> bool;
    fn print(&self, line: &str);
    fn route(&self, from: &Path, to: &Path);
}

/// Whether the arguments are a command rather than something to open.
pub fn is_command(args: &[String]) -> bool {
    let Some(first) = args.first() else { return false };
    if matches!(first.as_str(), "-h" | "-?" | "/?" | "--help") {
        return true;
    }
    verb(first).is_some() && args.len() > 1
}

fn verb(s: &str) -> Option<Verb> {
    Some(match s.to_ascii_lowercase().as_str() {
        "a" => Verb::Add,
        "d" => Verb::Delete,
        "e" => Verb::Flat,
        "l" => Verb::List,
        "rn" => Verb::Rename,
        "t" => Verb::Test,
        "x" => Verb::Extract,
        _ => return None,
    })
}

/// Case doesn't matter, as with file names on Windows.
pub fn matches(pattern: &str, name: &str) -> bool {
    let low = |s: &str| s.to_lowercase().chars().collect::<Vec<_>>();
    let (p, n) = (low(pattern), low(name));
    let (mut i, mut k, mut star) = (0, 0, None);
    while k < n.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, k));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == n[k]) {
            (i, k) = (i + 1, k + 1);
        } else if let Some((s, at)) = star {
            (i, k) = (s + 1, at + 1);
            star = Some((s, at + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// A pattern means a file, or a folder with all that is in it. Without a
/// slash it is looked for in every folder.
fn covers(pattern: &str, path: &str) -> bool {
    let p = clean_name(pattern);
    let ends = path.match_indices('/').map(|(i, _)| i).chain([path.len()]);
    let mut from = 0;
    for end in ends {
        let part = if p.contains('/') { &path[..end] } else { &path[from..end] };
        if matches(&p, part) {
            return true;
        }
        from = end + 1;
    }
    false
}

fn type_of(t: &str) -> Option<Format> {
    Some(match t {
        "7z" => Format::SevenZ,
        "zip" => Format::Zip,
        "tar" => Format::Tar(TarCodec::Store),
        "tgz" | "tar.gz" => Format::Tar(TarCodec::Gzip),
        "tbz2" | "tbz" | "tar.bz2" => Format::Tar(TarCodec::Bzip2),
        "txz" | "tar.xz" => Format::Tar(TarCodec::Xz),
        "gzip" | "gz" => Format::Single(TarCodec::Gzip),
        "bzip2" | "bz2" => Format::Single(TarCodec::Bzip2),
        "xz" => Format::Single(TarCodec::Xz),
        _ => return None,
    })
}

fn size(s: &str) -> Option<u64> {
    let (n, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => s.split_at(i),
        None => (s, "b"),
    };
    let k = match unit {
        "b" => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        _ => return None,
    };
    n.parse::<u64>().ok()?.checked_mul(1 << k).filter(|n| *n > 0)
}

fn on(s: &str) -> Option<bool> {
    match s {
        "" | "=on" | "+" => Some(true),
        "=off" | "-" => Some(false),
        _ => None,
    }
}

/// Reads a command line. The error says what is wrong with it.
pub fn parse(args: &[String]) -> std::result::Result<Command, String> {
    let mut c = Command {
        verb: args.first().and_then(|a| verb(a)).ok_or("There is no such command.")?,
        archives: vec![],
        names: vec![],
        out: None,
        password: None,
        ask_password: false,
        yes: false,
        overwrite: None,
        exclude: vec![],
        deep: false,
        options: create::Options::default(),
        details: false,
        bare: false,
        window: false,
        quiet: false,
        progress: true,
        utf8: false,
        mark: true,
    };
    let mut format = None;
    let mut plain = vec![];
    let mut switches = true;
    for a in &args[1..] {
        if !switches || !a.starts_with('-') || a.len() < 2 {
            match a.strip_prefix('@').filter(|_| switches) {
                Some(f) => {
                    let t = std::fs::read(f).map_err(|e| format!("{f}: {e}"))?;
                    let t = match &t[..] {
                        [0xFF, 0xFE, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect::<Vec<_>>()),
                        t => String::from_utf8_lossy(t.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(t)).into_owned(),
                    };
                    plain.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
                }
                None => plain.push(a.clone()),
            }
            continue;
        }
        let wrong = || format!("{a} isn't a switch Creel knows.");
        let low = a.to_lowercase();
        // The ones whose value keeps its case come first.
        if let Some(v) = a.strip_prefix("-o") {
            if v.is_empty() {
                return Err("-o needs a folder right after it, without a space.".into());
            }
            c.out = Some(v.into());
        } else if let Some(v) = a.strip_prefix("-p") {
            c.password = (!v.is_empty()).then(|| v.into());
            c.ask_password = v.is_empty();
        } else if let Some(v) = ["-x!", "-xr!", "-xr0!"].iter().find_map(|s| a.strip_prefix(s)) {
            c.exclude.push(v.into());
        } else if let Some(v) = low.strip_prefix("-t") {
            format = Some(type_of(v).ok_or(format!("Creel can't make archives of the type {v}."))?);
        } else if let Some(v) = low.strip_prefix("-mx") {
            let v = v.strip_prefix('=').unwrap_or(v);
            c.options.level = if v.is_empty() { 9 } else { v.parse().ok().filter(|n| *n < 10).ok_or_else(wrong)? };
        } else if let Some(v) = low.strip_prefix("-mm=").or(low.strip_prefix("-m0=")) {
            c.options.method = match v {
                "lzma2" => Method::Lzma2,
                "lzma" => Method::Lzma,
                "ppmd" => Method::Ppmd,
                "bzip2" => Method::Bzip2,
                "deflate" => Method::Deflate,
                "copy" | "store" => Method::Store,
                _ => return Err(format!("Creel can't compress with {v}.")),
            };
        } else if let Some(v) = low.strip_prefix("-mhe") {
            c.options.encrypt_names = on(v).ok_or_else(wrong)?;
        } else if let Some(v) = low.strip_prefix("-ms") {
            c.options.solid = on(v).ok_or_else(wrong)?;
        } else if let Some(v) = low.strip_prefix("-v") {
            c.options.volume = Some(size(v).ok_or(format!("{a} isn't a size like -v100m."))?);
        } else {
            match low.as_str() {
                "--" => switches = false,
                "-y" => c.yes = true,
                "-aoa" => c.overwrite = Some(Overwrite::Replace),
                "-aos" => c.overwrite = Some(Overwrite::Skip),
                "-aou" => c.overwrite = Some(Overwrite::Rename),
                "-r" => c.deep = true,
                "-slt" => c.details = true,
                "-ba" => c.bare = true,
                "-bd" | "-bsp0" => c.progress = false,
                "-bso0" | "--quiet" => c.quiet = true,
                "--window" => c.window = true,
                "-sccutf-8" => c.utf8 = true,
                // Nothing to change: Creel works like this anyway.
                "-r0" | "-r-" | "-bb" | "-bb0" | "-bb1" | "-bso1" | "-bse0" | "-bse1" | "-bse2" | "-bsp1" | "-bsp2" | "-scsutf-8" => {}
                s if s.starts_with("-mmt") => {}
                _ => return Err(wrong()),
            }
        }
    }
    let mut plain = plain.into_iter();
    let archive = plain.next().ok_or("Which archive? Its name is missing.")?;
    c.names = plain.collect();
    if c.verb == Verb::Add {
        let mut p = PathBuf::from(&archive);
        let named = match extension(&archive).as_str() {
            e @ ("gz" | "bz2" | "xz") if archive.to_lowercase().ends_with(&format!(".tar.{e}")) => type_of(&format!("tar.{e}")),
            e => type_of(e),
        };
        c.options.format = format.or(named).unwrap_or(Format::SevenZ);
        if p.extension().is_none() {
            let mut n = p.into_os_string();
            n.push(create::suffix(c.options.format));
            p = n.into();
        } else if format.is_none() && named.is_none() {
            return Err(format!("{archive}: Creel can't make this type. Say which one with -t, for example -t7z."));
        }
        if c.names.is_empty() {
            return Err("Which files? Name them after the archive.".into());
        }
        c.archives = vec![full(&p)];
    } else {
        c.archives = on_disk(&archive);
        if c.archives.is_empty() {
            return Err(format!("{archive}: nothing here has this name."));
        }
        if c.verb == Verb::Delete && c.names.is_empty() {
            return Err("Which files? Name what to delete after the archive.".into());
        }
        if c.verb == Verb::Rename && (c.names.is_empty() || c.names.len() % 2 == 1) {
            return Err("Names come in pairs: the old one, then the new one.".into());
        }
        if matches!(c.verb, Verb::Delete | Verb::Rename) && c.archives.len() > 1 {
            return Err("This works on one archive at a time.".into());
        }
    }
    if c.verb != Verb::List && (c.details || c.bare) {
        return Err("-slt and -ba go with the command l.".into());
    }
    if c.verb == Verb::List && c.window {
        return Err("A list has no progress window.".into());
    }
    Ok(c)
}

fn full(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.into())
}

/// The files a name stands for, which may have wildcards in its last part.
fn on_disk(name: &str) -> Vec<PathBuf> {
    let p = full(Path::new(name));
    let last = name.rsplit(['/', '\\']).next().unwrap_or(name);
    if !last.contains(['*', '?']) {
        return if p.exists() { vec![p] } else { vec![] };
    }
    // Asking Windows for the full path may trim the pattern.
    let cut = &name[..name.len() - last.len()];
    let dir = if cut.is_empty() { full(Path::new(".")) } else { full(Path::new(cut)) };
    // *.* means everything, as ever on Windows.
    let last = if last == "*.*" { "*" } else { last };
    let mut v: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|l| l.flatten().filter(|e| matches(last, &e.file_name().to_string_lossy())).map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// The folder part that files keep in the archive. Like 7-Zip: what was named
/// with its folder keeps it, unless the name starts with .\ or is a full path.
fn prefix(name: &str) -> String {
    let n = name.replace('\\', "/");
    let Some((dir, _)) = n.trim_end_matches('/').rsplit_once('/') else { return String::new() };
    if Path::new(name).has_root() || Path::new(name).is_absolute() || n.contains(':') || n.starts_with("./") || n.split('/').any(|p| p == "..") {
        return String::new();
    }
    format!("{dir}/")
}

pub fn run(c: &Command, ctx: &Ctx, talk: &dyn Talk) -> Outcome {
    let r = match c.verb {
        Verb::Add => add(c, ctx, talk),
        Verb::Delete | Verb::Rename => change(c, ctx, talk),
        Verb::List => list(c, ctx, talk),
        Verb::Extract | Verb::Flat => unpack(c, ctx, talk),
        Verb::Test => test(c, ctx, talk),
    };
    r.unwrap_or_else(|e| Outcome { code: if matches!(e, Error::Cancelled) { 255 } else { 2 }, text: e.to_string(), notes: vec![] })
}

/// Tries with the password given, then asks for as long as someone answers.
fn with_password<T>(c: &Command, talk: &dyn Talk, name: &str, mut f: impl FnMut(Option<&str>) -> Result<T>) -> Result<T> {
    let mut pw = c.password.clone();
    if c.ask_password {
        pw = Some(talk.password(name, false).ok_or_else(missing)?);
    }
    loop {
        match f(pw.as_deref()) {
            Err(e @ (Error::Password | Error::WrongPassword)) if talk.can_ask() => {
                pw = Some(talk.password(name, matches!(e, Error::WrongPassword)).ok_or(Error::Cancelled)?);
            }
            Err(Error::Password) => return Err(missing()),
            r => return r,
        }
    }
}

fn missing() -> Error {
    Error::Other("This archive needs a password. Give it with -p.".into())
}

fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn files(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

fn wanted(c: &Command, entries: &[Entry]) -> Vec<bool> {
    let ok = |e: &Entry| (c.names.is_empty() || c.names.iter().any(|n| covers(n, &e.path))) && !c.exclude.iter().any(|n| covers(n, &e.path));
    entries.iter().map(ok).collect()
}

/// Does `f` for every archive. With several, a bad one doesn't stop the rest.
fn each(c: &Command, ctx: &Ctx, out: &mut Outcome, mut f: impl FnMut(&Path, &mut Outcome) -> Result<()>) -> Result<()> {
    let sizes: Vec<f64> = c.archives.iter().map(|p| std::fs::metadata(p).map_or(1, |m| m.len().max(1)) as f64).collect();
    for (n, p) in c.archives.iter().enumerate() {
        ctx.next_part(Part::nth(n, &sizes));
        match f(p, out) {
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) if c.archives.len() == 1 => return Err(e),
            Err(e) => {
                out.notes.push((name_of(p), e.to_string()));
                out.code = 2;
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

fn unpack(c: &Command, ctx: &Ctx, talk: &dyn Talk) -> Result<Outcome> {
    let mut out = Outcome::default();
    let (mut done, mut skipped) = (0, 0);
    // Without an answer, files that are there stay as they are.
    let asks = c.overwrite.is_none() && !c.yes;
    each(c, ctx, &mut out, |p, out| {
        let source = Source::file(p)?;
        let dest = match &c.out {
            Some(o) => full(Path::new(&o.replace('*', &safe_name(&folder_name(p))))),
            None => full(Path::new(".")),
        };
        talk.route(p, &dest);
        let mut opt = extract::Options::new(&dest);
        opt.flat = c.verb == Verb::Flat;
        opt.allow_bomb = c.yes;
        opt.mark = if c.mark { platform::read_mark(p) } else { None };
        opt.overwrite = match c.overwrite {
            Some(o) => o,
            None if c.yes => Overwrite::Replace,
            None if talk.can_ask() => Overwrite::Ask,
            None => Overwrite::Skip,
        };
        let size = source.len()?;
        let r = loop {
            let r = with_password(c, talk, &name_of(p), |pw| {
                let mut a = open(&source, pw, ctx)?;
                let want = wanted(c, a.entries());
                if !want.contains(&true) && !a.entries().is_empty() {
                    return Err(Error::Other("Nothing in the archive has this name.".into()));
                }
                extract::extract(&mut *a, &want, &opt, ctx, &mut |x| talk.conflict(x), size)
            });
            match r {
                Err(Error::Other(s)) if s == BOMB && talk.can_ask() => {
                    if !talk.sure(&format!("{BOMB} Archives like that are made to fill up a disk.")) {
                        return Err(Error::Cancelled);
                    }
                    opt.allow_bomb = true;
                }
                r => break r?,
            }
        };
        done += r.files;
        skipped += r.skipped;
        for (n, why) in r.problems {
            out.code = out.code.max(if why.starts_with("Left out") { 1 } else { 2 });
            out.notes.push((n, why));
        }
        Ok(())
    })?;
    out.text = format!("Extracted {}", files(done));
    if skipped > 0 {
        out.text += &format!(", skipped {skipped} that {} there already", if skipped == 1 { "was" } else { "were" });
        if asks && !talk.can_ask() {
            out.text += ". -aoa replaces them, -aou keeps both";
            out.code = out.code.max(1);
        }
    }
    out.text += ".";
    Ok(out)
}

fn test(c: &Command, ctx: &Ctx, talk: &dyn Talk) -> Result<Outcome> {
    let mut out = Outcome::default();
    let mut good = 0;
    each(c, ctx, &mut out, |p, out| {
        talk.route(p, Path::new(""));
        let source = Source::file(p)?;
        with_password(c, talk, &name_of(p), |pw| {
            let mut a = open(&source, pw, ctx)?;
            let mut t = TestSink::default();
            let want = wanted(c, a.entries());
            a.read(&want, ctx, &mut t)?;
            good += t.ok;
            out.notes.extend(t.failed.iter().map(|(i, e)| (a.entries()[*i].path.clone(), e.clone())));
            out.notes.extend(a.info().warnings.iter().map(|w| (name_of(p), w.clone())));
            Ok(())
        })
    })?;
    if out.notes.is_empty() {
        out.text = format!("No damage found in {}.", files(good));
    } else {
        out.text = format!("Damaged. {} came out fine.", files(good));
        out.code = 2;
    }
    Ok(out)
}

fn date(t: u64) -> String {
    if t == 0 {
        return String::new();
    }
    let (y, mo, d, h, m, s) = platform::civil_from_ticks(platform::utc_to_local(t));
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
}

fn attributes(e: &Entry) -> String {
    [(0x10, 'D'), (1, 'R'), (2, 'H'), (4, 'S'), (0x20, 'A')]
        .iter()
        .map(|(bit, c)| if e.attrs & bit != 0 || (*c == 'D' && e.dir) { *c } else { '.' })
        .collect()
}

fn list(c: &Command, ctx: &Ctx, talk: &dyn Talk) -> Result<Outcome> {
    let mut out = Outcome::default();
    let number = |n: Option<u64>| n.map_or(String::new(), |n| n.to_string());
    each(c, ctx, &mut out, |p, out| {
        let source = Source::file(p)?;
        let a = with_password(c, talk, &name_of(p), |pw| open(&source, pw, ctx))?;
        let info = a.info();
        if !c.bare {
            talk.print(&format!("{}\nType: {}\n", p.display(), info.format));
            if !c.details {
                talk.print("Date       Time     Attr          Size   Compressed  Name");
                talk.print("------------------- ----- ------------ ------------  ------------------------");
            }
        }
        let (mut n, mut folders, mut all, mut packed) = (0, 0, 0u64, 0u64);
        for (e, _) in a.entries().iter().zip(wanted(c, a.entries())).filter(|(_, w)| *w) {
            let path = e.path.replace('/', std::path::MAIN_SEPARATOR_STR);
            if c.details {
                talk.print(&format!(
                    "Path = {path}\nFolder = {}\nSize = {}\nPacked Size = {}\nModified = {}\nAttributes = {}\nEncrypted = {}\nCRC = {}\nMethod = {}\n",
                    if e.dir { "+" } else { "-" },
                    number(e.size),
                    number(e.packed),
                    date(e.mtime),
                    attributes(e),
                    if e.encrypted { "+" } else { "-" },
                    e.crc.map_or(String::new(), |c| format!("{c:08X}")),
                    e.method
                ));
            } else {
                talk.print(&format!("{:19} {} {:>12} {:>12}  {path}", date(e.mtime), attributes(e), number(e.size), number(e.packed)));
            }
            if e.dir {
                folders += 1;
            } else {
                n += 1;
            }
            all = all.saturating_add(e.size.unwrap_or(0));
            packed = packed.saturating_add(e.packed.unwrap_or(0));
        }
        if !c.bare && !c.details {
            talk.print("------------------- ----- ------------ ------------  ------------------------");
            let f = match folders {
                0 => String::new(),
                1 => ", 1 folder".into(),
                n => format!(", {n} folders"),
            };
            talk.print(&format!("{:25} {all:>12} {packed:>12}  {}{f}\n", "", files(n)));
        }
        if !info.warnings.is_empty() {
            out.code = 1;
            out.notes.extend(info.warnings.iter().map(|w| (name_of(p), w.clone())));
        }
        Ok(())
    })?;
    Ok(out)
}

fn add(c: &Command, ctx: &Ctx, talk: &dyn Talk) -> Result<Outcome> {
    let dest = &c.archives[0];
    let mut out = Outcome::default();
    let mut items: Vec<create::Item> = vec![];
    ctx.name("Looking through the folders");
    for n in &c.names {
        let found = if c.deep {
            let last = n.rsplit(['/', '\\']).next().unwrap_or(n);
            let dir = &n[..n.len() - last.len()];
            let top = on_disk(&format!("{dir}*"));
            let mut v = create::gather(&top, &prefix(n), ctx, &mut out.notes)?;
            v.retain(|i| !i.dir && matches(if last == "*.*" { "*" } else { last }, i.name.rsplit('/').next().unwrap_or("")));
            v
        } else {
            create::gather(&on_disk(n), &prefix(n), ctx, &mut out.notes)?
        };
        if found.is_empty() && out.notes.is_empty() {
            out.notes.push((n.clone(), "Nothing here has this name.".into()));
        }
        for i in found {
            // Two patterns may find the same file.
            if !items.iter().any(|o| o.name.eq_ignore_ascii_case(&i.name)) {
                items.push(i);
            }
        }
    }
    // An archive being made in one of its own folders.
    items.retain(|i| i.disk != *dest && !i.name.contains(".~creel") && !c.exclude.iter().any(|x| covers(x, &i.name)));
    if items.is_empty() {
        return Ok(Outcome { code: 2, text: "There is nothing to add.".into(), notes: out.notes });
    }
    ctx.total.store(items.iter().map(|i| i.size).sum(), Relaxed);
    ctx.files_total.store(items.iter().filter(|i| !i.dir).count() as u64, Relaxed);
    talk.route(items[0].disk.parent().unwrap_or(Path::new("")), dest);
    let count = items.iter().filter(|i| !i.dir).count();
    let mut opt = c.options.clone();
    let there = dest.exists() && opt.volume.is_none();
    if there {
        if !matches!(opt.format, Format::SevenZ | Format::Zip | Format::Tar(TarCodec::Store)) {
            return Err(Error::Other(format!("{} is there already, and nothing can be added to this type.", name_of(dest))));
        }
        let ch = Changes { add: items, ..Default::default() };
        with_password(c, talk, &name_of(dest), |pw| update::apply(dest, pw, &ch, &opt, ctx))?;
    } else {
        opt.password = c.password.clone();
        if c.ask_password {
            opt.password = Some(talk.password(&name_of(dest), false).ok_or_else(missing)?);
        }
        if opt.password.is_some() && !matches!(opt.format, Format::SevenZ | Format::Zip) {
            return Err(Error::Other("Only 7z and ZIP can have a password.".into()));
        }
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        create::create(dest, &items, &opt, ctx)?;
    }
    out.text = format!("Added {} to {}.", files(count), name_of(dest));
    if !out.notes.is_empty() {
        out.code = 1;
    }
    Ok(out)
}

fn change(c: &Command, ctx: &Ctx, talk: &dyn Talk) -> Result<Outcome> {
    let p = &c.archives[0];
    talk.route(p, Path::new(""));
    let mut text = String::new();
    with_password(c, talk, &name_of(p), |pw| {
        let a = open_path(p, pw, ctx)?;
        let mut ch = Changes::default();
        if c.verb == Verb::Delete {
            ch.delete = wanted(c, a.entries()).iter().enumerate().filter(|(_, w)| **w).map(|(i, _)| i).collect();
            text = format!("Deleted {} from {}.", files(ch.delete.len()), name_of(p));
        } else {
            for pair in c.names.chunks(2) {
                let (old, new) = (clean_name(&pair[0]), clean_name(&pair[1]));
                let before = ch.rename.len();
                for (i, e) in a.entries().iter().enumerate() {
                    // Names are told apart without case, folders take along what is in them.
                    let whole = e.path.to_lowercase() == old.to_lowercase();
                    if whole || e.path.to_lowercase().starts_with(&format!("{}/", old.to_lowercase())) {
                        let rest: String = e.path.chars().skip(old.chars().count()).collect();
                        ch.rename.insert(i, format!("{new}{rest}"));
                    }
                }
                if new.is_empty() || ch.rename.len() == before {
                    return Err(Error::Other(format!("{old} isn't in the archive.")));
                }
            }
            for n in ch.rename.values() {
                if a.entries().iter().enumerate().any(|(i, e)| !ch.rename.contains_key(&i) && e.path.eq_ignore_ascii_case(n)) {
                    return Err(Error::Other(format!("{n} is in the archive already.")));
                }
            }
            text = format!("Renamed {} in {}.", files(ch.rename.len()), name_of(p));
        }
        if ch.delete.is_empty() && ch.rename.is_empty() {
            return Err(Error::Other("Nothing in the archive has this name.".into()));
        }
        drop(a);
        update::apply(p, pw, &ch, &c.options, ctx)
    })?;
    Ok(Outcome { code: 0, text, notes: vec![] })
}
