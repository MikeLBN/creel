//! Computers and shares on the network. Everything in here can take long when
//! a computer doesn't answer, so all of it runs on worker threads.

use super::model::{NETWORK, Row, What, unc};
use super::shell;
use super::win::*;
use std::io;
use std::path::Path;
use windows::Win32::NetworkManagement::NetManagement::NetApiBufferFree;
use windows::Win32::NetworkManagement::WNet::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::CoTaskMemFree;

/// Whether reaching this path may mean waiting for another computer.
pub fn remote(p: &str) -> bool {
    unc(p).is_some() || p.as_bytes().get(1) == Some(&b':') && unsafe { GetDriveTypeW(&hs(&format!("{}\\", &p[..2]))) } == 4
}

/// What a tab shows for this address. `ask` is the window that Windows' own
/// sign-in may cover; without it, a share that wants one just fails.
pub fn list(path: &str, ask: Option<isize>, known: &[String]) -> io::Result<Vec<Row>> {
    if path.is_empty() {
        return Ok(shell::list_drives());
    }
    match unc(path).as_deref() {
        Some([]) => Ok(computers(known)),
        Some([computer]) => signed_in(path, ask, || shares(computer)),
        _ => signed_in(path, ask, || shell::list_folder(Path::new(path))),
    }
}

/// Whether there is a folder, or a file, at this address.
pub fn is_folder(path: &str, ask: Option<isize>) -> io::Result<bool> {
    signed_in(path, ask, || std::fs::metadata(path).map(|m| m.is_dir()))
}

fn signed_in<T>(path: &str, ask: Option<isize>, f: impl Fn() -> io::Result<T>) -> io::Result<T> {
    let r = f();
    let (Err(e), Some(h), Some(p)) = (&r, ask, unc(path)) else { return r };
    // Refused, wrong name or password, no guests, no session.
    if !matches!(e.raw_os_error(), Some(5 | 65 | 86 | 1272 | 1312 | 1326 | 1327 | 1331 | 2202)) {
        return r;
    }
    let (root, kind) = match p[..] {
        [c] => (format!("{NETWORK}{c}\\IPC$"), RESOURCETYPE_ANY),
        [c, s, ..] => (format!("{NETWORK}{c}\\{s}"), RESOURCETYPE_DISK),
        _ => return r,
    };
    let mut name: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let to = NETRESOURCEW { dwType: kind, lpRemoteName: PWSTR(name.as_mut_ptr()), ..Default::default() };
    // Windows asks and, if told to, remembers. Creel never sees the password.
    let ok = unsafe { WNetAddConnection3W(Some(HWND(h as _)), &to, None, None, CONNECT_INTERACTIVE | CONNECT_TEMPORARY) };
    if ok == NO_ERROR { f() } else { r }
}

fn row(name: String, kind: &str, icon: SHSTOCKICONID) -> Row {
    let mut i = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = SHGetStockIconInfo(icon, SHGSI_SYSICONINDEX | SHGSI_SMALLICON, &mut i);
    }
    Row {
        name,
        what: What::Drive,
        size: None,
        packed: None,
        mtime: 0,
        attrs: 0,
        kind: kind.into(),
        crc: None,
        method: String::new(),
        encrypted: false,
        link: false,
        node: 0,
        place: String::new(),
        icon: i.iSysImageIndex,
    }
}

/// The computers Explorer finds, and those visited before.
fn computers(known: &[String]) -> Vec<Row> {
    let mut names: Vec<String> = known.iter().map(|k| format!("{NETWORK}{k}")).collect();
    let mut find = || -> windows::core::Result<()> {
        unsafe {
            let all: IShellItem = SHGetKnownFolderItem(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None)?;
            let each: IEnumShellItems = all.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut one = [None];
                each.Next(&mut one, None)?;
                let [Some(i)] = one else { return Ok(()) };
                if let Ok(p) = i.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) {
                    names.extend(p.to_string().ok().filter(|n| unc(n).is_some_and(|p| p.len() == 1)));
                    CoTaskMemFree(Some(p.0 as _));
                }
            }
        }
    };
    let _ = find();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by_key(|n| n.to_lowercase());
    names.into_iter().map(|n| row(n, "Computer", SIID_SERVER)).collect()
}

/// The folders a computer shares, without the hidden ones.
fn shares(computer: &str) -> io::Result<Vec<Row>> {
    let mut out = vec![];
    let mut resume = 0u32;
    loop {
        let (mut buf, mut n, mut total) = (std::ptr::null_mut(), 0u32, 0u32);
        let r = unsafe { NetShareEnum(&hs(&format!("{NETWORK}{computer}")), 1, &mut buf, u32::MAX, &mut n, &mut total, Some(&mut resume)) };
        if !buf.is_null() {
            let list = unsafe { std::slice::from_raw_parts(buf as *const SHARE_INFO_1, n as usize) };
            // Only folders: no printers, and nothing marked as special.
            out.extend(list.iter().filter(|s| s.shi1_type.0 == 0).filter_map(|s| unsafe { s.shi1_netname.to_string() }.ok()).filter(|n| !n.ends_with('$')));
            unsafe {
                NetApiBufferFree(Some(buf as _));
            }
        }
        match r {
            0 => break,
            234 if n > 0 => {}
            e => return Err(io::Error::from_raw_os_error(e as i32)),
        }
    }
    Ok(out.into_iter().map(|n| row(n, "Shared folder", SIID_SERVERSHARE)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use creel_engine::*;

    /// Shares a folder of this PC, then goes through it as over the network.
    /// Only an administrator may share, so others skip this.
    #[test]
    fn real_share() {
        let d = std::env::temp_dir().join(format!("creel-share-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "over the network").unwrap();
        let name = format!("creel{}", std::process::id());
        let net = |a: &[&str]| std::process::Command::new("net").arg("share").args(a).output().is_ok_and(|o| o.status.success());
        if !net(&[&format!("{name}={}", d.display()), "/GRANT:Everyone,FULL"]) {
            assert!(std::env::var("CI").is_err(), "couldn't share a folder");
            return;
        }
        let r = std::panic::catch_unwind(|| {
            let root = format!(r"\\localhost\{name}");
            assert!(list(r"\\localhost", None, &[]).unwrap().iter().any(|r| r.name == name && r.is_dir()));
            assert_eq!(list(&root, None, &[]).unwrap()[0].name, "a.txt");
            assert!(is_folder(&root, None).unwrap() && !is_folder(&format!(r"{root}\a.txt"), None).unwrap());
            assert!(is_folder(&format!(r"{root}\none"), None).is_err());
            // Packs and unpacks straight on the share.
            let (root, ctx) = (Path::new(&root), Ctx::default());
            let items = create::gather(&[root.join("a.txt")], "deep/er/", &ctx, &mut vec![]).unwrap();
            create::create(&root.join("a.7z"), &items, &create::Options::default(), &ctx).unwrap();
            let mut a = open_path(&root.join("a.7z"), None, &ctx).unwrap();
            let want = vec![true; a.entries().len()];
            let opt = extract::Options::new(&root.join("out"));
            let rep = extract::extract(&mut *a, &want, &opt, &ctx, &mut |_| extract::Choice::Cancel, 1 << 20).unwrap();
            assert!(rep.problems.is_empty() && rep.files == 1);
            assert_eq!(std::fs::read(root.join("out/deep/er/a.txt")).unwrap(), b"over the network");
        });
        net(&[&name, "/delete", "/y"]);
        let _ = std::fs::remove_dir_all(&d);
        r.unwrap();
    }
}
