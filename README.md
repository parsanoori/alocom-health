# wsping

A macOS WebSocket transport diagnostic CLI for Alocom and other WebSocket endpoints. It measures RFC 6455 Ping/Pong RTT on each persistent connection, independently of Engine.IO v4 heartbeats. It offers a terminal dashboard, a script-friendly console, CSV/JSONL event logs, and an optional passive Chrome DevTools Protocol observer.

## Safety during a live webinar

**An additional authenticated connection can have server-side effects.** The application may enforce a single session per JWT, user, or room, revoke the older session, allocate resources, trigger presence or middleware side effects, or enforce a limit at the CDN or origin. The observed protocol does not establish Alocom's session policy. Verify with the service owner before using a live webinar JWT. Prefer a dedicated, least-privilege monitoring or viewer credential with independent session eligibility. If that is unavailable, use the Chrome DevTools Network panel on the existing browser connection.

By default, the example config opens transport connections, answers mandatory Engine.IO and native WebSocket heartbeats, and sends native Ping controls. It never sends Socket.IO room registration, chat, or administrative events. A transport handshake itself may still be meaningful to the service, including the roomId query parameter. The tool never accesses browser credentials or browser connections automatically.

- One connection per configured endpoint, up to four endpoints.
- One probe per second, three-second deadline, at most four outstanding probes by default. No measurement bursts after scheduler stalls.
- Reconnect attempts are finite (five after the initial attempt), with five-second initial exponential backoff, up to 25% positive jitter and a two-minute cap. HTTP 4xx, certificate/handshake verification failures, namespace rejection, malformed opening, and policy/protocol close codes stop retries.
- TLS verifies the certificate chain and hostname with rustls and bundled WebPKI roots. There is no insecure TLS switch. Plaintext ws:// is limited to loopback test servers.
- No production endpoint is contacted by the automated tests or local examples.

Start with the passive option if the production credential cannot be safely duplicated. Never reload or close an active webinar tab for the sake of diagnostics.

## Install on macOS

