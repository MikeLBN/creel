//! Runs the engine against real archives: ones made by 7-Zip and other
//! tools, ones it makes itself (7-Zip checks those), and hostile ones.

use creel_engine::{create::*, extract::*, *};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Dir {
        // Tests run at the same time, and some use the same name.
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("creel-test-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn noise(n: usize, mut x: u32) -> Vec<u8> {
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

/// A folder with the kinds of files that trip archivers up.
fn sample(d: &Path) -> PathBuf {
    let r = d.join("sample");
    fs::create_dir_all(r.join("empty folder")).unwrap();
    fs::create_dir_all(r.join("deep/er/est")).unwrap();
    fs::write(r.join("empty.txt"), "").unwrap();
    fs::write(r.join("hello.txt"), "Hello, world.\r\n").unwrap();
    fs::write(r.join("Zażółć gęślą jaźń.txt"), "Polish names\n".repeat(500)).unwrap();
    fs::write(r.join("deep/er/est/noise.bin"), noise(300_000, 7)).unwrap();
    fs::write(r.join("deep/numbers.csv"), (0..60_000).map(|i| format!("{i},{}\n", i * 7 % 1000)).collect::<String>()).unwrap();
    let mut exe = noise(200_000, 99);
    for i in (0..exe.len() - 5).step_by(40) {
        exe[i] = 0xE8;
        exe[i + 4] = 0;
    }
    fs::write(r.join("deep/program.exe"), exe).unwrap();
    r
}

fn tree(d: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(root: &Path, d: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            let n = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if n.ends_with(".mark") {
                continue;
            }
            if p.is_dir() {
                out.insert(n, None);
                walk(root, &p, out);
            } else {
                out.insert(n, Some(fs::read(&p).unwrap()));
            }
        }
    }
    let mut m = BTreeMap::new();
    walk(d, d, &mut m);
    m
}

fn same(a: &Path, b: &Path) {
    let (a, b) = (tree(a), tree(b));
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    for (k, v) in &a {
        assert!(b[k] == *v, "{k} differs");
    }
}

fn seven_zip() -> Option<&'static str> {
    ["7z", "7zz", r"C:\Program Files\7-Zip\7z.exe"].into_iter().find(|c| Command::new(c).output().is_ok())
}

