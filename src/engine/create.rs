//! Making archives.

use super::single::Codec;
use super::*;
use sevenz_rust2 as sz;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    SevenZ,
    Zip,
    Tar(Codec),
    /// One file, compressed without a container.
    Single(Codec),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Method {
    /// The format's usual one: LZMA2 for 7z, Deflate for ZIP.
    Auto,
    Lzma2,
    Lzma,
    Ppmd,
    Bzip2,
    Deflate,
    Store,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub format: Format,
    pub method: Method,
    /// 0 stores, 1 is fastest, 9 is smallest.
    pub level: u32,
    pub solid: bool,
    pub password: Option<String>,
    pub encrypt_names: bool,
    /// Cuts the archive into pieces of this size.
    pub volume: Option<u64>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            format: Format::SevenZ,
            method: Method::Auto,
            level: 5,
            solid: true,
            password: None,
            encrypt_names: false,
            volume: None,
        }
    }
}

impl Options {
    fn pw(&self) -> Option<&str> {
        self.password.as_deref().filter(|p| !p.is_empty())
    }
}

pub fn can_encode(c: Codec) -> bool {
    matches!(c, Codec::Store | Codec::Gzip | Codec::Bzip2 | Codec::Xz)
}

pub fn suffix(f: Format) -> &'static str {
    match f {
        Format::SevenZ => ".7z",
        Format::Zip => ".zip",
        Format::Tar(Codec::Gzip) => ".tar.gz",
        Format::Tar(Codec::Bzip2) => ".tar.bz2",
        Format::Tar(Codec::Xz) => ".tar.xz",
        Format::Tar(_) => ".tar",
        Format::Single(Codec::Gzip) => ".gz",
        Format::Single(Codec::Bzip2) => ".bz2",
        Format::Single(_) => ".xz",
    }
}

/// Something on disk that goes into an archive.
#[derive(Clone, Debug)]
pub struct Item {
    /// Empty for a new folder that doesn't exist on disk.
    pub disk: PathBuf,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub attrs: u32,
}

pub type Notes = Vec<(String, String)>;

/// Lists files and everything in folders. What can't be read is noted, and
/// left out, instead of failing halfway through.
pub fn gather(paths: &[PathBuf], prefix: &str, ctx: &Ctx, notes: &mut Notes) -> Result<Vec<Item>> {
    let mut out = vec![];
    let mut stack: Vec<(PathBuf, String)> = paths
        .iter()
        .rev()
        .map(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (p.clone(), format!("{prefix}{n}"))
        })
        .collect();
    while let Some((p, name)) = stack.pop() {
        ctx.check()?;
        let mut note = |why: String| notes.push((p.display().to_string(), why));
        let link = fs::symlink_metadata(&p).map(|m| m.file_type().is_symlink()).unwrap_or(false);
        let m = match fs::metadata(&p) {
            Ok(m) => m,
            Err(e) => {
                note(e.to_string());
                continue;
            }
        };
        if link && m.is_dir() {
            note("Left out: it's a link to another folder.".into());
            continue;
        }
        let t = |t: io::Result<std::time::SystemTime>| t.map(platform::ticks_from_system).unwrap_or(0);
        let mut item = Item {
            disk: p.clone(),
            name: name.clone(),
            dir: m.is_dir(),
            size: if m.is_dir() { 0 } else { m.len() },
            mtime: t(m.modified()),
            ctime: t(m.created()),
            attrs: platform::attributes(&p) & 0x37,
        };
        if m.is_dir() {
            let list = match fs::read_dir(&p) {
                Ok(l) => l,
                Err(e) => {
                    note(e.to_string());
                    continue;
                }
            };
            item.attrs |= 0x10;
            out.push(item);
            let mut names: Vec<_> = list.flatten().map(|e| e.file_name()).collect();
            names.sort();
            for n in names.into_iter().rev() {
                stack.push((p.join(&n), format!("{name}/{}", n.to_string_lossy())));
            }
        } else {
            // Better to find out now that a file is locked.
            if let Err(e) = File::open(&p) {
                note(e.to_string());
                continue;
            }
            ctx.total.fetch_add(item.size, Relaxed);
            ctx.files_total.fetch_add(1, Relaxed);
            out.push(item);
        }
    }
    Ok(out)
}

