# Vetro M1: external security review packet

Prepared by Vetro contributors. All excerpts are at `main` commit `a2c2553` (2026-12-21); those from `vetro-engine/src/lib.rs`, `PairUri.kt` and `vetro-client/src/session.rs` were re-cut there, the rest are unchanged since `be5418e`.

## 1. Your role and the answer format

You are a senior security and systems reviewer. Vetro turns an Android tablet into an extended monitor for a Windows PC over Wi-Fi: the PC captures a virtual display, encodes it and sends it over QUIC; the tablet decodes and shows it, and its touch and pen are injected on the PC. Everything is Rust except the Android UI (Kotlin). Below: design, trust boundaries, security-critical excerpts.

Find real defects: protocol, crypto and pairing flaws, parsing bugs (panics, unbounded memory or CPU), races and time-of-check/time-of-use gaps, input reaching where it must not. No style, naming or documentation remarks; do not repeat the known limits of section 6. If something depends on code you cannot see, say what you would need.

Answer in this order:
1. **Findings**, numbered. Each: severity (critical / high / medium / low), location (`file:line` as given in the excerpt headers), the attack or failure scenario step by step, and a suggested fix.
2. **Answers to the questions** of section 5, Q1 to Q5, short.
3. **Nothing found**: the areas you checked and found sound, one line each.

## 2. The system

- **Processes.** `vetro-engine.exe`: headless host, runs as the logged-in user (unprivileged); owns the QUIC port (UDP 47800 on `0.0.0.0`), the mDNS advert and the named pipe. `Vetro.exe`: tray app (Tauri 2), shows the pairing QR and paired devices, talks to the engine over the pipe (line-delimited JSON-RPC). Android app: Kotlin UI plus a Rust library (`vetro-client`) for transport, reassembly, FEC and the hardware decoder.
- **Transport.** QUIC (`quinn` 0.11, `rustls` with ring), TLS 1.3 only, ALPN `vetro/1`, mutual TLS with self-signed certificates pinned by SHA-256 (no WebPKI). Video in datagrams (host to client only); control, input and telemetry in streams.
- **Pairing.** The tray shows `vetro://pair?fp=<host cert SHA-256>&t=<TOKEN-PLACEHOLDER: 32 hex digits>&a=<IPv4,…>&p=<port>`. The tablet pins `fp`, connects with its own certificate and sends `t` in its first message (`Hello`); the host checks the token and pins the tablet's fingerprint in `paired.json`.
- **Trust boundaries.** (a) LAN attacker: reaches the QUIC handshake and the mDNS responder, does not see the QR. (b) Local process on the PC: other accounts, other logon sessions and Low-integrity processes of the same user must not reach the pipe; same-user Medium-integrity processes are trusted by design. (c) Malicious or stolen tablet: trusted until unpaired in the tray; the host parses everything it sends, and its input drives the PC desktop. Conversely, a malicious host (only if the tablet scanned its QR) feeds the tablet's reassembler.

## 3. Key decisions (security and robustness only)

- [ADR-0008](../adr/0008-security-pairing.md): mandatory QR pairing; single-use 128-bit token, 5-minute TTL; pinned mutual TLS on every transport, no insecure mode; parsers fuzzed and property-tested; unpair revokes at once.
- [ADR-0006](../adr/0006-transport-quic.md): QUIC; video datagrams with Reed–Solomon parity, no retransmission; streams for control, input (highest priority), telemetry.
- [ADR-0011](../adr/0011-host-processes.md): engine and tray are separate processes; per-user named pipe with JSON-RPC.
- [ADR-0009](../adr/0009-input-injection.md): native touch (10 contacts) and pen through synthetic pointer devices, on their own highest-priority stream and thread; coordinates normalised to the virtual monitor; unprivileged, so UIPI keeps input out of elevated windows and nothing reaches the secure desktop.
- [ADR-0010](../adr/0010-android-client.md): parsing, reassembly and FEC in Rust on the tablet, not Kotlin.
- [ADR-0001](../adr/0001-strategy-new-rust-core.md): our own Rust core. `vetro-protocol`, `vetro-transport` and `vetro-engine` are `#![forbid(unsafe_code)]`; `unsafe` lives only in the Win32/JNI/FFI code: `vetro-ipc`'s pipe module, `vetro-input`'s Windows backend, `vetro-display`, `vetro-encode` (DDA, D3D11, FFmpeg) and `vetro-client`'s Android glue.
- No resumption or 0-RTT on either side: every connection runs the verifiers.
- Close codes are QUIC application codes, append-only, outside version negotiation; an unknown code is a plain connection end (ARCHITECTURE §7.1).
- Wire limits: control message ≤ 512 KiB, input ≤ 16 KiB and ≤ 256 events, telemetry ≤ 1 KiB, IPC line ≤ 64 KiB, frame ≤ 8 MiB, ≤ 8192 fragments, ≤ 255 parity fragments.

