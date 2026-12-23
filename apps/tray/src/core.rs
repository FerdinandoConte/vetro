//! The tray's state machine, with no I/O: replies and notifications from the engine and the
//! user's clicks go in, requests to send and a [`View`] come out. `conn` does the pipe I/O.
//!
//! Rules from `apps/tray/README.md`: the QR is hidden on expiry, when the engine reports the
//! window closed, and when the window closes; every hide sends `pairing.stop`. The pairing
//! URI is only ever turned into SVG: it is never logged, stored, or kept after the QR hides.

use crate::{qr, settings};
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;
use tokio::time::Instant;
use vetro_ipc::{
    ENGINE_ERROR, IPC_VERSION, PairingStarted, Request, RpcError, Settings, Status,
    parse_fingerprint,
};

/// What the engine is doing, as the tray icon and status line show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Stopped,
    Idle,
    Streaming,
    UpdateNeeded,
}

/// What the user can ask for (the window's buttons and closing it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserAction {
    PairStart,
    /// The QR is hidden: the Hide button, or the window closed.
    PairStop,
    Unpair(String),
    SetBitrate(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceRow {
    pub fingerprint: String,
    pub label: String,
    pub connected: bool,
}

/// Everything the window and the tray icon show. Rebuilt after every change.
#[derive(Clone, PartialEq, Serialize)]
pub struct View {
    pub mode: Mode,
    pub headline: String,
    pub note: Option<String>,
    pub can_pair: bool,
    /// Set while the QR is visible.
    pub qr_svg: Option<String>,
    pub qr_starting: bool,
    pub devices: Vec<DeviceRow>,
    pub bind: Option<String>,
    pub bitrate_kbps: Option<u32>,
    pub bitrate_min: u32,
    pub bitrate_max: u32,
    pub error: Option<String>,
}

enum Link {
    /// No engine; the reason when it is not simply "not running".
    Down(Option<String>),
    UpdateNeeded,
    Up,
}

enum QrState {
    Hidden,
    /// `pairing.start` sent, reply not in yet.
    Starting,
    Shown {
        svg: String,
        expires: Instant,
        /// A status said `pairing: true` since the QR appeared. A `false` before that is a
        /// stale notification from before the window opened, not "used or expired".
        seen_open: bool,
    },
}

pub struct Core {
    link: Link,
    status: Option<Status>,
    settings: Option<Settings>,
    qr: QrState,
    error: Option<String>,
}

/// "Tablet 1a2b3c4d": the protocol carries no device names, only the certificate fingerprint.
pub fn device_label(fingerprint: &str) -> String {
    format!("Tablet {}", fingerprint.chars().take(8).collect::<String>())
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}

impl Core {
    pub fn new() -> Self {
        Self {
            link: Link::Down(None),
            status: None,
            settings: None,
            qr: QrState::Hidden,
            error: None,
        }
    }

    pub fn update_needed(&self) -> bool {
        matches!(self.link, Link::UpdateNeeded)
    }

    /// The engine said that it was told to stop, so its end is not a crash.
    pub fn stopping(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.stopping)
    }

    /// The pipe is open: subscribe first and send nothing else until the version is checked.
    pub fn on_connect(&mut self) -> Vec<Request> {
        self.link = Link::Up;
        self.error = None;
        vec![Request::Subscribe]
    }

    /// The pipe is gone (no engine, EOF, refused). `reason` is shown when it is not simply
    /// "the engine is not running".
    pub fn on_disconnect(&mut self, reason: Option<String>) {
        self.link = Link::Down(reason);
        self.status = None;
        self.settings = None;
        // The engine closes the window when the connection that opened it ends.
        self.qr = QrState::Hidden;
    }

    pub fn on_status(&mut self, s: Status) -> Vec<Request> {
        let pairing = s.pairing;
        self.status = Some(s);
        match &mut self.qr {
            QrState::Shown { seen_open, .. } if pairing => {
                *seen_open = true;
                vec![]
            }
            QrState::Shown {
                seen_open: true, ..
            } => {
                // Token used or expired engine-side.
                self.qr = QrState::Hidden;
                vec![Request::PairingStop]
            }
            // A window the tray did not open (`vetro-engine --pair`, another tray) is not ours to stop.
            QrState::Shown { .. } | QrState::Starting | QrState::Hidden => vec![],
        }
    }

    /// The reply to `req`. Anything the engine could not do is shown; replies to `status`,
    /// `devices.list` and `pairing.stop` carry nothing the tray needs.
    pub fn on_reply(
        &mut self,
        req: &Request,
        reply: Result<Value, RpcError>,
        now: Instant,
    ) -> Vec<Request> {
        let value = match reply {
            Ok(v) => v,
            Err(e) => return self.on_error(req, &e),
        };
        match req {
            Request::Subscribe => match serde_json::from_value::<Status>(value) {
                Ok(s) if s.ipc_version != IPC_VERSION => {
                    self.link = Link::UpdateNeeded;
                    self.status = None;
                    vec![]
                }
                Ok(s) => {
                    let mut next = self.on_status(s);
                    next.push(Request::SettingsGet);
                    next
                }
                Err(_) => self.fail("The engine sent a status this tray cannot read."),
            },
            Request::SettingsGet | Request::SettingsSet { .. } => {
                match serde_json::from_value::<Settings>(value) {
                    Ok(s) => {
                        self.settings = Some(s);
                        vec![]
                    }
                    Err(_) => self.fail("The engine sent settings this tray cannot read."),
                }
            }
            Request::PairingStart => self.on_pairing_started(value, now),
            _ => vec![],
        }
    }

    fn on_pairing_started(&mut self, value: Value, now: Instant) -> Vec<Request> {
        let shown = serde_json::from_value::<PairingStarted>(value)
            .map_err(|_| "The engine sent a pairing code this tray cannot read.".to_owned())
            .and_then(|p| qr::svg(&p.uri).map(|svg| (svg, p.expires_in_s)));
        // Hidden again before the reply: the token is live, kill it.
        if matches!(self.qr, QrState::Hidden) {
            return vec![Request::PairingStop];
        }
        match shown {
            Ok((svg, secs)) => {
                self.qr = QrState::Shown {
                    svg,
                    expires: now + Duration::from_secs(secs),
                    seen_open: false,
                };
                vec![]
            }
            Err(m) => {
                self.qr = QrState::Hidden;
                self.error = Some(m);
                vec![Request::PairingStop]
            }
        }
    }

    fn on_error(&mut self, req: &Request, e: &RpcError) -> Vec<Request> {
        if matches!(req, Request::PairingStart) {
            self.qr = QrState::Hidden;
        }
        if matches!(req, Request::PairingStop) {
            return vec![];
        }
        self.error = Some(if e.code == ENGINE_ERROR {
            e.message.clone()
        } else {
            // Any other code is a bug in the tray; the code only, never the request.
            format!("Internal error (code {}). Please report it.", e.code)
        });
        vec![]
    }

    fn fail(&mut self, message: &str) -> Vec<Request> {
        self.error = Some(message.to_owned());
        vec![]
    }

    pub fn user(&mut self, action: UserAction) -> Vec<Request> {
        self.error = None;
        if !matches!(self.link, Link::Up) && action != UserAction::PairStop {
            return self.fail("Not connected to the engine.");
        }
        match action {
            UserAction::PairStart => {
                self.qr = QrState::Starting;
                vec![Request::PairingStart]
            }
            UserAction::PairStop => match self.qr {
                QrState::Hidden => vec![],
                _ if !matches!(self.link, Link::Up) => {
                    self.qr = QrState::Hidden;
                    vec![]
                }
                _ => {
                    self.qr = QrState::Hidden;
                    vec![Request::PairingStop]
                }
            },
            UserAction::Unpair(fp) => match parse_fingerprint(&fp) {
                Some(fingerprint) => vec![Request::DevicesUnpair { fingerprint }],
                None => self.fail("That is not a device fingerprint."),
            },
            UserAction::SetBitrate(kbps) => match settings::validate_bitrate(kbps) {
                Ok(bitrate_kbps) => vec![Request::SettingsSet { bitrate_kbps }],
                Err(m) => self.fail(&m),
            },
        }
    }

    /// When the QR expires, if one is up.
    pub fn deadline(&self) -> Option<Instant> {
        match self.qr {
            QrState::Shown { expires, .. } => Some(expires),
            _ => None,
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Request> {
        match self.qr {
            QrState::Shown { expires, .. } if now >= expires => {
                self.qr = QrState::Hidden;
                vec![Request::PairingStop]
            }
            _ => vec![],
        }
    }

    pub fn mode(&self) -> Mode {
        match (&self.link, &self.status) {
            (Link::Down(_), _) => Mode::Stopped,
            (Link::UpdateNeeded, _) => Mode::UpdateNeeded,
            (Link::Up, Some(s)) if s.session.is_some() => Mode::Streaming,
            (Link::Up, _) => Mode::Idle,
        }
    }

    pub fn view(&self) -> View {
        let mode = self.mode();
        let session = self.status.as_ref().and_then(|s| s.session.as_deref());
        let (headline, note) = match (&self.link, mode) {
            (Link::Down(Some(why)), _) => ("Engine stopped".to_owned(), Some(why.clone())),
            (Link::Down(None), _) => (
                "Engine stopped".to_owned(),
                Some("Start the Vetro engine; this window connects by itself.".to_owned()),
            ),
            (Link::UpdateNeeded, _) => (
                "Update Vetro".to_owned(),
                Some("The engine and this window are different versions.".to_owned()),
            ),
            (Link::Up, Mode::Streaming) => (
                format!("Streaming to {}", device_label(session.unwrap_or_default())),
                None,
            ),
            (Link::Up, _) => (
                "Ready, waiting for a tablet".to_owned(),
                self.status
                    .as_ref()
                    .and_then(|s| s.problem.as_ref())
                    .map(|p| format!("The last connection failed: {p}")),
            ),
        };
        View {
            mode,
            headline,
            note,
            can_pair: matches!(self.link, Link::Up),
            qr_svg: match &self.qr {
                QrState::Shown { svg, .. } => Some(svg.clone()),
                _ => None,
            },
            qr_starting: matches!(self.qr, QrState::Starting),
            devices: self
                .status
                .iter()
                .flat_map(|s| &s.devices)
                .map(|d| DeviceRow {
                    label: device_label(&d.fingerprint),
                    connected: session == Some(d.fingerprint.as_str()),
                    fingerprint: d.fingerprint.clone(),
                })
                .collect(),
            bind: self.settings.as_ref().map(|s| s.bind.clone()),
            bitrate_kbps: self.settings.as_ref().map(|s| s.bitrate_kbps),
            bitrate_min: vetro_ipc::BITRATE_KBPS_MIN,
            bitrate_max: vetro_ipc::BITRATE_KBPS_MAX,
            error: self.error.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vetro_ipc::Device;

    const FP_A: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    const FP_B: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

    fn status(pairing: bool, session: Option<&str>) -> Status {
        Status {
            ipc_version: IPC_VERSION,
            engine_version: "0.0.0".into(),
            host_fingerprint: "9f".into(),
            listen: "0.0.0.0:47800".into(),
            pairing,
            session: session.map(str::to_owned),
            problem: None,
            stopping: false,
            devices: [FP_A, FP_B]
                .iter()
                .map(|f| Device {
                    fingerprint: (*f).into(),
                })
                .collect(),
        }
    }

    fn up(now: Instant) -> Core {
        let mut c = Core::new();
        assert_eq!(c.on_connect(), [Request::Subscribe]);
        let reply = serde_json::to_value(status(false, None)).unwrap();
        assert_eq!(
            c.on_reply(&Request::Subscribe, Ok(reply), now),
            [Request::SettingsGet]
        );
        c
    }

    #[test]
    fn the_reason_a_session_failed_is_shown_until_one_works() {
        let mut c = up(Instant::now());
        assert_eq!(c.view().note, None);
        let mut s = status(false, None);
        s.problem = Some("no driver".into());
        c.on_status(s);
        assert_eq!(
            c.view().note.as_deref(),
            Some("The last connection failed: no driver")
        );
        c.on_status(status(false, Some(FP_A)));
        assert_eq!(c.view().note, None);
    }

    fn started(c: &mut Core, now: Instant) {
        assert_eq!(c.user(UserAction::PairStart), [Request::PairingStart]);
        let r =
            json!({"uri": "vetro://pair?fp=00&t=11&a=192.168.1.20&p=47800", "expires_in_s": 300});
        assert!(c.on_reply(&Request::PairingStart, Ok(r), now).is_empty());
    }

    #[test]
    fn labels_use_the_first_eight_hex_digits() {
        assert_eq!(device_label(FP_A), "Tablet 00112233");
        assert_eq!(device_label("ab"), "Tablet ab");
    }

    #[test]
    fn status_maps_to_mode_headline_and_device_rows() {
        let now = Instant::now();
        let c = Core::new();
        let v = c.view();
        assert_eq!(
            (v.mode, v.headline.as_str()),
            (Mode::Stopped, "Engine stopped")
        );
        assert!(!v.can_pair);

        let mut c = up(now);
        let v = c.view();
        assert_eq!(v.mode, Mode::Idle);
        assert!(v.can_pair && v.devices.iter().all(|d| !d.connected));

        c.on_status(status(false, Some(FP_B)));
        let v = c.view();
        assert_eq!(v.mode, Mode::Streaming);
        assert_eq!(v.headline, "Streaming to Tablet ffeeddcc");
        let rows: Vec<_> = v.devices.iter().map(|d| (&*d.label, d.connected)).collect();
        assert_eq!(
            rows,
            [("Tablet 00112233", false), ("Tablet ffeeddcc", true)]
        );
    }

    #[test]
    fn a_different_ipc_version_says_update_and_sends_nothing() {
        let mut c = Core::new();
        c.on_connect();
        let mut s = status(false, None);
        s.ipc_version = IPC_VERSION + 1;
        let reply = serde_json::to_value(s).unwrap();
        assert!(
            c.on_reply(&Request::Subscribe, Ok(reply), Instant::now())
                .is_empty()
        );
        assert!(c.update_needed());
        let v = c.view();
        assert_eq!(
            (v.mode, v.headline.as_str()),
            (Mode::UpdateNeeded, "Update Vetro")
        );
        assert!(!v.can_pair);
    }

    #[test]
    fn disconnect_goes_back_to_stopped_and_drops_everything() {
        let now = Instant::now();
        let mut c = up(now);
        started(&mut c, now);
        c.on_disconnect(None);
        let v = c.view();
        assert_eq!(v.mode, Mode::Stopped);
        assert!(v.qr_svg.is_none() && v.devices.is_empty() && v.bitrate_kbps.is_none());
        c.on_disconnect(Some("refused".into()));
        assert_eq!(c.view().note.as_deref(), Some("refused"));
    }

    #[test]
    fn qr_shows_then_hides_when_the_engine_says_the_window_closed() {
        let now = Instant::now();
        let mut c = up(now);
        started(&mut c, now);
        assert!(c.view().qr_svg.is_some() && !c.view().qr_starting);
        assert_eq!(c.deadline(), Some(now + Duration::from_secs(300)));

        // A stale "closed" from before the window opened keeps the QR.
        assert!(c.on_status(status(false, None)).is_empty());
        assert!(c.view().qr_svg.is_some());
        assert!(c.on_status(status(true, None)).is_empty());
        // The token was used: hide and make sure it is dead.
        assert_eq!(
            c.on_status(status(false, Some(FP_A))),
            [Request::PairingStop]
        );
        assert!(c.view().qr_svg.is_none() && c.deadline().is_none());
    }

    #[test]
    fn qr_hides_at_expiry_and_on_user_hide_or_window_close() {
        let now = Instant::now();
        let mut c = up(now);
        started(&mut c, now);
        assert!(c.tick(now + Duration::from_secs(299)).is_empty());
        assert!(c.view().qr_svg.is_some());
        assert_eq!(
            c.tick(now + Duration::from_secs(300)),
            [Request::PairingStop]
        );
        assert!(c.view().qr_svg.is_none());

        started(&mut c, now);
        assert_eq!(c.user(UserAction::PairStop), [Request::PairingStop]);
        assert!(c.view().qr_svg.is_none());
        // Nothing to stop when no QR is up.
        assert!(c.user(UserAction::PairStop).is_empty());
    }

    #[test]
    fn hiding_while_the_start_is_in_flight_stops_the_late_token() {
        let now = Instant::now();
        let mut c = up(now);
        c.user(UserAction::PairStart);
        assert_eq!(c.user(UserAction::PairStop), [Request::PairingStop]);
        let r = json!({"uri": "vetro://pair?t=11", "expires_in_s": 300});
        assert_eq!(
            c.on_reply(&Request::PairingStart, Ok(r), now),
            [Request::PairingStop]
        );
        assert!(c.view().qr_svg.is_none());
    }

    #[test]
    fn a_window_the_tray_did_not_open_is_left_alone() {
        // `vetro-engine --pair` or another tray opened it: no QR here, so nothing to stop.
        let mut c = up(Instant::now());
        assert!(c.on_status(status(true, None)).is_empty());
        c.user(UserAction::PairStart);
        assert!(c.on_status(status(true, None)).is_empty());
    }

    #[test]
    fn engine_errors_show_their_message_other_codes_stay_generic() {
        let now = Instant::now();
        let mut c = up(now);
        c.user(UserAction::PairStart);
        let e = RpcError::new(ENGINE_ERROR, "no LAN IPv4 address for the pairing URI");
        assert!(c.on_reply(&Request::PairingStart, Err(e), now).is_empty());
        let v = c.view();
        assert_eq!(
            v.error.as_deref(),
            Some("no LAN IPv4 address for the pairing URI")
        );
        assert!(!v.qr_starting);

        let e = RpcError::new(vetro_ipc::INVALID_PARAMS, "secret detail");
        c.on_reply(&Request::SettingsGet, Err(e), now);
        assert_eq!(
            c.view().error.as_deref(),
            Some("Internal error (code -32602). Please report it.")
        );
        // The next click clears it.
        c.user(UserAction::PairStop);
        assert!(c.view().error.is_none());
    }

    #[test]
    fn unpair_and_bitrate_are_validated_before_anything_is_sent() {
        let mut c = up(Instant::now());
        assert!(matches!(
            &c.user(UserAction::Unpair(FP_A.into()))[..],
            [Request::DevicesUnpair { .. }]
        ));
        assert!(c.user(UserAction::Unpair("nope".into())).is_empty());
        assert!(c.view().error.is_some());
        assert_eq!(
            c.user(UserAction::SetBitrate(80_000)),
            [Request::SettingsSet {
                bitrate_kbps: 80_000
            }]
        );
        assert!(c.user(UserAction::SetBitrate(999)).is_empty());
        assert!(c.view().error.unwrap().contains("1000"));
    }

    #[test]
    fn nothing_is_sent_while_the_engine_is_down() {
        let mut c = Core::new();
        assert!(c.user(UserAction::PairStart).is_empty());
        assert!(c.view().error.is_some());
        assert!(c.user(UserAction::PairStop).is_empty());
    }

    #[test]
    fn settings_replies_fill_the_settings_view() {
        let now = Instant::now();
        let mut c = up(now);
        let r = json!({"bind": "0.0.0.0:47800", "bitrate_kbps": 50_000, "future_field": 1});
        c.on_reply(&Request::SettingsGet, Ok(r), now);
        let v = c.view();
        assert_eq!(
            (v.bind.as_deref(), v.bitrate_kbps),
            (Some("0.0.0.0:47800"), Some(50_000))
        );
    }
}
