//! Checks of the invariants the protocol code relies on but does not state where it uses them
//! (`docs/quality/invariants.md`, ids `P-*`). Exhaustive loops are proofs for the domain they
//! cover; the `proofs` module holds the `cargo kani` harnesses.

#[cfg(test)]
mod tests {
    use crate::datagram::{
        Datagram, FRAGMENT_HEADER_BYTES, FragmentHeader, FrameFlags, FrameInfo,
        VIDEO_DATAGRAM_OVERHEAD, decode_datagram,
    };
    use crate::discovery::HostAdvert;
    use crate::fragment::parity_count;
    use crate::messages::{
        Bye, ByeReason, Capabilities, ClientFrameTimes, CodecSupport, ControlMessage, CursorShape,
        Display, Hello, HostFrameTimes, InputMessage, MAX_CODECS, MAX_CURSOR_SIDE,
        MAX_INPUT_EVENTS, PairToken, PointerAction, PointerEvent, PointerTool, Profile,
        StreamMessage, TelemetryMessage, decode_framed, encode_framed,
    };
    use crate::reassembly::is_newer;
    use crate::version::{Version, negotiate};
    use crate::{
        DecodeError, Fragmenter, MAX_FRAGMENT_PAYLOAD, MAX_FRAGMENTS, MAX_FRAME_BYTES, PushOutcome,
        Reassembler, ReassemblerConfig,
    };
    use proptest::prelude::*;

    /// `n` cases, or `PROPTEST_CASES` when set (a deep run: `PROPTEST_CASES=100000`).
    fn cases(n: u32) -> ProptestConfig {
        let d = ProptestConfig::default();
        match std::env::var_os("PROPTEST_CASES") {
            Some(_) => d,
            None => ProptestConfig { cases: n, ..d },
        }
    }

    /// P-1: a flag byte is accepted exactly when it has no unknown bit, and keeps its bits.
    #[test]
    fn p1_flags_every_byte() {
        for b in 0..=u8::MAX {
            match FrameFlags::from_bits(b) {
                Some(f) => {
                    assert_eq!(b & !0b11, 0, "{b:#x} has an unknown bit");
                    assert_eq!(f.bits(), b);
                }
                None => assert_ne!(b & !0b11, 0, "{b:#x} refused"),
            }
        }
    }

    fn spec_ok(h: &FragmentHeader, payload: usize) -> bool {
        (1..=MAX_FRAGMENTS).contains(&h.frag_count)
            && u16::from(h.fec_parity) < h.frag_count
            && h.frag_index < h.frag_count
            && payload >= 2
            && payload.is_multiple_of(2)
            && payload <= MAX_FRAGMENT_PAYLOAD
    }

    /// P-2: `FragmentHeader::check` accepts exactly the specified headers, and an accepted one
    /// has at least one data fragment and `data + parity == count` (what reassembly indexes by).
    /// Every `(frag_count, fec_parity)` pair up to one past the limit, at the index edges.
    #[test]
    fn p2_header_check_every_count_and_parity() {
        let mut h = FragmentHeader {
            frame_id: 0,
            frag_index: 0,
            frag_count: 0,
            fec_parity: 0,
            flags: FrameFlags::empty(),
            capture_ts_us: 0,
        };
        for count in 0..=MAX_FRAGMENTS + 1 {
            for parity in 0..=u8::MAX {
                for index in [0, count.saturating_sub(1), count, u16::MAX] {
                    (h.frag_count, h.fec_parity, h.frag_index) = (count, parity, index);
                    let ok = h.check(2).is_ok();
                    assert_eq!(ok, spec_ok(&h, 2), "{h:?}");
                    if ok {
                        assert!(h.data_count() >= 1);
                        assert_eq!(h.data_count() + u16::from(h.fec_parity), h.frag_count);
                    }
                }
            }
        }
        (h.frag_count, h.fec_parity, h.frag_index) = (1, 0, 0);
        for payload in 0..=MAX_FRAGMENT_PAYLOAD + 2 {
            assert_eq!(h.check(payload).is_ok(), spec_ok(&h, payload), "{payload}");
        }
    }

