fn main() {
    println!("cargo:rerun-if-changed=assets");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/instantdictate.ico")
            .set_manifest_file("assets/instantdictate.manifest")
            .set("ProductName", "InstantDictate")
            .set("FileDescription", "InstantDictate")
            .compile()
            .expect("resource compilation failed");
    }
}
