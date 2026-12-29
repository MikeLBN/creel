//! NTFS and ext2/3/4, through the ntfs and ext4-view libraries.

use super::tree::*;
use super::*;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};

/// The ntfs library asks for whole sectors.
struct Sectors(io::BufReader<source::Reader>);

impl Read for Sectors {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl Seek for Sectors {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

struct Nt {
    fs: ::ntfs::Ntfs,
    r: Sectors,
    /// File numbers.
    at: Vec<u64>,
}

fn nt(e: ::ntfs::NtfsError) -> Error {
    match e {
        ::ntfs::NtfsError::Io(e) => e.into(),
        e => Error::Corrupt(e.to_string()),
    }
}

pub fn ntfs(s: &Source) -> Result<Volume> {
    use ::ntfs::structured_values::NtfsFileNamespace as Space;
    let mut r = Sectors(s.reader()?);
    let fs = ::ntfs::Ntfs::new(&mut r).map_err(nt)?;
    let label = match fs.volume_name(&mut r) {
        Some(Ok(n)) => n.name().to_string_lossy(),
        _ => String::new(),
    };
    let (mut entries, mut at, mut warnings) = (vec![], vec![], vec![]);
    let mut seen = HashSet::new();
    let mut stack = vec![(5u64, String::new())];
    while let Some((n, prefix)) = stack.pop() {
        if !seen.insert(n) || entries.len() > ENTRIES {
            continue;
        }
        let res = (|| -> std::result::Result<(), ::ntfs::NtfsError> {
            let dir = fs.file(&mut r, n)?;
            let index = dir.directory_index(&mut r)?;
            let mut list = index.entries();
            while let Some(e) = list.next(&mut r) {
                let e = e?;
                let Some(name) = e.key() else { continue };
                let name = name?;
                let id = e.file_reference().file_record_number();
                // The short DOS name is listed beside the real one.
                if name.namespace() == Space::Dos || id < 24 {
                    continue;
                }
                let path = clean_name(&format!("{prefix}{}", name.name().to_string_lossy()));
                let flags = name.file_attributes().bits();
                let (dir, link) = (name.is_directory(), flags & 0x400 != 0);
                if dir && !link {
                    stack.push((id, format!("{path}/")));
                }
                entries.push(Entry {
                    path,
                    dir,
                    size: Some(if dir { 0 } else { name.data_size() }),
                    packed: (!dir).then(|| name.allocated_size()),
                    mtime: name.modification_time().nt_timestamp(),
                    attrs: flags & 0x27,
                    encrypted: flags & 0x4000 != 0,
                    method: if flags & 0x800 != 0 { "LZNT1".into() } else { "Store".into() },
                    ..Default::default()
                });
                at.push(id);
            }
            Ok(())
        })();
        if let Err(e) = res {
            if n == 5 {
                return Err(nt(e));
            }
            warnings.push(format!("{prefix}: {e}"));
        }
    }
    let mut v = Volume::new("NTFS", entries, Nt { fs, r, at });
    v.label = label;
    v.warnings = warnings;
    // The size in the folder's list can be out of date; the file itself knows.
    v.entries.iter_mut().for_each(|e| e.size = if e.dir { Some(0) } else { e.size });
    Ok(v)
}

impl Files for Nt {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        use ::ntfs::NtfsReadSeek;
        let f = self.fs.file(&mut self.r, self.at[i]).map_err(nt)?;
        let Some(d) = f.data(&mut self.r, "") else { return Ok(()) };
        let d = d.map_err(nt)?;
        let a = d.to_attribute().map_err(nt)?;
        let flags = a.flags();
        if flags.contains(::ntfs::NtfsAttributeFlags::COMPRESSED) {
            return Err(Error::Unsupported("files compressed by NTFS".into()));
        }
        if flags.contains(::ntfs::NtfsAttributeFlags::ENCRYPTED) {
            return Err(Error::Unsupported("files encrypted by Windows".into()));
        }
        let mut v = a.value(&mut self.r).map_err(nt)?;
        let mut buf = vec![0u8; 1 << 17];
        loop {
            match v.read(&mut self.r, &mut buf).map_err(nt)? {
                0 => return Ok(()),
                n => out(&buf[..n])?,
            }
        }
    }
}

struct Disk(source::Reader);

impl ext4_view::Ext4Read for Disk {
    fn read(&mut self, at: u64, to: &mut [u8]) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        self.0.seek(SeekFrom::Start(at))?;
        Ok(self.0.read_exact(to)?)
    }
}

struct Ext {
    fs: ext4_view::Ext4,
    at: Vec<Vec<u8>>,
}

// SAFETY: the library counts its references without locks, but all of them
// live inside this struct and move to another thread together.
unsafe impl Send for Ext {}

fn ex(e: ext4_view::Ext4Error) -> Error {
    Error::Corrupt(e.to_string())
}

pub fn ext(s: &Source) -> Result<Volume> {
    let fs = ext4_view::Ext4::load(Box::new(Disk(s.raw()?))).map_err(ex)?;
    let label = String::from_utf8_lossy(fs.label().as_bytes()).trim_end_matches('\0').to_string();
    let (mut entries, mut at, mut warnings) = (vec![], vec![], vec![]);
    let mut stack = vec![(b"/".to_vec(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let list = match fs.read_dir(&dir[..]) {
            Ok(l) => l,
            Err(e) if dir != b"/" => {
                warnings.push(e.to_string());
                continue;
            }
            Err(e) => return Err(ex(e)),
        };
        for e in list {
            let Ok(e) = e else { break };
            let name = e.file_name();
            if matches!(name.as_ref(), b"." | b"..") || entries.len() > ENTRIES || depth > 200 {
                continue;
            }
            let path = e.path().as_ref().to_vec();
            let Ok(m) = fs.symlink_metadata(&path[..]) else { continue };
            if m.is_dir() {
                stack.push((path.clone(), depth + 1));
            }
            let link = m.is_symlink().then(|| fs.read_link(&path[..]).map(|p| String::from_utf8_lossy(p.as_ref()).into_owned()).unwrap_or_default());
            let regular = m.file_type().is_regular_file();
            let t = m.modified();
            entries.push(Entry {
                path: clean_name(&String::from_utf8_lossy(&path)),
                dir: m.is_dir(),
                size: Some(if regular { m.len() } else { 0 }),
                mtime: platform::ticks_from_unix(t.seconds(), t.nanoseconds()),
                method: "Store".into(),
                link: link.map(Link::Symbolic),
                ..Default::default()
            });
            at.push(if regular { path } else { vec![] });
        }
    }
    let mut v = Volume::new("ext4", entries, Ext { fs, at });
    v.label = label;
    v.warnings = warnings;
    Ok(v)
}

impl Files for Ext {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        if self.at[i].is_empty() {
            return Ok(());
        }
        let mut f = self.fs.open(&self.at[i][..]).map_err(ex)?;
        let mut buf = vec![0u8; 1 << 17];
        loop {
            match f.read_bytes(&mut buf).map_err(ex)? {
                0 => return Ok(()),
                n => out(&buf[..n])?,
            }
        }
    }
}