    /// P-3: every datagram shorter than a video header is refused, never read past its end.
    #[test]
    fn p3_short_video_datagrams_are_truncated() {
        let buf = [0u8; VIDEO_DATAGRAM_OVERHEAD];
        for len in 0..VIDEO_DATAGRAM_OVERHEAD {
            assert_eq!(
                decode_datagram(&buf[..len]),
                Err(DecodeError::Truncated),
                "{len}"
            );
        }
        assert_eq!(FRAGMENT_HEADER_BYTES + 1, VIDEO_DATAGRAM_OVERHEAD);
    }

    /// P-4: parity count, for every data count a frame can have and every percentage.
    #[test]
    fn p4_parity_every_data_count_and_percent() {
        for pct in 0..=u8::MAX {
            let mut prev = 0;
            for data in 1..=usize::from(MAX_FRAGMENTS) {
                let p = parity_count(data, pct);
                assert!(p <= 255, "{data} {pct}");
                assert!(p >= prev, "monotone in data: {data} {pct}");
                if pct > 0 {
                    assert!(p >= 1, "any non-zero percentage protects one loss");
                }
                if p < 255 {
                    assert!(p * 100 >= data * usize::from(pct), "rounded up");
                }
                // Also at the cap: never more than rounding up asks for.
                assert!(p == 0 || (p - 1) * 100 < data * usize::from(pct));
                prev = p;
            }
        }
    }

    /// The fragmenter's layout of one frame, read from its datagrams.
    fn layout(frame: &[u8], max_datagram: usize, fec: u8) -> Option<(usize, usize, usize)> {
        let mut f = Fragmenter::new();
        let dgrams: Vec<Vec<u8>> = f
            .fragment(FrameInfo::default(), frame, max_datagram, fec)
            .ok()?
            .map(<[u8]>::to_vec)
            .collect();
        let len = dgrams[0].len();
        assert!(dgrams.iter().all(|d| d.len() == len), "equal sizes");
        assert!(len <= max_datagram, "within the path's datagram size");
        let Ok(Datagram::Video { header, payload }) = decode_datagram(&dgrams[0]) else {
            panic!("the first fragment must decode");
        };
        assert_eq!(usize::from(header.frag_count), dgrams.len());
        Some((
            usize::from(header.data_count()),
            usize::from(header.fec_parity),
            payload.len(),
        ))
    }

    /// P-5: fragment layout. For every frame length up to 1 KiB and every datagram size from
    /// below the smallest usable one to 64 bytes plus a few real MTUs: shards are even, within the
    /// datagram, hold the frame with its 4-byte prefix, pad by less than two bytes per shard,
    /// and stay within the frame limits.
    #[test]
    fn p5_fragment_layout_on_a_grid() {
        let frame = vec![0xA5u8; 1024];
        let sizes = (20..=64).chain([1200, 1252, 1472, 65_535 + 19, 70_000]);
        for max in sizes {
            for len in 0..=frame.len() {
                let Some((data, parity, shard)) = layout(&frame[..len], max, 0) else {
                    // Only a datagram with no room for 2 payload bytes, or too many fragments.
                    let room = max.saturating_sub(VIDEO_DATAGRAM_OVERHEAD) & !1;
                    assert!(
                        room == 0 || (len + 4).div_ceil(room) > usize::from(MAX_FRAGMENTS),
                        "{len} {max}"
                    );
                    continue;
                };
                assert_eq!(parity, 0);
                assert!(shard >= 2 && shard.is_multiple_of(2), "{len} {max}");
                assert!(shard + VIDEO_DATAGRAM_OVERHEAD <= max, "{len} {max}");
                assert!(data * shard >= len + 4, "{len} {max}");
                assert!(data * shard - (len + 4) < 2 * data, "padding {len} {max}");
                assert!(data <= usize::from(MAX_FRAGMENTS));
                assert!(data * shard <= MAX_FRAME_BYTES);
            }
        }
    }

