fn main() {
    #[cfg(windows)]
    {
        // tauri-build 2.6 looks for `<target>/<profile>/build/build` when it copies WebView2Loader.dll
        // for the GNU toolchain. With cargo's new build-dir layout (`build/<pkg>/<hash>/out`) its
        // guess of the target dir is one level off, and a missing folder fails the build with
        // "path not found". Creating it is harmless (MSVC never reads it).
        let out = std::env::var_os("OUT_DIR").map(std::path::PathBuf::from);
        if let Some(dir) = out.as_deref().and_then(|o| o.ancestors().nth(3)) {
            let _ = std::fs::create_dir_all(dir.join("build"));
        }
        tauri_build::build();
    }
}