## 4. Security-critical excerpts

Excerpts are trimmed and some lines re-wrapped; `// …` and `/* … */` mark cuts, and short comments may be ours. The code itself is verbatim.

### 4.1 Pairing token and the QR

`crates/vetro-transport/src/pairing.rs:10-88`. Look for: expiry and single use under races; whether a wrong token can cancel the owner's pairing.

```rust
pub const PAIR_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
struct State {
    paired: HashSet<Fingerprint>,
    pending: Option<(PairToken, Instant)>,
}
impl State {
    fn live_token(&mut self, now: Instant) -> Option<&PairToken> {
        if self.pending.as_ref().is_some_and(|(_, exp)| now >= *exp) {
            self.pending = None;
        }
        self.pending.as_ref().map(|(t, _)| t)
    }
}
// … Trust(Mutex<State>); lock() recovers from poison
    pub(crate) fn pairing_open(&self, now: Instant) -> bool {
        self.lock().live_token(now).is_some()
    }
    pub(crate) fn start_pairing(&self, now: Instant) -> Result<PairToken, Error> {
        let mut bytes = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
            .map_err(|_| Error::Identity("system random generator failed"))?;
        let token = PairToken(bytes);
        self.lock().pending = Some((token.clone(), now + PAIR_TOKEN_TTL));
        Ok(token)
    }
    pub(crate) fn stop_pairing(&self) { self.lock().pending = None; }
    pub(crate) fn token_matches(&self, token: &PairToken, now: Instant) -> bool {
        self.lock().live_token(now) == Some(token)
    }
    pub(crate) fn redeem(&self, token: &PairToken, fp: Fingerprint, now: Instant) -> bool {
        let mut state = self.lock();
        if state.live_token(now) != Some(token) {
            return false;
        }
        state.pending = None;
        state.paired.insert(fp);
        true
    }
```

`PairToken`'s `==` is constant time (`crates/vetro-protocol/src/messages.rs:159-168`); its `Debug` is redacted.

The QR content, `crates/vetro-engine/src/lib.rs:790-810` (shown by the tray, or printed on stdout by `vetro-engine --pair`; never logged): `a=` lists up to 4 LAN IPv4 addresses, USB tethering first (`discovery.rs:188-198`). The tablet's parser, `android/app/src/main/java/dev/vetro/app/PairUri.kt:32-48`. A `vetro://pair` link opened from another app only fills the field; the owner taps Pair.

```rust
        let ip = ips.join(",");
        let t: String = token.0.iter().map(|b| format!("{b:02x}")).collect();
        Ok(format!("vetro://pair?fp={}&t={t}&a={ip}&p={}", self.fingerprint, addr.port()))
```

```kotlin
        fun parse(text: String): PairUri? {
            val t = text.trim()
            if (!t.startsWith(PREFIX)) return null
            val fields = HashMap<String, String>()
            for (pair in t.removePrefix(PREFIX).split('&')) {
                val kv = pair.split('=')
                if (kv.size != 2 || kv[0] !in FIELDS) return null
                if (fields.put(kv[0], kv[1]) != null) return null
            }
            val fp = hex(fields["fp"], 32) ?: return null
            val token = hex(fields["t"], 16) ?: return null
            // … a= split on ',', every address IPv4 (strict) or IPv6 (shape only); port 1..65535
```

The tablet dials one address, `PairUri.dialAddress` (`PairUri.kt:19-20, 56-65`): the first listed one on one of its own IPv4 networks, else the first. The pin, not the address, authenticates the host.

### 4.2 Session setup: how a device becomes paired

`crates/vetro-transport/src/endpoint.rs:414-458`. Look for: any path where an unpaired peer gets past `Hello`; the check-then-redeem gap; the host sending anything before the token check.

