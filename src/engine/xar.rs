//! XAR, the container of macOS packages (.pkg) and .xip files, and `pbzx`,
//! the wrapping of the files inside newer ones.

use super::tree::*;
use super::*;
use sha1::Digest;
use std::io::{Read, Seek, SeekFrom};

/// One element of an XML text.
#[derive(Default)]
struct Node {
    name: String,
    attrs: String,
    text: String,
    kids: Vec<Node>,
}

impl Node {
    fn kid(&self, name: &str) -> Option<&Node> {
        self.kids.iter().find(|k| k.name == name)
    }
    fn get(&self, name: &str) -> &str {
        self.kid(name).map_or("", |k| k.text.trim())
    }
    fn num(&self, name: &str) -> u64 {
        self.get(name).parse().unwrap_or(0)
    }
    fn attr(&self, name: &str) -> &str {
        let key = format!("{name}=\"");
        let at = self.attrs.find(&key).map(|i| i + key.len());
        at.and_then(|i| self.attrs[i..].split('"').next()).unwrap_or("")
    }
}

fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(e) = rest.find(';') else { break };
        match &rest[1..e] {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            n => {
                let c = n.strip_prefix("#x").map_or_else(|| n.strip_prefix('#').and_then(|d| d.parse().ok()), |h| u32::from_str_radix(h, 16).ok());
                out.extend(c.and_then(char::from_u32));
            }
        }
        rest = &rest[e + 1..];
    }
    out + rest
}

/// As much of XML as this table needs.
fn parse(s: &str) -> Result<Node> {
    let mut stack = vec![Node::default()];
    for piece in s.split('<').skip(1) {
        let (tag, text) = piece.split_once('>').unwrap_or((piece, ""));
        if tag.starts_with(['?', '!']) {
            continue;
        }
        if tag.starts_with('/') {
            let Some(n) = stack.pop().filter(|_| !stack.is_empty()) else { return bad("its table is unreadable") };
            stack.last_mut().unwrap().kids.push(n);
            continue;
        }
        let closed = tag.ends_with('/');
        let (name, attrs) = tag.trim_end_matches('/').split_once(char::is_whitespace).unwrap_or((tag.trim_end_matches('/'), ""));
        let n = Node { name: name.into(), attrs: attrs.into(), text: plain(text), kids: vec![] };
        if closed {
            stack.last_mut().unwrap().kids.push(n);
        } else if stack.len() > 512 {
            return bad("its folders are nested too deeply");
        } else {
            stack.push(n);
        }
    }
    // Close what the text left open.
    while stack.len() > 1 {
        let n = stack.pop().unwrap();
        stack.last_mut().unwrap().kids.push(n);
    }
    Ok(stack.pop().unwrap())
}

struct Item {
    at: u64,
    packed: u64,
    style: String,
    sum: String,
}

struct Xar {
    r: source::Reader,
    at: Vec<Option<Item>>,
}

fn time(s: &str) -> u64 {
    let n: Vec<u32> = s.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect();
    match n[..] {
        [y, mo, d, h, mi, s, ..] if (1..=12).contains(&mo) => platform::ticks_from_unix(platform::unix_from_civil(y as i64, mo, d, h, mi, s), 0),
        _ => 0,
    }
}

pub fn open(s: &Source) -> Result<Volume> {
    let mut r = s.raw()?;
    let h = load(&mut r, 0, 28)?;
    let (head, packed, size) = (h.be16(4) as u64, h.be64(8), h.be64(16));
    if size > TABLE {
        return bad("its table is far too long");
    }
    let toc = inflate(&load(&mut r, head, packed)?, size as usize, true)?;
    let toc = parse(&String::from_utf8_lossy(&toc))?;
    let Some(toc) = toc.kid("xar").and_then(|x| x.kid("toc")) else { return bad("its table is missing") };
    let heap = head + packed;
    let (mut entries, mut at) = (vec![], vec![]);
    let mut stack: Vec<(&Node, String)> = toc.kids.iter().rev().filter(|k| k.name == "file").map(|k| (k, String::new())).collect();
    while let Some((n, prefix)) = stack.pop() {
        let name = n.kid("name").map_or(String::new(), |k| {
            if k.attr("enctype") == "base64" { String::from_utf8_lossy(&dmg::base64(&k.text)).into_owned() } else { k.text.trim().to_string() }
        });
        let path = clean_name(&format!("{prefix}{}", name.replace('/', ":")));
        let kind = n.get("type");
        let dir = kind == "directory";
        stack.extend(n.kids.iter().rev().filter(|k| k.name == "file").map(|k| (k, format!("{path}/"))));
        let d = n.kid("data");
        let link = (kind == "symlink").then(|| Link::Symbolic(n.get("link").to_string()));
        let item = d.filter(|_| !dir && link.is_none()).map(|d| Item {
            at: heap.saturating_add(d.num("offset")),
            packed: d.num("length"),
            style: d.kid("encoding").map_or("", |e| e.attr("style")).trim_start_matches("application/").to_string(),
            sum: format!("{} {}", d.kid("extracted-checksum").map_or("", |e| e.attr("style")).to_ascii_lowercase(), d.get("extracted-checksum").to_ascii_lowercase()),
        });
        entries.push(Entry {
            path,
            dir,
            size: Some(if dir || link.is_some() { 0 } else { d.map_or(0, |d| d.num("size")) }),
            packed: item.as_ref().map(|i| i.packed),
            mtime: time(n.get("mtime")),
            method: match item.as_ref().map(|i| i.style.as_str()) {
                Some("x-gzip") => "Deflate",
                Some("x-bzip2") => "BZIP2",
                Some("x-xz") => "XZ",
                Some("x-lzma") => "LZMA",
                _ => "Store",
            }
            .into(),
            link,
            ..Default::default()
        });
        at.push(item);
    }
    Ok(Volume::new("XAR", entries, Xar { r, at }))
}

