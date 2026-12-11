fn main() {
    #[cfg(windows)]
    {
        // shortcut: tauri-build 2.6 guesses the target dir one level off under cargo's new
        // build-dir layout; delete this and the DLL copy in tools/run-tray.ps1 once tauri-build
        // handles it.
        let out = std::env::var_os("OUT_DIR").map(std::path::PathBuf::from);
        if let Some(dir) = out.as_deref().and_then(|o| o.ancestors().nth(3)) {
            let _ = std::fs::create_dir_all(dir.join("build"));
        }
        tauri_build::build();
    }
}