```rust
    async fn run(incoming: quinn::Incoming, trust: Arc<Trust>) -> Result<HostSession, Error> {
        let conn = incoming.accept()?.await?;
        let peer = peer_fingerprint(&conn)?;      // SHA-256 of the first peer certificate
        let (send, recv) = conn.accept_bi().await?;
        let mut control_tx = MsgSender::new(send, PRIORITY_CONTROL);
        let mut control_rx = MsgReceiver::new(recv);
        let hello = read_hello(&conn, &mut control_rx).await?;   // first message must be Hello
        let token = if trust.is_paired(&peer) {
            None
        } else {
            match hello.pair_token {
                Some(t) if trust.token_matches(&t, Instant::now()) => Some(t),
                _ => {
                    close(&conn, close_code::NOT_PAIRED);
                    return Err(Error::NotPaired);
                }
            }
        };
        control_tx.send(&our_hello()).await?;
        let version = agree(&conn, &mut control_tx, hello.version).await?;
        let telemetry_tx = MsgSender::new(conn.open_uni().await?, PRIORITY_TELEMETRY);
        let newly_paired = token.is_some();
        if let Some(t) = token
            && !trust.redeem(&t, peer, Instant::now())
        {
            close(&conn, close_code::NOT_PAIRED);
            return Err(Error::NotPaired);
        }
        Ok(HostSession { peer, version, newly_paired, /* … */ })
    }
```

Setup has a 5 s timeout. Admission, `endpoint.rs:56-57, 283-301`: every client first passes a QUIC Retry; then `MAX_SETUPS = 64` in total, `MAX_SETUPS_PER_IP = 2` (over the limit: `incoming.refuse()`); when 64 are in progress the oldest setup is evicted.

The engine side, `crates/vetro-engine/src/lib.rs:307-319` (setup task: `persist()` then `token_used()` for a new pairing, then hands the session over; a newer session replaces the running one), `413-417` and `435-437` (session loop: `is_paired` at session start and on every unpair wake-up, else close code 2; `Control::unpair` revokes before it wakes the loop), `744-789` (one pairing window at a time; `pairing_lock` serialises opening, closing and the expiry check). Look for: a window that stays open with no owner or UI, and a status that says closed while a token is live.

```rust
    fn start_pairing(self: &Arc<Self>) -> Result<(PairToken, u64), Error> {
        let _one_change = self.pairing_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let token = self.host.start_pairing()?;
        let generation = self.pairing_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.publish(|st| st.pairing = true);
        // … a task sleeps PAIR_TOKEN_TTL, takes pairing_lock and, if pairing_gen is still
        // `generation`, publishes pairing = false (status only; Trust expires the token itself)
        Ok((token, generation))
    }
    fn token_used(&self) {
        let _one_change = self.pairing_lock.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.host.pairing_open() {      // a window opened during the save stays open
            self.close_pairing();
        }
    }
    fn close_pairing(&self) {               // call with pairing_lock held
        self.pairing_gen.fetch_add(1, Ordering::Relaxed);
        self.publish(|st| st.pairing = false);
    }
```

Window ownership: `Control::start_pairing` gives the tray connection a `PairingLease(generation)`; `lib.rs:889-899` closes a window only if it is still the leased one. Each IPC connection holds its last lease in `OwnedWindow`, released on `pairing.stop` and on drop, `crates/vetro-engine/src/ipc.rs:96-116, 139-152`. Look for: one tray closing another tray's (or `--pair`'s) window; a window that survives its tray's crash.

```rust
    pub(crate) fn release_pairing(&self, lease: PairingLease) {
        let _one_change = self.0.pairing_lock.lock().unwrap_or_else(PoisonError::into_inner);
        if self.0.pairing_gen.load(Ordering::Relaxed) == lease.0 {
            self.0.host.stop_pairing();
            self.0.close_pairing();
        }
    }
// ipc.rs: PairingStart stores the new lease in window.lease; PairingStop and
// Drop for OwnedWindow both do: if let Some(lease) = window.lease.take() { release_pairing(lease) }
```

`paired.json`, `crates/vetro-engine/src/paired.rs:46-65, 80-90`: ≤ 64 KiB, `deny_unknown_fields`, version checked, fingerprints exactly 64 lowercase hex, no duplicates; saved via `<name>.tmp` + `sync_all` + `rename`.

### 4.3 Identity and TLS pinning

