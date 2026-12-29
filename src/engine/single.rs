//! Formats that compress one stream: GZIP, XZ and so on. What is inside may
//! be a plain file or a TAR.

use super::source::ReadSeek;
use super::*;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Codec {
    Store,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
    Lzma,
    Lzip,
    Lz4,
    Brotli,
    Compress,
    Pbzx,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::Store => "Store",
            Codec::Gzip => "GZIP",
            Codec::Bzip2 => "BZIP2",
            Codec::Xz => "XZ",
            Codec::Zstd => "Zstandard",
            Codec::Lzma => "LZMA",
            Codec::Lzip => "LZIP",
            Codec::Lz4 => "LZ4",
            Codec::Brotli => "Brotli",
            Codec::Compress => "Compress",
            Codec::Pbzx => "pbzx",
        }
    }

    /// A reader of the unpacked data.
    pub fn decode(self, r: Box<dyn ReadSeek>) -> Result<Box<dyn Read + Send>> {
        const MEM_KB: u32 = 2 * 1024 * 1024;
        let r = BufReader::with_capacity(256 * 1024, r);
        Ok(match self {
            Codec::Store => Box::new(r),
            Codec::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(r)),
            Codec::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(r)),
            Codec::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(r, true, MEM_KB)),
            Codec::Lzip => Box::new(lzma_rust2::LzipReader::new(r)),
            Codec::Lzma => Box::new(lzma_rust2::LzmaReader::new_mem_limit(r, MEM_KB, None)?),
            Codec::Lz4 => Box::new(lz4_flex::frame::FrameDecoder::new(r)),
            Codec::Brotli => Box::new(brotli::Decompressor::new(r, 64 * 1024)),
            Codec::Zstd => Box::new(Zstd { state: ZState::Between(r) }),
            Codec::Compress => Box::new(Lzw::new(r)?),
            Codec::Pbzx => Box::new(xar::Pbzx::new(r)?),
        })
    }
}

/// Zstandard files may hold several frames, and frames to skip.
struct Zstd<R: Read> {
    state: ZState<R>,
}

/// A reader with a few bytes put back in front.
struct Unread<R> {
    back: [u8; 4],
    left: usize,
    r: R,
}

impl<R: Read> Read for Unread<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return self.r.read(buf);
        }
        let n = (&self.back[4 - self.left..]).read(buf)?;
        self.left -= n;
        Ok(n)
    }
}

enum ZState<R: Read> {
    Between(R),
    Frame(Box<ruzstd::decoding::StreamingDecoder<Unread<R>, ruzstd::decoding::FrameDecoder>>),
    End,
}

impl<R: BufRead> Read for Zstd<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let bad = |s: String| io::Error::new(io::ErrorKind::InvalidData, s);
        loop {
            match std::mem::replace(&mut self.state, ZState::End) {
                ZState::End => return Ok(0),
                ZState::Frame(mut d) => {
                    let n = d.read(buf).map_err(|e| bad(e.to_string()))?;
                    if n > 0 {
                        self.state = ZState::Frame(d);
                        return Ok(n);
                    }
                    let sums = (d.decoder.get_checksum_from_data(), d.decoder.get_calculated_checksum());
                    if let (Some(a), Some(b)) = sums
                        && a != b
                    {
                        return Err(bad("a checksum doesn't match".into()));
                    }
                    self.state = ZState::Between(d.into_inner().r);
                }
                ZState::Between(mut r) => {
                    if r.fill_buf()?.is_empty() {
                        return Ok(0);
                    }
                    let mut back = [0u8; 4];
                    r.read_exact(&mut back)?;
                    if back[1..] == [0x2A, 0x4D, 0x18] && back[0] & 0xF0 == 0x50 {
                        let mut n = [0u8; 4];
                        r.read_exact(&mut n)?;
                        io::copy(&mut r.by_ref().take(u32::from_le_bytes(n) as u64), &mut io::sink())?;
                        self.state = ZState::Between(r);
                        continue;
                    }
                    let d = ruzstd::decoding::StreamingDecoder::new_with_max_window_size(
                        Unread { back, left: 4, r },
                        2 << 30,
                    )
                    .map_err(|e| bad(e.to_string()))?;
                    self.state = ZState::Frame(Box::new(d));
                }
            }
        }
    }
}

/// The LZW method of the old Unix `compress`, `.Z` files.
struct Lzw<R> {
    r: R,
    max_bits: u32,
    block: bool,
    bits: u32,
    acc: u64,
    have: u32,
    /// Codes come in groups of eight, padded when the width changes.
    group: u32,
    prefix: Vec<u16>,
    suffix: Vec<u8>,
    prev: Option<u16>,
    first: u8,
    out: Vec<u8>,
    pos: usize,
    done: bool,
}

impl<R: Read> Lzw<R> {
    fn new(mut r: R) -> io::Result<Self> {
        let mut h = [0u8; 3];
        r.read_exact(&mut h)?;
        let max_bits = (h[2] & 31) as u32;
        if !(9..=16).contains(&max_bits) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let block = h[2] & 0x80 != 0;
        let n = 256 + usize::from(block);
        Ok(Lzw {
            r,
            max_bits,
            block,
            bits: 9,
            acc: 0,
            have: 0,
            group: 0,
            prefix: vec![0; n],
            suffix: (0..n).map(|i| i as u8).collect(),
            prev: None,
            first: 0,
            out: vec![],
            pos: 0,
            done: false,
        })
    }

