# Vetro M1: external security review packet

Prepared by Vetro contributors. All excerpts and line numbers are at `main` commit `385bdde` (2026-12-22).

## 1. Your role and the answer format

You are a senior security and systems reviewer. Vetro turns an Android tablet into an extended monitor for a Windows PC: the PC captures a virtual display, encodes it and sends it over QUIC; the tablet decodes and shows it, and its touch and pen are injected on the PC. Everything is Rust except the Android UI (Kotlin).

Find real defects: protocol, crypto and pairing flaws, parsing bugs (panics, unbounded memory or CPU), races and time-of-check gaps, input reaching where it must not. No style remarks; do not repeat the known limits of section 6. If you need code you cannot see, say which.

Answer in this order:
1. **Findings**, numbered. Each: severity (critical / high / medium / low), location (`file:line`), the attack or failure scenario step by step, and a suggested fix.
2. **Answers to the questions** of section 5, Q1 to Q5, short.
3. **Nothing found**: the areas you checked and found sound, one line each.

## 2. The system

- **Processes.** `vetro-engine.exe`: headless host, runs as the logged-in user (unprivileged); owns the QUIC port (UDP 47800 on `0.0.0.0`), the mDNS advert and the named pipe. `Vetro.exe`: tray app (Tauri 2), shows the pairing QR and paired devices, talks to the engine over the pipe (line-delimited JSON-RPC). Android app: Kotlin UI plus a Rust library (`vetro-client`) for transport, reassembly, FEC and the hardware decoder.
- **Transport.** QUIC (`quinn` 0.11, `rustls` with ring), TLS 1.3 only, ALPN `vetro/1`, mutual TLS with self-signed certificates pinned by SHA-256 (no WebPKI). Video in datagrams (host to client only); control, input and telemetry in streams. Wi-Fi or USB tethering.
- **Pairing.** The tray shows `vetro://pair?fp=<host cert SHA-256>&t=<TOKEN-PLACEHOLDER: 32 hex digits>&a=<IPv4,…>&p=<port>`. The tablet pins `fp`, connects with its own certificate and sends `t` in its first message (`Hello`); the host checks the token and pins the tablet's fingerprint in `paired.json`.
- **Trust boundaries.** (a) LAN attacker: reaches the QUIC handshake and the mDNS responder, does not see the QR. (b) Local process on the PC: other accounts, other logon sessions and Low-integrity processes of the same user must not reach the pipe; same-user Medium-integrity processes are trusted by design. (c) Malicious or stolen tablet: trusted until unpaired in the tray; the host parses everything it sends, and its input drives the PC desktop. A malicious host (only if the tablet scanned its QR) feeds the reassembler.

## 3. Key decisions (security and robustness only)

- [ADR-0008](../adr/0008-security-pairing.md): mandatory QR pairing; single-use 128-bit token, 5-minute TTL; pinned mutual TLS on every transport, no insecure mode; parsers property-tested; unpair revokes at once.
- [ADR-0006](../adr/0006-transport-quic.md): QUIC; video datagrams with Reed–Solomon parity, no retransmission; streams for control, input (highest priority), telemetry.
- [ADR-0019](../adr/0019-frame-numbering-never-restarts.md): frame numbering never restarts within a stream; the reassembler ignores older fragments, and a watchdog covers a host that breaks the rule.
- [ADR-0009](../adr/0009-input-injection.md): native touch (10 contacts) and pen through synthetic pointer devices, on their own stream and thread; coordinates normalised to the virtual monitor; unprivileged, so UIPI keeps input out of elevated windows and nothing reaches the secure desktop.
- [ADR-0023](../adr/0023-tethering-firewall-rule.md): on the Public USB-tethering network the owner adds one inbound firewall rule, scoped to the engine, UDP, that adapter and the local subnet.
- [ADR-0001](../adr/0001-strategy-new-rust-core.md): our own Rust core. `vetro-protocol`, `vetro-transport` and `vetro-engine` are `#![forbid(unsafe_code)]`; `unsafe` lives only in Win32/JNI/FFI code.
- No resumption or 0-RTT on either side.
- Close codes are QUIC application codes, append-only, outside version negotiation; an unknown code is a plain connection end (ARCHITECTURE §7.1).
- Wire limits: control message ≤ 512 KiB, input ≤ 16 KiB and ≤ 256 events, telemetry ≤ 1 KiB, IPC line ≤ 64 KiB, frame ≤ 8 MiB, ≤ 8192 fragments, ≤ 255 parity fragments.