`crates/vetro-transport/src/identity.rs:90-124` (`load_or_generate`): an existing file is read bounded (`take(MAX_FILE + 1)`), must parse with a key matching its certificate, and is never overwritten; on Unix a file group or others can read is refused. A missing one is generated (rcgen, ECDSA P-256, self-signed), written with `create_new` (mode 0600 on Unix) plus `sync_all`, and removed if the write fails. Windows: `%LOCALAPPDATA%\Vetro\identity.bin`; Android: app-private storage.

Verifiers, `crates/vetro-transport/src/verify.rs:49-62` (tablet pins the host) and `124-138` (host). Both delegate `verify_tls13_signature` to rustls' own function and refuse TLS 1.2.

```rust
    fn verify_server_cert(&self, end_entity: &CertificateDer<'_>, intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>, _ocsp_response: &[u8], _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if intermediates.is_empty() && Fingerprint::of(end_entity) == self.host {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rejected())
        }
    }
// …
    fn verify_client_cert(&self, end_entity: &CertificateDer<'_>, intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let fp = Fingerprint::of(end_entity);
        if intermediates.is_empty()
            && (self.trust.is_paired(&fp) || self.trust.pairing_open(Instant::now()))
        {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(rejected())
        }
    }
```

Host TLS config, `crates/vetro-transport/src/endpoint.rs:121-127` (the client side also disables resumption):

```rust
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert()], identity.key())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
```

### 4.4 IPC: named pipe ACL and integrity level

`crates/vetro-ipc/src/pipe.rs:52-74, 100-111, 126-142`. Look for: DACL and label gaps, the tray-side squatting check, the label parser.

```rust
pub fn sddl(user_sid: &str) -> String {
    format!("O:{user_sid}D:P(A;;GA;;;{user_sid})S:(ML;;NWNR;;;ME)")
}
pub fn label_at_least_medium(sddl: &str) -> bool {
    let Some(start) = sddl.find("(ML;") else { return false; };
    let ace = sddl[start + 1..].split(')').next().unwrap_or("");
    let fields: Vec<&str> = ace.split(';').collect();
    if fields.len() != 6 { return false; }
    match fields[5] {
        "ME" | "MP" | "HI" | "SI" => true,
        sid => sid.strip_prefix("S-1-16-").and_then(|rid| rid.parse::<u32>().ok())
            .is_some_and(|rid| rid >= 0x2000),
    }
}
// … Listener::accept (engine, 100-111): every instance has the SDDL above and
// PIPE_REJECT_REMOTE_CLIENTS, the first FILE_FLAG_FIRST_PIPE_INSTANCE (146-160); a client whose
// GetNamedPipeClientSessionId differs from the engine's session is disconnected.
// … connect (tray), after opening the pipe:
    let owner = owner_sid(&client)?;
    let label = security_sddl(&client, LABEL_SECURITY_INFORMATION)?;
    // … GetNamedPipeServerSessionId(client) into `server`
    if owner != current_user_sid()?
        || server != current_session()?
        || !label_at_least_medium(&label)
    {
        return Err(/* PermissionDenied */);
    }
```

Requests: `crates/vetro-ipc/src/lib.rs:146-170` parses one line (≤ 64 KiB, UTF-8, `jsonrpc` "2.0", numeric id, `deny_unknown_fields` params object). The engine's reader, `crates/vetro-engine/src/ipc.rs:48-63, 82-83`, never holds more than 64 KiB + 1 (`rd.take(room).read_until(b'\n', line)`) and answers "message too large" then disconnects. At most 4 pipe clients; a non-subscribed client idle 30 s is closed.

### 4.5 Packet parsing

Stream framing, `crates/vetro-protocol/src/messages.rs:74-94` and the reader `crates/vetro-transport/src/channel.rs:73-94`. Every frame is `[len u32 LE][postcard]`. Look for: buffering beyond `4 + MAX_BYTES`, overflow, trailing data.