fn run(dir: &Path, cmd: &str, args: &[&str]) -> bool {
    match Command::new(cmd).args(args).current_dir(dir).output() {
        Ok(o) => {
            assert!(o.status.success(), "{cmd} {args:?}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            true
        }
        Err(_) => {
            println!("skipped, no {cmd}");
            false
        }
    }
}

fn unpack(archive: &Path, to: &Path, pw: Option<&str>) -> Result<Report> {
    let ctx = Ctx::default();
    let mut a = open_path(archive, pw, &ctx)?;
    let want = vec![true; a.entries().len()];
    let mut opt = extract::Options::new(to);
    opt.overwrite = Overwrite::Replace;
    let size = fs::metadata(archive)?.len();
    extract(&mut *a, &want, &opt, &ctx, &mut |_| Choice::Cancel, size)
}

fn check(archive: &Path, original: &Path, pw: Option<&str>) {
    let d = Dir::new(&format!("out-{}", archive.file_name().unwrap().to_string_lossy()));
    let r = unpack(archive, &d.0, pw).unwrap_or_else(|e| panic!("{}: {e}", archive.display()));
    assert!(r.problems.is_empty(), "{}: {:?}", archive.display(), r.problems);
    let root = original.parent().unwrap();
    let only = original.file_name().unwrap();
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
    same(&root.join(only), &d.0.join(only));
}

#[test]
fn opens_what_7zip_makes() {
    let Some(z) = seven_zip() else { return println!("skipped, no 7-Zip") };
    let d = Dir::new("from7z");
    let s = sample(&d.0);
    let cases: &[(&str, &[&str], Option<&str>)] = &[
        ("plain.7z", &[], None),
        ("fast.7z", &["-mx1", "-ms=off"], None),
        ("lzma.7z", &["-m0=lzma"], None),
        ("ppmd.7z", &["-m0=ppmd"], None),
        ("bzip2.7z", &["-m0=bzip2"], None),
        ("deflate.7z", &["-m0=deflate"], None),
        ("store.7z", &["-mx0"], None),
        ("bcj2.7z", &["-m0=bcj2", "-m1=lzma:d23", "-m2=lzma:d19", "-m3=lzma:d19", "-mb0:1", "-mb0s1:2", "-mb0s2:3"], None),
        ("secret.7z", &["-psesame"], Some("sesame")),
        ("names.7z", &["-psesame", "-mhe=on"], Some("sesame")),
        ("plain.zip", &["-tzip"], None),
        ("d64.zip", &["-tzip", "-mm=deflate64"], None),
        ("bzip2.zip", &["-tzip", "-mm=bzip2"], None),
        ("lzma.zip", &["-tzip", "-mm=lzma"], None),
        ("ppmd.zip", &["-tzip", "-mm=ppmd"], None),
        ("aes.zip", &["-tzip", "-psesame", "-mem=AES256"], Some("sesame")),
        ("old.zip", &["-tzip", "-psesame", "-mem=ZipCrypto"], Some("sesame")),
        ("plain.tar", &["-ttar"], None),
        ("split.7z", &["-v100k"], None),
        ("split.zip", &["-tzip", "-v100k"], None),
    ];
    for (name, args, pw) in cases {
        let mut a = vec!["a", "-bd"];
        a.extend(*args);
        a.extend([*name, "sample"]);
        run(&d.0, z, &a);
        let p = if name.starts_with("split") { d.0.join(format!("{name}.001")) } else { d.0.join(name) };
        check(&p, &s, *pw);
        if pw.is_some() {
            let out = Dir::new("pw");
            assert!(matches!(unpack(&p, &out.0, None), Err(Error::Password)), "{name} without password");
            match unpack(&p, &out.0, Some("wrong")) {
                Err(Error::WrongPassword) => {}
                r => panic!("{name} with a wrong password: {r:?}"),
            }
            assert!(tree(&out.0).values().all(|v| v.as_ref().is_none_or(|v| v.is_empty())), "{name} left files behind");
        }
    }
}

#[test]
fn opens_tar_family_and_friends() {
    let d = Dir::new("tars");
    let s = sample(&d.0);
    if !cfg!(unix) {
        return;
    }
    for (name, args) in [
        ("a.tar", vec!["-cf"]),
        ("a.tar.gz", vec!["-czf"]),
        ("a.tgz", vec!["-czf"]),
        ("a.tar.bz2", vec!["-cjf"]),
        ("a.tar.xz", vec!["-cJf"]),
        ("a.tar.zst", vec!["--zstd", "-cf"]),
        ("a.tar.lz", vec!["--lzip", "-cf"]),
        ("a.tar.lzma", vec!["--lzma", "-cf"]),
        ("pax.tar", vec!["--format=pax", "-cf"]),
        ("ustar.tar", vec!["--format=ustar", "-cf"]),
        ("a.tar.Z", vec!["-I", "compress", "-cf"]),
        ("a.tar.lz4", vec!["-I", "lz4", "-cf"]),
        ("a.tar.br", vec!["-I", "brotli", "-cf"]),
    ] {
        let mut a = args.clone();
        a.extend([name, "sample"]);
        if run(&d.0, "tar", &a) {
            check(&d.0.join(name), &s, None);
        }
    }
    for fmt in ["newc", "odc"] {
        let n = format!("{fmt}.cpio");
        run(&d.0, "sh", &["-c", &format!("find sample | cpio -o -H {fmt} > {n} 2>/dev/null")]);
        check(&d.0.join(n), &s, None);
    }
    if run(&d.0, "genisoimage", &["-quiet", "-input-charset", "utf-8", "-J", "-r", "-o", "both.iso", "-graft-points", "sample=sample"]) {
        check(&d.0.join("both.iso"), &s, None);
        run(&d.0, "genisoimage", &["-quiet", "-input-charset", "utf-8", "-J", "-joliet-long", "-o", "joliet.iso", "-graft-points", "sample=sample"]);
        check(&d.0.join("joliet.iso"), &s, None);
    }
    let files = ["hello.txt", "deep/numbers.csv", "deep/er/est/noise.bin"];
    for args in [vec!["-c"], vec!["-c", "-z"]] {
        let p = d.0.join("t.cab");
        let _ = fs::remove_file(&p);
        let mut a = args.clone();
        a.push("t.cab");
        let full: Vec<String> = files.iter().map(|f| format!("sample/{f}")).collect();
        a.extend(full.iter().map(String::as_str));
        if run(&d.0, "gcab", &a) {
            let out = Dir::new("cab");
            let r = unpack(&p, &out.0, None).unwrap();
            assert!(r.problems.is_empty(), "{r:?}");
            assert_eq!(r.files, 3);
            for v in tree(&out.0).values().flatten() {
                assert!(files.iter().any(|f| fs::read(s.join(f)).unwrap() == *v));
            }
        }
    }
    if run(&d.0, "ar", &["rc", "t.a", "sample/hello.txt", "sample/deep/numbers.csv"]) {
        let out = Dir::new("ar");
        assert_eq!(unpack(&d.0.join("t.a"), &out.0, None).unwrap().files, 2);
        assert_eq!(fs::read(out.0.join("numbers.csv")).unwrap(), fs::read(s.join("deep/numbers.csv")).unwrap());
    }
}

/// Dates survive a round trip, to the second at least.
fn dates_match(a: &Path, b: &Path) {
    for f in ["hello.txt", "deep/numbers.csv"] {
        let t = |p: &Path| platform::ticks_from_system(fs::metadata(p.join(f)).unwrap().modified().unwrap()) / 10_000_000;
        assert_eq!(t(a), t(b), "{f}");
    }
}

#[test]
fn makes_archives_7zip_accepts() {
    use Format as F;
    let d = Dir::new("make");
    let s = sample(&d.0);
    let o = |format, method, level, solid, pw: Option<&str>, names| create::Options {
        format,
        method,
        level,
        solid,
        password: pw.map(Into::into),
        encrypt_names: names,
        volume: None,
    };
    let codec = |n: &str| tar_codec(n);
    let cases = [
        ("a.7z", o(F::SevenZ, Method::Auto, 5, true, None, false)),
        ("max.7z", o(F::SevenZ, Method::Auto, 9, true, None, false)),
        ("one.7z", o(F::SevenZ, Method::Lzma, 3, false, None, false)),
        ("ppmd.7z", o(F::SevenZ, Method::Ppmd, 5, true, None, false)),
        ("bz.7z", o(F::SevenZ, Method::Bzip2, 5, true, None, false)),
        ("store.7z", o(F::SevenZ, Method::Auto, 0, true, None, false)),
        ("pw.7z", o(F::SevenZ, Method::Auto, 5, true, Some("zażółć"), false)),
        ("names.7z", o(F::SevenZ, Method::Auto, 5, true, Some("sesame"), true)),
        ("a.zip", o(F::Zip, Method::Auto, 5, true, None, false)),
        ("max.zip", o(F::Zip, Method::Auto, 9, true, None, false)),
        ("store.zip", o(F::Zip, Method::Auto, 0, true, None, false)),
        ("bz.zip", o(F::Zip, Method::Bzip2, 5, true, None, false)),
        ("ppmd.zip", o(F::Zip, Method::Ppmd, 5, true, None, false)),
        ("pw.zip", o(F::Zip, Method::Auto, 5, true, Some("sesame"), false)),
        ("a.tar", o(F::Tar(codec("")), Method::Auto, 5, true, None, false)),
        ("a.tar.gz", o(F::Tar(codec("gz")), Method::Auto, 5, true, None, false)),
        ("a.tar.bz2", o(F::Tar(codec("bz2")), Method::Auto, 5, true, None, false)),
        ("a.tar.xz", o(F::Tar(codec("xz")), Method::Auto, 5, true, None, false)),
    ];
    for (name, opt) in &cases {
        let ctx = Ctx::default();
        let mut notes = vec![];
        let items = gather(&[s.clone()], "", &ctx, &mut notes).unwrap();
        assert!(notes.is_empty());
        let p = d.0.join(name);
        create::create(&p, &items, opt, &ctx).unwrap_or_else(|e| panic!("{name}: {e}"));
        // The progress window shows these.
        let n = |v: &std::sync::atomic::AtomicU64| v.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!((n(&ctx.files_done), n(&ctx.done)), (n(&ctx.files_total), n(&ctx.total)), "{name}");
        assert!(n(&ctx.written).abs_diff(fs::metadata(&p).unwrap().len()) < 100, "{name}");
        let pw = opt.password.as_deref();
        check(&p, &s, pw);
        if let Some(z) = seven_zip() {
            let out = Dir::new("make7z");
            let o = format!("-o{}", out.0.display());
            let pwa = format!("-p{}", pw.unwrap_or("none"));
            run(&d.0, z, &["x", "-bd", "-y", &o, &pwa, name]);
            if !name.contains(".tar.") {
                same(&s, &out.0.join("sample"));
                dates_match(&s, &out.0.join("sample"));
            }
            if opt.encrypt_names {
                let o = Command::new(z).args(["l", "-pwrong", name]).current_dir(&d.0).output().unwrap();
                assert!(!String::from_utf8_lossy(&o.stdout).contains("hello"));
            }
        }
        let out = Dir::new("dates");
        unpack(&p, &out.0, pw).unwrap();
        dates_match(&s, &out.0.join("sample"));
    }
    // In pieces.
    for (n, f) in [("cut.7z", F::SevenZ), ("cut.zip", F::Zip)] {
        let ctx = Ctx::default();
        let items = gather(&[s.clone()], "", &ctx, &mut vec![]).unwrap();
        let mut opt = o(f, Method::Auto, 5, true, None, false);
        opt.volume = Some(100_000);
        create::create(&d.0.join(n), &items, &opt, &ctx).unwrap();
        assert!(d.0.join(format!("{n}.003")).exists());
        check(&d.0.join(format!("{n}.001")), &s, None);
        if let Some(z) = seven_zip() {
            run(&d.0, z, &["t", "-bd", &format!("{n}.001")]);
        }
    }
}

fn tar_codec(n: &str) -> TarCodec {
    match n {
        "gz" => TarCodec::Gzip,
        "bz2" => TarCodec::Bzip2,
        "xz" => TarCodec::Xz,
        _ => TarCodec::Store,
    }
}

#[test]
fn changes_archives() {
    use Format as F;
    let d = Dir::new("change");
    let s = sample(&d.0);
    fs::write(d.0.join("new.txt"), "brand new").unwrap();
    fs::write(d.0.join("hello.txt"), "replaced").unwrap();
    for (name, format, pw, names) in [
        ("a.7z", F::SevenZ, None, false),
        ("pw.7z", F::SevenZ, Some("sesame"), false),
        ("names.7z", F::SevenZ, Some("sesame"), true),
        ("a.zip", F::Zip, None, false),
        ("pw.zip", F::Zip, Some("sesame"), false),
        ("a.tar", F::Tar(TarCodec::Store), None, false),
        ("a.tar.gz", F::Tar(TarCodec::Gzip), None, false),
    ] {
        let ctx = Ctx::default();
        let items = gather(&[s.clone()], "", &ctx, &mut vec![]).unwrap();
        let opt = create::Options { format, password: pw.map(Into::into), encrypt_names: names, ..Default::default() };
        let p = d.0.join(name);
        create::create(&p, &items, &opt, &ctx).unwrap();

        let entries = open_path(&p, pw, &ctx).unwrap().entries().to_vec();
        let at = |n: &str| entries.iter().position(|e| e.path == n).unwrap();
        let mut ch = update::Changes::default();
        ch.delete.insert(at("sample/deep/numbers.csv"));
        for i in update::inside(&entries, "sample/deep/er") {
            ch.rename.insert(i, entries[i].path.replace("sample/deep/er", "sample/moved"));
        }
        ch.add = gather(&[d.0.join("new.txt")], "sample/", &ctx, &mut vec![]).unwrap();
        ch.add.extend(gather(&[d.0.join("hello.txt")], "sample/", &ctx, &mut vec![]).unwrap());
        update::apply(&p, pw, &ch, &create::Options::default(), &ctx).unwrap_or_else(|e| panic!("{name}: {e}"));

        let out = Dir::new("changed");
        let r = unpack(&p, &out.0, pw).unwrap();
        assert!(r.problems.is_empty(), "{name}: {r:?}");
        let got = tree(&out.0.join("sample"));
        let mut expect = tree(&s);
        expect.remove("deep/numbers.csv");
        let noise = expect.remove("deep/er/est/noise.bin").unwrap();
        expect.remove("deep/er/est");
        expect.remove("deep/er");
        expect.insert("moved".into(), None);
        expect.insert("moved/est".into(), None);
        expect.insert("moved/est/noise.bin".into(), noise);
        expect.insert("new.txt".into(), Some(b"brand new".to_vec()));
        expect.insert("hello.txt".into(), Some(b"replaced".to_vec()));
        assert!(got == expect, "{name}: {:?} instead of {:?}", got.keys(), expect.keys());
        if let Some(z) = seven_zip() {
            run(&d.0, z, &["t", "-bd", &format!("-p{}", pw.unwrap_or("x")), name]);
        }
        if let Some(pw) = pw {
            // What was added must not lie there in the clear.
            let a = open_path(&p, Some(pw), &ctx).unwrap();
            assert!(a.entries().iter().filter(|e| !e.dir && e.size != Some(0)).all(|e| e.encrypted));
            assert_eq!(a.info().names_encrypted, names);
        }
        assert_eq!(fs::read_dir(&d.0).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("~creel")).count(), 0);
    }
}

