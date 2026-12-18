//! Paired client fingerprints on disk (ARCHITECTURE section 8): `paired.json` next to the
//! identity, `{"v":1,"paired":["<64 lowercase hex>", ...]}`.
//!
//! Read strictly: a file that is too large, not that exact shape, or lists a fingerprint twice
//! is an error and the engine refuses to start (it never overwrites it, as with the identity:
//! a silent reset would drop every pairing). Written atomically: a temporary file in the same
//! directory, flushed to disk, then renamed over the old one, so a crash leaves the old list
//! or the new one, never half of one.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::Path;
use vetro_transport::Fingerprint;

const VERSION: u32 = 1;
/// About 900 devices; anything bigger is not a file the engine wrote.
const MAX_FILE: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    v: u32,
    paired: Vec<String>,
}

/// The stored list; a missing file is an empty one.
pub fn load(path: &Path) -> io::Result<Vec<Fingerprint>> {
    let mut bytes = Vec::new();
    match std::fs::File::open(path) {
        Ok(f) => f.take(MAX_FILE + 1).read_to_end(&mut bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    parse(&bytes).map_err(|why| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: {why}; fix or delete it (deleting forgets every paired tablet)",
                path.display()
            ),
        )
    })
}

pub fn parse(bytes: &[u8]) -> Result<Vec<Fingerprint>, &'static str> {
    if bytes.len() as u64 > MAX_FILE {
        return Err("file too large");
    }
    let f: File = serde_json::from_slice(bytes).map_err(|_| "not a paired-devices file")?;
    if f.v != VERSION {
        return Err("unknown version");
    }
    let mut seen = HashSet::new();
    f.paired
        .iter()
        .map(|s| {
            let fp =
                vetro_ipc::parse_fingerprint(s).ok_or("fingerprint is not 64 lowercase hex")?;
            seen.insert(fp)
                .then_some(Fingerprint(fp))
                .ok_or("fingerprint listed twice")
        })
        .collect()
}

/// Replaces the stored list with `paired`.
pub fn save(path: &Path, paired: &[Fingerprint]) -> io::Result<()> {
    let mut list: Vec<String> = paired.iter().map(ToString::to_string).collect();
    list.sort();
    let json = serde_json::to_vec(&File {
        v: VERSION,
        paired: list,
    })
    .map_err(io::Error::other)?;
    replace(path, &json)
}

/// Writes the file whole or not at all.
pub(crate) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // Appended to the whole name: installer/hooks.nsh deletes these files by name.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    // Replaces an existing file (MoveFileExW with MOVEFILE_REPLACE_EXISTING on Windows).
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn fp(b: u8) -> Fingerprint {
        Fingerprint([b; 32])
    }

    #[test]
    fn save_then_load_round_trips_and_replaces() {
        let dir = std::env::temp_dir().join(format!("vetro-paired-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("paired.json");
        let _ = std::fs::remove_file(&path);
        assert_eq!(load(&path).unwrap(), vec![], "missing file: nothing paired");
        save(&path, &[fp(2), fp(1)]).unwrap();
        assert_eq!(load(&path).unwrap(), vec![fp(1), fp(2)]);
        save(&path, &[fp(2)]).unwrap();
        assert_eq!(load(&path).unwrap(), vec![fp(2)]);
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::write(&path, b"{}").unwrap();
        let e = load(&path).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("paired.json"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn strict_format() {
        let a = "ab".repeat(32);
        assert_eq!(
            parse(format!(r#"{{"v":1,"paired":["{a}"]}}"#).as_bytes()),
            Ok(vec![fp(0xab)])
        );
        assert_eq!(parse(br#"{"v":1,"paired":[]}"#), Ok(vec![]));
        for bad in [
            String::new(),
            "[]".into(),
            r#"{"v":2,"paired":[]}"#.into(),
            r#"{"paired":[]}"#.into(),
            r#"{"v":1,"paired":[],"x":0}"#.into(),
            format!(r#"{{"v":1,"paired":["{a}","{a}"]}}"#),
            format!(r#"{{"v":1,"paired":["{}"]}}"#, a.to_uppercase()),
            format!(r#"{{"v":1,"paired":["{}"]}}"#, &a[1..]),
            format!(r#"{{"v":1,"paired":[{}]}}"#, " ".repeat(MAX_FILE as usize)),
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:.80}");
        }
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(b in proptest::collection::vec(any::<u8>(), 0..256)) {
            let _ = parse(&b);
        }

        #[test]
        fn any_saved_list_parses_back(list in proptest::collection::hash_set(any::<[u8; 32]>(), 0..20)) {
            let mut fps: Vec<Fingerprint> = list.into_iter().map(Fingerprint).collect();
            let mut text: Vec<String> = fps.iter().map(ToString::to_string).collect();
            text.sort();
            let json = serde_json::to_vec(&File { v: VERSION, paired: text }).unwrap();
            let mut got = parse(&json).unwrap();
            got.sort_by_key(|f| f.0);
            fps.sort_by_key(|f| f.0);
            prop_assert_eq!(got, fps);
        }
    }
}
