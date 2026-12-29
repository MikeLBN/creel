//! RAR, through the rars library. Reading only: the format's owner doesn't
//! allow programs that make RAR archives with its own method.

use super::*;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{SyncSender, sync_channel};

pub struct Rar {
    volumes: Vec<rars::Archive>,
    entries: Vec<Entry>,
    info: Info,
    password: Option<String>,
}

fn error(e: rars::Error) -> Error {
    use rars::ErrorKind as K;
    match e.kind() {
        K::PasswordRequired => Error::Password,
        K::BadPassword => Error::WrongPassword,
        K::Cancelled => Error::Cancelled,
        K::UnsupportedFeature | K::UnsupportedFormat => Error::Unsupported(e.to_string()),
        K::ResourceLimit => Error::Unsupported(format!("unpacking this needs too much memory ({e})")),
        _ => Error::Corrupt(e.to_string()),
    }
}

fn options(pw: Option<&[u8]>) -> rars::ArchiveReadOptions<'_> {
    rars::ArchiveReadOptions::with_optional_password(pw)
        .with_max_rar50_dictionary_bytes(4 << 30)
        .with_rar3_vm_programs(true)
}

pub fn open(source: &Source, password: Option<&str>) -> Result<Box<dyn Archive>> {
    let pw = password.filter(|p| !p.is_empty());
    let read = |s: &Source| {
        rars::ArchiveReader::read_reader_with_options(s.raw()?, options(pw.map(str::as_bytes))).map_err(error)
    };
    let mut first = read(source)?;
    let mut warnings = vec![];
    let mut volumes = vec![];
    if first.is_volume()
        && let Some(path) = &source.path
    {
        // Opening part 3 of a set means opening the set.
        if first.is_first_volume() == Some(false)
            && let Some(p) = first_volume(path)
            && let Ok(a) = read(&Source::file(&p)?)
        {
            return open_set(a, &p, password, read);
        }
        return open_set(first, path, password, read);
    }
    if first.truncation().is_some() {
        warnings.push("The end of the archive is missing.".into());
    }
    let entries = first.members().map(|m| entry(&m)).collect::<Vec<_>>();
    let info = info(&mut first, password, warnings);
    volumes.push(first);
    Ok(Box::new(Rar { volumes, entries, info, password: password.map(Into::into) }))
}

/// `name.part3.rar` starts at `name.part1.rar`, `name.r01` at `name.rar`.
fn first_volume(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    if let Some(at) = lower.rfind(".part") {
        let digits = lower[at + 5..].bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let one = format!("{:0digits$}", 1);
            let p = path.with_file_name(format!("{}{one}{}", &name[..at + 5], &name[at + 5 + digits..]));
            return p.is_file().then_some(p);
        }
    }
    let p = path.with_extension("rar");
    p.is_file().then_some(p)
}