/// Opens its file when reading starts, counts progress, honors Cancel.
pub(super) struct Feed<'a> {
    path: PathBuf,
    name: String,
    file: Option<File>,
    ctx: &'a Ctx,
}

impl<'a> Feed<'a> {
    pub fn new(i: &Item, ctx: &'a Ctx) -> Self {
        Feed { path: i.disk.clone(), name: i.name.clone(), file: None, ctx }
    }
}

impl Read for Feed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ctx.check()?;
        if self.file.is_none() {
            self.ctx.name(&self.name);
            self.file = Some(source::open_shared(&self.path)?);
        }
        let n = self.file.as_mut().unwrap().read(buf).map_err(|e| {
            io::Error::new(e.kind(), format!("{}: {e}", self.path.display()))
        })?;
        self.ctx.add(n as u64);
        if n == 0 {
            self.ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(n)
    }
}

/// Writes to `name.001`, `name.002` and so on, and can go back to the start,
/// which 7z needs to fill in its header.
pub struct Pieces {
    base: PathBuf,
    size: u64,
    files: Vec<File>,
    pos: u64,
    len: u64,
}

impl Pieces {
    pub fn path(base: &Path, n: usize) -> PathBuf {
        let mut s = base.as_os_str().to_owned();
        s.push(format!(".{:03}", n + 1));
        s.into()
    }
    pub fn new(base: &Path, size: u64) -> Self {
        Pieces { base: base.into(), size: size.max(64 * 1024), files: vec![], pos: 0, len: 0 }
    }
    fn remove(&mut self) {
        let n = self.files.len();
        self.files.clear();
        for i in 0..n {
            let _ = fs::remove_file(Self::path(&self.base, i));
        }
    }
}