```rust
pub fn decode_framed<M: StreamMessage>(buf: &[u8]) -> Result<Option<(M, usize)>, DecodeError> {
    let Some(prefix) = buf.first_chunk::<4>() else { return Ok(None); };
    let len = u32::from_le_bytes(*prefix) as usize;
    if len > M::MAX_BYTES {
        return Err(DecodeError::TooLong { len, max: M::MAX_BYTES });
    }
    let Some(body) = buf.get(4..4 + len) else { return Ok(None); };
    let (msg, rest) = postcard::take_from_bytes::<M>(body)?;
    if !rest.is_empty() { return Err(DecodeError::TrailingBytes); }
    msg.validate().map_err(DecodeError::Invalid)?;      // range checks per message
    Ok(Some((msg, 4 + len)))
}
// MsgReceiver::recv loop:
            match decode_framed::<M>(&self.buf) {
                Ok(Some((msg, used))) => { self.buf.drain(..used); return Ok(Some(msg)); }
                Ok(None) => {}
                Err(e) => { let _ = self.stream.stop(close_code::PROTOCOL_ERROR.into()); return Err(Error::Decode(e)); }
            }
            let room = (4 + M::MAX_BYTES).saturating_sub(self.buf.len()).max(1);
            match self.stream.read_chunk(room, true).await? {
                Some(chunk) => self.buf.extend_from_slice(&chunk.bytes),
                None if self.buf.is_empty() => return Ok(None),
                None => return Err(Error::Protocol("stream ended inside a message")),
            }
```

Video fragment header (`[kind=0][frame_id u32][frag_index u16][frag_count u16][fec_parity u8][flags u8][capture_ts_us u64]`, then payload), `crates/vetro-protocol/src/datagram.rs:92-107, 147-161`:

```rust
    pub fn check(&self, payload_len: usize) -> Result<(), &'static str> {
        if self.frag_count == 0 || self.frag_count > MAX_FRAGMENTS { return Err("fragment.frag_count"); }
        if u16::from(self.fec_parity) >= self.frag_count { return Err("fragment.fec_parity"); }
        if self.frag_index >= self.frag_count { return Err("fragment.frag_index"); }
        if payload_len == 0 || !payload_len.is_multiple_of(2) || payload_len > MAX_FRAGMENT_PAYLOAD {
            return Err("fragment.payload");
        }
        Ok(())
    }
// decode_datagram, kind 0:
            let (h, payload) = body.split_first_chunk::<FRAGMENT_HEADER_BYTES>().ok_or(DecodeError::Truncated)?;
            let header = FragmentHeader { /* fields read little-endian from h[0..18] */
                flags: FrameFlags::from_bits(h[9]).ok_or(DecodeError::Invalid("fragment.flags"))?, /* … */ };
            header.check(payload.len()).map_err(DecodeError::Invalid)?;
```

Reassembler (tablet), `crates/vetro-protocol/src/reassembly.rs:174-175, 243-313`; the tablet uses `max_in_flight = 4`, `max_frame_bytes = 8 MiB`, a one-frame timeout. Look for: memory bound, panics on indexing or subtraction, restarts under adversarial frame ids, crafted parity.

```rust
            max_in_flight: cfg.max_in_flight.clamp(1, 16),
            max_frame_bytes: cfg.max_frame_bytes.min(MAX_FRAME_BYTES),
// … push():
        header.check(payload.len()).map_err(ReassemblyError::InvalidHeader)?;
        self.expire(now_us);
        let shard = payload.len();
        let found = self.slots.iter().position(|s| s.active && s.info.frame_id == header.frame_id);
        let idx = match found {
            Some(i) => {
                if !self.slots[i].matches(header, shard) {     // count, parity, flags, ts, shard size
                    return Err(ReassemblyError::Inconsistent);
                }
                i
            }
            None => {
                if let Some(l) = self.last_finished
                    && !is_newer(header.frame_id, l)            // wrapping (RFC 1982) order
                {
                    if l.wrapping_sub(header.frame_id) <= RESTART_WINDOW { return Ok(PushOutcome::Ignored); }
                    self.restart();                             // drop everything in flight
                }
                let count = usize::from(header.frag_count);
                let data = usize::from(header.data_count());
                if count.saturating_mul(shard) > self.cfg.max_frame_bytes || data * shard < LEN_PREFIX {
                    return Err(ReassemblyError::TooLarge);
                }
                let Some(i) = self.free_slot(header.frame_id) else { return Ok(PushOutcome::Ignored); };
                self.slots[i].start(header, shard, now_us);    // buf grows to count*shard, reused
                i
            }
        };
        let slot = &mut self.slots[idx];
        let k = usize::from(header.frag_index);
        if slot.have[k] { return Ok(PushOutcome::Ignored); }
        slot.have[k] = true;
        slot.received += 1;
        let data = slot.data_count();
        if k < data { slot.data_received += 1; }
        slot.buf[k * shard..(k + 1) * shard].copy_from_slice(payload);
        let missing = data - usize::from(slot.data_received);
        if missing > 0 {
            if usize::from(slot.received) < data { return Ok(PushOutcome::Pending); }
            if let Err(e) = recover(&mut self.decoder, slot) {   // reed-solomon-simd decoder
                self.drop_slot(idx);
                return Err(ReassemblyError::Fec(e));
            }
        }
        let slot = &self.slots[idx];
        let region = data * slot.shard;
        let len = u32::from_le_bytes([slot.buf[0], slot.buf[1], slot.buf[2], slot.buf[3]]) as usize;
        if len > region - LEN_PREFIX {
            self.drop_slot(idx);
            return Err(ReassemblyError::BadLength);
        }
```

