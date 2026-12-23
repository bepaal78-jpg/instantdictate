fn main() {
    println!("cargo:rerun-if-changed=assets");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/blitztext.ico")
            .set_manifest_file("assets/blitztext.manifest")
            .set("ProductName", "Blitztext")
            .set("FileDescription", "Blitztext")
            .compile()
            .expect("resource compilation failed");
    }
}
