//! The few things that differ between Windows and the Linux machine the
//! engine tests run on.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 100 ns ticks between 1601 and 1970.
pub const UNIX_TICKS: u64 = 116_444_736_000_000_000;

pub fn ticks_from_unix(secs: i64, nanos: u32) -> u64 {
    let t = secs as i128 * 10_000_000 + nanos as i128 / 100 + UNIX_TICKS as i128;
    if t <= 0 || t > i64::MAX as i128 { 0 } else { t as u64 }
}

pub fn ticks_from_system(t: SystemTime) -> u64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => ticks_from_unix(d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => UNIX_TICKS.saturating_sub((e.duration().as_nanos() / 100) as u64),
    }
}

pub fn system_from_ticks(t: u64) -> SystemTime {
    if t >= UNIX_TICKS {
        let d = t - UNIX_TICKS;
        // Windows can't hold dates as late as an archive can claim.
        UNIX_EPOCH
            .checked_add(Duration::new(d / 10_000_000, (d % 10_000_000) as u32 * 100))
            .unwrap_or(UNIX_EPOCH)
    } else {
        let d = UNIX_TICKS - t;
        UNIX_EPOCH
            .checked_sub(Duration::new(d / 10_000_000, (d % 10_000_000) as u32 * 100))
            .unwrap_or(UNIX_EPOCH)
    }
}

/// Seconds since 1970 for a calendar date, no time zone applied.
pub fn unix_from_civil(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * ((mo as i64 + 9) % 12) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) * 86_400 + h as i64 * 3600 + mi as i64 * 60 + s as i64
}

/// Year, month, day, hour, minute, second for ticks, no time zone applied.
pub fn civil_from_ticks(t: u64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = (t / 10_000_000) as i64 - (UNIX_TICKS / 10_000_000) as i64;
    let days = secs.div_euclid(86_400);
    let r = secs.rem_euclid(86_400) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, r / 3600, r / 60 % 60, r % 60)
}

/// Ticks in UTC for a wall-clock time in this computer's time zone, which is
/// how ZIP, CAB and old RAR archives store dates.
pub fn ticks_from_local(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> u64 {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 {
        return 0;
    }
    local_to_utc(ticks_from_unix(unix_from_civil(y, mo, d, h, mi, s.min(59)), 0))
}

pub fn ticks_from_dos(date: u16, time: u16) -> u64 {
    if date == 0 {
        return 0;
    }
    ticks_from_local(
        1980 + (date >> 9) as i64,
        (date >> 5 & 15) as u32,
        (date & 31) as u32,
        (time >> 11) as u32,
        (time >> 5 & 63) as u32,
        (time & 31) as u32 * 2,
    )
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Time::*;

    pub fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }

    fn ft(t: u64) -> FILETIME {
        FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }
    }
    fn unft(f: FILETIME) -> u64 {
        (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
    }

    fn convert(
        t: u64,
        f: unsafe extern "system" fn(*const TIME_ZONE_INFORMATION, *const SYSTEMTIME, *mut SYSTEMTIME) -> i32,
    ) -> u64 {
        unsafe {
            let mut a: SYSTEMTIME = std::mem::zeroed();
            let mut b: SYSTEMTIME = std::mem::zeroed();
            let mut out = ft(0);
            if FileTimeToSystemTime(&ft(t), &mut a) != 0
                && f(std::ptr::null(), &a, &mut b) != 0
                && SystemTimeToFileTime(&b, &mut out) != 0
            {
                // Calendar fields lose what is below a millisecond.
                unft(out) + t % 10_000
            } else {
                t
            }
        }
    }

    pub fn local_to_utc(t: u64) -> u64 {
        convert(t, TzSpecificLocalTimeToSystemTime)
    }
    pub fn utc_to_local(t: u64) -> u64 {
        convert(t, SystemTimeToTzSpecificLocalTime)
    }

    /// Names in old ZIP files are in the DOS code page of the country they
    /// were made in, which is most likely this one's.
    pub fn decode_oem(b: &[u8]) -> String {
        unsafe {
            let n = MultiByteToWideChar(CP_OEMCP, 0, b.as_ptr(), b.len() as i32, std::ptr::null_mut(), 0);
            if n <= 0 {
                return String::from_utf8_lossy(b).into_owned();
            }
            let mut w = vec![0u16; n as usize];
            MultiByteToWideChar(CP_OEMCP, 0, b.as_ptr(), b.len() as i32, w.as_mut_ptr(), n);
            String::from_utf16_lossy(&w)
        }
    }

    pub fn set_attributes(p: &Path, attrs: u32) {
        // Read-only, hidden, system, archive, not content indexed.
        let a = attrs & (1 | 2 | 4 | 0x20 | 0x2000);
        if a != 0 {
            unsafe { SetFileAttributesW(wide(p).as_ptr(), a) };
        }
    }

    pub fn attributes(p: &Path) -> u32 {
        let a = unsafe { GetFileAttributesW(wide(p).as_ptr()) };
        if a == INVALID_FILE_ATTRIBUTES { 0 } else { a }
    }

    pub fn free_space(dir: &Path) -> Option<u64> {
        let mut dir = dir;
        while !dir.exists() {
            dir = dir.parent()?;
        }
        let mut free = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide(dir).as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }

    pub fn memory() -> u64 {
        use windows_sys::Win32::System::SystemInformation::*;
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.ullTotalPhys } else { 4 << 30 }
    }

    /// Puts `new` in place of `old`, keeping the old file's permissions.
    pub fn replace(new: &Path, old: &Path) -> std::io::Result<()> {
        if old.exists() {
            let ok = unsafe {
                ReplaceFileW(
                    wide(old).as_ptr(),
                    wide(new).as_ptr(),
                    std::ptr::null(),
                    REPLACEFILE_IGNORE_MERGE_ERRORS,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            if ok != 0 {
                return Ok(());
            }
            if !old.exists() || !new.exists() {
                return Err(std::io::Error::last_os_error());
            }
        }
        std::fs::rename(new, old)
    }

    /// The "downloaded from the internet" mark, if the file has one.
    pub fn read_mark(p: &Path) -> Option<Vec<u8>> {
        let mut s = p.as_os_str().to_owned();
        s.push(":Zone.Identifier");
        let v = std::fs::read(s).ok()?;
        (v.len() < 64 * 1024).then_some(v)
    }

    pub fn write_mark(p: &Path, mark: &[u8]) -> std::io::Result<()> {
        let mut s = p.as_os_str().to_owned();
        s.push(":Zone.Identifier");
        std::fs::write(s, mark)
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;
    pub fn local_to_utc(t: u64) -> u64 {
        t
    }
    pub fn utc_to_local(t: u64) -> u64 {
        t
    }
    pub fn decode_oem(b: &[u8]) -> String {
        b.iter().map(|&c| c as char).collect()
    }
    pub fn set_attributes(_: &Path, _: u32) {}
    pub fn attributes(p: &Path) -> u32 {
        if p.is_dir() { 0x10 } else { 0x20 }
    }
    pub fn memory() -> u64 {
        8 << 30
    }
    pub fn free_space(_: &Path) -> Option<u64> {
        None
    }
    pub fn replace(new: &Path, old: &Path) -> std::io::Result<()> {
        std::fs::rename(new, old)
    }
    pub fn read_mark(p: &Path) -> Option<Vec<u8>> {
        std::fs::read(format!("{}.mark", p.display())).ok()
    }
    pub fn write_mark(p: &Path, mark: &[u8]) -> std::io::Result<()> {
        std::fs::write(format!("{}.mark", p.display()), mark)
    }
}

pub use sys::*;