fn open_set(
    mut first: rars::Archive,
    path: &Path,
    password: Option<&str>,
    read: impl Fn(&Source) -> Result<rars::Archive>,
) -> Result<Box<dyn Archive>> {
    let mut warnings = vec![];
    let info_first = &mut first;
    let mut info = info(info_first, password, vec![]);
    let mut volumes = vec![];
    let mut next = first.has_next_volume().unwrap_or(true);
    let naming = first.clone();
    volumes.push(first);
    while next {
        let Some(p) = naming.volume_path(path, volumes.len()) else { break };
        if !p.is_file() {
            // Old sets don't mark their last part.
            if volumes.last().unwrap().has_next_volume() == Some(true) {
                warnings.push(format!(
                    "Part {} is missing: {}",
                    volumes.len() + 1,
                    p.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
            break;
        }
        let v = read(&Source::file(&p)?)?;
        next = v.has_next_volume().unwrap_or(true);
        volumes.push(v);
    }
    let members = match rars::volume_members(&volumes) {
        Ok(m) => m,
        Err(e) => {
            warnings.push(e.to_string());
            volumes[0].members().collect()
        }
    };
    info.format = format!("{}, {} parts", info.format, volumes.len());
    info.warnings.extend(warnings);
    let entries = members.iter().map(entry).collect();
    Ok(Box::new(Rar { volumes, entries, info, password: password.map(Into::into) }))
}

fn info(a: &mut rars::Archive, password: Option<&str>, warnings: Vec<String>) -> Info {
    let format = match a.family() {
        rars::ArchiveFamily::Rar13 => "RAR 1.3",
        rars::ArchiveFamily::Rar15To40 => "RAR 4",
        _ => "RAR 5",
    };
    let comment = a
        .comment(password.map(str::as_bytes))
        .ok()
        .flatten()
        .map(|c| String::from_utf8(c).unwrap_or_else(|e| platform::decode_oem(e.as_bytes())))
        .unwrap_or_default();
    Info {
        format: format.into(),
        solid: a.has_solid_flag(),
        names_encrypted: a.has_encrypted_headers(),
        comment: comment.trim_end_matches('\0').to_string(),
        editable: false,
        warnings,
    }
}

fn entry(m: &rars::ArchiveMember) -> Entry {
    let meta = &m.meta;
    let raw = &meta.name;
    let name = match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => platform::decode_oem(raw),
    };
    let t = m.times().ok().and_then(|t| t.modified);
    let dos = matches!(meta.attr_source(), rars::AttrSource::Dos);
    let unix_link = !dos && meta.file_attr & 0o170000 == 0o120000;
    let link = if let Some(r) = m.readable_redirection() {
        Some(Link::Symbolic(clean_name(&String::from_utf8_lossy(&r.target_name))))
    } else {
        (meta.is_redirection || unix_link).then(|| Link::Symbolic(String::new()))
    };
    Entry {
        path: clean_name(&name),
        dir: meta.is_directory,
        size: Some(meta.unpacked_size),
        packed: (!meta.is_directory).then_some(meta.packed_size),
        mtime: t.map_or(0, |t| platform::ticks_from_unix(t.unix_seconds(), t.nanoseconds())),
        attrs: if dos { meta.file_attr as u32 & 0x3f } else { 0 },
        crc: m.crc32().filter(|_| !meta.is_directory),
        encrypted: meta.is_encrypted,
        method: if meta.is_stored { "Store".into() } else { "RAR".into() },
        link,
    }
}

enum Msg {
    Begin(usize),
    Data(Vec<u8>),
    /// The library flushes a writer once, after the checksum was right.
    Done,
    Failed(usize, Error),
}

struct Pipe(SyncSender<Msg>);

impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.send(Msg::Data(b.to_vec())).map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.send(Msg::Done).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

impl Archive for Rar {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn set_password(&mut self, p: &str) {
        self.password = Some(p.into());
    }
    fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        let pw = self.password.clone().filter(|p| !p.is_empty());
        if pw.is_none() && self.entries.iter().zip(want).any(|(e, w)| *w && e.encrypted) {
            return Err(Error::Password);
        }
        // Entries with no data of their own never reach the library's writer.
        let mut left = want.to_vec();
        for (i, e) in self.entries.iter().enumerate() {
            if want[i] && (e.dir || e.link.is_some()) {
                sink.begin(i)?;
                sink.end(i, Ok(()))?;
                ctx.files_done.fetch_add(1, Relaxed);
                left[i] = false;
            }
        }
        let Some(last) = left.iter().rposition(|w| *w) else { return Ok(()) };

        // The library pushes data into writers it owns, so it runs on its own
        // thread and hands the data over.
        let stop = rars::ReadCancellation::new();
        let volumes = &self.volumes;
        let entries = &self.entries;
        let solid = self.info.solid;
        std::thread::scope(|scope| {
            let (tx, rx) = sync_channel::<Msg>(16);
            let (left, stop2) = (&left, &stop);
            let worker = scope.spawn(move || {
                let opt = options(pw.as_deref().map(str::as_bytes)).with_cancellation(stop2);
                let mut n = 0;
                if volumes.len() == 1 {
                    let tx2 = tx.clone();
                    let mut at = 0;
                    let seen = std::cell::Cell::new(0);
                    return volumes[0]
                        .extract_with_control_and_errors(
                            opt,
                            |m| {
                                let i = at;
                                at += 1;
                                seen.set(i);
                                if i > last {
                                    return Ok(rars::ExtractionDecision::Stop);
                                }
                                if left[i] {
                                    let _ = tx.send(Msg::Begin(i));
                                    return Ok(rars::ExtractionDecision::Extract(Box::new(Pipe(tx.clone()))));
                                }
                                if solid && !m.meta.is_directory {
                                    return Ok(rars::ExtractionDecision::Extract(Box::new(io::sink())));
                                }
                                Ok(rars::ExtractionDecision::Skip)
                            },
                            |_, e| {
                                let e = error(e.clone());
                                if matches!(e, Error::Password | Error::WrongPassword | Error::Cancelled) {
                                    return Ok(rars::ExtractionErrorAction::Abort);
                                }
                                if left[seen.get()] {
                                    let _ = tx2.send(Msg::Failed(seen.get(), e));
                                }
                                Ok(rars::ExtractionErrorAction::Continue)
                            },
                        )
                        .map(|_| ());
                }
                // Across parts, the callback comes for files and folders only.
                rars::extract_volumes_to_with_options(volumes, opt, |_| {
                    while entries.get(n).is_some_and(|e| e.link.is_some()) {
                        n += 1;
                    }
                    let i = n;
                    n += 1;
                    if left.get(i) == Some(&true) {
                        let _ = tx.send(Msg::Begin(i));
                        return Ok(Box::new(Pipe(tx.clone())));
                    }
                    Ok(Box::new(io::sink()))
                })
            });

            let mut open = None;
            let mut run = || -> Result<()> {
                for m in rx.iter() {
                    ctx.check()?;
                    match m {
                        Msg::Begin(i) => {
                            if let Some(i) = open.take() {
                                sink.end(i, Err(Error::Corrupt("the file couldn't be unpacked".into())))?;
                            }
                            ctx.name(&entries[i].path);
                            sink.begin(i)?;
                            open = Some(i);
                        }
                        Msg::Data(d) => {
                            ctx.add(d.len() as u64);
                            sink.data(&d)?;
                        }
                        Msg::Done => {
                            if let Some(i) = open.take() {
                                sink.end(i, Ok(()))?;
                                ctx.files_done.fetch_add(1, Relaxed);
                            }
                        }
                        Msg::Failed(i, e) => {
                            if open.take().is_none() {
                                sink.begin(i)?;
                            }
                            sink.end(i, Err(e))?;
                        }
                    }
                }
                Ok(())
            };
            let res = run();
            if res.is_err() {
                stop.cancel();
            }
            drop(rx);
            let lib = worker.join().unwrap_or_else(|_| {
                Err(rars::Error::InvalidHeader("the RAR library stopped unexpectedly"))
            });
            let res = res.and(lib.map_err(error));
            if let Some(i) = open {
                match &res {
                    Err(Error::Corrupt(s)) => {
                        let s = s.clone();
                        sink.end(i, Err(Error::Corrupt(s)))?;
                    }
                    _ => {
                        let _ = sink.end(i, Err(Error::Cancelled));
                    }
                }
            }
            res
        })
    }
}
