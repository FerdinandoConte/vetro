# Vetro M1: external security review packet

## 1. Your role and the answer format

You are a senior security and systems reviewer. Vetro turns an Android tablet into an extended monitor for a Windows PC over Wi-Fi: the PC captures a virtual display, encodes it, sends it over QUIC to the tablet, which decodes and shows it. Everything is Rust except the Android UI (Kotlin). Below are the design, the trust boundaries and excerpts of the security-critical code as it is on `main` today.

Find real defects: protocol, crypto and pairing flaws, parsing bugs (panics, unbounded memory or CPU), races and time-of-check/time-of-use gaps. Do not comment on style, naming or documentation. Do not repeat the known limits in section 6. If something depends on code you cannot see, say what you would need to see.

Answer in this order:
1. **Findings**, numbered. Each: severity (critical / high / medium / low), location (`file:line` as given in the excerpt headers), the attack or failure scenario step by step, and a suggested fix.
2. **Answers to the questions** of section 5, Q1 to Q5, short.
3. **Nothing found**: the areas you checked and found sound, one line each.

## 2. The system

- **Processes.** `vetro-engine.exe`: headless host, runs as the logged-in user (unprivileged, per-user install). It owns the QUIC port (UDP 47800 on `0.0.0.0`), the mDNS advert and the named pipe. `Vetro.exe`: tray app (Tauri 2), shows the pairing QR and the paired devices, talks to the engine over the named pipe with line-delimited JSON-RPC. Android app: Kotlin UI plus a Rust library (`vetro-client`) that owns transport, reassembly, FEC and feeding the hardware decoder.
- **Transport.** QUIC with `quinn` 0.11 and `rustls` (ring provider), TLS 1.3 only, ALPN `vetro/1`, mutual TLS with self-signed certificates pinned by SHA-256 fingerprint (no WebPKI). Video goes in unreliable datagrams (host to client only); control, input and telemetry go in streams.
- **Pairing.** The tray shows `vetro://pair?fp=<host cert SHA-256>&t=<128-bit token>&a=<IPv4>&p=<port>`. The tablet pins `fp`, connects with its own certificate and sends `t` in its first message (`Hello`); the host checks the token and pins the tablet's fingerprint in `paired.json`.
- **Trust boundaries.** (a) LAN attacker: reaches the QUIC handshake and the mDNS responder, reads mDNS adverts, does not see the QR. (b) Local unprivileged process on the PC: other accounts, other logon sessions and Low-integrity processes of the same user must not reach the pipe; same-user Medium-integrity processes are trusted by design (they can already read the key file and control the desktop). (c) Malicious or stolen tablet: a paired tablet is trusted until unpaired in the tray; everything it sends is parsed by the host. Conversely, a malicious host (only if the tablet scanned its QR) feeds datagrams to the tablet's reassembler.
- **Input injection is not on `main`** (work item M1-10, issue #24). The host reads the input stream, validates each message and discards it (`crates/vetro-engine/src/lib.rs:400-404`).

## 3. Key decisions (security and robustness only)

- [ADR-0008](../adr/0008-security-pairing.md): mandatory QR pairing; single-use 128-bit token, 5-minute TTL; pinned mutual TLS on every transport, no insecure mode; parsers fuzzed and property-tested; unpair revokes at once.
- [ADR-0006](../adr/0006-transport-quic.md): QUIC/quinn; video in datagrams with Reed–Solomon parity, no retransmission; separate streams for control, input (highest priority), telemetry.
- [ADR-0011](../adr/0011-host-processes.md): engine and tray are separate processes; per-user named pipe with JSON-RPC.
- [ADR-0009](../adr/0009-input-injection.md): input only from an authenticated session; MVP unprivileged (no input into elevated windows).
- [ADR-0010](../adr/0010-android-client.md): parsing, reassembly and FEC in Rust on the tablet, not Kotlin.
- [ADR-0001](../adr/0001-strategy-new-rust-core.md): our own Rust core, no GPL code. `vetro-protocol` (no I/O), `vetro-transport` and `vetro-engine` are `#![forbid(unsafe_code)]`; `unsafe` lives only in the pipe module (Win32), the Android JNI/NDK glue and the FFmpeg/D3D11 FFI.
- Resumption and 0-RTT are off on both sides, so every connection runs the verifiers (a resumed handshake would skip an unpair).
- Wire limits: control message ≤ 512 KiB, input ≤ 16 KiB, telemetry ≤ 1 KiB, IPC line ≤ 64 KiB, frame ≤ 8 MiB, ≤ 8192 fragments, ≤ 255 parity fragments.

## 4. Security-critical excerpts (`main`, commit 60f53f1)

Excerpts are trimmed and some lines re-wrapped; `// …` and `/* … */` mark cuts. Short trailing comments may be ours, added for this packet; the code itself is verbatim.

### 4.1 Pairing token: creation, lifetime, single use

`crates/vetro-transport/src/pairing.rs:10-88`. Look for: expiry and single use under races; whether a wrong token can cancel the owner's pairing; the provisional handshake window.

```rust
pub const PAIR_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
// …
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
    pub(crate) fn stop_pairing(&self) {
        self.lock().pending = None;
    }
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

`crates/vetro-protocol/src/messages.rs:156-165`, the token compare:

```rust
impl PartialEq for PairToken {
    fn eq(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}
```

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

The whole setup runs under a 5 s timeout. Admission before it, `endpoint.rs:56-57, 283-301`:

```rust
const MAX_SETUPS: usize = 64;
const MAX_SETUPS_PER_IP: usize = 2;
// …
            let incoming = self.endpoint.accept().await?;
            if !incoming.remote_address_validated() {
                if let Err(e) = incoming.retry() {
                    e.into_incoming().refuse();
                }
                continue;
            }
            let Some(slot) = self.setups.take(incoming.remote_address().ip()) else {
                incoming.refuse();     // this IP already has 2 setups in progress
                continue;
            };
            // when 64 are in progress, take() evicts the oldest setup
```

The engine side, `crates/vetro-engine/src/lib.rs:257-269` (setup task), `359-363` and `379-381` (session loop), `609-653` (one pairing window at a time; `pairing_lock` serialises opening, closing and the expiry check). Look for: a window that stays open with no owner or UI, and a status that says closed while a token is live.

```rust
                    match connecting.establish().await {
                        Ok(s) => {
                            if s.newly_paired {
                                if let Err(e) = shared.persist().await { /* log only */ }
                                shared.token_used();
                            }
                            let _ = tx.send(s).await;   // a newer session replaces the running one
// …
        if !shared.is_paired(&s.peer) {                 // at session start
            s.close(close_code::NOT_PAIRED);
            return End::Closed;
        }
// …
                Some(()) = kick.recv() => if !shared.is_paired(&s.peer) {   // woken by unpair
                    break (End::Closed, close_code::NOT_PAIRED, "unpaired".into());
                },
// …
    fn start_pairing(self: &Arc<Self>) -> Result<(PairToken, u64), Error> {
        let _one_change = self.pairing_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let token = self.host.start_pairing()?;
        let generation = self.pairing_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.publish(|st| st.pairing = true);
        let weak: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(PAIR_TOKEN_TTL).await;
            if let Some(s) = weak.upgrade() {
                let _one_change = s.pairing_lock.lock().unwrap_or_else(PoisonError::into_inner);
                if s.pairing_gen.load(Ordering::Relaxed) == generation {
                    s.publish(|st| st.pairing = false);   // status only; Trust expires the token itself
                }
            }
        });
        Ok((token, generation))
    }
    fn token_used(&self) {
        let _one_change = self.pairing_lock.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.host.pairing_open() {      // a window opened during the save stays open
            self.close_pairing();
        }
    }
    /// Call with `pairing_lock` held.
    fn close_pairing(&self) {
        self.pairing_gen.fetch_add(1, Ordering::Relaxed);
        self.publish(|st| st.pairing = false);
    }
```

Window ownership. `Control::start_pairing` hands the tray connection a `PairingLease(generation)`; `crates/vetro-engine/src/lib.rs:748-758` closes a window only if it is still the leased one. Each IPC connection holds its last lease in `OwnedWindow`, released on `pairing.stop` and on drop, `crates/vetro-engine/src/ipc.rs:96-116, 139-152`. Look for: one tray closing another tray's (or `--pair`'s) window; a window that survives its tray's crash; a lease that could match a later window.

```rust
    pub(crate) fn release_pairing(&self, lease: PairingLease) {
        let _one_change = self.0.pairing_lock.lock().unwrap_or_else(PoisonError::into_inner);
        if self.0.pairing_gen.load(Ordering::Relaxed) == lease.0 {
            self.0.host.stop_pairing();
            self.0.close_pairing();
        }
    }
// ipc.rs:
struct OwnedWindow {
    control: Control,
    lease: Option<PairingLease>,
}
impl Drop for OwnedWindow {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.control.release_pairing(lease);
        }
    }
}
// … in handle():
        Request::PairingStart => match control.start_pairing() {
            Ok((p, lease)) => {
                window.lease = Some(lease);
                result_line(id, &p)
            }
            Err(e) => failed(e),
        },
        Request::PairingStop => {
            if let Some(lease) = window.lease.take() {
                control.release_pairing(lease);
            }
            result_line(id, &Empty {})
        }