## 4. Security-critical excerpts

Code lines are verbatim from our repository. A line `//@N` is not code: it says that the next line is line N of the file and that what lies between is cut.

### 4.1 Pairing token and the QR

`crates/vetro-transport/src/pairing.rs`. Look for: expiry and single use under races; a wrong token cancelling the owner's pairing.

```rust
//@10
pub const PAIR_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
//@13
struct State {
    paired: HashSet<Fingerprint>,
//@16
    pending: Option<(PairToken, Instant)>,
}
//@21
    fn live_token(&mut self, now: Instant) -> Option<&PairToken> {
        if self.pending.as_ref().is_some_and(|(_, exp)| now >= *exp) {
            self.pending = None;
        }
        self.pending.as_ref().map(|(t, _)| t)
    }
//@52
    pub(crate) fn pairing_open(&self, now: Instant) -> bool {
        self.lock().live_token(now).is_some()
    }
//@57
    pub(crate) fn start_pairing(&self, now: Instant) -> Result<PairToken, Error> {
        let mut bytes = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
            .map_err(|_| Error::Identity("system random generator failed"))?;
        let token = PairToken(bytes);
        self.lock().pending = Some((token.clone(), now + PAIR_TOKEN_TTL));
        Ok(token)
    }
//@73
    pub(crate) fn token_matches(&self, token: &PairToken, now: Instant) -> bool {
        self.lock().live_token(now) == Some(token)
    }
//@80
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

`PairToken`'s `==` is constant time (`crates/vetro-protocol/src/messages.rs:159-168`).

The QR content, `crates/vetro-engine/src/lib.rs` (never logged):

```rust
//@835
        let ip = ips.join(",");
        let t: String = token.0.iter().map(|b| format!("{b:02x}")).collect();
        Ok(format!(
            "vetro://pair?fp={}&t={t}&a={ip}&p={}",
            self.fingerprint,
            addr.port()
        ))
```

`a=` lists up to 4 LAN IPv4 addresses, USB tethering first (`crates/vetro-engine/src/discovery.rs:188-198`). The tablet's parser, `android/app/src/main/java/dev/vetro/app/PairUri.kt`; a `vetro://pair` link opened from another app only fills the field, and the owner taps Pair.

```kotlin
//@32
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
//@47
            return PairUri(fp, token, addresses, port)
        }
```

The cut lines check `a` (IP addresses) and `p` (1..65535). The pin, not the address, authenticates the host.

### 4.2 Session setup: how a device becomes paired

`crates/vetro-transport/src/endpoint.rs`. Look for: any path where an unpaired peer gets past `Hello`; the check-then-redeem gap; the host sending anything before the token check.

```rust
//@414
    async fn run(incoming: quinn::Incoming, trust: Arc<Trust>) -> Result<HostSession, Error> {
        let conn = incoming.accept()?.await?;
        let peer = peer_fingerprint(&conn)?;
        let (send, recv) = conn.accept_bi().await?;
        let mut control_tx = MsgSender::new(send, PRIORITY_CONTROL);
        let mut control_rx = MsgReceiver::new(recv);
        let hello = read_hello(&conn, &mut control_rx).await?;
//@424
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
//@436
        control_tx.send(&our_hello()).await?;
        let version = agree(&conn, &mut control_tx, hello.version).await?;
        let telemetry_tx = MsgSender::new(conn.open_uni().await?, PRIORITY_TELEMETRY);

        let newly_paired = token.is_some();
        if let Some(t) = token
            && !trust.redeem(&t, peer, Instant::now())
        {
//@445
            close(&conn, close_code::NOT_PAIRED);
            return Err(Error::NotPaired);
        }
```

