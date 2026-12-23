//! Version resource of `vetro-engine.exe` (SignPath's metadata rule, issue #29). Version, company and
//! description come from Cargo.toml. Only the MSVC build, the one that ships: others stay as they were.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let env = |key| std::env::var(key).unwrap_or_default();
    if env("CARGO_CFG_TARGET_OS") != "windows" || env("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let authors = env("CARGO_PKG_AUTHORS");
    tauri_winres::WindowsResource::new()
        .set("ProductName", "Vetro")
        .set("CompanyName", &authors)
        .set("LegalCopyright", &authors)
        .compile()
        .expect("version resource");
}