```

`paired.json`, `crates/vetro-engine/src/paired.rs:46-83`. Look for: strictness of the load, atomicity of the save.

```rust
pub fn parse(bytes: &[u8]) -> Result<Vec<Fingerprint>, &'static str> {
    if bytes.len() as u64 > MAX_FILE {                        // 64 KiB
        return Err("file too large");
    }
    let f: File = serde_json::from_slice(bytes).map_err(|_| "not a paired-devices file")?;  // deny_unknown_fields
    if f.v != VERSION {
        return Err("unknown version");
    }
    let mut seen = HashSet::new();
    f.paired.iter().map(|s| {
        let fp = vetro_ipc::parse_fingerprint(s).ok_or("fingerprint is not 64 lowercase hex")?;
        seen.insert(fp).then_some(Fingerprint(fp)).ok_or("fingerprint listed twice")
    }).collect()
}
pub fn save(path: &Path, paired: &[Fingerprint]) -> io::Result<()> {
    // … sorted list to JSON
    let tmp = path.with_extension("json.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(&json)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}
```

### 4.3 Identity and TLS pinning

`crates/vetro-transport/src/identity.rs:90-124`. Look for: permissions, overwrite on corruption, partial writes. On Windows the file is `%LOCALAPPDATA%\Vetro\identity.bin` (profile ACL only, key not encrypted); on Android it is in app-private storage.

```rust
    pub fn load_or_generate(path: &Path) -> Result<Self, Error> {
        match std::fs::File::open(path) {
            Ok(f) => {
                #[cfg(unix)]
                { if f.metadata()?.permissions().mode() & 0o077 != 0 { return Err(/* … */); } }
                let mut bytes = Vec::new();
                f.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
                Self::from_bytes(&bytes)     // bounded parse; key must match the cert; never overwritten
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = Self::generate()?;   // rcgen, ECDSA P-256, self-signed
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
                let mut f = opts.open(path)?;
                let written = f.write_all(&id.to_bytes()).and_then(|()| f.sync_all());
                if let Err(e) = written {
                    drop(f);
                    let _ = std::fs::remove_file(path);
                    return Err(e.into());
                }
                Ok(id)
            }
            Err(e) => Err(e.into()),
        }
    }
```

Verifiers, `crates/vetro-transport/src/verify.rs:49-62` (tablet pins the host) and `124-138` (host). Both delegate `verify_tls13_signature` to rustls' own function and refuse TLS 1.2. Look for: anything that skips the signature check; the provisional accept.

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

Host TLS config, `crates/vetro-transport/src/endpoint.rs:121-127` (client auth is mandatory in the verifier; the client side also disables resumption):

```rust
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert()], identity.key())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
```

### 4.4 IPC: named pipe and request parsing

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
// … Listener::accept (engine). Every instance: the SDDL above, PIPE_REJECT_REMOTE_CLIENTS;
// the first one FILE_FLAG_FIRST_PIPE_INSTANCE (pipe.rs:146-160).
            let connected = self.next.connect().await;
            let conn = std::mem::replace(&mut self.next, create(&self.name, &self.sddl, false)?);
            connected?;
            if client_session(&conn).ok() == Some(self.session) {   // GetNamedPipeClientSessionId
                return Ok(conn);
            }
            let _ = conn.disconnect();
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

`crates/vetro-ipc/src/lib.rs:146-170` and the engine's line reader `crates/vetro-engine/src/ipc.rs:48-63, 82-83`. At most 4 pipe clients; a non-subscribed client idle 30 s is closed. Look for: the size limit on every path, strictness.

```rust
pub fn parse_request(line: &[u8]) -> Result<(u64, Request), (Option<u64>, RpcError)> {
    if line.len() > MAX_MESSAGE {                       // 64 KiB
        return Err(invalid("message too large"));
    }
    let text = std::str::from_utf8(line).map_err(/* PARSE_ERROR */)?;
    let env: Envelope<'_> = serde_json::from_str(text).map_err(/* … */)?;  // deny_unknown_fields, id: u64
    if env.jsonrpc != "2.0" { return Err(invalid("jsonrpc must be \"2.0\"")); }
    // … params must start with '{'; each method parses its own deny_unknown_fields struct;
    // fingerprint exactly 64 lowercase hex; bitrate_kbps in 1000..=500000
// engine side:
            n = read_more(&mut rd, &mut line) => {
                let n = n?;
                if line.len() > MAX_MESSAGE {
                    let e = RpcError::new(INVALID_REQUEST, "message too large");
                    wr.write_all(error_line(None, &e).as_bytes()).await?;
                    return Ok(());
                }
                if n == 0 { return Ok(()); }
                if line.ends_with(b"\n") {
                    let reply = handle(&control, &line, &mut events, &mut window).await;
                    line.clear();
                    // …
// read_more:
    let room = (MAX_MESSAGE + 1).saturating_sub(line.len()) as u64;
    rd.take(room).read_until(b'\n', line).await
```

### 4.5 Packet parsing

Stream framing, `crates/vetro-protocol/src/messages.rs:74-94` and the reader `crates/vetro-transport/src/channel.rs:66-86`. Every frame is `[len u32 LE][postcard]`. Look for: buffering beyond `4 + MAX_BYTES`, overflow, trailing data.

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

Video datagram header (`[kind=0][frame_id u32][frag_index u16][frag_count u16][fec_parity u8][flags u8][capture_ts_us u64]`, then payload), `crates/vetro-protocol/src/datagram.rs:92-107, 147-161`:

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

Parity count on the sender, `crates/vetro-protocol/src/fragment.rs:47-51`:

```rust
pub fn parity_count(data_count: usize, fec_percent: u8) -> usize {
    (data_count * usize::from(fec_percent)).div_ceil(100).min(usize::from(MAX_PARITY_FRAGMENTS))
}
```

Reassembler (tablet side), `crates/vetro-protocol/src/reassembly.rs:174-178, 243-313`. The tablet uses `max_in_flight = 4`, `max_frame_bytes = 8 MiB`, timeout of one frame interval. Look for: memory bound, panics on indexing or subtraction, the restart/eviction logic under adversarial frame ids, FEC with crafted parity.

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

mDNS advert (any LAN host can send one; the address it gives is only a hint, the handshake still pins), `crates/vetro-protocol/src/discovery.rs:60-104`:

```rust
    pub fn parse<'a>(entries: impl IntoIterator<Item = (&'a str, Option<&'a [u8]>)>) -> Result<Self, AdvertError> {
        let (mut major, mut fp) = (None, None);
        for (key, val) in entries {
            if key.eq_ignore_ascii_case(KEY_VERSION) { major.get_or_insert(val); }
            else if key.eq_ignore_ascii_case(KEY_FINGERPRINT) { fp.get_or_insert(val); }
        }
        // … Missing errors, then parse_major / parse_fingerprint
    }
fn parse_major(v: Option<&[u8]>) -> Option<u16> {
    let v = v?;
    let plain = !v.is_empty() && v.len() <= 5 && v.iter().all(u8::is_ascii_digit);
    if !plain || (v[0] == b'0' && v.len() > 1) { return None; }
    core::str::from_utf8(v).ok()?.parse().ok()
}
fn parse_fingerprint(v: Option<&[u8]>) -> Option<[u8; 32]> {
    let v = v?;
    if v.len() != 64 { return None; }
    // nibble: '0'..='9' | 'a'..='f' only
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(v.as_chunks::<2>().0) {
        *o = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(out)
}
```

## 5. Questions

- **Q1. Pairing window.** During the 5-minute window any LAN peer passes the TLS handshake provisionally and only the 128-bit token in `Hello` decides (4.1, 4.2). Are token entropy, lifetime, constant-time compare and the check-then-redeem split enough against a LAN attacker? Is there any path where an unpaired peer receives frames or control, or keeps a session after an unpair (setup in flight during the unpair, the `sessions` queue, the "newer session replaces the running one" rule)? Is a window closed when its tray connection ends, and can one tray close another's window?
- **Q2. Pinning.** Is "no intermediates + SHA-256 of the end-entity DER equals the pin + rustls' own `verify_tls13_signature`" a sound pin on both sides? With resumption, tickets and 0-RTT off, is there any rustls or quinn path where `verify_client_cert` does not run, or where `peer_identity()` (first certificate) differs from the certificate that was verified?
- **Q3. Reassembler bounds.** With adversarial fragments from a malicious host, is memory bounded by about `max_in_flight × (max_frame_bytes + MAX_FRAGMENTS)` plus the Reed–Solomon work space? Can any input panic (`slot.buf` slicing, `region - LEN_PREFIX`, `data - data_received`), or force a CPU-heavy FEC decode per datagram?
- **Q4. Pipe ACL.** Is `O:<sid>D:P(A;;GA;;;<sid>)S:(ML;;NWNR;;;ME)` with remote clients rejected, the first-instance flag and the session-id check enough against another local account, an AppContainer or Low-integrity process of the same user, and a name-squatting process? Is the tray's string-based label check (`label_at_least_medium`) robust against SDDL it does not expect?
- **Q5. Stream framing.** Can a paired (or provisional) peer make the host buffer more than `4 + MAX_BYTES` per stream, cause quadratic work in `MsgReceiver::recv` (`drain` per message), or allocate beyond the frame body inside `postcard` (for example a huge `Vec` length prefix in a 512 KiB control message)?

## 6. Known limits (already tracked: do not report)

- **Tray IPC (#26).** The tray cannot stop the engine yet (no `engine.stop` method; it ends the process) and the QR lists one address. By design a `vetro-engine --pair` window has no lease: no tray's `pairing.stop` closes it (a new `pairing.start` replaces it); otherwise it ends when used or after 5 minutes.
- **Setup-slot eviction (ARCHITECTURE R11).** A LAN host with many addresses and enough CPU can keep evicting the tablet's setup; accepted for M1.
- **Input injection** not implemented yet (#24, M1-10).
- **Same-user Medium-integrity processes are trusted**; the key in `identity.bin` is not encrypted (profile ACL only). By design (ADR-0008, ARCHITECTURE §8).
- **`mdns-sd`'s own DNS packet parser** is not fuzzed by us; covered by the `cargo deny` advisory gate.
- **`paired.json` rename is not write-through**: a power cut can bring back the previous list, never a half one.
- **`FFMPEG_DIR`** is a development DLL search path; the future privileged service must ignore it.
- Licences of the bundled FFmpeg build (#67); flaky loopback test (#60); yanked `serde` versions (#59); USB tethering path (#28); unsigned installer (#29).
