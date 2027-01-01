//! Opens a real sample of every rarer format and compares each file in it.
//! Then damages the samples in many ways: nothing may crash or hang.

use creel_engine::{extract::*, *};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

type Tree = BTreeMap<String, Vec<u8>>;

fn tree(root: &Path) -> Tree {
    let (mut out, mut stack) = (Tree::new(), vec![root.to_path_buf()]);
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let name = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                out.insert(format!("{name}/"), vec![]);
                stack.push(p);
            } else {
                out.insert(name, fs::read(&p).unwrap());
            }
        }
    }
    out
}

fn unpack(archive: &Path, to: &Path) -> Result<Report> {
    let ctx = Ctx::default();
    let mut a = open_path(archive, Some("sesame"), &ctx)?;
    let want = vec![true; a.entries().len()];
    let mut opt = extract::Options::new(to);
    opt.overwrite = Overwrite::Replace;
    let r = extract(&mut *a, &want, &opt, &ctx, &mut |_| Choice::Cancel, fs::metadata(archive)?.len())?;
    if r.problems.is_empty() {
        // The progress window shows these.
        let n = |v: &std::sync::atomic::AtomicU64| v.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(n(&ctx.files_done), n(&ctx.files_total), "{}", archive.display());
        if a.entries().iter().all(|e| e.size.is_some()) {
            assert_eq!(n(&ctx.done), n(&ctx.total), "{}", archive.display());
        }
    }
    Ok(r)
}

/// The samples, unpacked once for all tests by the program itself.
fn samples() -> &'static PathBuf {
    static S: OnceLock<PathBuf> = OnceLock::new();
    S.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("creel-rare-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let r = unpack(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/rare.tar.xz"), &d).unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        d
    })
}

#[test]
fn opens_the_rare_formats() {
    let root = samples();
    let all = tree(&root.join("s"));
    let files: Tree = all.iter().filter(|f| !f.0.ends_with('/')).map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut kinds = 0;
    for e in fs::read_dir(root.join("open")).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let out = root.join(format!("out-{name}"));
        fs::create_dir_all(&out).unwrap();
        let r = unpack(&p, &out).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(r.problems.is_empty(), "{name}: {:?}", r.problems);
        let got = tree(&out);
        let has = |sub: &str, want: &Tree| {
            for (k, v) in want {
                let k = format!("{sub}{k}");
                assert!(got.get(&k).is_some_and(|g| g == v), "{name}: {k} is missing or wrong");
            }
        };
        match name.as_str() {
            "gpt.raw" => {
                has("1 Files/", &all);
                has("2 Linux/", &all);
            }
            "mbr.raw" => {
                has("1 linux/", &all);
                has("2 MID/", &all);
            }
            "two.wim" => {
                has("1 One/", &all);
                assert_eq!(got["2 Two/program.exe"], all["deep/program.exe"]);
            }
            "help.chm" => {
                assert_eq!(got["sub/big.html"], all["numbers.csv"]);
                assert_eq!(got["sub/noise.bin"], all["deep/er/noise.bin"]);
            }
            "test.msi" => {
                assert_eq!(got["Test/readme.txt"], all["readme.txt"]);
                assert_eq!(got["Test/numbers.csv"], all["numbers.csv"]);
                assert_eq!(got["Test/deep folder/program.exe"], all["deep/program.exe"]);
            }
            "mac.dmg" => {
                let csv = &all["numbers.csv"];
                for (n, len) in [("inline", 4000), ("fork", csv.len()), ("lzvn", 3000), ("lzvn2", 3000), ("lzfse", csv.len())] {
                    assert_eq!(got[&format!("{n}.csv")], csv[..len], "{n}");
                }
            }
            "apfs.raw" => {
                assert_eq!(got["a_directory/another_file"], b"This is another file.\n");
                assert_eq!(got["a_directory/a_file"].len(), 53);
                assert_eq!(got["a_link"], got["a_directory/another_file"]);
            }
            "program.hex" => assert_eq!(got["08000000.bin"], all["deep/program.exe"]),
            // Apple writes accents as letters of their own.
            n if n.starts_with("ns-") || n == "hfs.dmg" => {
                has("", &files.iter().filter(|f| f.0.is_ascii()).map(|(k, v)| (k.clone(), v.clone())).collect());
                if n == "hfs.dmg" {
                    assert_eq!(got["link"], all["deep/program.exe"]);
                    assert_eq!(got.len(), all.len() + 1);
                }
            }
            // ARJ keeps no empty folders.
            n if n.ends_with(".arj") => has("", &files),
            "android.img" => has("", &all),
            _ => assert!(got == all, "{name}: {:?}", got.keys()),
        }
        kinds += 1;
    }
    assert!(kinds > 25);
}

