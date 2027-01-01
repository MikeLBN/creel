//! What names tell and which ones are given. Explorer's menu is built with
//! this file too, so it needs nothing else of the engine.

use std::path::{Path, PathBuf};

pub const FORMATS: &[(&str, &[&str])] = &[
    ("7z", &["7z"]),
    ("ZIP", &["zip", "zipx", "jar", "xpi", "apk", "cbz", "epub", "docx", "xlsx", "pptx", "odt", "ods", "odp", "nupkg", "vsix", "whl", "appx", "msix", "rmskin", "ipa"]),
    ("RAR", &["rar", "cbr"]),
    ("TAR", &["tar", "ova", "gem"]),
    ("GZIP", &["gz", "tgz"]),
    ("BZIP2", &["bz2", "tbz2", "tbz"]),
    ("XZ", &["xz", "txz"]),
    ("Zstandard", &["zst", "tzst"]),
    ("LZMA", &["lzma", "tlz"]),
    ("LZIP", &["lz"]),
    ("LZ4", &["lz4"]),
    ("Brotli", &["br"]),
    ("Compress", &["z", "taz"]),
    ("CAB", &["cab"]),
    ("ISO", &["iso", "udf"]),
    ("WIM", &["wim", "swm"]),
    ("MSI", &["msi", "msm"]),
    ("XAR", &["pkg", "mpkg", "xar", "xip"]),
    ("DMG", &["dmg", "sparseimage"]),
    ("VHD", &["vhd"]),
    ("VHDX", &["vhdx"]),
    ("VMDK", &["vmdk"]),
    ("VDI", &["vdi"]),
    ("QCOW2", &["qcow2", "qcow"]),
    ("Disk image", &["img", "ima"]),
    ("SquashFS", &["squashfs", "sfs", "snap"]),
    ("CramFS", &["cramfs"]),
    ("CHM", &["chm"]),
    ("LZH", &["lzh", "lha"]),
    ("ARJ", &["arj"]),
    ("CPIO", &["cpio"]),
    ("AR", &["a", "ar", "deb", "lib"]),
    ("RPM", &["rpm"]),
    ("Intel HEX", &["ihex", "hex"]),
];

/// Whether double-clicking a file with this name should look inside it.
/// Office files and the like are ZIP archives too, but open in their own app.
pub fn opens_as_archive(name: &str) -> bool {
    const APPS: &[&str] = &["docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "a", "lib", "gem", "rmskin", "msix", "appx", "vsix", "chm", "msi", "msm", "hex"];
    let ext = extension(name);
    if ext.len() == 3 && ext.bytes().all(|b| b.is_ascii_digit()) {
        return ext == "001";
    }
    !APPS.contains(&ext.as_str()) && FORMATS.iter().any(|(_, e)| e.contains(&ext.as_str()))
}

/// Whether only the content can tell: files in Mac packages have no ending.
pub fn may_be_archive(name: &str) -> bool {
    extension(name).is_empty()
}

pub fn extension(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

pub fn safe_name(part: &str) -> String {
    let mut s: String = part
        .chars()
        .map(|c| match c {
            // A colon would write into a hidden stream of another file.
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => '_',
            c if (c as u32) < 32 => '_',
            // Characters that turn text around are used to fake extensions.
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '_',
            c => c,
        })
        .collect();
    // Windows drops these silently, which would make two names one.
    if s.ends_with(['.', ' ']) {
        s.pop();
        s.push('_');
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|r| {
            r.chars().count() == 1 && r.chars().all(|c| c.is_ascii_digit() && c != '0' || "¹²³".contains(c))
        })
    };
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$")
        || numbered("COM")
        || numbered("LPT")
    {
        s.insert(0, '_');
    }
    s
}

/// `name (2).ext`, with the first number that is free.
pub fn free_name(p: &Path) -> PathBuf {
    if std::fs::symlink_metadata(p).is_err() {
        return p.to_path_buf();
    }
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !p.is_dir() => (s.to_string(), format!(".{e}")),
        _ => (name, String::new()),
    };
    (2..).map(|n| p.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| std::fs::symlink_metadata(p).is_err()).unwrap()
}

/// The name of the folder an archive is unpacked into.
pub fn folder_name(p: &Path) -> String {
    let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut s = n.as_str();
    s = s.strip_suffix(".001").unwrap_or(s);
    let low = s.to_lowercase();
    if let Some(i) = low.rfind(".part")
        && low.ends_with(".rar")
        && low[i + 5..low.len() - 4].bytes().all(|b| b.is_ascii_digit())
    {
        s = &s[..i];
    } else if let Some((a, _)) = s.rsplit_once('.').filter(|(a, _)| !a.is_empty()) {
        s = a;
        if s.to_lowercase().ends_with(".tar") {
            s = &s[..s.len() - 4];
        }
    }
    let s = safe_name(s.trim());
    // Without an extension the folder would have the archive's own name.
    if s == n { format!("{s} files") } else { s }
}

/// The name an archive of these files gets, without its extension.
pub fn base_name(list: &[PathBuf]) -> PathBuf {
    let dir = list[0].parent().unwrap_or(Path::new("C:\\"));
    let name = match list {
        [p] if p.is_dir() => p.file_name().map(|n| n.to_string_lossy().into_owned()),
        [p] => p.file_stem().map(|n| n.to_string_lossy().into_owned()),
        _ => dir.file_name().map(|n| n.to_string_lossy().into_owned()),
    };
    dir.join(name.unwrap_or_else(|| "Archive".into()))
}