    proptest! {
        #![proptest_config(cases(256))]

        /// P-5 with parity, and P-6: whatever the fragmenter emits, the reassembler takes as
        /// consistent and within its limits (the two sides share the limits).
        #[test]
        fn p6_every_fragmented_frame_reassembles(
            len in 0usize..200_000,
            max in 21usize..=1500,
            fec in 0u8..=100,
        ) {
            let frame: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            let mut f = Fragmenter::new();
            let Ok(dgrams) = f.fragment(FrameInfo::default(), &frame, max, fec) else {
                return Ok(());
            };
            let dgrams: Vec<Vec<u8>> = dgrams.map(<[u8]>::to_vec).collect();
            let mut r = Reassembler::new(ReassemblerConfig::for_refresh(120_000));
            let mut done = false;
            for d in &dgrams {
                let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
                    panic!("fragment does not decode");
                };
                prop_assert!(header.frag_count as usize * payload.len() <= MAX_FRAME_BYTES);
                match r.push(0, &header, payload) {
                    Ok(PushOutcome::Complete(got)) => {
                        prop_assert_eq!(got.data, &frame[..]);
                        done = true;
                    }
                    Ok(_) => {}
                    Err(e) => prop_assert!(false, "{e:?}"),
                }
            }
            prop_assert!(done);
        }
    }

    /// Frame bytes by id, and the datagrams that reach the client as `(frame id, bytes)`.
    type Link = (Vec<Vec<u8>>, Vec<(u32, Vec<u8>)>);

    /// A host that numbers frames +1 per frame (ADR-0019) behind a lossy, reordering,
    /// duplicating link.
    fn link(
        sizes: &[usize],
        fec: u8,
        loss: &[bool],
        swaps: &[(usize, usize)],
        dups: &[usize],
    ) -> Link {
        let mut frames = Vec::new();
        let mut wire = Vec::new();
        let mut f = Fragmenter::new();
        for (id, &len) in sizes.iter().enumerate() {
            let id = id as u32;
            let frame: Vec<u8> = (0..len).map(|i| (i as u32 ^ id) as u8).collect();
            let info = FrameInfo {
                frame_id: id,
                flags: FrameFlags::empty(),
                capture_ts_us: u64::from(id) * 8333,
            };
            for d in f.fragment(info, &frame, 600, fec).expect("fits") {
                wire.push((id, d.to_vec()));
            }
            frames.push(frame);
        }
        // Frame 0 arrives whole and first: it is the reference the loss count starts from.
        let first = wire.iter().take_while(|(id, _)| *id == 0).count();
        let mut rest: Vec<(u32, Vec<u8>)> = wire.split_off(first);
        for &(a, b) in swaps {
            if rest.is_empty() {
                break;
            }
            // Local reordering only: at most 8 datagrams apart.
            let a = a % rest.len();
            let b = (a + b % 8).min(rest.len() - 1);
            rest.swap(a, b);
        }
        for &d in dups {
            if !rest.is_empty() {
                let i = d % rest.len();
                let copy = rest[i].clone();
                rest.insert((i + 3).min(rest.len()), copy);
            }
        }
        let mut kept: Vec<(u32, Vec<u8>)> = wire;
        kept.extend(
            rest.into_iter()
                .enumerate()
                .filter(|(i, _)| !loss.get(*i).copied().unwrap_or(false))
                .map(|(_, d)| d),
        );
        (frames, kept)
    }

    proptest! {
        #![proptest_config(cases(64))]

        /// P-7 (reassembly, tested from outside): with a +1 host numbering and only local
        /// reordering, delivered frames come out with strictly increasing ids and their exact
        /// bytes, and every frame id up to the newest finished one is either delivered or counted
        /// lost, exactly once.
        #[test]
        fn p7_every_frame_is_delivered_or_lost_exactly_once(
            sizes in proptest::collection::vec(0usize..4000, 1..48),
            fec in prop_oneof![Just(0u8), 5u8..=25],
            loss in proptest::collection::vec(proptest::bool::weighted(0.15), 0..600),
            swaps in proptest::collection::vec((any::<usize>(), any::<usize>()), 0..40),
            dups in proptest::collection::vec(any::<usize>(), 0..10),
            step_us in 1u64..3000,
        ) {
            let (frames, wire) = link(&sizes, fec, &loss, &swaps, &dups);
            let mut r = Reassembler::new(ReassemblerConfig::for_refresh(120_000));
            let mut delivered: Vec<u32> = Vec::new();
            let mut now = 0;
            for (_, d) in &wire {
                now += step_us;
                let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
                    panic!("bad datagram");
                };
                match r.push(now, &header, payload) {
                    Ok(PushOutcome::Complete(got)) => {
                        let id = got.info.frame_id;
                        prop_assert_eq!(got.data, &frames[id as usize][..], "frame {}", id);
                        if let Some(&prev) = delivered.last() {
                            prop_assert!(id > prev, "{} after {}", id, prev);
                        }
                        delivered.push(id);
                    }
                    Ok(_) => {}
                    Err(e) => prop_assert!(false, "{e:?}"),
                }
            }
            // Let every frame still in flight time out.
            for _ in 0..8 {
                now += r.expire_period_us();
                r.expire(now);
            }
            let newest = delivered.iter().copied().chain(r.last_lost_frame()).max().unwrap();
            prop_assert_eq!(
                delivered.len() as u64 + r.lost_frames(),
                u64::from(newest) + 1,
                "delivered {:?} lost {} newest {}", delivered, r.lost_frames(), newest
            );
        }

        /// P-17 (#80, ADR-0019): `head` is done and `head + 1` in flight when a whole frame from
        /// `back` ids earlier arrives, then the rest of `head + 1`. Before ADR-0019 a `back` over
        /// 64 read as a numbering restart, and the rest of `head + 1` as about `back` lost frames.
        /// Up to 64 frame intervals after `head`: later the watchdog may act, by design.
        #[test]
        fn p17_a_backward_jump_loses_nothing(
            head: u32,
            back in prop_oneof![1u32..=2_000, 1u32..=1 << 31],
            now in 0u64..=64 * 8_333,
        ) {
            let mut f = Fragmenter::new();
            let mut frame = |id: u32, len: usize| -> Vec<Vec<u8>> {
                let info = FrameInfo { frame_id: id, flags: FrameFlags::empty(), capture_ts_us: 0 };
                f.fragment(info, &vec![1; len], 1200, 0).expect("fits").map(<[u8]>::to_vec).collect()
            };
            let next = head.wrapping_add(1);
            let in_flight = frame(next, 5_000);
            let mut wire = vec![(0, frame(head, 10).remove(0)), (now, in_flight[0].clone())];
            wire.extend(frame(head.wrapping_sub(back), 10).into_iter().map(|d| (now, d)));
            wire.extend(in_flight[1..].iter().map(|d| (now, d.clone())));

            let mut r = Reassembler::new(ReassemblerConfig::for_refresh(120_000));
            let mut delivered = Vec::new();
            for (at, d) in &wire {
                let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
                    panic!("bad datagram");
                };
                if let Ok(PushOutcome::Complete(got)) = r.push(*at, &header, payload) {
                    delivered.push(got.info.frame_id);
                }
            }
            for k in 1..=8 {
                r.expire(now + k * r.expire_period_us());
            }
            prop_assert_eq!(r.lost_frames(), 0, "delivered {:?}", delivered);
            prop_assert_eq!(delivered, [head, next]);
        }

        /// P-18: `is_newer` depends only on the wrapped distance, which
        /// `p18_is_newer_every_distance` covers in full.
        #[test]
        fn p18_is_newer_depends_only_on_the_distance(a: u32, b: u32) {
            prop_assert_eq!(is_newer(a, b), is_newer(a.wrapping_sub(b), 0));
        }
    }

    /// P-18: over all 2^32 distances, exactly one of two ids is newer, except when they are equal
    /// or 2^31 apart: then neither is.
    /// `cargo test --release -p vetro-protocol p18 -- --ignored`
    #[test]
    #[ignore = "over a minute in a debug build"]
    fn p18_is_newer_every_distance() {
        for d in 0..=u32::MAX {
            // Without it the optimiser folds the whole loop away.
            let d = std::hint::black_box(d);
            let (ahead, behind) = (is_newer(d, 0), is_newer(0, d));
            assert_eq!(ahead, (1..1 << 31).contains(&d), "{d}");
            assert_eq!(behind, d > 1 << 31, "{d}");
        }
    }

    /// P-8: the largest valid message of every stream fits its stream's limit, so encoding a
    /// valid message never fails with `TooLong` and the peer's limit never refuses it.
    #[test]
    fn p8_largest_valid_messages_fit_their_stream() {
        let side = MAX_CURSOR_SIDE;
        let px = usize::from(side) * usize::from(side) * 4;
        let codec = CodecSupport {
            profile: Profile::Av1Main,
            max_width: crate::messages::MAX_DIMENSION,
            max_height: crate::messages::MAX_DIMENSION,
            max_refresh_mhz: crate::messages::MAX_REFRESH_MHZ,
        };
        let control = [
            ControlMessage::CursorShape(CursorShape {
                width: side,
                height: side,
                hotspot_x: side - 1,
                hotspot_y: side - 1,
                rgba: vec![0xFF; px],
            }),
            ControlMessage::Capabilities(Capabilities {
                display: Some(Display {
                    width: crate::messages::MAX_DIMENSION,
                    height: crate::messages::MAX_DIMENSION,
                    refresh_mhz: crate::messages::MAX_REFRESH_MHZ,
                    density_dpi: u16::MAX,
                }),
                codecs: vec![codec; MAX_CODECS],
            }),
            ControlMessage::Hello(Hello {
                version: Version {
                    major: u16::MAX,
                    minor: u16::MAX,
                },
                pair_token: Some(PairToken([0xFF; 16])),
            }),
            ControlMessage::Bye(Bye {
                reason: ByeReason::ProtocolError,
            }),
        ];
        for m in &control {
            fits(m);
        }
        let ev = PointerEvent {
            client_ts_us: u64::MAX,
            pointer_id: u32::MAX,
            tool: PointerTool::Eraser,
            action: PointerAction::HoverExit,
            x: u16::MAX,
            y: u16::MAX,
            pressure: u16::MAX,
            tilt_x: -90,
            tilt_y: -90,
            rotation_deg: 359,
            buttons: PointerEvent::BUTTON_BARREL | PointerEvent::BUTTON_SECONDARY,
        };
        fits(&InputMessage::Batch(vec![ev; MAX_INPUT_EVENTS]));
        fits(&TelemetryMessage::HostFrame(HostFrameTimes {
            frame_id: u32::MAX,
            capture_us: u64::MAX,
            encode_start_us: u64::MAX,
            encode_end_us: u64::MAX,
            send_us: u64::MAX,
            encoded_bytes: u32::MAX,
        }));
        fits(&TelemetryMessage::ClientFrame(ClientFrameTimes {
            frame_id: u32::MAX,
            received_us: u64::MAX,
            decode_in_us: u64::MAX,
            decode_out_us: u64::MAX,
            rendered_us: u64::MAX,
            fec_recovered: u16::MAX,
        }));
    }

    fn fits<M: StreamMessage + PartialEq + core::fmt::Debug>(m: &M) {
        let mut buf = Vec::new();
        encode_framed(m, &mut buf).expect("a valid message encodes");
        assert!(buf.len() - 4 <= M::MAX_BYTES);
        let (back, used) = decode_framed::<M>(&buf).unwrap().unwrap();
        assert_eq!((&back, used), (m, buf.len()));
    }

    /// P-9: framing never waits for more than `4 + MAX_BYTES` bytes and never reads past
    /// `4 + len`. Every length prefix from 0 to one past the input stream's limit, with the
    /// body cut one byte short, complete, and followed by more bytes.
    #[test]
    fn p9_framing_every_length_prefix() {
        let max = InputMessage::MAX_BYTES;
        let mut buf = Vec::with_capacity(max + 16);
        for len in 0..=max + 1 {
            buf.clear();
            buf.extend_from_slice(&(len as u32).to_le_bytes());
            buf.resize(4 + len, 0);
            let full = decode_framed::<InputMessage>(&buf);
            if len > max {
                assert!(matches!(full, Err(DecodeError::TooLong { .. })), "{len}");
                assert!(decode_framed::<InputMessage>(&buf[..4]).is_err(), "{len}");
                continue;
            }
            if len > 0 {
                assert_eq!(
                    decode_framed::<InputMessage>(&buf[..3 + len]),
                    Ok(None),
                    "{len}"
                );
            }
            // An all-zero body is `Batch([])` (2 bytes) and refused as anything longer.
            match len {
                2 => assert_eq!(full, Ok(Some((InputMessage::Batch(vec![]), 6)))),
                _ => assert!(full.is_err(), "{len}"),
            }
            buf.extend_from_slice(&[0xEE; 8]);
            assert_eq!(
                decode_framed::<InputMessage>(&buf).is_ok(),
                len == 2,
                "{len}"
            );
        }
        for len in 0..4 {
            assert_eq!(decode_framed::<InputMessage>(&buf[..len]), Ok(None));
        }
    }

    fn advert(v: &[u8], fp: &[u8]) -> Option<HostAdvert> {
        HostAdvert::parse([("v", Some(v)), ("fp", Some(fp))]).ok()
    }

    /// P-10: the TXT version has one spelling per value. Every u16 written by `to_txt` parses
    /// back, and of every decimal string of 1 to 5 digits only the canonical ones parse.
    #[test]
    fn p10_txt_major_every_spelling() {
        let fp = [b'0'; 64];
        for major in 0..=u16::MAX {
            let s = major.to_string();
            assert_eq!(advert(s.as_bytes(), &fp).map(|a| a.major), Some(major));
        }
        let mut s = Vec::new();
        for digits in 1..=5u32 {
            for n in 0..10u32.pow(digits) {
                s.clear();
                s.extend(format!("{n:0w$}", w = digits as usize).bytes());
                let canonical = n.to_string().len() == s.len() && n <= u32::from(u16::MAX);
                let got = advert(&s, &fp);
                assert_eq!(got.is_some(), canonical, "{}", String::from_utf8_lossy(&s));
                if let Some(a) = got {
                    assert_eq!(a.major.to_string().as_bytes(), &s[..]);
                }
            }
        }
    }

    /// P-11: the TXT fingerprint accepts exactly lowercase hex. Every pair of bytes in the
    /// first position (the parser handles every position alike).
    #[test]
    fn p11_txt_fingerprint_every_first_pair() {
        let hex = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        let mut fp = [b'0'; 64];
        for hi in 0..=u8::MAX {
            for lo in 0..=u8::MAX {
                (fp[0], fp[1]) = (hi, lo);
                let want = hex(hi).zip(hex(lo)).map(|(h, l)| h << 4 | l);
                assert_eq!(advert(b"1", &fp).map(|a| a.fingerprint[0]), want);
            }
        }
        for len in (0..64).chain(65..=130) {
            assert!(advert(b"1", &vec![b'a'; len]).is_none(), "{len}");
        }
    }

    /// P-12: negotiation, for every pair of minors around the real ones and every major pair
    /// that matters: symmetric, never above either side, refused exactly on a major mismatch.
    #[test]
    fn p12_negotiation_small_domain() {
        for (ma, mb) in [(0, 0), (1, 1), (1, 2), (u16::MAX, u16::MAX), (u16::MAX, 0)] {
            for a in 0..=64 {
                for b in 0..=64 {
                    let (x, y) = (
                        Version {
                            major: ma,
                            minor: a,
                        },
                        Version {
                            major: mb,
                            minor: b,
                        },
                    );
                    let (l, r) = (negotiate(x, y), negotiate(y, x));
                    assert_eq!(l.is_ok(), ma == mb);
                    assert_eq!(l.ok(), r.ok());
                    if let Ok(v) = l {
                        assert_eq!(
                            v,
                            Version {
                                major: ma,
                                minor: a.min(b)
                            }
                        );
                    }
                }
            }
        }
    }
}

