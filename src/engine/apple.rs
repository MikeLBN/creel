//! What Apple's two file systems have in common: files that macOS keeps
//! compressed, with the packed data in an attribute or the resource fork.

use super::tree::*;
use super::*;

/// Where data lies on the disk, in bytes. A piece at 0 is a hole.
pub type Pieces = Vec<(u64, u64)>;

/// `n` bytes from `at` of a file that lies in pieces.
pub fn range(r: &mut source::Reader, pieces: &[(u64, u64)], mut at: u64, n: u64) -> Result<Vec<u8>> {
    let mut v = vec![];
    for &(p, len) in pieces {
        if at >= len {
            at -= len;
            continue;
        }
        let k = (len - at).min(n - v.len() as u64);
        if k > TABLE {
            return bad("a table is far too long");
        }
        if p == 0 {
            v.resize(v.len() + k as usize, 0);
        } else {
            v.extend(load(r, p.saturating_add(at), k)?);
        }
        at = 0;
        if v.len() as u64 == n {
            break;
        }
    }
    if v.len() as u64 != n { bad("the end of the file is missing") } else { Ok(v) }
}

/// The size a file has once unpacked, out of its `com.apple.decmpfs`.
pub fn size(h: &[u8]) -> Option<u64> {
    h.is(0, b"fpmc").then(|| h.le64(8))
}

const BLOCK: u64 = 64 << 10;

fn block(kind: u64, d: &[u8], most: usize) -> Result<Vec<u8>> {
    let apple = |d: &[u8]| -> Result<Vec<u8>> {
        let mut v = vec![];
        lzfse_rust::decode_bytes(d, &mut v).map_err(|e| Error::Corrupt(e.to_string()))?;
        Ok(v)
    };
    let v = match (kind, d.first()) {
        (3 | 4, Some(b)) if b & 15 == 15 => d[1..].to_vec(),
        (7 | 8, Some(6)) => d[1..].to_vec(),
        (11 | 12, Some(b)) if *b != b'b' => d[1..].to_vec(),
        (3 | 4, _) => inflate(d, most, true)?,
        (7 | 8, _) => {
            // The same as in LZFSE, without the lines around it.
            let head = [b"bvxn", &(most as u32).to_le_bytes()[..], &(d.len() as u32).to_le_bytes()].concat();
            apple(&[&head, d, b"bvx$"].concat())?
        }
        _ => apple(d)?,
    };
    if v.len() != most { bad("a piece has the wrong size") } else { Ok(v) }
}

/// Unpacks a file. `fork` reads from its resource fork.
pub fn unsqueeze(h: &[u8], fork: &mut dyn FnMut(u64, u64) -> Result<Vec<u8>>, out: Out) -> Result<()> {
    let (kind, len) = (h.le32(4), h.le64(8));
    let count = len.div_ceil(BLOCK);
    let most = |i: u64| (len - i * BLOCK).min(BLOCK) as usize;
    match kind {
        1 | 9 => out(h.cut(16, len as usize)),
        3 | 7 | 11 if len <= BLOCK => out(&block(kind, h.cut(16, h.len()), len as usize)?),
        4 => {
            let base = fork(0, 4)?.be32(0) + 4;
            let n = fork(base, 4)?.le32(0);
            if n != count {
                return bad("a table is broken");
            }
            let t = fork(base + 4, n * 8)?;
            for (i, e) in t.chunks_exact(8).enumerate() {
                out(&block(kind, &fork(base + e.le32(0), e.le32(4).min(BLOCK * 2))?, most(i as u64))?)?;
            }
            Ok(())
        }
        8 | 12 => {
            let t = fork(0, (count + 1).saturating_mul(4))?;
            for i in 0..count {
                let (a, b) = (t.le32(i as usize * 4), t.le32(i as usize * 4 + 4));
                out(&block(kind, &fork(a, b.saturating_sub(a).min(BLOCK * 2))?, most(i))?)?;
            }
            Ok(())
        }
        k => Err(Error::Unsupported(format!("files compressed by macOS in way {k}"))),
    }
}
