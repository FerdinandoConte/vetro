//! Vetro tray (ADR-0011, ARCHITECTURE section 5.6). Everything but the Tauri shell is plain
//! Rust that builds and is tested on every OS; the shell (`app.rs`, Windows only, part of the
//! binary) wires it to the window, the tray icon and the named pipe.

pub mod conn;
pub mod core;
pub mod engine_start;
pub mod icon;
pub mod qr;
pub mod settings;
