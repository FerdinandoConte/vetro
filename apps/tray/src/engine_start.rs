//! When the tray starts the engine itself (ARCHITECTURE sections 5.5 and 14). Autostart runs only the
//! tray, because the engine is a console program that would flash a window at logon; the tray starts it
//! hidden. The decision is a pure function so it is tested on every OS; the spawn is in `app.rs`.

use std::io::ErrorKind;

/// `pipe_error` is the kind of error opening the engine's pipe gave (`None`: it opened).
///
/// Only when the pipe does not exist (`NotFound`): a refused or busy pipe means an engine is running
/// (or another user's is), and starting a second one would only make it exit. Only release builds: a
/// development tray never starts an engine of its own (the owner starts one with the flags needed).
/// Only when the engine exe is there, next to the tray.
pub fn should_start_engine(
    release_build: bool,
    pipe_error: Option<ErrorKind>,
    engine_exe_exists: bool,
) -> bool {
    release_build && engine_exe_exists && pipe_error == Some(ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_only_for_a_missing_pipe_in_a_release_build_with_the_exe_present() {
        assert!(should_start_engine(true, Some(ErrorKind::NotFound), true));
    }

    #[test]
    fn never_in_a_debug_build() {
        assert!(!should_start_engine(false, Some(ErrorKind::NotFound), true));
    }

    #[test]
    fn never_when_the_pipe_opened_or_exists_but_refuses() {
        assert!(!should_start_engine(true, None, true));
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::ConnectionRefused,
            ErrorKind::WouldBlock,
            ErrorKind::Other,
        ] {
            assert!(!should_start_engine(true, Some(kind), true), "{kind:?}");
        }
    }

    #[test]
    fn never_without_the_engine_exe() {
        assert!(!should_start_engine(true, Some(ErrorKind::NotFound), false));
    }
}
