// No console window for the tray.
#![cfg_attr(windows, windows_subsystem = "windows")]

// The Tauri shell is here and not in the library, so the library's tests never link tauri
// (a test binary has no application manifest and fails to load with STATUS_ENTRYPOINT_NOT_FOUND).
#[cfg(windows)]
mod app;

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Vetro tray runs on Windows only.");
}