    fn code(&mut self) -> io::Result<Option<u16>> {
        while self.have < self.bits {
            let mut b = [0u8];
            if self.r.read(&mut b)? == 0 {
                return Ok(None);
            }
            self.acc |= (b[0] as u64) << self.have;
            self.have += 8;
        }
        let c = (self.acc & ((1 << self.bits) - 1)) as u16;
        self.acc >>= self.bits;
        self.have -= self.bits;
        self.group = (self.group + 1) % 8;
        Ok(Some(c))
    }

    fn realign(&mut self) -> io::Result<()> {
        while self.group != 0 {
            if self.code()?.is_none() {
                break;
            }
        }
        self.acc = 0;
        self.have = 0;
        self.group = 0;
        Ok(())
    }

    fn step(&mut self) -> io::Result<()> {
        let Some(c) = self.code()? else {
            self.done = true;
            return Ok(());
        };
        if self.block && c == 256 {
            self.realign()?;
            self.prefix.truncate(257);
            self.suffix.truncate(257);
            self.bits = 9;
            self.prev = None;
            return Ok(());
        }
        let next = self.prefix.len();
        let start = self.out.len();
        let mut k = c as usize;
        match self.prev {
            None if k > 255 => return Err(io::ErrorKind::InvalidData.into()),
            Some(_) if k > next || (k == next && next >= 1 << self.max_bits) => {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Some(p) if k == next => {
                self.out.push(self.first);
                k = p as usize;
            }
            _ => {}
        }
        while k > 255 {
            self.out.push(self.suffix[k]);
            k = self.prefix[k] as usize;
        }
        self.out.push(k as u8);
        self.out[start..].reverse();
        self.first = k as u8;
        if let Some(p) = self.prev
            && next < 1 << self.max_bits
        {
            self.prefix.push(p);
            self.suffix.push(self.first);
        }
        self.prev = Some(c);
        if self.prefix.len() >= 1 << self.bits && self.bits < self.max_bits {
            self.realign()?;
            self.bits += 1;
        }
        Ok(())
    }
}

impl<R: Read> Read for Lzw<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos == self.out.len() {
            self.out.clear();
            self.pos = 0;
            while !self.done && self.out.len() < 32 * 1024 {
                self.step()?;
            }
        }
        let n = buf.len().min(self.out.len() - self.pos);
        buf[..n].copy_from_slice(&self.out[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

pub struct Single {
    source: Source,
    codec: Codec,
    entries: Vec<Entry>,
    info: Info,
}

pub fn open(source: &Source, codec: Codec, ctx: &Ctx) -> Result<Box<dyn Archive>> {
    // Read far enough to see whether a TAR or CPIO is inside.
    let mut head = vec![];
    let peek = codec.decode(source.raw()?).and_then(|d| Ok(d.take(1024).read_to_end(&mut head)?));
    if head.is_empty()
        && let Err(e) = peek
    {
        return Err(match (codec, e) {
            (Codec::Lzma | Codec::Brotli, Error::Corrupt(_)) => Error::NotArchive,
            (_, e) => e,
        });
    }
    if tarball::looks_like_tar(&head) {
        return tarball::open(source, codec, ctx);
    }
    if simple::looks_like_cpio(&head) {
        return simple::open_cpio(source, codec, 0, ctx, &format!("CPIO in {}", codec.name()));
    }

    let packed = source.len()?;
    let inner = source.inner_name();
    let stem = match inner.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s.to_string(),
        _ => format!("{inner}.out"),
    };
    let mut e = Entry { path: clean_name(&stem), packed: Some(packed), method: codec.name().into(), ..Default::default() };
    if let Some(p) = &source.path {
        e.mtime = p.metadata().and_then(|m| m.modified()).map(platform::ticks_from_system).unwrap_or(0);
    }
    if codec == Codec::Gzip {
        let h = source.head(10)?;
        if h.len() == 10 {
            let t = u32::from_le_bytes(h[4..8].try_into().unwrap());
            if t != 0 {
                e.mtime = platform::ticks_from_unix(t as i64, 0);
            }
        }
        // The last four bytes hold the size, as long as it's below 4 GB.
        if packed > 18 {
            let mut r = source.raw()?;
            r.seek(SeekFrom::End(-4))?;
            let mut b = [0u8; 4];
            r.read_exact(&mut b)?;
            let n = u32::from_le_bytes(b) as u64;
            if n >= packed / 1032 && packed < 1 << 31 {
                e.size = Some(n);
            }
        }
    }
    if codec == Codec::Xz {
        e.size = lzma_rust2::xz_uncompressed_size(source.reader()?).ok();
    }
    let info = Info { format: codec.name().into(), ..Default::default() };
    Ok(Box::new(Single { source: source.clone(), codec, entries: vec![e], info }))
}

impl Archive for Single {
    fn info(&self) -> &Info {
        &self.info
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn read(&mut self, want: &[bool], ctx: &Ctx, sink: &mut dyn Sink) -> Result<()> {
        if !want[0] {
            return Ok(());
        }
        plan(&self.entries, want, ctx);
        ctx.name(&self.entries[0].path);
        sink.begin(0)?;
        let res = self.codec.decode(self.source.raw()?).and_then(|mut d| pump(&mut d, ctx, sink));
        finish(sink, 0, res)?;
        ctx.files_done.fetch_add(1, Relaxed);
        Ok(())
    }
}

/// Hands an entry's outcome to the sink; what isn't damage ends the run.
pub fn finish(sink: &mut dyn Sink, i: usize, res: Result<()>) -> Result<()> {
    match res {
        Err(e @ (Error::Cancelled | Error::Io(_) | Error::Other(_) | Error::Password | Error::WrongPassword)) => {
            let _ = sink.end(i, Err(Error::Cancelled));
            Err(e)
        }
        r => sink.end(i, r),
    }
}