impl Write for Pieces {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let i = (self.pos / self.size) as usize;
        while self.files.len() <= i {
            let p = Self::path(&self.base, self.files.len());
            self.files.push(File::options().read(true).write(true).create_new(true).open(p)?);
        }
        let at = self.pos % self.size;
        let n = buf.len().min((self.size - at) as usize);
        self.files[i].seek(SeekFrom::Start(at))?;
        self.files[i].write_all(&buf[..n])?;
        self.pos += n as u64;
        self.len = self.len.max(self.pos);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Pieces {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// Keeps count of how big the archive has become.
pub(super) struct Counted<'a, W> {
    pub to: W,
    at: u64,
    ctx: &'a Ctx,
}

impl<'a, W> Counted<'a, W> {
    pub fn new(to: W, ctx: &'a Ctx) -> Self {
        Counted { to, at: 0, ctx }
    }
}

impl<W: Write> Write for Counted<'_, W> {
    fn write(&mut self, d: &[u8]) -> io::Result<usize> {
        let n = self.to.write(d)?;
        // Going back to fill in a header makes it no bigger.
        self.at += n as u64;
        self.ctx.written.fetch_max(self.at, Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

impl<W: Seek> Seek for Counted<'_, W> {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        self.at = self.to.seek(p)?;
        Ok(self.at)
    }
}

pub trait WriteSeek: Write + Seek {}
impl<T: Write + Seek> WriteSeek for T {}

/// Creates the archive at `dest`, which must not exist yet.
pub fn create(dest: &Path, items: &[Item], opt: &Options, ctx: &Ctx) -> Result<()> {
    if let Some(v) = opt.volume {
        let first = Pieces::path(dest, 0);
        if first.exists() {
            return Err(Error::Other(format!("{} is already there.", first.display())));
        }
        let mut p = Pieces::new(dest, v);
        let r = {
            let mut b = BufWriter::with_capacity(1 << 20, Counted::new(&mut p, ctx));
            write(&mut b, items, opt, ctx).and_then(|_| Ok(b.flush()?))
        };
        if r.is_err() {
            p.remove();
        }
        return r;
    }
    // The real name appears only when the archive is complete.
    let temp = temp_beside(dest);
    let r = (|| {
        let f = File::options().read(true).write(true).create_new(true).open(&temp)?;
        let mut b = BufWriter::with_capacity(1 << 20, Counted::new(f, ctx));
        write(&mut b, items, opt, ctx)?;
        b.into_inner().map_err(|e| e.into_error())?.to.sync_all()?;
        fs::rename(&temp, dest)?;
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(&temp);
    }
    r
}

pub(super) fn temp_beside(p: &Path) -> PathBuf {
    let mut n = p.file_name().unwrap_or_default().to_owned();
    n.push(format!(".~creel{}", std::process::id()));
    p.with_file_name(n)
}

fn write(out: &mut dyn WriteSeek, items: &[Item], opt: &Options, ctx: &Ctx) -> Result<()> {
    match opt.format {
        Format::SevenZ => {
            let mut w = sz::ArchiveWriter::new(out).map_err(sz_error)?;
            let mut head = vec![];
            if let Some(p) = opt.pw() {
                head.push(sz::encoder_options::AesEncoderOptions::new(p.into()).into());
                w.set_encrypt_header(opt.encrypt_names);
            }
            add_7z(&mut w, items, opt, ctx)?;
            // What is set last also applies to the list of files.
            head.push(sz::EncoderMethod::LZMA.into());
            w.set_content_methods(head);
            w.finish()?;
        }
        Format::Zip => {
            let mut w = zip::ZipWriter::new(out).set_auto_large_file();
            add_zip(&mut w, items, opt, ctx)?;
            w.finish().map_err(zipper::error)?;
        }
        Format::Tar(c) => {
            encode(out, c, opt.level, items.iter().map(|i| i.size).sum(), |w| {
                let mut b = tar::Builder::new(w);
                add_tar(&mut b, items, ctx)?;
                b.finish()?;
                Ok(())
            })?;
        }
        Format::Single(c) => {
            let [i] = items else {
                return Err(Error::Other("This format holds a single file. Pick a TAR version of it for more.".into()));
            };
            encode(out, c, opt.level, i.size, |w| {
                io::copy(&mut Feed::new(i, ctx), w)?;
                Ok(())
            })?;
        }
    }
    Ok(())
}

pub(super) fn sz_error(e: sz::Error) -> Error {
    sevenz::error(e, false)
}

/// Runs `f` with a writer that compresses into `out`.
pub(super) fn encode(
    out: &mut dyn Write,
    c: Codec,
    level: u32,
    size: u64,
    f: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    match c {
        Codec::Store => f(out)?,
        Codec::Gzip => {
            let mut w = flate2::write::GzEncoder::new(out, flate2::Compression::new(deflate_level(level) as u32));
            f(&mut w)?;
            w.finish()?;
        }
        Codec::Bzip2 => {
            let mut w = bzip2::write::BzEncoder::new(out, bzip2::Compression::new(level.clamp(1, 9)));
            f(&mut w)?;
            w.finish()?;
        }
        Codec::Xz => {
            let mut o = lzma_rust2::XzOptions::with_preset(level.min(9));
            let (dict, threads) = dictionary(level, size);
            o.lzma_options.dict_size = dict;
            if size > 32 << 20 && threads > 1 {
                o.set_block_size(std::num::NonZeroU64::new((dict as u64 * 4).max(16 << 20)));
                let mut w = lzma_rust2::XzWriterMt::new(out, o, threads)?;
                f(&mut w)?;
                w.finish()?;
            } else {
                let mut w = lzma_rust2::XzWriter::new(out, o)?;
                f(&mut w)?;
                w.finish()?;
            }
        }
        c => return Err(Error::Unsupported(format!("making {} files", c.name()))),
    }
    Ok(())
}

fn deflate_level(l: u32) -> i64 {
    match l {
        0..=2 => 1,
        3..=4 => 4,
        5..=6 => 6,
        7..=8 => 8,
        _ => 9,
    }
}

/// The dictionary for a level, and how many threads fit in memory with it.
fn dictionary(level: u32, size: u64) -> (u32, u32) {
    let d: u64 = match level {
        0..=1 => 1 << 20,
        2..=4 => 4 << 20,
        5..=6 => 16 << 20,
        7..=8 => 32 << 20,
        _ => 64 << 20,
    };
    let d = d.min(size.max(64 * 1024).next_power_of_two());
    // Each thread keeps its own tables, about 12 times the dictionary.
    let fit = (platform::memory() / 2 / (d * 12 + (64 << 20))).max(1);
    (d as u32, sevenz::threads().min(fit as u32))
}

const PROGRAMS: &[&str] = &["exe", "dll", "sys", "ocx", "scr", "cpl", "ax", "efi", "mui", "node", "pyd"];
/// Data that is compressed already only costs time.
const PACKED: &[&str] = &[
    "7z", "zip", "rar", "gz", "xz", "bz2", "zst", "cab", "jar", "apk", "jpg", "jpeg", "png", "gif", "webp", "heic", "avif", "mp3", "m4a",
    "aac", "ogg", "opus", "flac", "mp4", "mkv", "webm", "mov", "avi", "docx", "xlsx", "pptx", "epub", "woff2",
];

pub(super) fn add_7z<W: Write + Seek>(w: &mut sz::ArchiveWriter<W>, items: &[Item], opt: &Options, ctx: &Ctx) -> Result<()> {
    for i in items.iter().filter(|i| i.dir || i.size == 0) {
        w.push_archive_entry(sz_entry(i), None::<&[u8]>).map_err(sz_error)?;
        if !i.dir {
            ctx.files_done.fetch_add(1, Relaxed);
        }
    }
    // Alike files next to each other compress better.
    let mut files: Vec<(&Item, u8, String)> = items
        .iter()
        .filter(|i| !i.dir && i.size > 0)
        .map(|i| {
            let e = extension(&i.name);
            let kind = if PROGRAMS.contains(&e.as_str()) { 1 } else { u8::from(PACKED.contains(&e.as_str())) * 2 };
            (i, kind, e)
        })
        .collect();
    files.sort_by(|a, b| (a.1, &a.2).cmp(&(b.1, &b.2)));
    let mut at = 0;
    while at < files.len() {
        let kind = files[at].1;
        let mut end = at;
        let mut size = 0;
        // Blocks of up to 1 GB: solid enough, yet one file can be reached
        // without unpacking everything.
        while end < files.len() && files[end].1 == kind && (end == at || (opt.solid && size + files[end].0.size <= 1 << 30)) {
            size += files[end].0.size;
            end += 1;
        }
        let part = &files[at..end];
        at = end;
        let level = if kind == 2 { opt.level.min(1) } else { opt.level };
        w.set_content_methods(methods_7z(opt, level, size, kind == 1));
        let entries = part.iter().map(|f| sz_entry(f.0)).collect();
        let readers = part.iter().map(|f| sz::SourceReader::new(Feed::new(f.0, ctx))).collect();
        w.push_archive_entries(entries, readers).map_err(sz_error)?;
        ctx.check()?;
    }
    Ok(())
}

pub(super) fn methods_7z(opt: &Options, level: u32, size: u64, program: bool) -> Vec<sz::EncoderConfiguration> {
    use sz::encoder_options as eo;
    let mut m: Vec<sz::EncoderConfiguration> = vec![];
    if let Some(p) = opt.pw() {
        m.push(eo::AesEncoderOptions::new(p.into()).into());
    }
    let (dict, threads) = dictionary(level, size);
    let method = if opt.level == 0 { Method::Store } else { opt.method };
    match method {
        Method::Store => {
            m.push(sz::EncoderMethod::COPY.into());
            return m;
        }
        Method::Ppmd => {
            m.push(eo::PpmdOptions::from_level(level).into());
            return m;
        }
        Method::Bzip2 => {
            m.push(eo::Bzip2Options::from_level(level.clamp(1, 9)).into());
            return m;
        }
        Method::Deflate => {
            m.push(eo::DeflateOptions::from_level(deflate_level(level) as u32).into());
            return m;
        }
        Method::Lzma => {
            let mut o = eo::LzmaOptions::from_level(level);
            o.set_dictionary_size(dict);
            m.push(o.into());
        }
        Method::Auto | Method::Lzma2 => {
            let chunk = (dict as u64 * 4).max(8 << 20);
            let mut o = if threads > 1 && size > chunk {
                eo::Lzma2Options::from_level_mt(level, threads, chunk)
            } else {
                eo::Lzma2Options::from_level(level)
            };
            o.set_dictionary_size(dict);
            m.push(o.into());
        }
    }
    if program {
        m.push(sz::EncoderMethod::BCJ_X86_FILTER.into());
    }
    m
}

fn sz_entry(i: &Item) -> sz::ArchiveEntry {
    let mut e = if i.dir { sz::ArchiveEntry::new_directory(&i.name) } else { sz::ArchiveEntry::new_file(&i.name) };
    e.has_last_modified_date = i.mtime != 0;
    e.last_modified_date = i.mtime.into();
    e.has_creation_date = i.ctime != 0;
    e.creation_date = i.ctime.into();
    e.has_windows_attributes = true;
    e.windows_attributes = i.attrs;
    e
}

pub(super) fn add_zip<W: Write + Seek>(w: &mut zip::ZipWriter<W>, items: &[Item], opt: &Options, ctx: &Ctx) -> Result<()> {
    use zip::CompressionMethod as M;
    use zip::write::FileOptions;
    let method = match opt.method {
        _ if opt.level == 0 => M::Stored,
        Method::Store => M::Stored,
        Method::Bzip2 => M::Bzip2,
        Method::Ppmd => M::Ppmd,
        _ => M::Deflated,
    };
    for i in items {
        ctx.check()?;
        let (y, mo, d, h, mi, s) = platform::civil_from_ticks(platform::utc_to_local(i.mtime));
        let date = zip::DateTime::from_date_and_time(y.clamp(1980, 2107) as u16, mo as u8, d as u8, h as u8, mi as u8, s as u8)
            .unwrap_or_default();
        let packed = PACKED.contains(&extension(&i.name).as_str());
        let level = match method {
            M::Deflated => Some(deflate_level(if packed { 1 } else { opt.level })),
            M::Bzip2 => Some(opt.level.clamp(1, 9) as i64),
            _ => None,
        };
        let mut o: FileOptions<()> = FileOptions::default()
            .compression_method(if i.dir || i.size == 0 { M::Stored } else { method })
            .compression_level(if i.dir || i.size == 0 { None } else { level })
            .last_modified_time(date)
            .system(zip::System::Dos)
            .external_attributes(i.attrs)
            .large_file(i.size >= u32::MAX as u64);
        if let Some(p) = opt.pw()
            && !i.dir
        {
            o = o.with_aes_encryption(zip::AesMode::Aes256, p);
        }
        let mut full = o.into_full_options();
        if i.mtime != 0 {
            let c = if i.ctime != 0 { i.ctime } else { i.mtime };
            full = full.with_ntfs_times(i.mtime, i.mtime, c).map_err(zipper::error)?;
        }
        if i.dir {
            w.add_directory(format!("{}/", i.name), full).map_err(zipper::error)?;
            continue;
        }
        w.start_file(i.name.as_str(), full).map_err(zipper::error)?;
        let mut f = Feed::new(i, ctx);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
        }
    }
    Ok(())
}

pub(super) fn add_tar<W: Write>(b: &mut tar::Builder<W>, items: &[Item], ctx: &Ctx) -> Result<()> {
    for i in items {
        ctx.check()?;
        let mut h = tar::Header::new_gnu();
        h.set_mtime((platform::system_from_ticks(i.mtime).duration_since(std::time::UNIX_EPOCH)).map_or(0, |d| d.as_secs()));
        h.set_uid(0);
        h.set_gid(0);
        if i.dir {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            b.append_data(&mut h, format!("{}/", i.name), io::empty())?;
            continue;
        }
        h.set_entry_type(tar::EntryType::Regular);
        h.set_mode(0o644);
        h.set_size(i.size);
        // TAR writes the size first, so a file that grows or shrinks while
        // it's being read must still come out with that size.
        let mut f = Exact { r: Feed::new(i, ctx), left: i.size, name: &i.name };
        b.append_data(&mut h, &i.name, &mut f)?;
        ctx.files_done.fetch_add(1, Relaxed);
    }
    Ok(())
}

struct Exact<'a, R> {
    r: R,
    left: u64,
    name: &'a str,
}

impl<R: Read> Read for Exact<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let max = buf.len().min(self.left.min(1 << 30) as usize);
        let n = self.r.read(&mut buf[..max])?;
        if n == 0 {
            return Err(Error::Other(format!("{} got shorter while it was being read.", self.name)).into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}
