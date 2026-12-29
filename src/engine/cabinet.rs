//! Windows CAB files. The container is read here; LZX comes from the lzxd
//! library and MSZIP from flate2.

use super::single::finish;
use super::*;
use std::io::{BufReader, Read, Seek, SeekFrom};

struct Folder {
    first_block: u64,
    blocks: u16,
    method: u16,
}

pub struct Cab {
    source: Source,
    reserve: usize,
    folders: Vec<Folder>,
    entries: Vec<Entry>,
    /// Folder and offset in its unpacked data, per entry.
    at: Vec<(usize, u64)>,
    info: Info,
}

fn text0(r: &mut impl Read) -> Result<Vec<u8>> {
    let mut v = vec![];
    let mut b = [0u8];
    loop {
        r.read_exact(&mut b)?;
        if b[0] == 0 {
            return Ok(v);
        }
        v.push(b[0]);
        if v.len() > 1024 {
            return Err(Error::Corrupt("a file name is too long".into()));
        }
    }
}

pub fn open(source: &Source) -> Result<Box<dyn Archive>> {
    let mut r = source.reader()?;
    let mut h = [0u8; 36];
    r.read_exact(&mut h)?;
    let w = |o: usize| u16::from_le_bytes([h[o], h[o + 1]]);
    let files_at = u32::from_le_bytes(h[16..20].try_into().unwrap()) as u64;
    let (n_folders, n_files, flags) = (w(26), w(28), w(30));
    let (mut res_folder, mut reserve) = (0usize, 0usize);
    if flags & 4 != 0 {
        let mut b = [0u8; 4];
        r.read_exact(&mut b)?;
        res_folder = b[2] as usize;
        reserve = b[3] as usize;
        r.seek_relative(u16::from_le_bytes([b[0], b[1]]) as i64)?;
    }
    let mut warnings = vec![];
    for bit in [1, 2] {
        if flags & bit != 0 {
            text0(&mut r)?;
            text0(&mut r)?;
            warnings.push("This CAB is one part of a set. Files that span parts can't be unpacked.".to_string());
        }
    }
    warnings.dedup();
    let mut folders = vec![];
    for _ in 0..n_folders {
        let mut b = [0u8; 8];
        r.read_exact(&mut b)?;
        r.seek_relative(res_folder as i64)?;
        folders.push(Folder {
            first_block: u32::from_le_bytes(b[..4].try_into().unwrap()) as u64,
            blocks: u16::from_le_bytes([b[4], b[5]]),
            method: u16::from_le_bytes([b[6], b[7]]),
        });
    }
    r.seek(SeekFrom::Start(files_at))?;
    let (mut entries, mut at) = (vec![], vec![]);
    for _ in 0..n_files {
        let mut b = [0u8; 16];
        r.read_exact(&mut b)?;
        let name = text0(&mut r)?;
        let w = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let d = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
        let folder = match w(8) {
            0xFFFD | 0xFFFF => 0,
            0xFFFE => folders.len().saturating_sub(1),
            n => n as usize,
        };
        let Some(f) = folders.get(folder) else {
            return Err(Error::Corrupt("a file points outside the archive".into()));
        };
        let attrs = w(14) as u32;
        let name = if attrs & 0x80 != 0 { String::from_utf8_lossy(&name).into_owned() } else { tarball::text(&name) };
        entries.push(Entry {
            path: clean_name(&name),
            size: Some(d(0)),
            mtime: platform::ticks_from_dos(w(10), w(12)),
            attrs: attrs & 0x27,
            method: match f.method & 15 {
                0 => "Store".into(),
                1 => "MSZIP".into(),
                2 => "Quantum".into(),
                3 => format!("LZX:{}", f.method >> 8),
                n => format!("Method {n}"),
            },
            ..Default::default()
        });
        at.push((folder, d(4)));
    }
    let info = Info { format: "CAB".into(), solid: true, warnings, ..Default::default() };
    Ok(Box::new(Cab { source: source.clone(), reserve, folders, entries, at, info }))
}

/// Unpacks a folder's blocks one after the other.
struct Blocks {
    r: BufReader<source::Reader>,
    reserve: usize,
    left: u16,
    method: u16,
    lzx: Option<lzxd::Lzxd>,
    out: Vec<u8>,
}