### 4.6 Input injection (M1-10)

Decode-time bounds, `crates/vetro-protocol/src/messages.rs:31, 376-390, 425-436`: ≤ 256 events and ≤ 16 KiB per batch; tilt −90..=90, rotation < 360, known button bits only; positions and pressure `u16`.

Mapping, `crates/vetro-input/src/lib.rs:40-53`; the rectangle is `EnumDisplaySettingsW` of the session's monitor name (`win.rs:162-181`, `None` unless width and height > 0).

```rust
    pub fn map(&self, x: u16, y: u16) -> (i32, i32) {
        (axis(self.left, self.width, x), axis(self.top, self.height, y))
    }
fn axis(origin: i32, size: u32, v: u16) -> i32 {
    let span = u64::from(size.saturating_sub(1));
    let off = (span * u64::from(v) + 32_767) / 65_535;
    i32::try_from(i64::from(origin) + off as i64).unwrap_or(i32::MAX)
}
```

The tracker, `crates/vetro-input/src/track.rs:130-174, 205-233`, refuses (counts, never injects): any event without a rectangle, a client time going back, an 11th finger, a down for an id already down, a move/up/cancel for an unknown id, finger hover, a second pen.

```rust
    pub fn apply(&mut self, events: &[PointerEvent], inj: &mut dyn Injector) -> Counts {
        let mut c = Counts::default();
        for ev in events {
            let Some(rect) = self.rect else { c.rejected += 1; continue; };
            if ev.client_ts_us < self.last_ts { c.rejected += 1; continue; }
            self.last_ts = ev.client_ts_us;
            let (x, y) = rect.map(ev.x, ev.y);
            let accepted = match ev.tool {
                PointerTool::Finger => { /* … flush the pending frame if this event starts a new one;
                    accepted when self.touch_event(ev, x, y) returns Some(slot) */ }
                PointerTool::Pen | PointerTool::Eraser => {
                    self.flush(inj, &mut c);
                    self.pen_event(ev, x, y, inj, &mut c)
                }
            };
            if !accepted { c.rejected += 1; }
        }
        self.flush(inj, &mut c);
        c
    }
```

The engine's input thread, `crates/vetro-engine/src/input.rs:113-136` (one per session, started at `lib.rs:459-472`, after the `is_paired` check of 4.2). The rectangle is re-read only when no contact is down and the pen is out of range; a new target cancels every contact; the thread's end (session end, stream end or error) calls `cancel_all`.

```rust
            Next::Msg(Ok(Some(InputMessage::Batch(events)))) => {
                let recv_us = cx.clock.now_us();
                if inj.is_none() && monitor.is_some() && let Some(f) = factory.take() {
                    inj = f().inspect_err(/* log */).ok();
                }
                let Some(i) = inj.as_deref_mut() else { continue; };   // read and dropped
                if t.idle() {
                    t.set_rect(monitor.as_deref().and_then(|m| i.monitor_rect(m)));
                }
                let c = t.apply(&events, i);
                // … hold refresh, telemetry record
```

Windows backend, `crates/vetro-input/src/win.rs:188-230`: at most `MAX_TOUCHES` entries per frame into a fixed 10-entry buffer. Windows ignores an injected `POINTER_FLAG_CANCELED`, so a frame with a cancel first destroys and recreates the synthetic touch device (destroying it cancels its contacts), then puts the remaining contacts down again; a pen cancel recreates the pen device (`232-238`).

### 4.7 Close codes (PR #117)