#[test]
fn keeps_the_old_archive_when_a_change_fails() {
    let d = Dir::new("fail");
    let s = sample(&d.0);
    let ctx = Ctx::default();
    let items = gather(&[s.clone()], "", &ctx, &mut vec![]).unwrap();
    let p = d.0.join("a.7z");
    create::create(&p, &items, &Default::default(), &ctx).unwrap();
    let before = fs::read(&p).unwrap();
    let mut ch = update::Changes::default();
    ch.delete.insert(3);
    let mut ghost = items[1].clone();
    ghost.disk = d.0.join("not there");
    ghost.dir = false;
    ghost.size = 5;
    ghost.name = "ghost".into();
    ch.add.push(ghost);
    assert!(update::apply(&p, None, &ch, &Default::default(), &ctx).is_err());
    assert_eq!(fs::read(&p).unwrap(), before);
    ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(update::apply(&p, None, &ch, &Default::default(), &ctx), Err(Error::Cancelled)));
    assert_eq!(fs::read(&p).unwrap(), before);
}

fn tar_with(names: &[(&str, tar::EntryType, &str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(vec![]);
    for (name, kind, link, data) in names {
        let mut h = tar::Header::new_ustar();
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
        h.set_entry_type(*kind);
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append(&h, *data).unwrap();
    }
    b.into_inner().unwrap()
}

#[test]
fn hostile_paths_stay_inside() {
    use tar::EntryType as T;
    let d = Dir::new("evil");
    let data = tar_with(&[
        ("../escape.txt", T::Regular, "", b"x"),
        ("a/../../escape2.txt", T::Regular, "", b"x"),
        ("/etc/rooted.txt", T::Regular, "", b"x"),
        ("C:\\Windows\\drive.txt", T::Regular, "", b"x"),
        ("out", T::Symlink, "..", b""),
        ("out/through.txt", T::Regular, "", b"x"),
        ("link", T::Symlink, "good.txt", b""),
        ("hard", T::Link, "../../etc/passwd", b""),
        ("good.txt", T::Regular, "", b"good"),
        ("copy", T::Link, "good.txt", b""),
        ("CON.txt", T::Regular, "", b"x"),
        ("file.txt:hidden", T::Regular, "", b"x"),
        ("trailing. ", T::Regular, "", b"x"),
    ]);
    let p = d.0.join("evil.tar");
    fs::write(&p, data).unwrap();
    fs::write(d.0.join("evil.tar.mark"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    let out = d.0.join("in/side");
    let r = unpack(&p, &out, None).unwrap();
    let t = tree(&out);
    let names: Vec<_> = t.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        ["Windows", "Windows/drive.txt", "_CON.txt", "copy", "etc", "etc/rooted.txt", "file.txt_hidden", "good.txt", "link", "out", "out/through.txt", "trailing._"]
    );
    assert_eq!(t["link"].as_deref(), Some(&b"good"[..]));
    assert_eq!(r.problems.len(), 4, "{:?}", r.problems);
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 3);
    assert_eq!(fs::read_dir(d.0.join("in")).unwrap().count(), 1);
}

#[test]
fn names_windows_cannot_take() {
    for (a, b) in [("COM1", "_COM1"), ("com9.tar.gz", "_com9.tar.gz"), ("COM", "COM"), ("nul", "_nul"), ("a?b*c", "a_b_c"), ("gpj\u{202E}.exe", "gpj_.exe"), ("x ", "x_"), ("console", "console")] {
        assert_eq!(safe_name(a), b);
    }
    for p in ["..", "../x", "a/../..", "..\\x", "a\\..\\..\\b", "", "/", "."] {
        assert_eq!(safe_path(p), None, "{p}");
    }
}

#[test]
fn refuses_bombs() {
    let d = Dir::new("bomb");
    // 3 GB of zeros in a few KB of 7z.
    struct Zeros(u64);
    impl std::io::Read for Zeros {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            let n = b.len().min(self.0 as usize);
            b[..n].fill(0);
            self.0 -= n as u64;
            Ok(n)
        }
    }
    let p = d.0.join("bomb.gz");
    let mut w = flate2::write::GzEncoder::new(fs::File::create(&p).unwrap(), flate2::Compression::fast());
    std::io::copy(&mut Zeros(5 << 30), &mut w).unwrap();
    w.finish().unwrap();
    // The size field of GZIP wraps at 4 GB, so this one lies about itself.
    let small = d.0.join("bomb2.gz.xz");
    let mut x = lzma_rust2::XzWriter::new(fs::File::create(&small).unwrap(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    std::io::copy(&mut fs::File::open(&p).unwrap(), &mut x).unwrap();
    x.finish().unwrap();
    let ctx = Ctx::default();
    let mut a = open_path(&p, None, &ctx).unwrap();
    let mut opt = extract::Options::new(d.0.join("out"));
    opt.overwrite = Overwrite::Replace;
    let r = extract(&mut *a, &[true], &opt, &ctx, &mut |_| Choice::Cancel, 1000);
    assert!(matches!(&r, Err(Error::Other(s)) if s == BOMB), "{r:?}");
    assert!(tree(&d.0.join("out")).is_empty());
}

#[test]
fn damaged_archives_are_reported_not_trusted() {
    let d = Dir::new("damage");
    let s = sample(&d.0);
    let ctx = Ctx::default();
    let items = gather(&[s.clone()], "", &ctx, &mut vec![]).unwrap();
    for (name, format) in [
        ("a.7z", Format::SevenZ),
        ("a.zip", Format::Zip),
        ("a.tar.gz", Format::Tar(TarCodec::Gzip)),
        ("a.tar.xz", Format::Tar(TarCodec::Xz)),
        ("a.tar.bz2", Format::Tar(TarCodec::Bzip2)),
    ] {
        let p = d.0.join(name);
        create::create(&p, &items, &create::Options { format, ..Default::default() }, &ctx).unwrap();
        let good = fs::read(&p).unwrap();
        for at in [good.len() / 3, good.len() / 2, good.len() - 40] {
            let mut bad = good.clone();
            bad[at] ^= 0x55;
            bad[at + 1] ^= 0xAA;
            let b = d.0.join(format!("bad-{name}"));
            fs::write(&b, &bad).unwrap();
            let out = Dir::new("damaged");
            match unpack(&b, &out.0, None) {
                Err(_) => {}
                Ok(r) => {
                    let warned = open_path(&b, None, &ctx).is_ok_and(|a| !a.info().warnings.is_empty());
                    let orig = tree(&s);
                    // Damage to a stored date alone shows nowhere.
                    let intact = tree(&out.0.join("sample")) == orig;
                    assert!(!r.problems.is_empty() || warned || intact, "{name} damaged at {at} went unnoticed");
                    if !name.contains("tar") {
                        for (k, v) in tree(&out.0.join("sample")) {
                            assert!(orig[&k] == v, "{name}: {k} came out wrong and wasn't held back");
                        }
                    }
                }
            }
        }
        // Cut off, and pure garbage behind a good start: no crash, no hang.
        for n in [6, 40, good.len() / 2, good.len() - 1] {
            let b = d.0.join(format!("cut-{name}"));
            fs::write(&b, &good[..n]).unwrap();
            let out = Dir::new("cutoff");
            let _ = unpack(&b, &out.0, None);
        }
        for seed in 1..40u32 {
            let mut bad = good.clone();
            let r = noise(64, seed.wrapping_mul(2654435769));
            for c in r.chunks(4) {
                let at = u32::from_le_bytes(c.try_into().unwrap()) as usize % bad.len();
                bad[at] = c[0];
            }
            let b = d.0.join(format!("noise-{name}"));
            fs::write(&b, &bad).unwrap();
            let _ = open_path(&b, None, &ctx).map(|mut a| {
                let want = vec![true; a.entries().len()];
                let _ = a.read(&want, &Ctx::default(), &mut TestSink::default());
            });
        }
    }
}

#[test]
fn archives_in_archives_and_overwriting() {
    let d = Dir::new("nested");
    let s = sample(&d.0);
    let ctx = Ctx::default();
    let items = gather(&[s.clone()], "", &ctx, &mut vec![]).unwrap();
    let inner = d.0.join("inner.7z");
    create::create(&inner, &items, &Default::default(), &ctx).unwrap();
    let outer = d.0.join("outer.zip");
    let it = gather(&[inner], "", &ctx, &mut vec![]).unwrap();
    create::create(&outer, &it, &create::Options { format: Format::Zip, ..Default::default() }, &ctx).unwrap();
    let mut a = open_path(&outer, None, &ctx).unwrap();
    let data = preview::read_small(&mut *a, &[true], 10 << 20, &ctx).unwrap();
    assert!(preview::read_small(&mut *a, &[true], 100, &ctx).is_err());
    let b = open(&Source::memory("inner.7z", data), None, &ctx).unwrap();
    assert_eq!(b.entries().len(), items.len());
    assert!(!b.info().editable);

    // Overwriting: each choice does what it says.
    let out = Dir::new("over");
    fs::write(out.0.join("inner.7z"), "mine").unwrap();
    let mut go = |o: Overwrite, c: Choice| {
        let mut opt = extract::Options::new(&out.0);
        opt.overwrite = o;
        let mut n = 0;
        let r = extract(&mut *a, &[true], &opt, &ctx, &mut |_| { n += 1; c }, 1 << 20);
        (r, n)
    };
    let (r, n) = go(Overwrite::Ask, Choice::Skip);
    assert_eq!((r.unwrap().skipped, n), (1, 1));
    assert_eq!(fs::read(out.0.join("inner.7z")).unwrap(), b"mine");
    assert!(matches!(go(Overwrite::Ask, Choice::Cancel).0, Err(Error::Cancelled)));
    assert_eq!(fs::read(out.0.join("inner.7z")).unwrap(), b"mine");
    go(Overwrite::Rename, Choice::Cancel).0.unwrap();
    assert!(out.0.join("inner (2).7z").exists());
    assert_eq!(fs::read(out.0.join("inner.7z")).unwrap(), b"mine");
    go(Overwrite::Replace, Choice::Cancel).0.unwrap();
    assert_ne!(fs::read(out.0.join("inner.7z")).unwrap(), b"mine");
    assert_eq!(tree(&out.0).len(), 2);
}

/// RAR samples, when a folder of them is given.
#[test]
fn opens_rar() {
    let Ok(dir) = std::env::var("CREEL_RAR_SAMPLES") else { return println!("skipped, no samples") };
    let (mut ok, mut failed) = (0, vec![]);
    let mut stack = vec![PathBuf::from(dir)];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.extension().is_none_or(|e| e != "rar") {
                continue;
            }
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            let pw = n.split_once("password=").map(|(_, r)| r.trim_end_matches(".rar").split('.').next().unwrap().to_string());
            let ctx = Ctx::default();
            let test = |pw: Option<&str>| open_path(&p, pw, &ctx).and_then(|mut a| {
                let mut t = TestSink::default();
                let want = vec![true; a.entries().len()];
                a.read(&want, &ctx, &mut t)?;
                assert!(t.ok + t.failed.len() == want.len(), "{n}: {} + {} of {}", t.ok, t.failed.len(), want.len());
                match t.failed.pop() {
                    Some((_, e)) => Err(Error::Other(e)),
                    None => Ok(()),
                }
            });
            let mut r = test(pw.as_deref());
            for pw in ["password", "secret", "test", "1234", "12345678", "htb", "wrong"] {
                if matches!(r, Err(Error::Password | Error::WrongPassword)) {
                    r = test(Some(pw));
                }
            }
            match r {
                Ok(()) => ok += 1,
                Err(e) => failed.push(format!("{n}: {e}")),
            }
        }
    }
    println!("{ok} fine\n{}", failed.join("\n"));
    std::io::stdout().flush().unwrap();
}

/// Answers nothing, or always the same.
struct Nobody(Option<Choice>, std::cell::RefCell<String>);
impl cli::Talk for Nobody {
    fn can_ask(&self) -> bool {
        self.0.is_some()
    }
    fn conflict(&self, _: &Conflict) -> Choice {
        self.0.unwrap()
    }
    fn password(&self, _: &str, _: bool) -> Option<String> {
        None
    }
    fn sure(&self, _: &str) -> bool {
        false
    }
    fn print(&self, line: &str) {
        *self.1.borrow_mut() += &format!("{line}\n");
    }
    fn route(&self, _: &Path, _: &Path) {}
}

#[test]
fn command_lines() {
    let d = Dir::new("cli");
    let s = sample(&d.0);
    let at = |p: &str| d.0.join(p).to_string_lossy().into_owned();
    let go = |args: &[&str], answer| {
        let args: Vec<String> = args.iter().map(|a| a.replace('~', &d.0.to_string_lossy())).collect();
        let t = Nobody(answer, Default::default());
        match cli::parse(&args) {
            Ok(c) => {
                let o = cli::run(&c, &Ctx::default(), &t);
                (o.code, format!("{}{}{:?}", t.1.take(), o.text, o.notes))
            }
            Err(e) => (7, e),
        }
    };
    let ok = |args: &[&str]| {
        let (code, text) = go(args, None);
        assert_eq!(code, 0, "{args:?}: {text}");
        text
    };
    for (name, more) in [("a.7z", "-mx=1"), ("a.zip", "-mm=deflate"), ("a.tar.gz", "-bd"), ("secret.7z", "-pÄb c"), ("secret.zip", "-pÄb c")] {
        let (a, pw) = (format!("~/{name}"), if name.starts_with('s') { "-pÄb c" } else { "-bd" });
        ok(&["a", more, "-mhe", &a, "~/sample"]);
        ok(&["t", &a, pw]);
        ok(&["x", &a, pw, &format!("-o~/out/{name}")]);
        same(&s, &d.0.join(format!("out/{name}/sample")));
        if name.starts_with('s') {
            assert_eq!(go(&["x", &a, "-o~/none"], None).0, 2, "no password");
            assert_eq!(go(&["x", &a, "-pwrong", "-o~/none"], None).0, 2, "wrong password");
        }
    }
    // Every archive into a folder of its own name.
    ok(&["x", "~/*.zip", "-o~/all/*", "-pÄb c"]);
    same(&s, &d.0.join("all/a/sample"));
    same(&s, &d.0.join("all/secret/sample"));

    // Nothing that is there gets lost without being told so.
    let f = d.0.join("out/a.7z/sample/hello.txt");
    fs::write(&f, "mine").unwrap();
    let (code, text) = go(&["x", "~/a.7z", "-o~/out/a.7z"], None);
    assert!(code == 1 && text.contains("-aoa"), "{text}");
    ok(&["x", "~/a.7z", "-o~/out/a.7z", "-aos"]);
    assert_eq!(go(&["x", "~/a.7z", "-o~/out/a.7z"], Some(Choice::Cancel)).0, 255);
    assert_eq!(fs::read(&f).unwrap(), b"mine");
    ok(&["x", "~/a.7z", "-o~/out/a.7z", "HELLO*", "-aou"]);
    assert_eq!(fs::read_dir(f.parent().unwrap()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("hello")).count(), 2);
    ok(&["x", "~/a.7z", "-o~/out/a.7z", "-y"]);
    assert_eq!(fs::read(&f).unwrap(), b"Hello, world.\r\n");

    // Picking, leaving out, and no folders.
    ok(&["e", "~/a.zip", "-o~/flat", "*.csv", "er", "-x!noise.*"]);
    assert_eq!(tree(&d.0.join("flat")).keys().cloned().collect::<Vec<_>>(), ["numbers.csv"]);
    assert_eq!(go(&["x", "~/a.zip", "nope", "-o~/flat"], None).0, 2);

    // Into an archive that is there, out of it, and new names.
    ok(&["a", "~/a.zip", "-r", "~/sample/*.csv"]);
    ok(&["d", "~/a.zip", "sample/deep"]);
    ok(&["rn", "~/a.zip", "sample/hello.txt", "sample/bye.txt"]);
    let l = ok(&["l", "-ba", "~/a.zip"]).replace('\\', "/");
    assert!(l.contains(" deep/numbers.csv") && l.contains("sample/bye.txt") && !l.contains("program.exe") && !l.contains("hello"), "{l}");
    assert!(ok(&["l", "-slt", "~/a.zip"]).contains("Size = 15\n"));
    assert_eq!(go(&["a", "~/a.tar.gz", "~/sample"], None).0, 2, "can't add to this");

    // Pieces, a list of names, a single file, and what is missing.
    fs::write(d.0.join("list.txt"), format!("\u{feff}{}\r\n\r\n{}\r\n", at("sample/hello.txt"), at("nowhere.txt"))).unwrap();
    let (code, text) = go(&["a", "~/part.7z", "-v100k", "~/sample", "@~/list.txt"], None);
    assert!(code == 1 && text.contains("nowhere.txt"), "{text}");
    ok(&["t", "~/part.7z.001"]);
    ok(&["a", "-txz", "~/one.xz", "~/sample/hello.txt"]);

    // Damage shows in the exit code.
    let mut b = fs::read(at("a.7z")).unwrap();
    let n = b.len() / 3;
    b[n] ^= 0xFF;
    fs::write(at("bad.7z"), b).unwrap();
    assert_eq!(go(&["t", "~/bad.7z"], None).0, 2);
    assert_eq!(go(&["x", "~/bad.7z", "-o~/bad"], None).0, 2);
    assert_eq!(go(&["t", "~/*.7z"], None).0, 2, "one bad, one locked, the rest fine");

    for bad in [&["x", "~/none.7z"][..], &["x"], &["a", "~/b.7z"], &["a", "~/b.rar", "~/sample"], &["l", "~/a.7z", "-zz"], &["a", "-tfoo", "~/b", "~/sample"], &["rn", "~/a.7z", "x"]] {
        assert_eq!(go(bad, None).0, 7, "{bad:?}");
    }
    assert!(!cli::is_command(&["x".into()]) && !cli::is_command(&["C:\\a.zip".into(), "b".into()]) && cli::is_command(&["X".into(), "b".into()]));
}