impl Blocks {
    fn new(source: &Source, f: &Folder, reserve: usize) -> Result<Blocks> {
        let mut r = source.reader()?;
        r.seek(SeekFrom::Start(f.first_block))?;
        let lzx = match f.method & 15 {
            0 | 1 => None,
            3 => {
                use lzxd::WindowSize as W;
                Some(lzxd::Lzxd::new(match f.method >> 8 {
                    15 => W::KB32,
                    16 => W::KB64,
                    17 => W::KB128,
                    18 => W::KB256,
                    19 => W::KB512,
                    20 => W::MB1,
                    21 => W::MB2,
                    _ => return Err(Error::Corrupt("the window size is wrong".into())),
                }))
            }
            _ => return Err(Error::Unsupported("the Quantum compression method".into())),
        };
        Ok(Blocks { r, reserve, left: f.blocks, method: f.method & 15, lzx, out: vec![] })
    }

    /// Unpacks the next block into `out`.
    fn next(&mut self) -> Result<()> {
        if self.left == 0 {
            return Err(Error::Corrupt("the archive is cut off".into()));
        }
        self.left -= 1;
        let mut h = [0u8; 8];
        self.r.read_exact(&mut h)?;
        let mut extra = vec![0u8; self.reserve];
        self.r.read_exact(&mut extra)?;
        let packed = u16::from_le_bytes([h[4], h[5]]) as usize;
        let size = u16::from_le_bytes([h[6], h[7]]) as usize;
        let mut data = vec![0u8; packed];
        self.r.read_exact(&mut data)?;
        let sum = u32::from_le_bytes(h[..4].try_into().unwrap());
        if sum != 0 && self.reserve == 0 && checksum(&h[4..8], checksum(&data, 0)) != sum {
            return Err(Error::Corrupt("a checksum doesn't match".into()));
        }
        match self.method {
            0 => self.out = data,
            1 => {
                if !data.starts_with(b"CK") {
                    return Err(Error::Corrupt("a block is unreadable".into()));
                }
                // Each block may refer back to the one before it.
                let mut d = flate2::Decompress::new(false);
                if !self.out.is_empty() {
                    d.set_dictionary(&self.out).map_err(|e| Error::Corrupt(e.to_string()))?;
                }
                let mut out = Vec::with_capacity(size + 1);
                d.decompress_vec(&data[2..], &mut out, flate2::FlushDecompress::Finish)
                    .map_err(|e| Error::Corrupt(e.to_string()))?;
                self.out = out;
            }
            _ => {
                let out = self.lzx.as_mut().unwrap().decompress_next(&data, size);
                self.out = out.map_err(|e| Error::Corrupt(e.to_string()))?.to_vec();
            }
        }
        if self.out.len() != size {
            return Err(Error::Corrupt("a block has the wrong size".into()));
        }
        Ok(())
    }
}

fn checksum(d: &[u8], seed: u32) -> u32 {
    let mut c = d.chunks_exact(4);
    let mut s = c.by_ref().fold(seed, |s, w| s ^ u32::from_le_bytes(w.try_into().unwrap()));
    let r = c.remainder();
    if !r.is_empty() {
        s ^= r.iter().fold(0u32, |a, &b| a << 8 | b as u32);
    }
    s
}

impl Archive for Cab {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        plan(&self.entries, want, ctx);
        let mut order: Vec<usize> = (0..self.entries.len()).filter(|&i| want[i]).collect();
        order.sort_by_key(|&i| self.at[i]);
        // The folder being unpacked, and where its current block starts.
        let mut open: Option<(usize, Blocks, u64)> = None;
        for i in order {
            ctx.check()?;
            let (folder, start) = self.at[i];
            let size = self.entries[i].size.unwrap_or(0);
            ctx.name(&self.entries[i].path);
            sink.begin(i)?;
            let res = (|| {
                if size == 0 {
                    return Ok(());
                }
                let reuse = matches!(&open, Some((f, _, base)) if *f == folder && *base <= start);
                if !reuse {
                    let mut b = Blocks::new(&self.source, &self.folders[folder], self.reserve)?;
                    b.next()?;
                    open = Some((folder, b, 0));
                }
                let (_, b, base) = open.as_mut().unwrap();
                let mut pos = start;
                while pos < start + size {
                    ctx.check()?;
                    while pos >= *base + b.out.len() as u64 {
                        *base += b.out.len() as u64;
                        b.next()?;
                    }
                    let from = (pos - *base) as usize;
                    let to = b.out.len().min((start + size - *base) as usize);
                    ctx.add((to - from) as u64);
                    sink.data(&b.out[from..to])?;
                    pos = *base + to as u64;
                }
                Ok(())
            })();
            if res.is_err() {
                open = None;
            }
            finish(sink, i, res)?;
            ctx.files_done.fetch_add(1, Relaxed);
        }
        Ok(())
    }
}
