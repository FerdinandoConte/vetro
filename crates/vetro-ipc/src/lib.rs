//! Tray â†” engine IPC (ARCHITECTURE section 5.6, ADR-0011).
//!
//! JSON-RPC 2.0, one JSON object per line (`\n`-terminated, at most [`MAX_MESSAGE`] bytes),
//! over the per-user named pipe of [`pipe`] (Windows). The engine parses every request with
//! [`parse_request`], which accepts a strict subset of JSON-RPC: numeric ids only, no batches,
//! no notifications, no unknown fields, every parameter range-checked. Replies are built with
//! [`result_line`], [`error_line`] and [`status_event_line`]; the tray builds requests with
//! [`Request::to_line`] and reads replies with [`parse_server_message`].
//!
//! Versioning: [`IPC_VERSION`] is reported in [`Status::ipc_version`]. Within a version the
//! engine may add methods and result fields, never remove or change them; readers of results
//! therefore ignore unknown fields. Anything else bumps the version.
//!
//! The pairing URI in [`PairingStarted`] carries the one-time token: its `Debug` hides it, and
//! nothing in this crate logs.
#![deny(unsafe_code)]
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

// The only `unsafe` in the crate: Win32 security and pipe calls, each with a SAFETY comment.
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod pipe;

#[cfg(test)]
mod invariants;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::fmt;

/// Contract version, see the crate docs.
pub const IPC_VERSION: u32 = 1;

/// The engine's pipe (ARCHITECTURE section 5.5).
pub const PIPE_NAME: &str = r"\\.\pipe\vetro-engine";

/// The tray starts the engine with this flag: an engine that fails writes why as its last line on
/// stdout, after [`ERROR_PREFIX`]. The line never contains the pairing URI.
pub const ERRORS_FLAG: &str = "--errors-on-stdout";
pub const ERROR_PREFIX: &str = "vetro-engine: ";

/// Longest line, newline included, either way. A longer request is answered with
/// [`INVALID_REQUEST`] and the connection is closed.
pub const MAX_MESSAGE: usize = 64 * 1024;

/// `settings.set` bounds for `bitrate_kbps` (1 to 500 Mbit/s).
pub const BITRATE_KBPS_MIN: u32 = 1_000;
pub const BITRATE_KBPS_MAX: u32 = 500_000;

/// JSON-RPC 2.0 error codes.
pub const PARSE_ERROR: i32 = -32700;
pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
/// The engine could not do it (the message says why), e.g. no LAN address for the QR.
pub const ENGINE_ERROR: i32 = -32000;

/// A request the engine accepts. Method names are in [`Request::method`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// â†’ [`Status`].
    Status,
    /// â†’ [`Status`]; afterwards a `status` notification follows every change.
    Subscribe,
    /// Opens a pairing window â†’ [`PairingStarted`]. A new window replaces the old one.
    PairingStart,
    /// Closes the pairing window (QR hidden) â†’ `{}`.
    PairingStop,
    /// â†’ [`Devices`].
    DevicesList,
    /// Forgets a device and closes its running session at once â†’ [`Unpaired`].
    DevicesUnpair { fingerprint: [u8; 32] },
    /// â†’ [`Settings`].
    SettingsGet,
    /// Sets the rate-control cap; applies from the next stream â†’ [`Settings`].
    SettingsSet { bitrate_kbps: u32 },
}

impl Request {
    pub fn method(&self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Subscribe => "subscribe",
            Self::PairingStart => "pairing.start",
            Self::PairingStop => "pairing.stop",
            Self::DevicesList => "devices.list",
            Self::DevicesUnpair { .. } => "devices.unpair",
            Self::SettingsGet => "settings.get",
            Self::SettingsSet { .. } => "settings.set",
        }
    }

    /// The request as one line, for the tray.
    pub fn to_line(&self, id: u64) -> String {
        let mut v = json!({"jsonrpc": "2.0", "id": id, "method": self.method()});
        match self {
            Self::DevicesUnpair { fingerprint } => {
                v["params"] = json!({ "fingerprint": hex(fingerprint) });
            }
            Self::SettingsSet { bitrate_kbps } => {
                v["params"] = json!({ "bitrate_kbps": bitrate_kbps });
            }
            _ => {}
        }
        format!("{v}\n")
    }
}

