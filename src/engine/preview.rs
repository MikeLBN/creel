//! Reads single entries into memory, for previews and archives in archives.

use super::*;

struct Take {
    data: Vec<u8>,
    max: usize,
    full: bool,
    failed: Option<Error>,
}

impl Sink for Take {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, d: &[u8]) -> Result<()> {
        let room = self.max - self.data.len();
        self.data.extend_from_slice(&d[..d.len().min(room)]);
        if d.len() > room {
            // Enough was read; this ends the run early.
            self.full = true;
            return Err(Error::Cancelled);
        }
        Ok(())
    }
    fn end(&mut self, _: usize, res: Result<()>) -> Result<()> {
        if let Err(e) = res {
            self.failed = Some(e);
        }
        Ok(())
    }
}

/// The first `max` bytes of the wanted entry, and whether that was all of it.
pub fn read_start(a: &mut dyn Archive, index: usize, max: usize, ctx: &Ctx) -> Result<(Vec<u8>, bool)> {
    let mut want = vec![false; a.entries().len()];
    want[index] = true;
    let mut t = Take { data: vec![], max, full: false, failed: None };
    match a.read(&want, ctx, &mut t) {
        Err(Error::Cancelled) if t.full => return Ok((t.data, false)),
        r => r?,
    }
    match t.failed {
        // Part of a damaged file is still worth showing.
        Some(e) if t.data.is_empty() => Err(e),
        _ => Ok((t.data, true)),
    }
}

/// The whole entry marked in `want`, refusing more than `max` bytes.
pub fn read_small(a: &mut dyn Archive, want: &[bool], max: usize, ctx: &Ctx) -> Result<Vec<u8>> {
    let mut t = Take { data: vec![], max, full: false, failed: None };
    let r = a.read(want, ctx, &mut t);
    if t.full {
        return Err(Error::Other("It's too big to open from inside another archive. Extract it first.".into()));
    }
    r?;
    match t.failed {
        Some(e) => Err(e),
        None => Ok(t.data),
    }
}
