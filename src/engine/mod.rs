//! The archive engine. Nothing in here touches the user interface, and every
//! format is read by code written in Rust, but for Zstandard inside 7z, which
//! goes through the reference library.

pub mod cli;
pub mod create;
pub mod extract;
pub mod hash;
pub mod platform;
pub mod preview;
pub mod source;
pub mod update;

mod apfs;
mod apple;
mod arj;
mod cabinet;
mod chm;
mod disk;
mod dmg;
mod fat;
mod firmware;
mod hfs;
mod installer;
mod iso;
mod lha;
mod rar;
mod sevenz;
mod simple;
mod single;
pub use single::Codec as TarCodec;
mod squash;
mod tarball;
mod tree;
mod udf;
mod volumes;
mod wim;
mod xar;
mod zipper;

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

pub use source::Source;

#[derive(Debug)]
pub enum Error {
    /// A password is needed and none was given.
    Password,
    /// The password given doesn't open the archive.
    WrongPassword,
    Cancelled,
    /// The file isn't an archive this program knows.
    NotArchive,
    Unsupported(String),
    /// The archive is damaged.
    Corrupt(String),
    Io(io::Error),
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Password => f.write_str("This archive needs a password."),
            Error::WrongPassword => f.write_str("The password is wrong."),
            Error::Cancelled => f.write_str("Canceled."),
            Error::NotArchive => f.write_str("This file isn't an archive Creel can open."),
            Error::Unsupported(s) => write!(f, "Not supported: {s}"),
            Error::Corrupt(s) => write!(f, "The data is damaged: {s}"),
            Error::Io(e) if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof) && e.raw_os_error().is_none() => {
                write!(f, "The data is damaged: {e}")
            }
            Error::Io(e) => write!(f, "{e}"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

/// Errors travel through `io::Read` in many of the libraries, so ours are
/// packed into an `io::Error` on the way in and unpacked on the way out.
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if e.get_ref().is_some_and(|r| r.is::<Error>()) {
            return *e.into_inner().unwrap().downcast::<Error>().unwrap();
        }
        match e.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
                Error::Corrupt(e.to_string())
            }
            _ => Error::Io(e),
        }
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::Io(e) => e,
            e => io::Error::other(e),
        }
    }
}

/// One file or folder inside an archive.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    /// Always with forward slashes, no leading slash. Not yet safe to use on
    /// disk: see [`extract::safe_path`].
    pub path: String,
    pub dir: bool,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    /// 100 ns ticks since 1601 in UTC, as Windows counts them. 0 is unknown.
    pub mtime: u64,
    pub attrs: u32,
    pub crc: Option<u32>,
    pub encrypted: bool,
    pub method: String,
    pub link: Option<Link>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// Points at another path, relative to the entry's own folder.
    Symbolic(String),
    /// Same content as another entry of this archive.
    Hard(String),
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub format: String,
    pub solid: bool,
    /// The password also hides the names.
    pub names_encrypted: bool,
    pub comment: String,
    /// Files can be added, renamed and deleted.
    pub editable: bool,
    pub warnings: Vec<String>,
}

/// Progress and cancellation, shared between a job and the window showing it.
#[derive(Default)]
pub struct Ctx {
    pub cancel: AtomicBool,
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub files_done: AtomicU64,
    pub files_total: AtomicU64,
    pub current: Mutex<String>,
    /// Size of the archive being written.
    pub written: AtomicU64,
    pub part: Mutex<Part>,
}

/// One of several things done in a row, each with its own progress.
#[derive(Clone, Copy, Default)]
pub struct Part {
    pub number: usize,
    pub of: usize,
    /// How much of the whole lay before it, and how much it is, 0 to 1.
    pub before: f64,
    pub share: f64,
}

impl Part {
    /// The place of archive `n` among others, by their sizes.
    pub fn nth(n: usize, sizes: &[f64]) -> Part {
        let all: f64 = sizes.iter().sum();
        Part { number: n + 1, of: sizes.len(), before: sizes[..n].iter().sum::<f64>() / all, share: if sizes.len() > 1 { sizes[n] / all } else { 1.0 } }
    }
}

impl Ctx {
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Relaxed) { Err(Error::Cancelled) } else { Ok(()) }
    }
    /// Starts counting from zero, `bytes` being all there is to do.
    fn begin(&self, bytes: u64, files: u64) {
        self.done.store(0, Relaxed);
        self.files_done.store(0, Relaxed);
        self.total.store(bytes, Relaxed);
        self.files_total.store(files, Relaxed);
    }
    /// Goes on to the next of several parts.
    pub fn next_part(&self, p: Part) {
        let mut g = self.part.lock().unwrap_or_else(|e| e.into_inner());
        self.begin(0, 0);
        *g = p;
    }
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Relaxed);
    }
    pub fn name(&self, s: &str) {
        let mut c = self.current.lock().unwrap();
        c.clear();
        c.push_str(s);
    }
}