/// Bounded model checking proofs. Run with `cargo kani -p vetro-protocol` (Kani is not part of
/// the default toolchain; see `docs/quality/invariants.md`).
#[cfg(kani)]
mod proofs {
    use crate::datagram::{
        Datagram, FragmentHeader, FrameFlags, KIND_VIDEO, VIDEO_DATAGRAM_OVERHEAD, decode_datagram,
    };
    use crate::fragment::parity_count;
    use crate::messages::PairToken;
    use crate::version::{Version, negotiate};
    use crate::{DecodeError, MAX_FRAGMENT_PAYLOAD, MAX_FRAGMENTS};

    #[kani::proof]
    fn p1_flags() {
        let b: u8 = kani::any();
        let f = FrameFlags::from_bits(b);
        assert_eq!(f.is_some(), b & !0b11 == 0);
        if let Some(f) = f {
            assert_eq!(f.bits(), b);
        }
    }

    /// Any header the type can hold: every field value, and every flags value `from_bits` gives.
    fn any_header() -> FragmentHeader {
        let flags = FrameFlags::from_bits(kani::any());
        kani::assume(flags.is_some());
        FragmentHeader {
            frame_id: kani::any(),
            frag_index: kani::any(),
            frag_count: kani::any(),
            fec_parity: kani::any(),
            flags: flags.unwrap(),
            capture_ts_us: kani::any(),
        }
    }