Setup has a 5 s timeout. Admission (`endpoint.rs:56-57, 283-302, 334-356`): every client first passes a QUIC Retry; then at most 64 setups in total and 2 per IP (over the limit: refused); when 64 are in progress the oldest is evicted.

The engine side (`crates/vetro-engine/src/lib.rs:329-353`): a setup task calls `persist()` then `token_used()` for a new pairing, then hands the session over; a newer session replaces the running one. The session loop checks `is_paired` at session start and on every unpair wake-up (`lib.rs:443-447, 465-467`), and `Control::unpair` revokes before it wakes the loop (`lib.rs:936-942`). Opening, closing and the 5-minute expiry of the pairing window are serialised by `pairing_lock`. Look for: a window left open with no UI, a status saying closed while a token is live.

`crates/vetro-engine/src/lib.rs`:

```rust
//@774
    fn start_pairing(self: &Arc<Self>) -> Result<(PairToken, u64), Error> {
        let _one_change = self
            .pairing_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let token = self.host.start_pairing()?;
        let generation = self.pairing_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.publish(|st| st.pairing = true);
//@797
        Ok((token, generation))
    }
//@803
    fn token_used(&self) {
        let _one_change = self
            .pairing_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.host.pairing_open() {
            self.close_pairing();
        }
    }
//@815
    fn close_pairing(&self) {
        self.pairing_gen.fetch_add(1, Ordering::Relaxed);
        self.publish(|st| st.pairing = false);
    }
```

`Control::start_pairing` gives the tray connection a `PairingLease(generation)`:

```rust
//@921
    pub(crate) fn release_pairing(&self, lease: PairingLease) {
        let _one_change = self
            .0
            .pairing_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.0.pairing_gen.load(Ordering::Relaxed) == lease.0 {
            self.0.host.stop_pairing();
            self.0.close_pairing();
        }
    }
```

Each IPC connection holds its last lease and releases it on `pairing.stop` and on drop (`crates/vetro-engine/src/ipc.rs:110-116, 147-152`). Look for: one tray closing another tray's (or `--pair`'s) window; a window that survives its tray's crash.

`paired.json` (`crates/vetro-engine/src/paired.rs:46-65, 80-90`): bounded, strictly parsed, replaced via a temporary file and `rename`.

### 4.3 Identity and TLS pinning

`crates/vetro-transport/src/identity.rs:90-124` (`load_or_generate`): an existing file is read bounded, must parse with a key matching its certificate, and is never overwritten; a missing one is generated (ECDSA P-256, self-signed) with `create_new` (mode 0600 on Unix). Windows: `%LOCALAPPDATA%\Vetro\identity.bin`; Android: app storage.

Verifiers, `crates/vetro-transport/src/verify.rs`: the tablet pins the host, then the host checks the client. Both delegate `verify_tls13_signature` to rustls' own function and refuse TLS 1.2.

```rust
//@49
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if intermediates.is_empty() && Fingerprint::of(end_entity) == self.host {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rejected())
        }
    }
//@124
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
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

Host TLS config, `crates/vetro-transport/src/endpoint.rs` (client resumption disabled too):

```rust
//@121
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert()], identity.key())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
```

### 4.4 IPC: named pipe ACL and integrity level

`crates/vetro-ipc/src/pipe.rs`. Look for: DACL and label gaps, the tray-side squatting check, the label parser.

```rust
//@52
pub fn sddl(user_sid: &str) -> String {
    format!("O:{user_sid}D:P(A;;GA;;;{user_sid})S:(ML;;NWNR;;;ME)")
}
//@58
pub fn label_at_least_medium(sddl: &str) -> bool {
    let Some(start) = sddl.find("(ML;") else {
        return false;
    };
    let ace = sddl[start + 1..].split(')').next().unwrap_or("");
    let fields: Vec<&str> = ace.split(';').collect();
    if fields.len() != 6 {
        return false;
    }
    match fields[5] {
        "ME" | "MP" | "HI" | "SI" => true,
        sid => sid
            .strip_prefix("S-1-16-")
            .and_then(|rid| rid.parse::<u32>().ok())
            .is_some_and(|rid| rid >= 0x2000),
    }
}
```

On the engine side every instance has that SDDL and `PIPE_REJECT_REMOTE_CLIENTS`, the first one `FILE_FLAG_FIRST_PIPE_INSTANCE`, and a client from another logon session is disconnected (`pipe.rs:100-111, 153-155`).

Tray side, after opening the pipe (`server` is filled by `GetNamedPipeServerSessionId`):

```rust
//@126
    let owner = owner_sid(&client)?;
    let label = security_sddl(&client, LABEL_SECURITY_INFORMATION)?;