/// Receives the unpacked data of the wanted entries.
pub trait Sink {
    fn begin(&mut self, index: usize) -> Result<()>;
    fn data(&mut self, data: &[u8]) -> Result<()>;
    /// `res` is `Ok` only when the entry's own checksum was right. Returning
    /// an error stops the whole run; returning `Ok` goes on with the next.
    fn end(&mut self, index: usize, res: Result<()>) -> Result<()>;
}

/// Throws the data away; reading alone verifies the checksums.
#[derive(Default)]
pub struct TestSink {
    pub failed: Vec<(usize, String)>,
    pub ok: usize,
}

impl Sink for TestSink {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn end(&mut self, i: usize, res: Result<()>) -> Result<()> {
        match res {
            Ok(()) => self.ok += 1,
            Err(e @ (Error::Cancelled | Error::Password | Error::WrongPassword)) => return Err(e),
            Err(e) => self.failed.push((i, e.to_string())),
        }
        Ok(())
    }
}

pub trait Archive: Send {
    fn info(&self) -> &Info;
    fn entries(&self) -> &[Entry];
    fn set_password(&mut self, _password: &str) {}
    /// Unpacks the entries marked in `want`, in archive order.
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()>;
    /// The password the archive was opened with, to keep it on changes.
    fn password(&self) -> Option<&str> {
        None
    }
}

/// Copies a reader into a sink, counting progress and honoring Cancel.
fn pump(r: &mut dyn io::Read, ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        ctx.check()?;
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        ctx.add(n as u64);
        sink.data(&buf[..n])?;
    }
}

/// Sizes the progress bar for the wanted entries.
fn plan(entries: &[Entry], want: &[bool], ctx: &Ctx) {
    let mut bytes = 0u64;
    let mut files = 0;
    for (e, _) in entries.iter().zip(want).filter(|(_, w)| **w) {
        bytes = bytes.saturating_add(e.size.unwrap_or(0));
        files += 1;
    }
    ctx.begin(bytes, files);
}

/// Turns a name from an archive into the form [`Entry::path`] promises.
fn clean_name(s: &str) -> String {
    let s = s.replace('\\', "/");
    let mut out = String::with_capacity(s.len());
    for part in s.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(part);
    }
    out
}

pub const FORMATS: &[(&str, &[&str])] = &[
    ("7z", &["7z"]),
    ("ZIP", &["zip", "zipx", "jar", "xpi", "apk", "cbz", "epub", "docx", "xlsx", "pptx", "odt", "ods", "odp", "nupkg", "vsix", "whl", "appx", "msix", "rmskin", "ipa"]),
    ("RAR", &["rar", "cbr"]),
    ("TAR", &["tar", "ova", "gem"]),
    ("GZIP", &["gz", "tgz"]),
    ("BZIP2", &["bz2", "tbz2", "tbz"]),
    ("XZ", &["xz", "txz"]),
    ("Zstandard", &["zst", "tzst"]),
    ("LZMA", &["lzma", "tlz"]),
    ("LZIP", &["lz"]),
    ("LZ4", &["lz4"]),
    ("Brotli", &["br"]),
    ("Compress", &["z", "taz"]),
    ("CAB", &["cab"]),
    ("ISO", &["iso", "udf"]),
    ("WIM", &["wim", "swm"]),
    ("MSI", &["msi", "msm"]),
    ("XAR", &["pkg", "mpkg", "xar", "xip"]),
    ("DMG", &["dmg", "sparseimage"]),
    ("VHD", &["vhd"]),
    ("VHDX", &["vhdx"]),
    ("VMDK", &["vmdk"]),
    ("VDI", &["vdi"]),
    ("QCOW2", &["qcow2", "qcow"]),
    ("Disk image", &["img", "ima"]),
    ("SquashFS", &["squashfs", "sfs", "snap"]),
    ("CramFS", &["cramfs"]),
    ("CHM", &["chm"]),
    ("LZH", &["lzh", "lha"]),
    ("ARJ", &["arj"]),
    ("CPIO", &["cpio"]),
    ("AR", &["a", "ar", "deb", "lib"]),
    ("RPM", &["rpm"]),
    ("Intel HEX", &["ihex", "hex"]),
];