Rust 1.90 or newer is required. Install Xcode command line tools if they are missing, and install stable Rust through [rustup](https://rustup.rs/).

```sh
xcode-select --install
# Install Rust if needed, following the rustup installer prompts.
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
rustup update stable
rustc --version
cargo build --release --locked
```

AWS-LC is built as part of the rustls dependencies; if its build requests CMake, install it via Homebrew (`brew install cmake`). Run the release binary directly or install it into your Cargo bin directory.

```sh
./target/release/wsping --help
cargo install --path . --locked
wsping --help
```

Apple Silicon uses `aarch64-apple-darwin`; Intel uses `x86_64-apple-darwin`. A native installation of stable Rust on either machine will choose the correct target. Check `uname -m` and `rustc -vV`. To build a separate native binary for each architecture with the appropriate Xcode SDK and native build tools:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --locked --target aarch64-apple-darwin
cargo build --release --locked --target x86_64-apple-darwin
```

The ordinary release binary is `target/release/wsping`; explicit target builds appear in `target/<target>/release/wsping`. Native architecture builds are recommended, especially for the cryptographic dependency. Apple Silicon was used for the local verification; Intel requires verification on corresponding hardware.

## Configure

```sh
cp config.example.toml config.toml
wsping --config config.toml --transport-only --count 30
```

The supplied configuration contains both observed paths, with the Engine.IO query keys added automatically. The only credential values are references. The default example asks for the room ID and monitoring JWT in hidden terminal prompts. Do not put real authenticated URLs on the command line, in a shell history, or in a configuration file.

To use environment references, replace the two prompt values with `${ALOCOM_ROOM_ID}` and `${ALOCOM_JWT}`. Supply environment variables from an approved secret manager or a shell's hidden read. For zsh:

```zsh
read -rs 'ALOCOM_ROOM_ID?Room ID: '; echo
read -rs 'ALOCOM_JWT?Monitoring JWT: '; echo
export ALOCOM_ROOM_ID ALOCOM_JWT
wsping --config config.toml --tui --transport-only
unset ALOCOM_ROOM_ID ALOCOM_JWT
```

Environment secrets remain in the process environment and can be accessible to sufficiently privileged processes. Hidden prompts avoid that exposure. The application uses secret strings for resolved URLs, header values, and namespace auth. Secrets necessarily pass through networking and JSON buffers transiently. No application payload, session ID, complete URL, raw network error, or close reason text is logged. Errors in TOML syntax deliberately omit source snippets. Keep the base URL path free of credentials.

An example for a generic Engine.IO service requiring an Origin and credentials:

```toml
[[endpoints]]
url = "wss://socket.example.org/custom/socket.io/"
engine_io = true
origin = "https://webinar.example.org"
# namespace = "/"
# socket_auth = "${SOCKET_AUTH_JSON}"
[endpoints.query]
token = "${JWT}"
[endpoints.headers]
Cookie = "${COOKIE_HEADER}"
Authorization = "${AUTHORIZATION_HEADER}"
X-Custom-Header = "${CUSTOM_HEADER}"
```

Each query value (except fixed EIO and transport) and each custom header value must be an entire environment reference or hidden prompt. The value is URL-encoded exactly once. Authorization should contain the complete header value, such as a Bearer prefix followed by the credential. Cookie contains the complete Cookie header value. Header names that control the WebSocket handshake are reserved. The Origin setting takes a bare HTTP(S) origin. For plain RFC 6455 services, omit `engine_io`.

Namespace connection requires explicitly setting `namespace` to `"/"` or a custom Socket.IO namespace. Only then is `socket_auth` processed as a JSON object. An Engine.IO transport path is distinct from the namespace. `--transport-only` overrides configured namespace connection and skips namespace auth prompts. A namespace CONNECT can trigger application middleware and side effects, even without emitting any room events.

### Identify the authentication requirements in Chrome

1. Open DevTools on the existing webinar tab and select Network, then WS. Do not reload the page. If an existing request is shown, select it.
2. Inspect Headers for the exact WebSocket path, parameter names, Origin, Cookie names, Authorization header and whether any custom headers are present. Keep credential values private. The browser may have no explicit Authorization header.
3. Inspect Messages for the Engine.IO opening (packet 0), server heartbeat (2), client heartbeat (3) and any namespace CONNECT (40 or 40/namespace,). An auth JSON object may appear on CONNECT.
4. Do not send any message from DevTools. If the initial handshake was before DevTools started recording, its details may be unavailable. Wait for a natural reconnect or inspect a separate, approved test session after the event.
5. Include only demonstrated requirements in the config. Do not infer that the roomId implies registration, or that a token implies a namespace or administrator role.

## Usage

```sh
wsping --config config.toml
wsping --config config.toml --tui
wsping --config config.toml --interval 1s --timeout 3s --window 60s
wsping --config config.toml --count 100 --no-color
wsping --config config.toml --duration 30m --transport-only
wsping --config config.toml --csv results.csv --jsonl results.jsonl
wsping --config config.toml --jsonl . --no-color
```

Count limits attempted probes per endpoint across reconnects. An endpoint stops when the probe budget is exhausted and outstanding deadlines have resolved. A terminal shutdown or permanent error may finish with fewer probes. Duration is a whole-program deadline. CLI options override TOML interval/timeout/window.

Configuration bounds are 250 ms–1 hour for interval, 250 ms–60 seconds for probe timeout, 1 second–1 hour for rolling window, 1–60 seconds per connection stage, 2 seconds–1 hour for reconnect delays, 0–20 reconnect attempts, 1–16 outstanding probes, 1–4 endpoints, and 1–100 rotated backups. Thresholds must be finite positive values with critical greater than warning; rotation size must be at least 1024 bytes. Conservative defaults are appropriate for normal monitoring. Avoid raising probe rates or connection counts during a live webinar.

### Dashboard

Use a wide terminal (at least 110 columns and 30 rows for two fully visible panels, preferably 140×42) or a narrow, tall window for stacked panels. The graph panels adapt to available space. Each RTT sample is colored using the configured thresholds. Distribution bins are in milliseconds, with counts; the sparkline peak label is the displayed scale. P95 and P99 are rolling measurements. The logs highlight connection events, timeouts and latency spikes.

| Key | Action |
| --- | --- |
| q / Ctrl+C | Close owned connections and flush logs |
| p | Freeze snapshots and event view while sampling continues |
| r | Reset rolling and cumulative probe/traffic statistics |
| Tab / 1 / 2 | Select an endpoint |
| g | Toggle graphs |
| l | Toggle event logs |
| h | Show shortcut help |

The dashboard restores the normal terminal on normal exit, errors, Ctrl+C or Rust panic. An uncatchable SIGKILL or power loss cannot run cleanup.

### Logs and final report

CSV and JSONL use the same flat event schema. Every row includes UTC and local ISO 8601 timestamps at millisecond resolution, endpoint host and ordinal, event kind, optional sequence and RTT, running jitter and average for successful probes, heartbeat interval/deviation for heartbeat events, close code for close events, connection phase durations at upgrade, and a safe fixed event description. Application messages and control payloads are excluded. Use unique output paths; existing files are protected against truncation. Pass an existing directory for timestamped UTC filenames. Rotation keeps the active file plus the configured number of numbered backups, and each CSV segment has its own header.

On normal termination, a detailed JSON summary is printed and written alongside each log to `<log>.summary.json`. Counters and phases are per endpoint. The event queue is bounded so slow disk or terminal output does not slow measurements; the final summary contains the count of dropped events. If a disk error interrupts logging, the program shuts down its connections.

## Measurement definitions

- Native RTT measures time using the monotonic clock immediately before sending a unique 16-byte Ping through receipt of the matching Pong. A random connection nonce plus sequence prevents cross-connection matching. The receiver remains active between probes. Multiple outstanding probes may complete in any order. Sending and flushing are bounded to 500 ms to avoid hanging the connection on a blocked write.
- Timely Pong counts only matching responses received before the timeout. Late Pongs match retained expired probe IDs (up to 1024 IDs, five minutes); a late response never turns a timeout into a successful sample. Duplicate or unrelated Pongs count as unmatched. Probes still outstanding during a disconnect/shutdown are canceled, not counted as timeouts. Ping count represents attempted probes. Timeout percentage uses completed probes (timely Pongs plus timeouts); it is not an IP packet-loss estimate because WebSocket uses reliable TCP.
- Min/max/mean use actual RTTs, standard deviation is population standard deviation (Welford), percentiles are HDR histogram estimates with three significant digits and microsecond resolution, median equals P50. Variation is the absolute difference between consecutive successful RTTs in receipt order. Smoothed jitter is an EWMA beginning at zero, updated with (variation − previous jitter)/16. This is transport RTT variation, not RTP media jitter.
- Rolling probe observations expire by observation arrival time, independently of the cumulative histogram. Cumulative statistics span reconnects until reset. RTT plots include successful samples in receipt order; missing measurements are counted separately. Traffic and unmatched Pong counts use whole-second rolling buckets. Traffic counts payload bytes and WebSocket messages/control frames handled by the client, excluding TCP/TLS framing and HTTP upgrade traffic. Incoming and outgoing rates are rolling and cumulative since reset; the auto-queued RFC Pong is counted as outgoing after flush.
- Current freshness is available as age since the most recent message and timely Pong. Uptime spans the current upgraded connection; last connection uptime is recorded on disconnect. Monitoring duration spans the run. Reconnect count is the number of subsequent connection attempts. Close code is the latest observed server code, if available.
- Engine.IO v4 server Ping text `2` is answered with `3`. The opening parser reads sid, upgrades, pingInterval and pingTimeout. The first heartbeat establishes a baseline; later intervals and their signed difference from pingInterval are tracked. Failure to receive a Ping within pingInterval + pingTimeout triggers a disconnect. Native Pong samples and Engine.IO heartbeat intervals are independent. Socket.IO binary/text application data are accounted for as traffic and discarded. The monitor does not implement application events, acknowledgements, or binary attachment reconstruction.
- DNS resolution measures the system lookup, which may use caches; TCP includes address selection and connection; TLS includes the verified handshake; upgrade is the HTTP WebSocket handshake after TLS. These measure different phases of the latest successful connection and are not summed into RTT. For loopback plaintext, TLS is null.

## Passive Chrome mode

CDP Network events can observe existing browser WebSocket activity on a page target without creating a new authenticated application connection. The observer only enables the Network domain and reads events; it does not evaluate JavaScript, send application data, change network settings, or attach to other targets automatically. It reports frame counts, payload byte counts, closure/error events, and possible Engine.IO heartbeat arrival intervals when an inbound text packet is exactly 2. It discards contents and never prints authenticated URLs.

If Chrome already provides an explicitly enabled loopback debugging interface, obtain the page target URL from its local target list. This step reads metadata only:

```sh
curl --noproxy '*' http://127.0.0.1:9222/json/list
# Copy that page target's webSocketDebuggerUrl only.
wsping --cdp 'ws://127.0.0.1:9222/devtools/page/TARGET_ID' --duration 10m
```

The tool accepts an explicit numeric loopback IP and a page or browser debugger URL. Keep the debugging interface local.

Newer Chromium-based browsers (Chrome 144+ and compatible Brave versions) can start an authorized debugger without restarting the running session. Open `brave://inspect/#remote-debugging` (or `chrome://inspect/#remote-debugging`) in a separate tab, explicitly enable remote debugging, and approve the browser's debugger connection prompt when the monitor connects. The browser-level socket is recorded in the profile's `DevToolsActivePort` file; this newer authorization mode may not expose HTTP target-list endpoints.

```sh
wsping --cdp-active-port "$HOME/Library/Application Support/BraveSoftware/Brave-Browser/DevToolsActivePort" \
  --cdp-target 'https://example.org/webinar' --tui --duration 10m
```

Alternatively use `--cdp ws://127.0.0.1:PORT/devtools/browser/ID --cdp-target https://example.org/page`. Pass the exact existing page URL without query parameters or credentials. The client reads only the explicitly supplied debugger endpoint file, discovers page metadata to select one unique matching page, attaches only to that page, and enables its Network domain. It never accesses browser storage or runs JavaScript. The authorization prompt can take up to 90 seconds during connection setup. Disable the debugger again when finished. [Chrome existing-session debugging documentation](https://developer.chrome.com/docs/devtools/agents/get-started/configuration/).

 CDP has broad browser permissions, so treat access to the debugging port as sensitive. The target list itself can contain private page URLs; avoid recording it. Use `--tui` for the passive dashboard, or omit it for periodic console summaries. Passive mode uses independent browser-derived counters and charts; native RTT, loss and connection phase timings are unavailable. The dashboard supports the same pause, reset, selection, graph/log toggle, resize and quit controls. Unknown pre-existing sockets receive stable local ordinal labels, and hostnames are shown only when creation metadata is observed. Browser-observed text packet 2→3 turnaround is local heartbeat response timing, separate from network RTT. An expected heartbeat interval is shown only when the opening handshake is actually observed. Passive output does not include payload contents or authenticated URLs.

Chrome 136 and later generally require a non-default user data directory when starting Chrome with remote-debugging switches. If your live browser does not already expose a permitted local debugger, a separate debug-enabled profile or different setup would be required. Do not restart or move the production browser to enable this during the webinar. Use its built-in DevTools Network view instead. CDP does not guarantee replay of events from before attachment, and pre-existing sockets may lack creation metadata; they are shown as unknown sockets when subsequent frames appear. Worker targets and other pages are outside the selected target's scope.

Chrome's CDP event schema has WebSocket opcodes, but visibility of RFC 6455 Ping/Pong controls is implementation-dependent and browser instrumentation may omit them. Native WebSocket RTT is unavailable in this passive mode because it cannot send a correlated Ping or guarantee observation of both control frames. CDP timestamps are Chrome monotonic event timestamps; collection and event delivery may introduce delay. The mode does not estimate application response latency without a known request/response correlation.

References: [CDP Network events](https://chromedevtools.github.io/devtools-protocol/tot/Network/), [Chrome remote debugging changes](https://developer.chrome.com/blog/remote-debugging-port).

## Interpreting Alocom and ArvanCloud measurements

| Observation | What it can establish |
| --- | --- |
| Stable ICMP around 2 ms | The ICMP responder's path is responsive. The HTTP or WebSocket session may traverse different routing/processing. |
| High DNS/TCP/TLS/upgrade duration | A connection-establishment phase is slow; DNS caching, address selection or server/proxy processing may contribute. |
| High native WebSocket RTT | Round trip to the actual Pong responder is slow, including client scheduling, write buffers, TCP retransmissions and responder processing. |
| Low native RTT with irregular Engine.IO heartbeat | The Pong responder is responsive, while the Engine.IO timer may be affected by network variation, intermediary buffering or server event-loop stalls. Confirmation requires correlated evidence. |
| High native RTT and heartbeat deviations on both endpoints | A shared path or local scheduling issue is plausible, but this cannot isolate a segment by itself. |
| Normal transport RTT with slow chat/signaling | Application handlers, queues, namespace processing and origin services require application-level correlation or server-side telemetry. |
| Slow video/audio with low signaling RTT | Media may use a distinct path (WebRTC, HLS or another delivery protocol), requiring media-specific metrics. |

A CDN or reverse proxy may terminate TLS and WebSockets, respond to control frames itself, or forward frames to an origin. A native Pong measures the path to its responder, which may be the CDN edge or upstream server. HTTP 50–1000 ms variation cannot by itself tell you the CDN-to-origin contribution. This client has no direct access to origin processing, TCP retransmission counts, congestion windows, CDN cache timing, or local scheduling-delay decomposition. Mac local CPU load, sleep, application scheduling and TCP head-of-line blocking all affect observed RTT; compare with browser performance and OS network telemetry.

Actual webinar media quality requires separate evidence. For WebRTC inspect existing Chrome WebRTC internals / getStats-derived data for bitrate, packet loss, jitter, jitter-buffer delay, frame drops and freezes. For HLS inspect segment download duration, buffer level, rendition switches and stalls. Do this using existing browser observation without sending application events. The named sockets may be chat, signaling, presence or room-management connections; their message protocol alone cannot establish the media transport.

Protocol references: [Engine.IO v4 specification](https://github.com/socketio/engine.io-protocol), [Socket.IO protocol](https://github.com/socketio/socket.io-protocol), [RFC 6455](https://www.rfc-editor.org/rfc/rfc6455), [tokio-tungstenite API](https://docs.rs/tokio-tungstenite/0.28.0/tokio_tungstenite/), [ratatui API](https://docs.rs/ratatui/0.29.0/ratatui/).

## Local development and verification

Use two terminals for the mock servers (both loopback). The raw mock frame writer controls Pongs explicitly to model late, dropped and out-of-order responses; automatic library-generated Pongs cannot bypass the simulation.

```sh
cargo run --example mock_server -- --listen 127.0.0.1:9001 --latency-ms 5
cargo run --example mock_server -- --listen 127.0.0.1:9002 --latency-ms 150 --jitter-ms 70 --spike-every 5 --spike-ms 350 --drop-every 7
```

In another terminal:

```sh
cargo run -- --config examples/local.toml --tui
cargo run -- --config examples/local.toml --count 10 --no-color --csv local.csv --jsonl local.jsonl
```

Additional mock flags include `--delay-every 2 --delay-ms 3500`, `--heartbeat-ms 0`, `--disconnect-after 3`, `--reject` and `--malformed`. Delaying alternating Pongs by longer than the probe interval allows later sequences to return first. With shorter probe timeouts, the delayed responses become late Pongs. The mock never binds beyond loopback.

```sh
cargo fmt --all --check
cargo check --all-targets
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo build --release
```

All automated network tests use ephemeral loopback ports, never the Alocom configuration. An execution sandbox may need permission for the local server bind.

### Verification on Apple Silicon

The project was built and verified locally on macOS arm64 with Rust 1.90.0. The five requested Cargo commands completed successfully, including Clippy with warnings denied and an optimized release build. The tests reported **16 passed, 0 failed** (nine unit tests and seven integration tests).

A separate release-binary smoke test used two loopback mock servers with a 250 ms probe interval and 500 ms timeout. One run reported:

| Mock endpoint | Timely Pongs | Timeouts | Late Pongs | Average RTT |
| --- | ---: | ---: | ---: | ---: |
| Fixed 5 ms delay | 10 | 0 | 0 | 6.66 ms |
| 160 ms + jitter, dropped/delayed responses | 5 | 5 | 2 | 188.74 ms |

The smoke test verified both log formats, rotation, summary files and color-free redirected output. The release dashboard was exercised in a 144×42 pseudo-terminal, then resized to 100×40. The captured terminal rendering showed both endpoint panels, P95/P99, colored RTT/jitter graphs, heartbeat metrics, histogram counts and recent events. Pause, graph/log/help toggles, selection, reset and quit were exercised; the alternate screen and original terminal attributes were restored on exit. The passive observer was tested with simulated page and browser-level CDP targets. Those tests did not access a real browser or live production endpoints.

The passive TUI was additionally exercised with a loopback-only simulated browser debugger. The terminal smoke test verified both stable socket panels, frame-rate graphs, heartbeat interval and browser response metrics, pause, resize, reset, quit, and terminal restoration.

### Media and network health

The passive TUI includes a host and media overview. Press `m` to switch between
the WebSocket view and the media/network detail view. The host sampler reads
local interface counters, system CPU and memory, and the macOS aggregate TCP
retransmission counter where permitted. Interface rates are measured throughput
in megabits per second. A VPN and its underlying interface may show overlapping
traffic; the graph uses the busiest interface rather than summing them. No
bandwidth tests, download probes or application traffic are sent.

The CDP Media domain provides player properties and observed buffering/errors,
when Chromium exposes them. HTTP media throughput counts only requests marked
Media by CDP and is not a WebRTC bitrate measurement. Existing players can be
reported by Media.enable. Players may expose resolution, bitrate and frame
rate, but WebRTC RTP statistics are not available through the CDP Media domain.

For RTP stats, open `brave://webrtc-internals` in a separate tab and use its
**Download the PeerConnection updates and stats data** control. Save the JSON to
a file you explicitly choose. Do not enable audio recording or packet recording.
The observer can read that file and refresh its measurements when you replace
it with a newer export. Only the peer connections matching the selected page URL
are considered. The dashboard shows export age; this is a snapshot of browser
telemetry, not a live getStats subscription. The input dump itself may contain
private URLs and network details, so keep it private.

```sh
wsping --cdp-active-port "$HOME/Library/Application Support/BraveSoftware/Brave-Browser/DevToolsActivePort" \
  --cdp-target 'https://example.org/webinar' --tui \
  --rtc-dump /path/to/webrtc_internals_dump.txt \
  --diagnostic-report "diagnostics-$(date +%Y%m%d-%H%M%S).jsonl"
```

Omit `--rtc-dump` to observe available browser media and host measurements
without an export. The optional JSONL report includes UTC timestamps, WebSocket
metrics, media metrics and host throughput, aligned by snapshot. It contains no
application payloads or complete authenticated URLs. Existing report files are
protected against overwriting. Use `--health-cpu-percent 85`, `--health-memory-percent 90`,
`--health-loss-percent 3`, and `--health-jitter-ms 30` to set warning thresholds.
The colored indicators are operational heuristics, not a guarantee of media
quality. Packet loss is the change in RTP lost packets divided by the change in
received plus lost packets; bitrate and jitter-buffer delay use counter deltas
where timestamps and both samples are available. Candidate-pair RTT and bandwidth
estimates are displayed only for one unambiguous nominated successful pair.

Sources: [CDP Media domain](https://chromedevtools.github.io/devtools-protocol/tot/Media/),
[Chrome media panel](https://developer.chrome.com/docs/devtools/media-panel/).

The recent-event panel records threshold transitions for host CPU/memory, observed media buffering, fresh RTP loss/jitter and heartbeat deadlines. For pre-existing sockets whose opening handshake was unavailable, a heartbeat alert uses the observed average plus five seconds and is explicitly identified as a heuristic. A stale WebRTC export is displayed in gray.
