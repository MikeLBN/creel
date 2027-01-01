fn main() {
    println!("cargo:rerun-if-changed=res");
    println!("cargo:rerun-if-env-changed=CREEL_VERSION");
    println!("cargo:rerun-if-env-changed=CREEL_MENU");
    if std::env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    // The part that goes into Explorer's menu, from the folder "menu". Without
    // it the program lacks only that menu.
    let to = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("menu.dll");
    let menu = std::env::var("CREEL_MENU").ok().inspect(|m| println!("cargo:rerun-if-changed={m}"));
    std::fs::write(to, menu.map(|m| std::fs::read(m).expect("CREEL_MENU")).unwrap_or_default()).unwrap();
    let v = std::env::var("CREEL_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    let mut n = v.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).chain([0, 0, 0, 0]);
    let packed = (0..4).fold(0u64, |a, _| a << 16 | n.next().unwrap());
    let mut r = winresource::WindowsResource::new();
    r.set_icon("res/creel.ico")
        .set_manifest_file("res/creel.manifest")
        .set("ProductName", "Creel")
        .set("FileDescription", "Creel")
        .set("LegalCopyright", "Made by Claude, directed by MikeLBN")
        .set("FileVersion", &v)
        .set("ProductVersion", &v)
        .set_version_info(winresource::VersionInfo::FILEVERSION, packed)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, packed);
    r.compile().expect("resources");
}
