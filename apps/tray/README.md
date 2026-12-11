# apps/tray

Tauri 2 tray UI (`Vetro.exe`, ADR-0011). The directory is reserved by ARCHITECTURE section 13; the app itself is the tray half of M1-12. The engine side of the contract is done: this page is what the tray is built from. The normative contract is ARCHITECTURE section 5.6.

## Tray client guide

### Connecting
- Depend on `crates/vetro-ipc` and open the pipe with `vetro_ipc::pipe::connect(vetro_ipc::PIPE_NAME)`. It waits while the pipe is busy and refuses a pipe that another user owns, that is labelled below Medium integrity, or that another logon session serves. Do not open the pipe by hand, or you lose that check.
- `NotFound` means the engine is not running: show "engine stopped" and retry every couple of seconds. When the engine stops, the pipe hits EOF: reconnect the same way.
- First call `subscribe`. A connection that has not subscribed is closed after 30 s without a request, and the engine serves at most 4 trays. Check `ipc_version == vetro_ipc::IPC_VERSION`. If it differs, show "update Vetro" and send nothing else.
- Run the pipe on its own async task. Never block the UI thread on it.

### Framing
- One JSON object per line, `\n`-terminated, at most `vetro_ipc::MAX_MESSAGE` (64 KiB). Build requests with `Request::to_line(id)` and read every line with `parse_server_message`.
- Use a counter for `id`. Replies come in request order. Status notifications (`ServerMessage::Status`) can arrive between them at any time.
- Every result is an object. Ignore fields you do not know: a newer engine may add some within the same `ipc_version`.

### Screens and the calls behind them

| Tray feature | Call | Notes |
|---|---|---|
| Status line, tray icon colour | `subscribe`, then `status` notifications | `session` is the streaming device's fingerprint or `null`; `pairing` says whether a QR is live |
| "Pair a tablet": show the QR | `pairing.start` → `uri` | Render `uri` as a QR code. Hide it after `expires_in_s` (300 s), when a notification shows `pairing: false` (token used or expired), or when the window closes. Never log `uri` or write it to disk: it holds the one-time token (its `Debug` is redacted). |
| QR hidden or window closed | `pairing.stop` | Always call it when the QR is no longer visible, so the token dies at once |
| Devices list | `devices` in `Status`, or `devices.list` | Only fingerprints exist today. Label a device "Tablet" plus its first 8 hex digits, and mark the one whose fingerprint equals `session` as connected. |
| Unpair button | `devices.unpair {fingerprint}` | Ask for confirmation first. The engine closes that device's session immediately. `removed: false` means it was already gone. |
| Settings | `settings.get`, `settings.set {bitrate_kbps}` | `bind` is read-only (show it, explain it needs `--bind` and a restart). The bitrate (1000–500000 kbit/s) is the cap that rate control never exceeds; it applies from the next stream and is not saved yet. |

### Errors
`{"error":{"code":…,"message":…}}`. `-32000` is the engine's own error: show `message` (e.g. "no LAN IPv4 address for the pairing URI…"). Any other code means a bug in the tray. Log the code, never the request.

### Example session
Tray → engine (one line each):

```json
{"jsonrpc":"2.0","id":1,"method":"subscribe"}
{"jsonrpc":"2.0","id":2,"method":"pairing.start"}
{"jsonrpc":"2.0","id":3,"method":"devices.unpair","params":{"fingerprint":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"}}
{"jsonrpc":"2.0","id":4,"method":"engine.reboot"}
```

Engine → tray:

```json
{"id":1,"jsonrpc":"2.0","result":{"devices":[],"engine_version":"0.0.0","host_fingerprint":"9f…","ipc_version":1,"listen":"0.0.0.0:47800","pairing":false,"session":null}}
{"id":2,"jsonrpc":"2.0","result":{"expires_in_s":300,"uri":"vetro://pair?fp=9f…&t=…&a=192.168.1.20&p=47800"}}
{"jsonrpc":"2.0","method":"status","params":{"devices":[],"engine_version":"0.0.0","host_fingerprint":"9f…","ipc_version":1,"listen":"0.0.0.0:47800","pairing":true,"session":null}}
{"id":3,"jsonrpc":"2.0","result":{"removed":false}}
{"error":{"code":-32601,"message":"unknown method"},"id":4,"jsonrpc":"2.0"}
```

## The app (M1-12 part B)

```text
src/core.rs   state machine, no I/O: replies and notifications in, requests and a View out
src/conn.rs   the pipe task (generic over the stream), reconnect, request/reply queue
src/qr.rs     pairing URI to SVG        src/settings.rs  bitrate check     src/icon.rs  tray icon pixels
src/app.rs    Tauri shell, Windows only (tray icon, window, commands)
ui/           plain HTML/JS/CSS, no bundler; draws the View, forwards clicks
```

Build and run on Windows: `powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-tray.ps1` (debug build; it also copies `WebView2Loader.dll` next to `Vetro.exe`, which the GNU toolchain needs and MSVC does not). Or `cargo build -p vetro-tray` and run `target\debug\Vetro.exe`. Tests: `cargo test -p vetro-tray` (any OS). `build.rs` creates `target\<profile>\build\build`, because tauri-build 2.6 expects it and cargo's new build-dir layout makes its guess of the target dir one level off (it fails with "path not found" otherwise). The tray quits with its menu item "Quit tray"; the engine keeps running either way.

### Still open for the tray half
- Quitting the engine from the tray: there is no `engine.stop` method yet. Add one to the contract (`vetro-ipc`, ARCHITECTURE section 5.6) rather than killing the process.
- The QR's `a=` lists one address. Several addresses, and re-registering mDNS on a network change (ARCHITECTURE section 5.5), belong to the tray work.
- Device names: the protocol carries none, so the tray shows fingerprints.
- Autostart is done by the installer (per-user Run key for the tray, ARCHITECTURE section 14); a release-build tray starts the engine when it finds no pipe. A switch for it in the Settings tab is not done.
- The window text is English only; a second tray instance is allowed (the engine serves up to 4).
