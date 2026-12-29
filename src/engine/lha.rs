//! LZH, through the delharc library.

use super::single::finish;
use super::*;
use std::io::{BufReader, Read};

pub struct Lha {
    source: Source,
    entries: Vec<Entry>,
    info: Info,
}

fn start(source: &Source) -> Result<delharc::LhaDecodeReader<BufReader<source::Reader>>> {
    delharc::LhaDecodeReader::new(source.reader()?).map_err(|e| Error::Corrupt(e.to_string()))
}

pub fn open(source: &Source) -> Result<Box<dyn Archive>> {
    let mut r = start(source)?;
    let mut entries = vec![];
    let mut warnings = vec![];
    loop {
        let h = r.header();
        let path = h.parse_pathname_to_str();
        entries.push(Entry {
            path: clean_name(&path),
            dir: h.is_directory(),
            size: Some(h.original_size),
            packed: (!h.is_directory()).then_some(h.compressed_size),
            mtime: match h.parse_last_modified() {
                delharc::header::TimestampResult::Utc(t) => platform::ticks_from_unix(t.timestamp(), 0),
                delharc::header::TimestampResult::Naive(t) => {
                    platform::local_to_utc(platform::ticks_from_unix(t.and_utc().timestamp(), 0))
                }
                _ => 0,
            },
            method: String::from_utf8_lossy(&h.compression).trim_matches('-').to_string(),
            ..Default::default()
        });
        match r.next_file() {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                warnings.push(e.to_string());
                break;
            }
        }
    }
    let info = Info { format: "LZH".into(), warnings, ..Default::default() };
    Ok(Box::new(Lha { source: source.clone(), entries, info }))
}

impl Archive for Lha {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        let mut r = start(&self.source)?;
        for i in 0..self.entries.len() {
            ctx.check()?;
            if want[i] {
                ctx.name(&self.entries[i].path);
                sink.begin(i)?;
                let res = if self.entries[i].dir {
                    Ok(())
                } else if !r.is_decoder_supported() {
                    Err(Error::Unsupported(format!("compression method {}", self.entries[i].method)))
                } else {
                    pump(&mut (&mut r as &mut dyn Read), ctx, sink)
                        .and_then(|_| if r.crc_is_ok() { Ok(()) } else { Err(Error::Corrupt("a checksum doesn't match".into())) })
                };
                finish(sink, i, res)?;
                ctx.files_done.fetch_add(1, Relaxed);
            }
            if i + 1 < self.entries.len() {
                r.next_file().map_err(|e| Error::Corrupt(e.to_string()))?;
            }
        }
        Ok(())
    }
}
