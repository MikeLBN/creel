//! Updates from the project's GitHub releases. The download is compared with
//! the checksum GitHub publishes before it takes this program's place.

use super::app::App;
use super::controls::*;
use super::win::*;
use super::{icons, job};
use creel_engine::{Ctx, Error, Result};
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Networking::WinHttp::*;

pub const VERSION: &str = match option_env!("CREEL_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
pub const PAGE: &str = "https://github.com/MikeLBN/creel";
const LATEST: &str = "/repos/MikeLBN/creel/releases/latest";

struct Handle(*mut std::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn net(what: &str) -> Error {
    let e = std::io::Error::last_os_error();
    Error::Other(format!("{what} ({e})"))
}

fn get(host: &str, path: &str, max: usize, ctx: &Ctx) -> Result<Vec<u8>> {
    unsafe {
        let s = Handle(WinHttpOpen(&hs(&format!("Creel/{VERSION}")), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0));
        if s.0.is_null() {
            return Err(net("Windows couldn't start a connection."));
        }
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 20_000, 30_000);
        let c = Handle(WinHttpConnect(s.0, &hs(host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if c.0.is_null() {
            return Err(net("GitHub couldn't be reached."));
        }
        let r = Handle(WinHttpOpenRequest(c.0, w!("GET"), &hs(path), None, None, std::ptr::null(), WINHTTP_FLAG_SECURE));
        if r.0.is_null() || WinHttpSendRequest(r.0, None, None, 0, 0, 0).is_err() || WinHttpReceiveResponse(r.0, std::ptr::null_mut()).is_err() {
            return Err(net("GitHub couldn't be reached."));
        }
        let number = |what: u32| {
            let (mut v, mut n) = (0u32, 4u32);
            let ok = WinHttpQueryHeaders(r.0, what | WINHTTP_QUERY_FLAG_NUMBER, None, Some(&mut v as *mut _ as _), &mut n, std::ptr::null_mut());
            ok.is_ok().then_some(v)
        };
        match number(WINHTTP_QUERY_STATUS_CODE) {
            Some(200) => {}
            Some(404) => return Err(Error::Other("There is no release to update to yet.".into())),
            Some(403 | 429) => return Err(Error::Other("GitHub asks to wait a while before looking again.".into())),
            n => return Err(Error::Other(format!("GitHub answered with error {}.", n.unwrap_or(0)))),
        }
        ctx.total.store(number(WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or(0) as u64, Relaxed);
        let mut out = vec![];
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            ctx.check()?;
            let mut n = 0;
            WinHttpReadData(r.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n).map_err(|_| net("The connection broke off."))?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buf[..n as usize]);
            ctx.done.store(out.len() as u64, Relaxed);
            if out.len() > max {
                return Err(Error::Other("The answer is too long to be right.".into()));
            }
        }
    }
}

/// The text value of the first `"key"` at or after `from`.
fn field(json: &str, key: &str, from: usize) -> Option<(String, usize)> {
    let k = format!("\"{key}\"");
    let at = from + json.get(from..)?.find(&k)? + k.len();
    let rest = json[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some((rest[..end].to_string(), json.len() - rest.len() + end))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
}

fn parse(json: &str) -> Option<Release> {
    let (tag, _) = field(json, "tag_name", 0)?;
    // Each asset lists its name first and its digest and address later.
    let mut at = json.find("\"assets\"")?;
    loop {
        let (name, next) = field(json, "name", at)?;
        if name == "Creel.exe" {
            let (digest, _) = field(json, "digest", next)?;
            let (url, _) = field(json, "browser_download_url", next)?;
            return Some(Release {
                version: tag.trim_start_matches('v').into(),
                url,
                sha256: digest.strip_prefix("sha256:")?.to_ascii_lowercase(),
            });
        }
        at = next;
    }
}

fn newer(a: &str, b: &str) -> bool {
    let n = |s: &str| s.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    n(a) > n(b)
}

fn look(ctx: &Ctx) -> Result<Release> {
    let b = get("api.github.com", LATEST, 4 << 20, ctx)?;
    parse(&String::from_utf8_lossy(&b)).ok_or_else(|| Error::Other("The latest release has no file to download.".into()))
}

fn today() -> i64 {
    (creel_engine::platform::ticks_from_system(std::time::SystemTime::now()) / 864_000_000_000) as i64
}

/// Looks now and then on its own; says something only when there's news.
pub fn daily(app: &'static App) {
    {
        let mut s = app.settings.borrow_mut();
        if !s.on("update.auto", true) || s.num("update.day", 0) == today() {
            return;
        }
        s.set("update.day", today());
        s.save();
    }
    std::thread::spawn(|| {
        if let Ok(r) = look(&Ctx::default())
            && newer(&r.version, VERSION)
        {
            super::app::post(move |app| app.update_found(r));
        }
    });
}

pub fn check(app: &'static App) {
    job::run(app, "Looking for updates", |w| look(&w.ctx), |app, r| match r {
        Some(Ok(r)) if newer(&r.version, VERSION) => offer(app, r),
        Some(Ok(_)) => {
            message(app.h, (icons::DONE, Tone::Good), "You have the latest version", &format!("This is Creel {VERSION}."), &["OK"]);
        }
        Some(Err(Error::Cancelled)) => {}
        Some(Err(e)) => problem(app.h, "Looking for updates didn't work", &e.to_string()),
        None => {}
    });
}

pub fn offer(app: &'static App, r: Release) {
    let a = message(
        app.h,
        (icons::DOWNLOADS, Tone::Accent),
        &format!("Creel {} is out", r.version),
        &format!("You have {VERSION}. Creel downloads it, checks it and starts again with your tabs closed."),
        &["Update", "Later"],
    );
    if a != Some(0) {
        return;
    }
    job::run(
        app,
        job::about(format!("Updating to {}", r.version), icons::DOWNLOADS, "github.com/MikeLBN/creel", ""),
        move |w| -> Result<()> {
            let path = r.url.strip_prefix("https://github.com").filter(|p| p.starts_with("/MikeLBN/creel/releases/download/"));
            let path = path.ok_or_else(|| Error::Other("The download isn't on the project's page.".into()))?;
            let b = get("github.com", path, 200 << 20, &w.ctx)?;
            use sha2::Digest;
            let sum: String = sha2::Sha256::digest(&b).iter().map(|b| format!("{b:02x}")).collect();
            if sum != r.sha256 || !b.starts_with(b"MZ") {
                return Err(Error::Other("The download doesn't match GitHub's checksum, so nothing was changed.".into()));
            }
            let exe = std::env::current_exe()?;
            let new = exe.with_file_name("Creel.new");
            let old = exe.with_file_name("Creel.old");
            std::fs::write(&new, &b)?;
            let _ = std::fs::remove_file(&old);
            // A running program can be renamed, not overwritten.
            std::fs::rename(&exe, &old)?;
            if let Err(e) = std::fs::rename(&new, &exe) {
                let _ = std::fs::rename(&old, &exe);
                return Err(e.into());
            }
            Ok(())
        },
        |app, r| match r {
            Some(Ok(())) => {
                if let Ok(exe) = std::env::current_exe() {
                    
                    let _ = std::process::Command::new(exe).arg("--updated").spawn();
                }
                app.quit();
            }
            Some(Err(Error::Cancelled)) => {}
            Some(Err(e)) => problem(app.h, "The update didn't work", &e.to_string()),
            None => {}
        },
    );
}

/// Removes what the last update left behind.
pub fn tidy() {
    if let Ok(exe) = std::env::current_exe() {
        for n in ["Creel.old", "Creel.new"] {
            let _ = std::fs::remove_file(exe.with_file_name(n));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_release() {
        let j = r#"{"url":"x","tag_name":"v1.0.12","name":"v1.0.12","assets":[{"url":"u","name":"notes.txt","digest":"sha256:00","browser_download_url":"https://github.com/a"},
            {"url":"u","name":"Creel.exe","label":null,"digest": "sha256:ABCD","browser_download_url":"https://github.com/MikeLBN/creel/releases/download/v1.0.12/Creel.exe"}]}"#;
        let r = parse(j).unwrap();
        assert_eq!((r.version.as_str(), r.sha256.as_str()), ("1.0.12", "abcd"));
        assert!(r.url.ends_with("v1.0.12/Creel.exe"));
        assert!(parse(r#"{"tag_name":"v1","assets":[]}"#).is_none());
        assert!(newer("1.0.12", "1.0.9") && !newer("1.0.9", "1.0.9") && newer("1.1", "1.0.99"));
    }
}