/// An error reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    jsonrpc: &'a str,
    id: u64,
    method: &'a str,
    #[serde(borrow, default)]
    params: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnpairParams<'a> {
    fingerprint: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsParams {
    bitrate_kbps: u32,
}

/// Parses one request line (with or without its trailing newline). On error the id is the
/// request's when it could be read, for the error reply.
pub fn parse_request(line: &[u8]) -> Result<(u64, Request), (Option<u64>, RpcError)> {
    let invalid = |m: &str| (None, RpcError::new(INVALID_REQUEST, m));
    if line.len() > MAX_MESSAGE {
        return Err(invalid("message too large"));
    }
    let text =
        std::str::from_utf8(line).map_err(|_| (None, RpcError::new(PARSE_ERROR, "not UTF-8")))?;
    // A syntax error is a parse error, anything else wrong with the envelope an invalid request.
    let env: Envelope<'_> = serde_json::from_str(text).map_err(|e| {
        if e.is_syntax() || e.is_eof() {
            (None, RpcError::new(PARSE_ERROR, "not JSON"))
        } else {
            invalid("not a JSON-RPC 2.0 request with a numeric id")
        }
    })?;
    if env.jsonrpc != "2.0" {
        return Err(invalid("jsonrpc must be \"2.0\""));
    }
    let id = env.id;
    let bad = |m: &str| (Some(id), RpcError::new(INVALID_PARAMS, m));
    let raw = env.params.map_or("{}", RawValue::get);
    // serde would also read a struct from an array.
    if !raw.starts_with('{') {
        return Err(bad("params must be an object"));
    }
    let none = || {
        serde_json::from_str::<NoParams>(raw).map_err(|_| bad("this method takes no parameters"))
    };
    let req = match env.method {
        "status" => none().map(|_| Request::Status)?,
        "subscribe" => none().map(|_| Request::Subscribe)?,
        "pairing.start" => none().map(|_| Request::PairingStart)?,
        "pairing.stop" => none().map(|_| Request::PairingStop)?,
        "devices.list" => none().map(|_| Request::DevicesList)?,
        "settings.get" => none().map(|_| Request::SettingsGet)?,
        "devices.unpair" => {
            let p: UnpairParams<'_> = serde_json::from_str(raw)
                .map_err(|_| bad("expected {\"fingerprint\": \"<64 hex>\"}"))?;
            let fingerprint = parse_fingerprint(p.fingerprint)
                .ok_or_else(|| bad("fingerprint must be 64 lowercase hex digits"))?;
            Request::DevicesUnpair { fingerprint }
        }
        "settings.set" => {
            let p: SettingsParams = serde_json::from_str(raw)
                .map_err(|_| bad("expected {\"bitrate_kbps\": <integer>}"))?;
            if !(BITRATE_KBPS_MIN..=BITRATE_KBPS_MAX).contains(&p.bitrate_kbps) {
                return Err(bad("bitrate_kbps out of range 1000..=500000"));
            }
            Request::SettingsSet {
                bitrate_kbps: p.bitrate_kbps,
            }
        }
        _ => {
            return Err((Some(id), RpcError::new(METHOD_NOT_FOUND, "unknown method")));
        }
    };
    Ok((id, req))
}

/// A certificate fingerprint as written in the contract: exactly 64 lowercase hex digits.
pub fn parse_fingerprint(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 || !b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let nibble = |c: u8| if c <= b'9' { c - b'0' } else { c - b'a' + 10 };
    Some(std::array::from_fn(|i| {
        (nibble(b[2 * i]) << 4) | nibble(b[2 * i + 1])
    }))
}

