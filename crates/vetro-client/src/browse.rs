//! The mDNS browse as the Kotlin app sees it (ARCHITECTURE section 6.2, JNI browse): opaque
//! handles and one text line per event. Platform-neutral so x86 tests cover it; the JNI
//! functions in `android::browse` only convert arguments and the returned string.
//!
//! Everything in an event comes from an unauthenticated LAN record. The name is sanitized and
//! bounded here; the fingerprint is only a hint for matching a stored pin (see
//! [`crate::discovery::paired_hosts`]): the pairing QR is the only source of a pin.

use crate::discovery::{Browser, HostEvent};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The line `browse_next` returns once the browse is over (stopped, unknown handle, or the
/// mDNS daemon ended): the app leaves its loop.
pub const END: &str = "E";

/// Longest name kept, in characters: a DNS label (the instance name) is at most 63 bytes.
pub const MAX_NAME_CHARS: usize = 63;

/// At most this many addresses per event; more is not a real host.
pub const MAX_ADDRS: usize = 8;

/// Objects handed out as opaque `jlong` handles. A handle is never reused, so a stale, doubled
/// or invented one finds nothing instead of freed memory.
pub struct Handles<T> {
    inner: Mutex<(i64, BTreeMap<i64, Arc<T>>)>,
}

impl<T> Handles<T> {
    pub const fn new() -> Self {
        Self {
            inner: Mutex::new((0, BTreeMap::new())),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (i64, BTreeMap<i64, Arc<T>>)> {
        // The map stays consistent whatever panicked while holding it.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new handle for `t`, never 0.
    pub fn insert(&self, t: T) -> i64 {
        let mut g = self.lock();
        g.0 += 1;
        let h = g.0;
        g.1.insert(h, Arc::new(t));
        h
    }

    pub fn get(&self, h: i64) -> Option<Arc<T>> {
        self.lock().1.get(&h).cloned()
    }

    pub fn remove(&self, h: i64) -> Option<Arc<T>> {
        self.lock().1.remove(&h)
    }
}

static BROWSERS: Handles<Browser> = Handles::new();

/// Starts a browse: a handle, or 0 when the mDNS daemon could not start.
pub fn browse_start() -> i64 {
    Browser::start().map_or(0, |b| BROWSERS.insert(b))
}

/// Waits up to `timeout_ms` (negative counts as 0) for the next event: its line, `None` on
/// timeout, [`END`] once the browse is over. Never holds the handle table while waiting, so a
/// `browse_stop` from another thread wakes it up, and that call already returns [`END`].
pub fn browse_next(handle: i64, timeout_ms: i32) -> Option<String> {
    let Some(b) = BROWSERS.get(handle) else {
        return Some(END.into());
    };
    let timeout = Duration::from_millis(u64::try_from(timeout_ms).unwrap_or(0));
    let event = b.next_event(timeout);
    // Checked after the wait: an event still queued when a stop ran is not reported.
    let live = BROWSERS.get(handle).is_some() && !b.is_stopped();
    next_line(event, live)
}

fn next_line(event: Option<HostEvent>, live: bool) -> Option<String> {
    match event {
        _ if !live => Some(END.into()),
        Some(e) => Some(encode(&e)),
        None => None,
    }
}

/// Stops the browse and forgets the handle. A second call, 0 or an unknown handle do nothing.
pub fn browse_stop(handle: i64) {
    if let Some(b) = BROWSERS.remove(handle) {
        b.stop();
    }
}

/// One event as a tab-separated line; the name has no control characters, so no tabs:
/// - `F\t<name>\t<fingerprint, 64 lowercase hex>\t<port>\t<ipv4>[,<ipv4>...]`
/// - `L\t<name>`
pub fn encode(e: &HostEvent) -> String {
    match e {
        HostEvent::Found(h) => {
            let mut s = format!("F\t{}\t", display_name(&h.name));
            for b in h.fingerprint {
                let _ = write!(s, "{b:02x}");
            }
            let _ = write!(s, "\t{}\t", h.port);
            for (i, ip) in h.addrs.iter().take(MAX_ADDRS).enumerate() {
                let sep = if i == 0 { "" } else { "," };
                let _ = write!(s, "{sep}{ip}");
            }
            s
        }
        HostEvent::Lost { name } => format!("L\t{}", display_name(name)),
    }
}

/// `name` safe to show and to split on: control, line-separator and bidi characters become
/// U+FFFD (a forged name must not reorder the text around it), at most [`MAX_NAME_CHARS`].
/// Found and Lost go through the same function, so their names still match.
pub fn display_name(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            c if c.is_control() => '\u{FFFD}',
            // Bidi marks and overrides, and the line/paragraph separators (not `Cc`).
            '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}' => '\u{FFFD}',
            c => c,
        })
        .take(MAX_NAME_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::DiscoveredHost;
    use proptest::prelude::*;
    use std::net::Ipv4Addr;

    fn host(name: &str, addrs: Vec<Ipv4Addr>) -> HostEvent {
        HostEvent::Found(DiscoveredHost {
            name: name.into(),
            fingerprint: core::array::from_fn(|i| i as u8 * 7 + 1),
            addrs,
            port: 47800,
        })
    }

    // The same lines are parsed in android/app/src/test/.../BrowseEventTest.kt.
    #[test]
    fn encodes_the_documented_lines() {
        let found = host(
            "My PC",
            vec![Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(192, 168, 1, 9)],
        );
        assert_eq!(
            encode(&found),
            "F\tMy PC\t01080f161d242b323940474e555c636a71787f868d949ba2a9b0b7bec5ccd3da\t47800\t10.0.0.2,192.168.1.9"
        );
        let lost = HostEvent::Lost {
            name: "My PC".into(),
        };
        assert_eq!(encode(&lost), "L\tMy PC");
    }

    #[test]
    fn names_are_sanitized_and_bounded() {
        assert_eq!(display_name("a\tb\nc\0d"), "a\u{FFFD}b\u{FFFD}c\u{FFFD}d");
        assert_eq!(display_name("pc\u{202E}gnp.exe"), "pc\u{FFFD}gnp.exe");
        assert_eq!(
            display_name("a\u{061C}b\u{2028}c\u{2029}d"),
            "a\u{FFFD}b\u{FFFD}c\u{FFFD}d"
        );
        assert_eq!(display_name("Écran 🖥"), "Écran 🖥");
        assert_eq!(
            display_name(&"x".repeat(300)).chars().count(),
            MAX_NAME_CHARS
        );
    }

    #[test]
    fn a_stopped_browse_reports_the_end_even_with_an_event_queued() {
        let found = host("pc", vec![Ipv4Addr::LOCALHOST]);
        assert_eq!(next_line(Some(found.clone()), false).as_deref(), Some(END));
        assert_eq!(next_line(None, false).as_deref(), Some(END));
        assert_eq!(next_line(None, true), None);
        assert_eq!(next_line(Some(found.clone()), true), Some(encode(&found)));
    }

    #[test]
    fn handles_are_never_reused() {
        let t = Handles::new();
        let a = t.insert(1u8);
        assert_ne!(a, 0);
        assert_eq!(t.remove(a).as_deref(), Some(&1));
        assert!(t.remove(a).is_none(), "second remove finds nothing");
        assert!(t.get(a).is_none());
        let b = t.insert(2u8);
        assert_ne!(a, b);
        assert!(t.get(0).is_none() && t.get(-1).is_none() && t.get(i64::MAX).is_none());
    }

    #[test]
    fn unknown_handles_end_the_browse_and_stop_is_a_no_op() {
        for h in [0, -1, i64::MAX] {
            browse_stop(h);
            assert_eq!(browse_next(h, 1000).as_deref(), Some(END));
        }
    }

    // A real mDNS daemon (binds 5353/udp; no packet needs to arrive). Not on Windows: a dev
    // machine would show a firewall prompt for every new test binary. CI runs it on Linux.
    #[test]
    #[cfg_attr(
        windows,
        ignore = "binds 5353/udp: Windows Firewall prompt on a dev machine"
    )]
    fn stop_wakes_a_blocked_next_and_a_second_stop_is_harmless() {
        let h = browse_start();
        assert_ne!(h, 0, "mDNS daemon did not start");
        let waiter = std::thread::spawn(move || {
            let t = std::time::Instant::now();
            loop {
                // Another host on the runner's LAN may answer first: wait for the end.
                if browse_next(h, 30_000).as_deref() == Some(END) {
                    return t.elapsed();
                }
            }
        });
        std::thread::sleep(Duration::from_millis(200));
        browse_stop(h);
        let waited = waiter.join().unwrap();
        assert!(
            waited < Duration::from_secs(10),
            "next woke after {waited:?}"
        );
        browse_stop(h);
        assert_eq!(browse_next(h, 0).as_deref(), Some(END));
        let h2 = browse_start();
        assert!(h2 != 0 && h2 != h);
        browse_stop(h2);
    }

    proptest! {
        // Names and addresses come from the network: every line keeps its shape.
        #[test]
        fn lines_keep_their_shape(
            name in any::<String>(),
            addrs in proptest::collection::vec(any::<[u8; 4]>().prop_map(Ipv4Addr::from), 1..40),
        ) {
            let n = addrs.len().min(MAX_ADDRS);
            let found = encode(&host(&name, addrs));
            let f: Vec<&str> = found.split('\t').collect();
            prop_assert_eq!(f.len(), 5);
            prop_assert_eq!(f[0], "F");
            prop_assert!(f[1].chars().count() <= MAX_NAME_CHARS);
            prop_assert!(!f[1].chars().any(char::is_control));
            prop_assert_eq!(f[2].len(), 64);
            prop_assert_eq!(f[4].split(',').count(), n);
            for ip in f[4].split(',') {
                prop_assert!(ip.parse::<Ipv4Addr>().is_ok());
            }
            let lost = encode(&HostEvent::Lost { name: name.clone() });
            prop_assert_eq!(lost, format!("L\t{}", f[1]));
        }
    }
}
