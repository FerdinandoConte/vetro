//! Checks of the transport invariants (`docs/quality/invariants.md`, ids `T-*`).

use crate::pairing::{PAIR_TOKEN_TTL, Trust};
use crate::{Error, Fingerprint, close_code};
use proptest::prelude::*;
use std::time::{Duration, Instant};
use vetro_protocol::messages::PairToken;

/// `n` cases, or `PROPTEST_CASES` when set (a deep run: `PROPTEST_CASES=100000`).
fn cases(n: u32) -> ProptestConfig {
    let d = ProptestConfig::default();
    match std::env::var_os("PROPTEST_CASES") {
        Some(_) => d,
        None => ProptestConfig { cases: n, ..d },
    }
}

fn closed_with(code: u64) -> Error {
    quinn::ConnectionError::ApplicationClosed(quinn::ApplicationClose {
        error_code: quinn::VarInt::from_u64(code).expect("a varint"),
        reason: bytes::Bytes::new(),
    })
    .into()
}

/// T-1: every application close code below 2^17, and every code that shares its low 32 bits
/// with one of ours, is classified: only 2, 4 and 5 get their own error.
#[test]
fn t1_close_codes_exhaustive_below_2_pow_17() {
    let check = |code: u64| {
        let e = closed_with(code);
        let own = match code {
            c if c == u64::from(close_code::NOT_PAIRED) => matches!(e, Error::NotPaired),
            c if c == u64::from(close_code::HOST_ERROR) => matches!(e, Error::HostError),
            c if c == u64::from(close_code::HOST_SETUP) => matches!(e, Error::HostSetup),
            _ => matches!(e, Error::Connection(_)),
        };
        assert!(own, "{code}: {e:?}");
    };
    (0..1u64 << 17).for_each(check);
    for high in [1u64 << 32, 1 << 40, 1 << 61] {
        for low in 0..8 {
            check(high | low);
        }
    }
    check(quinn::VarInt::MAX.into_inner());
}

#[derive(Debug, Clone)]
enum Op {
    Start,
    Stop,
    /// Moves the clock on by this many seconds.
    Wait(u16),
    /// Redeems token `n` of those issued (or a never-issued one past the end) for client `fp`.
    Redeem(usize, u8),
    /// A client that is already paired brings token `n`.
    UseUp(usize),
    Matches(usize),
    Unpair(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => Just(Op::Start),
        1 => Just(Op::Stop),
        2 => (0u16..400).prop_map(Op::Wait),
        4 => (0usize..6, 0u8..4).prop_map(|(t, f)| Op::Redeem(t, f)),
        2 => (0usize..6).prop_map(Op::UseUp),
        2 => (0usize..6).prop_map(Op::Matches),
        1 => (0u8..4).prop_map(Op::Unpair),
    ]
}

proptest! {
    #![proptest_config(cases(512))]

    /// T-2: the pairing token, against a model (ARCHITECTURE section 8). At most one token is
    /// live; it works only before `issued + TTL`, only until it is redeemed or used up by a paired
    /// client once, a newer token is issued or pairing stops; a wrong or stale token changes
    /// nothing; the pin set changes only by a successful redeem (adds that client) or an unpair
    /// (removes it); and an unknown certificate may pass the handshake exactly while a token is
    /// live.
    #[test]
    fn t2_pairing_token_matches_its_model(ops in proptest::collection::vec(op(), 0..60)) {
        let trust = Trust::default();
        let mut now = Instant::now();
        let mut issued: Vec<PairToken> = Vec::new();
        // Model: the live token's index and expiry, and the pinned clients.
        let mut live: Option<(usize, Instant)> = None;
        let mut pins = [false; 4];
        let mut used: Vec<u32> = Vec::new();
        let fp = |f: u8| Fingerprint([f + 1; 32]);
        for op in ops {
            if live.is_some_and(|(_, exp)| now >= exp) {
                live = None;
            }
            match op {
                Op::Start => {
                    issued.push(trust.start_pairing(now).expect("random"));
                    used.push(0);
                    live = Some((issued.len() - 1, now + PAIR_TOKEN_TTL));
                }
                Op::Stop => {
                    trust.stop_pairing();
                    live = None;
                }
                Op::Wait(s) => now += Duration::from_secs(u64::from(s)),
                Op::Redeem(t, f) => {
                    let token = issued.get(t).cloned().unwrap_or(PairToken([0xEE; 16]));
                    let want = live.is_some_and(|(i, _)| i == t);
                    prop_assert_eq!(trust.redeem(&token, fp(f), now), want, "{:?}", op);
                    if want {
                        live = None;
                        pins[usize::from(f)] = true;
                        used[t] += 1;
                        prop_assert_eq!(used[t], 1, "a token works once");
                    }
                }
                Op::UseUp(t) => {
                    let token = issued.get(t).cloned().unwrap_or(PairToken([0xEE; 16]));
                    let want = live.is_some_and(|(i, _)| i == t);
                    prop_assert_eq!(trust.use_up(&token, now), want, "{:?}", op);
                    if want {
                        live = None;
                        used[t] += 1;
                        prop_assert_eq!(used[t], 1, "a token works once");
                    }
                }
                Op::Matches(t) => {
                    let token = issued.get(t).cloned().unwrap_or(PairToken([0xEE; 16]));
                    let want = live.is_some_and(|(i, _)| i == t);
                    prop_assert_eq!(trust.token_matches(&token, now), want);
                }
                Op::Unpair(f) => {
                    prop_assert_eq!(trust.unpair(&fp(f)), pins[usize::from(f)]);
                    pins[usize::from(f)] = false;
                }
            }
            if live.is_some_and(|(_, exp)| now >= exp) {
                live = None;
            }
            if let Some((_, exp)) = live {
                prop_assert!(exp.duration_since(now) <= PAIR_TOKEN_TTL);
            }
            prop_assert_eq!(trust.pairing_open(now), live.is_some());
            for f in 0..4u8 {
                prop_assert_eq!(trust.is_paired(&fp(f)), pins[usize::from(f)]);
            }
            prop_assert_eq!(trust.paired().len(), pins.iter().filter(|p| **p).count());
        }
    }
}

/// T-3: the TTL edge, to the nanosecond: a token works at `issued + TTL - 1 ns` and not at
/// `issued + TTL`.
#[test]
fn t3_token_expiry_edge() {
    let t = Trust::default();
    let now = Instant::now();
    let token = t.start_pairing(now).unwrap();
    let edge = now + PAIR_TOKEN_TTL;
    assert!(t.token_matches(&token, edge - Duration::from_nanos(1)));
    assert!(!t.token_matches(&token, edge));
    assert!(!t.redeem(&token, Fingerprint([9; 32]), edge));
    // Expired once means gone, even if the clock reads earlier again.
    assert!(!t.token_matches(&token, now));
}