/// Whether double-clicking a file with this name should look inside it.
/// Office files and the like are ZIP archives too, but open in their own app.
pub fn opens_as_archive(name: &str) -> bool {
    const APPS: &[&str] = &["docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "a", "lib", "gem", "rmskin", "msix", "appx", "vsix", "chm", "msi", "msm", "hex"];
    let ext = extension(name);
    if ext.len() == 3 && ext.bytes().all(|b| b.is_ascii_digit()) {
        return ext == "001";
    }
    !APPS.contains(&ext.as_str()) && FORMATS.iter().any(|(_, e)| e.contains(&ext.as_str()))
}

/// Whether only the content can tell: files in Mac packages have no ending.
pub fn may_be_archive(name: &str) -> bool {
    extension(name).is_empty()
}

pub fn extension(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Opens an archive, going by its content first and its name second.
pub fn open(source: &Source, password: Option<&str>, ctx: &Ctx) -> Result<Box<dyn Archive>> {
    let head = source.head(40 * 1024)?;
    let ext = extension(&source.inner_name());
    let at = |o: usize, m: &[u8]| head.len() >= o + m.len() && &head[o..o + m.len()] == m;

    if at(0, b"7z\xBC\xAF\x27\x1C") {
        return sevenz::open(source, password, 0);
    }
    if at(0, b"Rar!\x1A\x07") || at(0, b"RE~^") {
        return rar::open(source, password);
    }
    if at(0, b"PK\x03\x04") || at(0, b"PK\x05\x06") || at(0, b"PK\x07\x08") {
        return zipper::open(source, password);
    }
    if at(0, b"MSCF") {
        return cabinet::open(source);
    }
    if at(0, b"\x1F\x8B") {
        return single::open(source, single::Codec::Gzip, ctx);
    }
    if at(0, b"BZh") {
        return single::open(source, single::Codec::Bzip2, ctx);
    }
    if at(0, b"\xFD7zXZ\0") {
        return single::open(source, single::Codec::Xz, ctx);
    }
    if at(0, b"\x28\xB5\x2F\xFD") {
        return single::open(source, single::Codec::Zstd, ctx);
    }
    if at(0, b"\x04\x22\x4D\x18") {
        return single::open(source, single::Codec::Lz4, ctx);
    }
    if at(0, b"LZIP") {
        return single::open(source, single::Codec::Lzip, ctx);
    }
    if at(0, b"\x1F\x9D") {
        return single::open(source, single::Codec::Compress, ctx);
    }
    if at(0, b"!<arch>\n") {
        return simple::open_ar(source);
    }
    if at(0, b"pbzx") {
        return single::open(source, single::Codec::Pbzx, ctx);
    }
    if at(0, b"xar!") {
        return tree::guard(|| xar::open(source)).map(|v| v.archive());
    }
    if simple::looks_like_cpio(&head) {
        return simple::open_cpio(source, single::Codec::Store, 0, ctx, "CPIO");
    }
    if at(0, b"\xED\xAB\xEE\xDB") {
        return simple::open_rpm(source, ctx);
    }
    if at(32769, b"CD001") || at(32769, b"BEA01") {
        // Windows discs only have a notice in the older file system.
        let plain = if at(32769, b"CD001") { Some(iso::open(source)?) } else { None };
        let few = plain.as_ref().is_none_or(|a| a.entries().len() < 3);
        if few && udf::there(source) {
            match tree::guard(|| udf::open(source)) {
                Ok(v) if plain.as_ref().is_none_or(|a| v.entries.len() > a.entries().len()) => return Ok(v.archive()),
                Err(e) if plain.is_none() => return Err(e),
                _ => {}
            }
        }
        return plain.ok_or(Error::NotArchive);
    }
    if at(0, b"MSWIM\0\0\0") {
        return tree::guard(|| wim::open(source)).map(tree::Volume::archive);
    }
    if at(0, b"ITSF") {
        return tree::guard(|| chm::open(source)).map(tree::Volume::archive);
    }
    if at(0, b"\x60\xEA") {
        return tree::guard(|| arj::open(source, password));
    }
    if at(0, b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        return tree::guard(|| installer::msi(source)).map(|v| v.solid(true));
    }
    if tarball::looks_like_tar(&head) {
        return tarball::open(source, single::Codec::Store, ctx);
    }
    if head.len() > 21 && head[2] == b'-' && head[3] == b'l' && head[6] == b'-' {
        return lha::open(source);
    }
    match ext.as_str() {
        "lzma" | "tlz" => return single::open(source, single::Codec::Lzma, ctx),
        "br" => return single::open(source, single::Codec::Brotli, ctx),
        _ if at(0, b":") => {
            if let Ok(v) = tree::guard(|| firmware::ihex(source)) {
                return Ok(v.archive());
            }
        }
        _ => {}
    }
    if let Some(a) = tree::guard(|| disk::open(source))? {
        return Ok(a);
    }
    // A program can carry an archive: installers and self-extracting files.
    if at(0, b"MZ") {
        if let Some(pos) = installer::find(source)? {
            return tree::guard(|| installer::nsis(source, pos)).map(|v| v.solid(true));
        }
        if let Some(pos) = source.find(b"7z\xBC\xAF\x27\x1C\x00", 4 * 1024 * 1024)? {
            if let Ok(a) = sevenz::open(source, password, pos) {
                return Ok(a);
            }
        }
        if source.find(b"Rar!\x1A\x07", 1024 * 1024)?.is_some() {
            if let Ok(a) = rar::open(source, password) {
                return Ok(a);
            }
        }
    }
    // ZIP keeps its directory at the end, so anything may come before it.
    match zipper::open(source, password) {
        Ok(a) => Ok(a),
        Err(e @ Error::Cancelled) => Err(e),
        Err(_) if ext == "zip" || ext == "7z" || ext == "rar" => {
            Err(Error::Corrupt("the start of the archive is missing or unreadable".into()))
        }
        Err(_) => Err(Error::NotArchive),
    }
}

/// Opens the archive at `path`.
pub fn open_path(path: &Path, password: Option<&str>, ctx: &Ctx) -> Result<Box<dyn Archive>> {
    open(&Source::file(path)?, password, ctx)
}