/// From a DMG through the packages in it down to the last file.
#[test]
fn opens_mac_packages_all_the_way() {
    let ctx = Ctx::default();
    let step = |s: &Source, format: &str, path: &str| {
        let mut a = open(s, None, &ctx).unwrap();
        assert_eq!(a.info().format, format);
        let want: Vec<bool> = a.entries().iter().map(|e| e.path == path).collect();
        Source::memory(path.rsplit('/').next().unwrap(), preview::read_small(&mut *a, &want, 1 << 24, &ctx).unwrap())
    };
    let root = samples();
    let pkg = step(&Source::file(&root.join("open/mac.dmg")).unwrap(), "DMG, HFS+", "Fonts.pkg");
    for (part, format) in [("Fonts.pkg", "CPIO in GZIP"), ("More.pkg", "CPIO in pbzx")] {
        let payload = step(&pkg, "XAR", &format!("{part}/Payload"));
        for (name, same) in [("numbers.csv", "numbers.csv"), ("noise.bin", "deep/er/noise.bin"), ("program.exe", "deep/program.exe")] {
            let f = step(&payload, format, &format!("Library/Fonts/{name}"));
            assert_eq!(f.head(1 << 24).unwrap(), fs::read(root.join("s").join(same)).unwrap(), "{part}: {name}");
        }
    }
    let p = root.join("inner.pkg");
    fs::write(&p, pkg.head(1 << 24).unwrap()).unwrap();
    let out = root.join("out-inner");
    fs::create_dir_all(&out).unwrap();
    assert!(unpack(&p, &out).unwrap().problems.is_empty());
    let (got, all) = (tree(&out), tree(&root.join("s")));
    assert_eq!(got["Resources/numbers.csv"], all["numbers.csv"]);
    assert_eq!(got["Resources/program.exe"], all["deep/program.exe"]);
    assert_eq!(got["Resources/link"], all["readme.txt"]);
}

#[test]
fn opens_zstandard_in_7z() {
    use sevenz_rust2 as sz;
    let p = samples().join("zstd.7z");
    let data = &fs::read(samples().join("s/numbers.csv")).unwrap();
    let mut w = sz::ArchiveWriter::create(&p).unwrap();
    w.set_content_methods(vec![sz::EncoderMethod::ZSTD.into()]);
    w.push_archive_entry(sz::ArchiveEntry::new_file("a/numbers.csv"), Some(&data[..])).unwrap();
    w.finish().unwrap();
    let a = open_path(&p, None, &Ctx::default()).unwrap();
    assert!(a.entries()[0].method.to_uppercase().contains("ZSTD"), "{}", a.entries()[0].method);
    let out = samples().join("out-zstd");
    fs::create_dir_all(&out).unwrap();
    assert!(unpack(&p, &out).unwrap().problems.is_empty());
    assert_eq!(&fs::read(out.join("a/numbers.csv")).unwrap(), data);
}

/// How many ways each sample is damaged; set CREEL_DAMAGE for a long run.
#[test]
fn damage_never_crashes() {
    let rounds: u64 = std::env::var("CREEL_DAMAGE").ok().and_then(|n| n.parse().ok()).unwrap_or(12);
    let root = samples();
    let names: Vec<PathBuf> = fs::read_dir(root.join("open")).unwrap().map(|e| e.unwrap().path()).collect();
    std::panic::set_hook(Box::new(|_| {}));
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(p) = names.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let good = fs::read(p).unwrap();
                    let name = p.file_name().unwrap().to_string_lossy().into_owned();
                    // Where there is anything to damage at all.
                    let busy: Vec<usize> = (0..good.len()).step_by(64).filter(|&i| good[i..good.len().min(i + 64)].iter().any(|b| *b != 0)).collect();
                    for round in 0..rounds {
                        let mut x = round.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ name.len() as u64 ^ (good.len() as u64) << 20 | 1;
                        let mut rnd = || {
                            x ^= x << 13;
                            x ^= x >> 7;
                            x ^= x << 17;
                            (x >> 16) as usize
                        };
                        let mut bad = good.clone();
                        for _ in 0..1 + rnd() % 6 {
                            // Half of it in the first blocks, where the tables are.
                            let k = if rnd() % 2 == 0 { rnd() % busy.len() } else { rnd() % busy.len().min(40) };
                            let at = (busy[k] + rnd() % 64).min(bad.len() - 1);
                            bad[at] = [0, 0xFF, 0x80, rnd() as u8][rnd() % 4];
                        }
                        if round % 5 == 4 {
                            bad.truncate(rnd() % bad.len());
                        }
                        let t = Instant::now();
                        let s = Source::memory(&name, bad);
                        let ctx = Ctx::default();
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if let Ok(mut a) = open(&s, Some("sesame"), &ctx) {
                                let want = vec![true; a.entries().len()];
                                let _ = a.read(&want, &ctx, &mut Stop(TestSink::default(), 0));
                            }
                        }));
                        assert!(r.is_ok(), "{name}, round {round}: crashed");
                        assert!(t.elapsed() < Duration::from_secs(20), "{name}, round {round}: took {:?}", t.elapsed());
                    }
                }
            });
        }
    });
    let _ = std::panic::take_hook();
}

/// Gives up after 64 MB, as damaged sizes can be anything.
struct Stop(TestSink, u64);

impl Sink for Stop {
    fn begin(&mut self, i: usize) -> Result<()> {
        self.0.begin(i)
    }
    fn data(&mut self, d: &[u8]) -> Result<()> {
        self.1 += d.len() as u64;
        if self.1 > 64 << 20 { Err(Error::Cancelled) } else { Ok(()) }
    }
    fn end(&mut self, i: usize, r: Result<()>) -> Result<()> {
        self.0.end(i, r)
    }
}
