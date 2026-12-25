//! The bitrate cap the user set, on disk (ARCHITECTURE section 5.6): `settings.json` next to the
//! identity, `{"v":1,"bitrate_kbps":<1000..=500000>}`. Without the file the default applies, so
//! a later default reaches everybody who never set a cap.
//!
//! Read strictly, but a file that is not exactly this only costs the setting: the engine says so
//! and starts with the default. Written whole or not at all, like `paired.json`.

use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::Path;
use vetro_ipc::{BITRATE_KBPS_MAX, BITRATE_KBPS_MIN};

const VERSION: u32 = 1;
const MAX_FILE: u64 = 4096;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    v: u32,
    bitrate_kbps: u32,
}

/// The saved cap, or why there is none to use.
pub fn load(path: &Path) -> Result<u32, String> {
    let mut bytes = Vec::new();
    match std::fs::File::open(path).and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes)) {
        Ok(_) => parse(&bytes).map_err(|why| format!("{}: {why}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err("none saved".into()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn parse(bytes: &[u8]) -> Result<u32, &'static str> {
    if bytes.len() as u64 > MAX_FILE {
        return Err("file too large");
    }
    let f: File = serde_json::from_slice(bytes).map_err(|_| "not a settings file")?;
    if f.v != VERSION {
        return Err("unknown version");
    }
    if !(BITRATE_KBPS_MIN..=BITRATE_KBPS_MAX).contains(&f.bitrate_kbps) {
        return Err("bitrate_kbps out of range 1000..=500000");
    }
    Ok(f.bitrate_kbps)
}

pub fn save(path: &Path, bitrate_kbps: u32) -> io::Result<()> {
    let v = VERSION;
    let json = serde_json::to_vec(&File { v, bitrate_kbps }).map_err(io::Error::other)?;
    crate::paired::replace(path, &json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_crash_while_saving_leaves_the_old_cap_and_the_next_save_works() {
        let dir = std::env::temp_dir().join(format!("vetro-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (path, tmp) = (dir.join("settings.json"), dir.join("settings.json.tmp"));
        assert_eq!(load(&path), Err("none saved".into()));
        save(&path, 20_000).unwrap();
        // Killed before the rename: half a file under the temporary name.
        std::fs::write(&tmp, br#"{"v":1,"bitr"#).unwrap();
        assert_eq!(load(&path), Ok(20_000));
        save(&path, 80_000).unwrap();
        assert_eq!(load(&path), Ok(80_000));
        assert!(!tmp.exists());
        // A save that fails keeps the old cap too.
        std::fs::create_dir(&tmp).unwrap();
        assert!(save(&path, 30_000).is_err());
        assert_eq!(load(&path), Ok(80_000));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn strict_format() {
        assert_eq!(parse(br#"{"v":1,"bitrate_kbps":1000}"#), Ok(1_000));
        for bad in [
            "",
            "20000",
            r#"{"v":1}"#,
            r#"{"v":2,"bitrate_kbps":20000}"#,
            r#"{"bitrate_kbps":20000}"#,
            r#"{"v":1,"bitrate_kbps":20000,"x":0}"#,
            r#"{"v":1,"bitrate_kbps":"20000"}"#,
            r#"{"v":1,"bitrate_kbps":-1}"#,
            r#"{"v":1,"bitrate_kbps":4294987296}"#,
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
        let long = format!(r#"{{"v":1,"bitrate_kbps":20000{}}}"#, " ".repeat(4096));
        assert_eq!(parse(long.as_bytes()), Err("file too large"));
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(b in proptest::collection::vec(any::<u8>(), 0..256)) {
            let _ = parse(&b);
        }

        #[test]
        fn exactly_the_caps_in_range_are_read_back(
            kbps in prop_oneof![any::<u32>(), 0..600_000u32, Just(999), Just(500_000), Just(500_001)],
        ) {
            let json = serde_json::to_vec(&File { v: VERSION, bitrate_kbps: kbps }).unwrap();
            prop_assert_eq!(parse(&json).ok(), (1_000..=500_000).contains(&kbps).then_some(kbps));
        }
    }
}
