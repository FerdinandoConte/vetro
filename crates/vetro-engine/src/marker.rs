//! The marker file of the virtual monitor (ADR-0021): what the engine must still know after it
//! was killed. `{"v":1,"before":"off|duplicate|extended","places":[[<monitor>,<x>,<y>],...],
//! "left":"<layout>"|null}`, written before the engine changes the desktop and deleted once the
//! monitor is back to how it was. Files from before #162 have no `places`.
//!
//! Read strictly. A file that is not exactly this says nothing, so nothing is changed for it.

use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::Path;
use vetro_display::Preset;

const VERSION: u32 = 1;
/// A monitor takes about 40 bytes.
const MAX_FILE: u64 = 4096;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marker {
    v: u32,
    /// How the monitor was before Vetro used it.
    #[serde(with = "Before")]
    pub before: Preset,
    /// Where the owner's monitors were then (`Snapshot::places`).
    #[serde(default)]
    pub places: Vec<(u32, i32, i32)>,
    /// The layout Vetro made (`Snapshot::layout`); `None` while it is changing the desktop.
    pub left: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Preset")]
enum Before {
    #[serde(rename = "off")]
    PanelOnly,
    #[serde(rename = "duplicate")]
    Duplicate,
    #[serde(rename = "extended")]
    Extend,
}

impl Marker {
    pub fn new(before: Preset, left: Option<String>) -> Self {
        Self {
            v: VERSION,
            before,
            places: Vec::new(),
            left,
        }
    }

    /// `None`: no file. `InvalidData`: not a marker of this version.
    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        let mut bytes = Vec::new();
        match std::fs::File::open(path) {
            Ok(f) => f.take(MAX_FILE + 1).read_to_end(&mut bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        parse(&bytes)
            .map(Some)
            .map_err(|why| io::Error::new(io::ErrorKind::InvalidData, why))
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        crate::paired::replace(path, &json)
    }
}

fn parse(bytes: &[u8]) -> Result<Marker, &'static str> {
    if bytes.len() as u64 > MAX_FILE {
        return Err("marker too large");
    }
    let m: Marker = serde_json::from_slice(bytes).map_err(|_| "not a marker")?;
    if m.v != VERSION {
        return Err("marker of another version");
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn only_the_exact_shape_is_a_marker() {
        let good = br#"{"v":1,"before":"duplicate","left":null}"#;
        assert_eq!(parse(good), Ok(Marker::new(Preset::Duplicate, None)));
        for bad in [
            "",
            "{}",
            r#"{"v":2,"before":"off","left":null}"#,
            r#"{"v":1,"before":"on","left":null}"#,
            r#"{"v":1,"before":"off","left":null,"more":1}"#,
            r#"{"v":1,"before":"off","left":"#,
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(parse(&[b' '; MAX_FILE as usize + 1]).is_err());
    }

    proptest! {
        #[test]
        fn any_marker_round_trips(
            before in prop::sample::select(vec![Preset::PanelOnly, Preset::Duplicate, Preset::Extend]),
            left in prop::option::of(".{0,200}"),
            places in prop::collection::vec(any::<(u32, i32, i32)>(), 0..9),
        ) {
            let mut m = Marker::new(before, left);
            m.places = places;
            prop_assert_eq!(parse(&serde_json::to_vec(&m).unwrap()), Ok(m));
        }

        #[test]
        fn any_bytes_are_read_without_a_panic(bytes in prop::collection::vec(any::<u8>(), 0..300)) {
            let _ = parse(&bytes);
        }
    }
}
