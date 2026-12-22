//! Checks of the tray IPC invariants (`docs/quality/invariants.md`, ids `IPC-*`).

use crate::{
    BITRATE_KBPS_MAX, BITRATE_KBPS_MIN, INVALID_PARAMS, MAX_MESSAGE, Request, hex,
    parse_fingerprint, parse_request,
};

/// IPC-1: the pipe's label check passes exactly the integrity levels Medium and above: every
/// RID of `S-1-16-<rid>` up to 2^17, and every two-letter SDDL alias.
#[cfg(windows)]
#[test]
fn ipc1_label_check_every_rid_and_alias() {
    use crate::pipe::label_at_least_medium;
    for rid in 0..=1u32 << 17 {
        let sddl = format!("S:(ML;;NWNR;;;S-1-16-{rid})");
        assert_eq!(label_at_least_medium(&sddl), rid >= 0x2000, "{sddl}");
    }
    for a in b'A'..=b'Z' {
        for b in b'A'..=b'Z' {
            let alias = String::from_utf8(vec![a, b]).unwrap();
            let want = matches!(alias.as_str(), "ME" | "MP" | "HI" | "SI");
            let sddl = format!("S:AI(ML;;NW;;;{alias})");
            assert_eq!(label_at_least_medium(&sddl), want, "{sddl}");
            // As ACE flags, known or not: refused.
            let sddl = format!("S:AI(ML;{alias};NW;;;ME)");
            assert!(!label_at_least_medium(&sddl), "{sddl}");
        }
    }
}

/// IPC-2: a fingerprint is exactly 64 lowercase hex digits. Every byte pair in the first
/// position, every length up to 130, and `hex` is its inverse.
#[test]
fn ipc2_fingerprint_every_first_pair_and_length() {
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut s = [b'7'; 64];
    for hi in 0..=u8::MAX {
        for lo in 0..=u8::MAX {
            (s[0], s[1]) = (hi, lo);
            let want = nib(hi).zip(nib(lo)).map(|(h, l)| h << 4 | l);
            let got = std::str::from_utf8(&s).ok().and_then(parse_fingerprint);
            assert_eq!(got.map(|f| f[0]), want, "{hi:#x} {lo:#x}");
            if let Some(f) = got {
                assert_eq!(hex(&f).as_bytes(), &s[..]);
            }
        }
    }
    for len in (0..64).chain(65..=130) {
        assert!(parse_fingerprint(&"a".repeat(len)).is_none(), "{len}");
    }
}

/// IPC-3: `settings.set` accepts exactly the documented bitrate range: every value from 0 to
/// 20 % past the maximum, and the u32/u64 edges.
#[test]
fn ipc3_bitrate_every_value() {
    let line = |b: u64| {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"settings.set","params":{{"bitrate_kbps":{b}}}}}"#
        )
    };
    let edges = [u64::from(u32::MAX), u64::from(u32::MAX) + 1, u64::MAX];
    for b in (0..=u64::from(BITRATE_KBPS_MAX) * 6 / 5).chain(edges) {
        let got = parse_request(line(b).as_bytes());
        let ok = (u64::from(BITRATE_KBPS_MIN)..=u64::from(BITRATE_KBPS_MAX)).contains(&b);
        match got {
            Ok((1, Request::SettingsSet { bitrate_kbps })) => {
                assert!(ok, "{b}");
                assert_eq!(u64::from(bitrate_kbps), b);
            }
            Err((Some(1), e)) => assert!(!ok && e.code == INVALID_PARAMS, "{b}"),
            other => panic!("{b}: {other:?}"),
        }
    }
}

/// IPC-4: a request is accepted up to exactly `MAX_MESSAGE` bytes, newline included (what the
/// engine's reader passes on), and refused one byte later.
#[test]
fn ipc4_request_length_edge() {
    let base = r#"{"jsonrpc":"2.0","id":7,"method":"status"}"#;
    for total in [
        base.len() + 1,
        MAX_MESSAGE - 1,
        MAX_MESSAGE,
        MAX_MESSAGE + 1,
        MAX_MESSAGE + 2,
    ] {
        let mut line = base.as_bytes().to_vec();
        line.resize(total - 1, b' ');
        line.push(b'\n');
        assert_eq!(line.len(), total);
        let ok = parse_request(&line).is_ok();
        assert_eq!(ok, total <= MAX_MESSAGE, "{total}");
    }
}