//@134
    if owner != current_user_sid()?
        || server != current_session()?
        || !label_at_least_medium(&label)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the pipe belongs to another user, session or a low-integrity process",
        ));
    }
    Ok(client)
```

Requests: `crates/vetro-ipc/src/lib.rs:149-175` strictly parses one JSON-RPC line (≤ 64 KiB). The engine's reader (`crates/vetro-engine/src/ipc.rs:48-54, 78-84`) never holds more than 64 KiB + 1 and answers "message too large" then disconnects. At most 4 pipe clients; a non-subscribed client idle 30 s is closed.

### 4.5 Packet parsing

Every stream frame is `[len u32 LE][postcard]`. Look for: buffering beyond `4 + MAX_BYTES`, overflow, trailing data. `crates/vetro-protocol/src/messages.rs`:

```rust
//@74
pub fn decode_framed<M: StreamMessage>(buf: &[u8]) -> Result<Option<(M, usize)>, DecodeError> {
    let Some(prefix) = buf.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = u32::from_le_bytes(*prefix) as usize;
    if len > M::MAX_BYTES {
        return Err(DecodeError::TooLong {
            len,
            max: M::MAX_BYTES,
        });
    }
    let Some(body) = buf.get(4..4 + len) else {
        return Ok(None);
    };
    let (msg, rest) = postcard::take_from_bytes::<M>(body)?;
    if !rest.is_empty() {
        return Err(DecodeError::TrailingBytes);
    }
    msg.validate().map_err(DecodeError::Invalid)?;
    Ok(Some((msg, 4 + len)))
}
```

The reader, `crates/vetro-transport/src/channel.rs`:

```rust
//@73
    pub async fn recv(&mut self) -> Result<Option<M>, Error> {
        loop {
            match decode_framed::<M>(&self.buf) {
                Ok(Some((msg, used))) => {
                    self.buf.drain(..used);
                    return Ok(Some(msg));
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = self.stream.stop(close_code::PROTOCOL_ERROR.into());
                    return Err(Error::Decode(e));
                }
            }
//@88
            let room = (4 + M::MAX_BYTES).saturating_sub(self.buf.len()).max(1);
            match self.stream.read_chunk(room, true).await? {
                Some(chunk) => self.buf.extend_from_slice(&chunk.bytes),
                None if self.buf.is_empty() => return Ok(None),
                None => return Err(Error::Protocol("stream ended inside a message")),
            }
        }
    }
```

Video fragment header (`[kind=0][frame_id u32][frag_index u16][frag_count u16][fec_parity u8][flags u8][capture_ts_us u64]`, little-endian, then payload), `crates/vetro-protocol/src/datagram.rs`; `decode_datagram` (`datagram.rs:144-163`) refuses unknown flag bits and calls:

```rust
//@92
    pub fn check(&self, payload_len: usize) -> Result<(), &'static str> {
        if self.frag_count == 0 || self.frag_count > MAX_FRAGMENTS {
            return Err("fragment.frag_count");
        }
        if u16::from(self.fec_parity) >= self.frag_count {
            return Err("fragment.fec_parity");
        }
        if self.frag_index >= self.frag_count {
            return Err("fragment.frag_index");
        }
        if payload_len == 0 || !payload_len.is_multiple_of(2) || payload_len > MAX_FRAGMENT_PAYLOAD
        {
            return Err("fragment.payload");
        }
        Ok(())
    }