impl Files for Xar {
    fn file(&mut self, i: usize, out: Out) -> Result<()> {
        let Some(it) = &self.at[i] else { return Ok(()) };
        let mut r = io::BufReader::with_capacity(1 << 17, source::Slice::new(&mut self.r, it.at, it.packed));
        r.seek(SeekFrom::Start(0))?;
        let mut d: Box<dyn Read> = match it.style.as_str() {
            "" | "octet-stream" => Box::new(r),
            "x-gzip" => Box::new(flate2::bufread::ZlibDecoder::new(r)),
            "x-bzip2" => Box::new(bzip2::bufread::MultiBzDecoder::new(r)),
            "x-xz" => Box::new(lzma_rust2::XzReader::new_mem_limit(r, true, 2 << 20)),
            "x-lzma" => {
                // Either of the two goes by this name.
                let mut head = [0u8; 6];
                let n = r.read(&mut head)?;
                r.seek(SeekFrom::Start(0))?;
                if head[..n] == *b"\xFD7zXZ\0" { Box::new(lzma_rust2::XzReader::new_mem_limit(r, true, 2 << 20)) } else { Box::new(lzma_rust2::LzmaReader::new_mem_limit(r, 2 << 20, None)?) }
            }
            m => return Err(Error::Unsupported(format!("compression method {m}"))),
        };
        let (mut a, mut b) = (sha1::Sha1::new(), sha2::Sha256::new());
        let (name, want) = it.sum.split_once(' ').unwrap_or_default();
        drain(&mut *d, u64::MAX, &mut |d| {
            match name {
                "sha1" => a.update(d),
                "sha256" => b.update(d),
                _ => {}
            }
            out(d)
        })?;
        let hex = |v: &[u8]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let got = match name {
            "sha1" => hex(&a.finalize()),
            "sha256" => hex(&b.finalize()),
            _ => return Ok(()),
        };
        if got != want && !want.is_empty() { bad("a checksum doesn't match") } else { Ok(()) }
    }
}

/// Pieces of up to 16 MB, each packed as XZ unless that didn't help.
pub struct Pbzx<R> {
    r: R,
    d: Vec<u8>,
    at: usize,
}

impl<R: Read> Pbzx<R> {
    pub fn new(mut r: R) -> io::Result<Self> {
        let mut h = [0u8; 12];
        r.read_exact(&mut h)?;
        Ok(Pbzx { r, d: vec![], at: 0 })
    }
}

impl<R: Read> Read for Pbzx<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.d.len() {
            let mut h = [0u8; 16];
            let n = self.r.read(&mut h[..1])?;
            if n == 0 {
                return Ok(0);
            }
            self.r.read_exact(&mut h[1..])?;
            let (size, packed) = (h.be64(0), h.be64(8));
            if size > 1 << 30 || packed > 1 << 30 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut d = vec![];
            (&mut self.r).take(packed).read_to_end(&mut d)?;
            if d.len() as u64 != packed {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.at = 0;
            self.d = if packed < size || d.starts_with(b"\xFD7zXZ\0") && packed != size {
                let mut v = vec![];
                lzma_rust2::XzReader::new_mem_limit(&d[..], true, 2 << 20).take(size).read_to_end(&mut v)?;
                v
            } else {
                d
            };
        }
        let n = buf.len().min(self.d.len() - self.at);
        buf[..n].copy_from_slice(&self.d[self.at..][..n]);
        self.at += n;
        Ok(n)
    }
}