/// Lowercase hex, the inverse of [`parse_fingerprint`].
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `status` / `subscribe` result and the `status` notification's params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub ipc_version: u32,
    pub engine_version: String,
    pub host_fingerprint: String,
    /// The engine's bound QUIC address, e.g. `0.0.0.0:47800`.
    pub listen: String,
    /// A pairing window is open: started, not yet used, stopped or expired.
    pub pairing: bool,
    /// Fingerprint of the device streaming now.
    pub session: Option<String>,
    /// Why the last session failed on the PC, for the owner. Gone once the next session has its
    /// virtual monitor.
    #[serde(default)]
    pub problem: Option<String>,
    /// The engine was told to stop and is about to: its end is not a crash.
    #[serde(default)]
    pub stopping: bool,
    /// Paired devices, sorted by fingerprint.
    pub devices: Vec<Device>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Devices {
    pub devices: Vec<Device>,
}

/// `pairing.start` result. `uri` is the QR content and contains the one-time token: show it,
/// never log it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingStarted {
    pub uri: String,
    pub expires_in_s: u64,
}

impl fmt::Debug for PairingStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PairingStarted {{ uri: <redacted>, expires_in_s: {} }}",
            self.expires_in_s
        )
    }
}

/// The `{}` result (`pairing.stop`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unpaired {
    /// The device was paired (false: nothing to do).
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Read-only: change with `--bind` and a restart.
    pub bind: String,
    pub bitrate_kbps: u32,
}

/// A success reply. Every result is a JSON object.
pub fn result_line(id: u64, result: &impl Serialize) -> String {
    format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "id": id, "result": result})
    )
}

pub fn error_line(id: Option<u64>, e: &RpcError) -> String {
    let err = json!({"code": e.code, "message": e.message});
    format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "error": err}))
}

pub fn status_event_line(s: &Status) -> String {
    format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "method": "status", "params": s})
    )
}

/// What the engine sends, as the tray reads it. `Debug` leaves out a result's content: a
/// `pairing.start` result holds the one-time token.
#[derive(Clone, PartialEq)]
pub enum ServerMessage {
    Result { id: u64, result: Value },
    Error { id: Option<u64>, error: RpcError },
    Status(Status),
}

impl fmt::Debug for ServerMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Result { id, .. } => write!(f, "Result {{ id: {id}, result: <not shown> }}"),
            Self::Error { id, error } => f
                .debug_struct("Error")
                .field("id", id)
                .field("error", error)
                .finish(),
            Self::Status(s) => f.debug_tuple("Status").field(s).finish(),
        }
    }
}

#[derive(Deserialize)]
struct Incoming {
    jsonrpc: String,
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<ErrorObject>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<Status>,
}

#[derive(Deserialize)]
struct ErrorObject {
    code: i32,
    message: String,
}

