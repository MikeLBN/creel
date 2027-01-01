fn main() {
    println!("cargo:rerun-if-changed=../res/creel.ico");
    if std::env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    let mut r = winresource::WindowsResource::new();
    r.set_icon("../res/creel.ico").set("ProductName", "Creel").set("FileDescription", "Creel in Explorer's menu").set("LegalCopyright", "Made by Claude, directed by MikeLBN");
    r.compile().expect("resources");
}