`crates/vetro-transport/src/lib.rs:48-61, 168-184`: `0` normal, `1` protocol error, `2` not paired, `3` version mismatch, `4` host error (retry may help), `5` host setup (virtual display driver missing or mode not offered: retry cannot help). The host never sends a close reason (`conn.close(code.into(), b"")`, `endpoint.rs:153-155`).

```rust
            C::ApplicationClosed(c) => match u32::try_from(c.error_code.into_inner()) {
                Ok(close_code::NOT_PAIRED) => Self::NotPaired,
                Ok(close_code::HOST_ERROR) => Self::HostError,
                Ok(close_code::HOST_SETUP) => Self::HostSetup,
                _ => Self::Connection(e),
            },
```

Host, `crates/vetro-engine/src/lib.rs:450-452` and `648-660`: `DisplayError::DriverMissing | ModeNotOffered` → code 5, other display errors → 4; the reason goes to the tray only. Client, `crates/vetro-client/src/session.rs:156-166`: only `HostError`, or a non-handshake transport error while already retrying before `Configure`, is retried (5 waits, 0.5–8 s); `HostSetup` ends at once.

## 5. Questions

- **Q1. Pairing window.** During the 5-minute window any LAN peer passes the TLS handshake provisionally and only the 128-bit token in `Hello` decides (4.1, 4.2). Are entropy, lifetime, constant-time compare and the check-then-redeem split enough against a LAN attacker? Can an unpaired peer receive frames or control, or keep a session after an unpair (a setup in flight, the `sessions` queue, "newer session replaces the running one")? Can one tray close another's window, or a window outlive its tray?
- **Q2. Pinning.** Is "no intermediates + SHA-256 of the end-entity DER equals the pin + rustls' own `verify_tls13_signature`" a sound pin on both sides? With resumption, tickets and 0-RTT off, can `verify_client_cert` be skipped, or `peer_identity()` (first certificate) differ from the verified one?
- **Q3. Untrusted bytes.** Is the reassembler's memory bounded by about `max_in_flight × (max_frame_bytes + MAX_FRAGMENTS)` plus the Reed–Solomon work space? Can input panic it (`slot.buf` slicing, `region - LEN_PREFIX`, `data - data_received`) or force a heavy FEC decode per datagram? Can a stream peer make the host buffer more than `4 + MAX_BYTES`, cause quadratic work (`drain` per message), or make `postcard` allocate beyond the frame body?
- **Q4. Pipe ACL.** Are this SDDL, remote clients rejected, the first-instance flag and the session-id check enough against another local account, an AppContainer or Low-integrity process of the same user, and a name squatter? Is the string-based `label_at_least_medium` robust against SDDL it does not expect?
- **Q5. Input and close codes.** Can a wire event reach a desktop pixel outside the virtual monitor, or leave a contact or the pen down after a session ends, the monitor changes, or `Device::new` fails during a cancel? The input thread runs apart from the session loop: how much input can still go in after `Control::unpair`? Can a paired tablet turn device recreation on cancel into CPU or handle exhaustion? Is classifying close codes by `u32` value sound, and can anyone but the pinned host make the tablet stop retrying?

## 6. Known limits (already tracked: do not report)

- **Tray:** no `engine.stop` yet; the tablet tries only the address `dialAddress` picks. A `vetro-engine --pair` window has no lease: it ends when used, replaced or after 5 minutes.
- **Setup-slot eviction (ARCHITECTURE R11).** A LAN host with many addresses and enough CPU can keep evicting the tablet's setup; accepted for M1.
- **Same-user Medium-integrity processes are trusted**; the key in `identity.bin` is not encrypted (profile ACL only). By design (ADR-0008, ARCHITECTURE §8).
- **Input:** none into elevated windows (UIPI); after a network stall the backlog (at most one stream window, about 30 batches) is injected late, in order; thread priority is not MMCSS yet (#103).
- **Reassembler (#80):** after a numbering restart, late fragments of the old numbering open slots instead of being ignored.
- **`PairUri.kt`** shape-checks IPv6 only; the Rust client rejects a bad one; the host is IPv4-only.
- **mDNS:** `mdns-sd`'s DNS parser is not fuzzed by us (`cargo deny` gate).
- **`paired.json` rename is not write-through**: a power cut can restore the previous list, never a half one.
- **`FFMPEG_DIR`** is a development DLL search path; the future privileged service must ignore it.
- USB tethering path (#28); unsigned installer (#29).