/// Parses one line from the engine. Unknown fields are ignored (see the versioning rule).
pub fn parse_server_message(line: &[u8]) -> Result<ServerMessage, String> {
    if line.len() > MAX_MESSAGE {
        return Err("message too large".into());
    }
    let m: Incoming = serde_json::from_slice(line).map_err(|e| e.to_string())?;
    if m.jsonrpc != "2.0" {
        return Err("jsonrpc must be \"2.0\"".into());
    }
    match (m.id, m.result, m.error, m.method.as_deref(), m.params) {
        (Some(id), Some(result), None, None, None) => Ok(ServerMessage::Result { id, result }),
        (id, None, Some(e), None, None) => Ok(ServerMessage::Error {
            id,
            error: RpcError::new(e.code, e.message),
        }),
        (None, None, None, Some("status"), Some(s)) => Ok(ServerMessage::Status(s)),
        _ => Err("not a reply or a status notification".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn all_requests() -> Vec<Request> {
        vec![
            Request::Status,
            Request::Subscribe,
            Request::PairingStart,
            Request::PairingStop,
            Request::DevicesList,
            Request::DevicesUnpair {
                fingerprint: [0xab; 32],
            },
            Request::SettingsGet,
            Request::SettingsSet {
                bitrate_kbps: 50_000,
            },
        ]
    }

    fn code(line: &str) -> (Option<u64>, i32) {
        let (id, e) = parse_request(line.as_bytes()).unwrap_err();
        (id, e.code)
    }

    #[test]
    fn every_request_round_trips() {
        for (id, r) in all_requests().into_iter().enumerate() {
            let line = r.to_line(id as u64);
            assert!(line.ends_with('\n') && line.len() < 200, "{line}");
            assert_eq!(parse_request(line.as_bytes()), Ok((id as u64, r)));
        }
    }

    #[test]
    fn documented_example_parses() {
        let line = br#"{"jsonrpc":"2.0","id":7,"method":"devices.unpair","params":{"fingerprint":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"}}"#;
        let (id, Request::DevicesUnpair { fingerprint }) = parse_request(line).unwrap() else {
            panic!("unpair");
        };
        assert_eq!(id, 7);
        assert_eq!(fingerprint[..4], [0x00, 0x11, 0x22, 0x33]);
        assert_eq!(
            parse_request(br#"{"jsonrpc":"2.0","id":1,"method":"status","params":{}}"#),
            Ok((1, Request::Status))
        );
    }

    #[test]
    fn strict_parsing() {
        let p = |s: &str| format!(r#"{{"jsonrpc":"2.0","id":3,"method":{s}}}"#);
        assert_eq!(code(&p(r#""reboot""#)), (Some(3), METHOD_NOT_FOUND));
        assert_eq!(code(&p(r#""Status""#)), (Some(3), METHOD_NOT_FOUND));
        assert_eq!(
            code(&p(r#""status","params":{"x":1}"#)),
            (Some(3), INVALID_PARAMS)
        );
        assert_eq!(
            code(&p(r#""status","params":[]"#)),
            (Some(3), INVALID_PARAMS)
        );
        assert_eq!(code(&p(r#""devices.unpair""#)), (Some(3), INVALID_PARAMS));
        let fp = |f: &str| {
            p(&format!(
                r#""devices.unpair","params":{{"fingerprint":"{f}"}}"#
            ))
        };
        assert_eq!(code(&fp(&"A".repeat(64))), (Some(3), INVALID_PARAMS));
        assert_eq!(code(&fp(&"a".repeat(63))), (Some(3), INVALID_PARAMS));
        let set = |b: &str| {
            p(&format!(
                r#""settings.set","params":{{"bitrate_kbps":{b}}}"#
            ))
        };
        for b in ["999", "500001", "-1", "1.5", "\"50000\"", "null"] {
            assert_eq!(code(&set(b)), (Some(3), INVALID_PARAMS), "{b}");
        }
        assert!(parse_request(set("1000").as_bytes()).is_ok());
        assert!(parse_request(set("500000").as_bytes()).is_ok());
        let dup = p(r#""settings.set","params":{"bitrate_kbps":1000,"bitrate_kbps":2000}"#);
        assert_eq!(code(&dup), (Some(3), INVALID_PARAMS));

        for bad in [
            r#"{"jsonrpc":"2.0","id":"1","method":"status"}"#,
            r#"{"jsonrpc":"2.0","id":-1,"method":"status"}"#,
            r#"{"jsonrpc":"2.0","id":null,"method":"status"}"#,
            r#"{"jsonrpc":"2.0","method":"status"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"status","extra":0}"#,
            r#"{"jsonrpc":"1.0","id":1,"method":"status"}"#,
            r#"[{"jsonrpc":"2.0","id":1,"method":"status"}]"#,
            r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"status"}"#,
            "42",
        ] {
            assert_eq!(code(bad).1, INVALID_REQUEST, "{bad}");
        }
        for bad in ["", "{", "{\"jsonrpc\":", "nope"] {
            assert_eq!(code(bad).1, PARSE_ERROR, "{bad}");
        }
        assert_eq!(parse_request(b"\xff\xfe").unwrap_err().1.code, PARSE_ERROR);
        let huge = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"{}"}}"#,
            "x".repeat(MAX_MESSAGE)
        );
        assert_eq!(code(&huge), (None, INVALID_REQUEST));
    }

    #[test]
    fn a_server_line_is_valid_up_to_max_message_bytes_newline_included() {
        let event = r#"{"jsonrpc":"2.0","method":"status","params":{"ipc_version":1,"engine_version":"0","host_fingerprint":"ab","listen":"x","pairing":false,"session":null,"devices":[]}}"#;
        let padded = |total: usize| {
            let mut line = event.to_owned();
            line.push_str(&" ".repeat(total - 1 - event.len()));
            line.push('\n');
            assert_eq!(line.len(), total);
            line
        };
        assert!(parse_server_message(padded(MAX_MESSAGE).as_bytes()).is_ok());
        assert_eq!(
            parse_server_message(padded(MAX_MESSAGE + 1).as_bytes()),
            Err("message too large".into())
        );
    }

    #[test]
    fn replies_parse_back() {
        let s = Status {
            ipc_version: IPC_VERSION,
            engine_version: "0.0.0".into(),
            host_fingerprint: "ab".repeat(32),
            listen: "0.0.0.0:47800".into(),
            pairing: false,
            session: None,
            problem: Some("no driver".into()),
            stopping: true,
            devices: vec![Device {
                fingerprint: "cd".repeat(32),
            }],
        };
        assert_eq!(
            parse_server_message(status_event_line(&s).as_bytes()),
            Ok(ServerMessage::Status(s.clone()))
        );
        let ok = result_line(4, &s);
        let Ok(ServerMessage::Result { id: 4, result }) = parse_server_message(ok.as_bytes())
        else {
            panic!("{ok}");
        };
        assert_eq!(serde_json::from_value::<Status>(result).unwrap(), s);
        let err = error_line(None, &RpcError::new(METHOD_NOT_FOUND, "unknown method"));
        assert_eq!(
            parse_server_message(err.as_bytes()),
            Ok(ServerMessage::Error {
                id: None,
                error: RpcError::new(METHOD_NOT_FOUND, "unknown method")
            })
        );
        // Forward compatibility: a newer engine's extra field is ignored.
        let newer = ok.replace("\"pairing\"", "\"future\":1,\"pairing\"");
        assert!(parse_server_message(newer.as_bytes()).is_ok());
    }

    #[test]
    fn pairing_uri_is_not_in_debug() {
        let p = PairingStarted {
            uri: "vetro://pair?t=secret".into(),
            expires_in_s: 300,
        };
        assert!(!format!("{p:?}").contains("secret"));
        assert!(format!("{p:?}").contains("300"), "{p:?}");
        // Nor in the tray's view of the reply.
        let m = parse_server_message(result_line(2, &p).as_bytes()).unwrap();
        assert!(matches!(m, ServerMessage::Result { id: 2, .. }));
        assert!(!format!("{m:?}").contains("secret"), "{m:?}");
        assert!(format!("{m:?}").contains("id: 2"), "{m:?}");
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_request(&bytes);
            let _ = parse_server_message(&bytes);
        }

        #[test]
        fn arbitrary_json_is_rejected_or_well_formed(
            method in "[a-z.]{0,16}",
            id in any::<u64>(),
            params in prop_oneof![
                Just(String::new()),
                Just(r#","params":{}"#.to_owned()),
                "[a-z_]{1,12}".prop_map(|k| format!(r#","params":{{"{k}":1}}"#)),
                any::<u32>().prop_map(|b| format!(r#","params":{{"bitrate_kbps":{b}}}"#)),
                "[0-9a-fA-F]{60,68}".prop_map(|f| format!(r#","params":{{"fingerprint":"{f}"}}"#)),
            ],
        ) {
            let line = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}"{params}}}"#);
            match parse_request(line.as_bytes()) {
                // Whatever is accepted is one of the known methods and re-encodes to itself.
                Ok((got, req)) => {
                    prop_assert_eq!(got, id);
                    prop_assert_eq!(req.method(), method.as_str());
                    prop_assert_eq!(parse_request(req.to_line(id).as_bytes()), Ok((id, req)));
                }
                Err((got, e)) => {
                    prop_assert_eq!(got, Some(id));
                    let known = all_requests().iter().any(|r| r.method() == method);
                    prop_assert_eq!(e.code, if known { INVALID_PARAMS } else { METHOD_NOT_FOUND });
                }
            }
        }

        #[test]
        fn fingerprint_hex_round_trips(b in any::<[u8; 32]>()) {
            prop_assert_eq!(parse_fingerprint(&hex(&b)), Some(b));
        }
    }
}