```

Reassembler (tablet), `crates/vetro-protocol/src/reassembly.rs`; the tablet uses 4 frames in flight, 8 MiB per frame and a timeout of one frame interval. Look for: memory bound, panics on indexing or subtraction, freezes or losses under adversarial frame ids and timing, crafted parity.

```rust
//@239
    pub fn expire(&mut self, now_us: u64) -> u32 {
        let step = now_us.saturating_sub(self.last_now_us);
        self.clock_us += step.min(self.expire_period_us());
        self.last_now_us = now_us;
        let mut dropped = 0;
        for i in 0..self.slots.len() {
            let s = &self.slots[i];
            if s.active && self.clock_us - s.last_seen_us > self.cfg.frame_timeout_us {
//@265
        header
            .check(payload.len())
            .map_err(ReassemblyError::InvalidHeader)?;
        self.expire(now_us);
        let shard = payload.len();
        let found = self
            .slots
            .iter()
            .position(|s| s.active && s.info.frame_id == header.frame_id);
        let idx = match found {
            Some(i) => {
                if !self.slots[i].matches(header, shard) {
                    return Err(ReassemblyError::Inconsistent);
                }
                i
            }
            None => {
                let count = usize::from(header.frag_count);
                let data = usize::from(header.data_count());
                if count.saturating_mul(shard) > self.cfg.max_frame_bytes
                    || data * shard < LEN_PREFIX
                {
                    return Err(ReassemblyError::TooLarge);
                }
//@290
                if let Some(l) = self.last_finished
                    && !is_newer(header.frame_id, l)
                {
                    let stuck = WATCHDOG_INTERVALS.saturating_mul(self.cfg.frame_timeout_us);
                    if u64::from(l.wrapping_sub(header.frame_id)) > WATCHDOG_INTERVALS
                        && now_us.saturating_sub(self.finished_us) > stuck
                    {
//@300
                        self.last_finished = Some(header.frame_id);
                        self.finished_us = now_us;
                        self.lost += 1;
                        self.last_lost = Some(header.frame_id);
                    }
                    return Ok(PushOutcome::Ignored);
                }
                let Some(i) = self.free_slot(header.frame_id) else {
                    return Ok(PushOutcome::Ignored);
                };
                self.slots[i].start(header, shard, self.clock_us);
                i
            }
```

```rust
//@315
        let slot = &mut self.slots[idx];
        let k = usize::from(header.frag_index);
        if slot.have[k] {
            return Ok(PushOutcome::Ignored);
        }
        slot.have[k] = true;
        slot.last_seen_us = self.clock_us;
        slot.received += 1;
        let data = slot.data_count();
        if k < data {
            slot.data_received += 1;
        }
        slot.buf[k * shard..(k + 1) * shard].copy_from_slice(payload);

        let missing = data - usize::from(slot.data_received);
        if missing > 0 {
            if usize::from(slot.received) < data {
                return Ok(PushOutcome::Pending);
            }
            if let Err(e) = recover(&mut self.decoder, slot) {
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

`recover` runs the `reed-solomon-simd` decoder. `retire` (`reassembly.rs:393-417`) counts ids skipped between two finished frames as lost.

### 4.6 Input injection

Decode-time bounds, `crates/vetro-protocol/src/messages.rs:31, 376-390, 425-436`: ≤ 256 events and ≤ 16 KiB per batch; tilt −90..=90, rotation < 360, known button bits only; positions and pressure `u16`.

The rectangle is `EnumDisplaySettingsW` of the session's monitor name (`crates/vetro-input/src/win.rs:160-179`). The mapping, `crates/vetro-input/src/lib.rs`:

```rust
//@42
    pub fn map(&self, x: u16, y: u16) -> (i32, i32) {
        (
            axis(self.left, self.width, x),
            axis(self.top, self.height, y),
        )
    }
//@50
fn axis(origin: i32, size: u32, v: u16) -> i32 {
    let span = u64::from(size.saturating_sub(1));
    let off = (span * u64::from(v) + 32_767) / 65_535;
    // `off` < 2^32, so it fits an i64; saturate at the end of the desktop's coordinate range.
    i32::try_from(i64::from(origin) + off as i64).unwrap_or(i32::MAX)
}
```

The tracker, `crates/vetro-input/src/track.rs`, refuses (counts, never injects) any event without a rectangle, a client time going back, an 11th finger, a down for an id already down, a move/up/cancel for an unknown id, finger hover and a second pen.

```rust
//@126
    pub fn apply(&mut self, events: &[PointerEvent], inj: &mut dyn Injector) -> Counts {
        let mut c = Counts::default();
        for ev in events {
            let Some(rect) = self.rect else {
                c.rejected += 1;
                continue;
            };
            if ev.client_ts_us < self.last_ts {
                c.rejected += 1;
                continue;
            }
            self.last_ts = ev.client_ts_us;
            let (x, y) = rect.map(ev.x, ev.y);
            let accepted = match ev.tool {
//@201
    fn touch_event(&mut self, ev: &PointerEvent, x: i32, y: i32) -> Option<usize> {
        let found = self.find(ev.pointer_id);
        match (ev.action, found) {
            (PointerAction::Down, None) => {
                let i = self.slots.iter().position(Option::is_none)?;
//@215
            (PointerAction::Move | PointerAction::Up, Some(i)) => {
                let s = self.slots[i].as_mut()?;
//@223
            (PointerAction::Cancel, Some(i)) => {
                self.slots[i].as_mut()?.phase = Phase::Cancel;
//@227
            _ => None,
        }
```

The engine's input thread, `crates/vetro-engine/src/input.rs` (one per session, started after the `is_paired` check of 4.2). The rectangle is re-read only when no contact is down and the pen is out of range (`input.rs:132-134`). A new target monitor (`input.rs:102-108`) and the thread's end (`input.rs:160-162`; session end, stream end or error) call `cancel_all`; the session loop ends the thread after closing the connection (`crates/vetro-engine/src/lib.rs:539-552`). Windows ignores an injected `POINTER_FLAG_CANCELED`, so on a cancel the backend destroys and recreates the synthetic device, which cancels its contacts, and the remaining ones go down again (`crates/vetro-input/src/win.rs:186-192`, pen `230-236`).

### 4.7 Close codes and reconnection

`crates/vetro-transport/src/lib.rs:51-62`: `0` normal, `1` protocol error, `2` not paired, `3` version mismatch, `4` host error (retry may help), `5` host setup (virtual display driver missing or mode not offered: retry cannot help). The host never sends a close reason.

```rust
//@194
            C::ApplicationClosed(c) => match u32::try_from(c.error_code.into_inner()) {
                Ok(close_code::NOT_PAIRED) => Self::NotPaired,
                Ok(close_code::HOST_ERROR) => Self::HostError,
                Ok(close_code::HOST_SETUP) => Self::HostSetup,
                _ => Self::Connection(e),
            },
            _ => Self::Connection(e),
```

The tablet reconnects by itself. `is_lost()` (`lib.rs:105-115`) means the link ended without an answer: I/O error, timeout (idle 5 s), or a connection error other than an application close, local close or version mismatch. `crates/vetro-client/src/session.rs`:

```rust
//@118
fn retry(e: &Error, configured: bool, before: Option<Cause>) -> Option<Cause> {
    match e {
        Error::HostError => Some(Cause::HostError),
        // A first connection that never worked is not a lost network: the address may be wrong.
        Error::Transport(e)
            if e.is_lost() && (configured || before == Some(Cause::NetworkLost)) =>
        {
            Some(Cause::NetworkLost)
        }
//@130
        Error::Transport(e)
            if !configured
                && before == Some(Cause::HostError)
                && !matches!(e, vetro_transport::Error::Handshake(_)) =>
        {
            Some(Cause::HostError)
        }
        _ => None,
    }
}
```

After a lost network it waits 0.5, 1, 2, 2, … s without end; after code 4 it gives up after 5 attempts (`session.rs:159-180`). Retries drop the pairing token and use a new UDP socket (`session.rs:222, 228`). Host: missing driver or mode gives code 5, other display errors 4 (`crates/vetro-engine/src/lib.rs:684-690`).

## 5. Questions

- **Q1. Pairing window.** During the 5-minute window any LAN peer passes the TLS handshake provisionally and only the 128-bit token in `Hello` decides (4.1, 4.2). Are entropy, lifetime, constant-time compare and the check-then-redeem split enough against a LAN attacker? Can an unpaired peer receive frames or control, or keep a session after an unpair (a setup in flight, the `sessions` queue, "newer session replaces the running one")? Can one tray close another's window, or a window outlive its tray?
- **Q2. Pinning.** Is "no intermediates + SHA-256 of the end-entity DER equals the pin + rustls' own `verify_tls13_signature`" a sound pin on both sides? With resumption, tickets and 0-RTT off, can `verify_client_cert` be skipped, or `peer_identity()` (first certificate) differ from the verified one?
- **Q3. Untrusted bytes.** Is the reassembler's memory bounded by about `max_in_flight × (max_frame_bytes + MAX_FRAGMENTS)` plus the Reed–Solomon work space? Can input panic it (`slot.buf` slicing, `region - LEN_PREFIX`, `data - data_received`, `clock_us - last_seen_us`) or force a heavy FEC decode per datagram? Can frame ids or timing freeze the picture for longer than the watchdog allows? Can a stream peer make the host buffer more than `4 + MAX_BYTES`, cause quadratic work (`drain` per message), or make `postcard` allocate beyond the frame body?
- **Q4. Pipe ACL.** Are this SDDL, remote clients rejected, the first-instance flag and the session-id check enough against another local account, an AppContainer or Low-integrity process of the same user, and a name squatter? Is the string-based `label_at_least_medium` robust against SDDL it does not expect?
- **Q5. Input, close codes, reconnection.** Can a wire event reach a desktop pixel outside the virtual monitor, or leave a contact or the pen down after a session ends, the network drops, the monitor changes, or `Device::new` fails during a cancel? How much input can still go in after `Control::unpair`? Can a paired tablet turn device recreation on cancel into CPU or handle exhaustion? Can anyone but the pinned host make the tablet stop retrying, retry forever when it should stop, or connect elsewhere?

## 6. Known limits (already tracked: do not report)

- **Tray:** there is no `engine.stop`. A `vetro-engine --pair` window has no lease: it ends when used, replaced or after 5 minutes.
- **Setup-slot eviction (ARCHITECTURE R11).** A LAN host with many addresses and enough CPU can keep evicting the tablet's setup; accepted for M1.
- **Same-user Medium-integrity processes are trusted**; the key in `identity.bin` is not encrypted (profile ACL only). By design (ADR-0008, ARCHITECTURE §8).
- **Input:** none into elevated windows (UIPI); after a network stall the backlog (at most one stream window, about 30 batches) is injected late, in order.
- **Reassembler (ADR-0019):** if the host broke the numbering rule, the picture freezes for about 66 frame intervals. A stray fragment more than 64 frames back after as long a silence costs one keyframe request and can, rarely, deliver a frame twice or out of order.
- **`PairUri.kt`** shape-checks IPv6 only; the Rust client rejects a bad one; the host is IPv4-only.
- **mDNS:** we do not fuzz `mdns-sd`'s DNS parser.
- **`paired.json` rename is not write-through**: a power cut can restore the previous list, never a half one.
- **`FFMPEG_DIR`** is a development DLL search path; the future privileged service must ignore it.
- The installer is not signed yet.
