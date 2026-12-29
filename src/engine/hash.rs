//! Checksums of files on disk.

use super::*;
use sha1::Digest;
use std::io::Read;

pub struct Hashes {
    pub crc32: String,
    pub sha1: String,
    pub sha256: String,
    pub size: u64,
}

pub fn file(path: &Path, ctx: &Ctx) -> Result<Hashes> {
    let mut f = source::open_shared(path)?;
    let mut crc = crc32fast::Hasher::new();
    let mut s1 = sha1::Sha1::new();
    let mut s2 = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0;
    loop {
        ctx.check()?;
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let d = &buf[..n];
        crc.update(d);
        s1.update(d);
        s2.update(d);
        size += n as u64;
        ctx.add(n as u64);
    }
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok(Hashes {
        crc32: format!("{:08X}", crc.finalize()),
        sha1: hex(&s1.finalize()),
        sha256: hex(&s2.finalize()),
        size,
    })
}