    #[kani::proof]
    fn p2_header_check() {
        let h = any_header();
        let payload: usize = kani::any();
        let ok = h.check(payload).is_ok();
        let spec = (1..=MAX_FRAGMENTS).contains(&h.frag_count)
            && u16::from(h.fec_parity) < h.frag_count
            && h.frag_index < h.frag_count
            && payload >= 2
            && payload % 2 == 0
            && payload <= MAX_FRAGMENT_PAYLOAD;
        assert_eq!(ok, spec);
        if ok {
            assert!(h.data_count() >= 1);
            assert_eq!(h.data_count() + u16::from(h.fec_parity), h.frag_count);
        }
    }

    /// Any video datagram of 1..=2048 bytes: shorter than the overhead is `Truncated`; an accepted
    /// one is consistent and its payload is exactly the bytes after the header. The bound is
    /// memory: at the largest datagram (65,553 bytes) the solver needs more than a runner has.
    #[kani::proof]
    #[kani::unwind(25)]
    fn p3_decode_video_datagram() {
        const N: usize = 2048;
        let mut buf: [u8; N] = kani::any();
        buf[0] = KIND_VIDEO;
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= buf.len());
        let decoded = decode_datagram(&buf[..len]);
        if len < VIDEO_DATAGRAM_OVERHEAD {
            assert!(matches!(decoded, Err(DecodeError::Truncated)));
        } else if let Ok(d) = decoded {
            let Datagram::Video { header, payload } = d else {
                panic!("a video datagram decoded as something else");
            };
            kani::cover!(payload.len() > 1024, "a large datagram is accepted");
            assert!(header.check(payload.len()).is_ok());
            assert_eq!(payload.len(), len - VIDEO_DATAGRAM_OVERHEAD);
            assert_eq!(payload.as_ptr(), buf[VIDEO_DATAGRAM_OVERHEAD..].as_ptr());
            assert!(header.frag_index < header.frag_count);
        }
    }

    /// Every valid header survives the wire: `write` then `decode_datagram` gives it back.
    #[kani::proof]
    #[kani::unwind(25)]
    fn p3_header_roundtrip() {
        let h = any_header();
        kani::assume(h.check(2).is_ok());
        let mut buf = [0u8; VIDEO_DATAGRAM_OVERHEAD + 2];
        h.write(buf.first_chunk_mut().unwrap());
        let Ok(Datagram::Video { header, payload }) = decode_datagram(&buf) else {
            panic!("a valid header was refused");
        };
        kani::cover!(
            header.frag_count == MAX_FRAGMENTS && header.flags.bits() == 0b11,
            "the largest frame and both flags are in"
        );
        assert_eq!(header, h);
        assert_eq!(payload.len(), 2);
    }

    #[kani::proof]
    fn p4_parity() {
        let data: usize = kani::any();
        let pct: u8 = kani::any();
        kani::assume(data >= 1 && data <= usize::from(MAX_FRAGMENTS));
        // True for every input (far below 2^64), so it excludes none: it spares the solver
        // multiplying out.
        kani::assume((data + 1) * usize::from(pct) == data * usize::from(pct) + usize::from(pct));
        let p = parity_count(data, pct);
        kani::cover!(p == 255 && pct < 100, "the cap is reached");
        assert!(p <= 255);
        assert!(pct == 0 || p >= 1);
        assert!(p == 255 || p * 100 >= data * usize::from(pct));
        assert!(p == 0 || (p - 1) * 100 < data * usize::from(pct));
        assert!(parity_count(data + 1, pct) >= p);
    }

    /// The constant-time comparison of pairing tokens is plain equality, for every two tokens.
    #[kani::proof]
    #[kani::unwind(17)]
    fn p20_pair_token_eq() {
        let (a, b): ([u8; 16], [u8; 16]) = (kani::any(), kani::any());
        let i: usize = kani::any();
        kani::assume(i < 16);
        if PairToken(a) == PairToken(b) {
            assert_eq!(a[i], b[i]);
        }
        assert!(PairToken(a) == PairToken(a));
    }

    #[kani::proof]
    fn p12_negotiation() {
        let a = Version {
            major: kani::any(),
            minor: kani::any(),
        };
        let b = Version {
            major: kani::any(),
            minor: kani::any(),
        };
        let (l, r) = (negotiate(a, b), negotiate(b, a));
        assert_eq!(l.is_ok(), a.major == b.major);
        assert_eq!(l.ok(), r.ok());
        if let Ok(v) = l {
            assert!(v.minor <= a.minor && v.minor <= b.minor);
            assert!(v.minor == a.minor || v.minor == b.minor);
        }
    }
}
