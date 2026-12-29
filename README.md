# acstats · Webinar playback and network monitor

A macOS diagnostic CLI focused on **voice and video playback quality**. The
dashboard puts incoming WebRTC media first, then TLS connection setup, TCP
connection setup, and ICMP echo. Network throughput, host utilization and
WebSocket signaling stay visible underneath. It uses browser-exposed WebRTC and
media diagnostics, operating-system counters, and optional low-rate path probes.
An independent active WebSocket mode is available for transport-specific RTT.

## 1. Recommended during a live webinar

Use the existing signed-in browser session. No additional authenticated webinar
connection is needed. Keep the webinar open, and open
`brave://webrtc-internals` (Chrome: `chrome://webrtc-internals`) in a separate tab.
Do not enable any recording controls on that page.

In a separate browser tab, enable the local debugger at
`brave://inspect/#remote-debugging` (Chrome: `chrome://inspect/#remote-debugging`).
This existing-session feature is available on Chrome 144+ and compatible Brave
versions. Do not restart the live browser. When the browser requests debugger
authorization, approve the selected local monitoring client.

Build and run:

```zsh
cargo build --release --locked
read -r 'WEBINAR_URL?Exact existing page URL: '
./target/release/acstats \
  --cdp-active-port "$HOME/Library/Application Support/BraveSoftware/Brave-Browser/DevToolsActivePort" \
  --cdp-target "$WEBINAR_URL" \
  --webrtc-live --rtc-interval 5s \
  --tui --diagnostic-report "diagnostics-$(date +%Y%m%d-%H%M%S).jsonl"
```

The target URL is supplied by the operator at runtime. The debugger file is
explicitly selected, and the monitor attaches only to the unique matching page
and (when requested) the one browser-owned WebRTC diagnostics page. The URL is
not printed in reports. On Chrome the equivalent debugger file is
`$HOME/Library/Application Support/Google/Chrome/DevToolsActivePort`.

If your browser only provides an explicit page CDP WebSocket endpoint, use
`--cdp ws://127.0.0.1:PORT/devtools/page/ID --tui`. Browser-level
`--cdp-target` selection is required for live WebRTC diagnostics.

## 2. Read the dashboard

The default view stays on one screen, prioritizing:

1. **Voice and video playback.** Separate inbound audio/video RTP tracks, local
   estimated health, bitrate, packet loss, jitter, jitter-buffer delay, audio
   concealment and interruptions, video frame rate, frame drops and freezes.
   Browser player buffering, errors and resolution appear when CDP provides them.
2. **TLS handshake.** Browser-observed setup time and, if enabled, separately
   measured verified TLS probes.
3. **TCP setup.** Browser-estimated TCP setup and optional direct TCP connection
   duration.
4. **ICMP echo.** Optional low-rate echo RTT to a specified host.
5. **Supporting information.** Host interface throughput, CPU, RAM, aggregate
   TCP retransmissions, signaling heartbeat timing and frame errors.

A TLS warning or ICMP spike by itself does not establish impaired playback.
Correlate it with actual audio/video interval metrics and the observed timestamps.

Use a terminal around 140 columns by 40 rows for the most detailed layout. The
interface compresses panels at smaller terminal sizes.

| Key | Action |
| --- | --- |
| q / Ctrl+C | Detach the debugger, stop owned probes, flush reports |
| p | Pause rendering while measurements continue |
| r | Reset WebSocket counters |
| Tab / 1 / 2 | Select a media track |
| m | Expand the selected track's detailed interval table on the same screen |
| g | Toggle graphs |
| l | Toggle recent events |
| h | Show shortcut help |

### Playback rating

Alocom publicly describes a connection-status feature, but its exact thresholds,
input metrics and averaging algorithm were not established. acstats's English
labels are a separate, documented **playback estimate**, based on the most
recent valid browser-measured interval.

| Status | Meaning |
| --- | --- |
| Good | Fresh interval, measured RTP reception, loss/jitter below warning thresholds, and available playback evidence (audio concealment or video freeze metric). |
| Fair | Loss, jitter or audio concealment above a warning threshold, dropped video frames, or average jitter-buffer delay at least 100 ms. |
| Poor | Loss or concealment at least the configured loss threshold, jitter at least the configured jitter threshold, an observed audio interruption or video freeze, average jitter-buffer delay at least 200 ms, or browser-reported buffering. |
| Unknown | No matching track, missing measurements, zero observed reception, or stale telemetry without sufficient evidence of quality. |

Default poor thresholds are 3% loss/concealment and 30 ms jitter; warning levels
are half the loss threshold and two-thirds of the jitter threshold. Set
`--health-loss-percent` and `--health-jitter-ms` to adjust these heuristics. Host
CPU and memory warnings use `--health-cpu-percent` (85%) and
`--health-memory-percent` (90%). An aggregate estimate reflects the worst
observed track; an unknown track is never silently marked good. A sample older
than 15 seconds is treated as stale. These operational thresholds are not a MOS
score or a reproduction of Alocom's private calculation.

Public feature reference: [Alocom connection-status feature announcement](https://t.me/s/alocom_ir?before=44).
Technical reference: [W3C WebRTC statistics](https://www.w3.org/TR/webrtc-stats/).

## 3. Detailed WebRTC interval measurements

The live observer attaches to the **already open browser-owned diagnostics
page**, not to a production application's JavaScript execution context. It
reads only the numeric/allowlisted statistics already collected by that page
for the exact selected webinar. The command is bound to a verified unique
internal-page context, so a navigation invalidates the binding. There is one
read outstanding, a default five-second monitor read interval, bounded data
collection, and no direct call to an application's getStats method. If the
browser does not expose the required diagnostic data, the panel reports
unavailable; no fallback executes code in the webinar.

The detailed view retains up to 60 valid latest consecutive browser intervals.
The browser sample timestamp determines interval duration (which can vary);
the monitor's polling period is not substituted for source timing.

| Measurement | Interval calculation / interpretation |
| --- | --- |
| RTP inbound bitrate | Change in bytes received × 8 / elapsed browser sample time. |
| RTP loss | Change in packets lost / change in packets received plus lost. Counter decreases or missing pairs are unavailable. |
| RTP jitter | Browser's reported jitter converted from seconds to milliseconds. |
| Discarded packets | Change in jitter-buffer packet discard count. |
| Jitter-buffer delay | Change in cumulative delay / change in emitted samples or frames. Target delay uses the target-delay counter if provided. |
| Audio concealment | Change in concealed samples / change in total samples received. Concealment events and interruptions use their own counter deltas. |
| Audio interruption | Interval interruption count and total interruption duration. Silence alone is not evidence of a network failure. |
| Video FPS | Rendered/decoded frame counter deltas per actual interval when present; instantaneous reported FPS is shown otherwise. |
| Video drops/freezes | Interval deltas of frames dropped, freeze count, and total freeze duration. |
| Decode time | Change in total decode time / change in decoded frames. |
| Feedback | Interval NACK and PLI count changes in the detailed JSONL report. |
| ICE path | Current candidate-pair RTT and bandwidth estimates only for a unique selected (or uniquely nominated successful) pair. |
| Freshness | Browser sample timestamp, last-packet age where available, and telemetry age. |

Counter resets, missing properties and incompatible series timelines are
suppressed rather than interpreted as healthy zeroes. For legacy exported
series with no per-point timestamps, the parser requires corresponding series
lengths and matching end times where provided. Browser-bundled implementation
details may change; an unsupported WebRTC internal data format displays unknown.

### File-based alternative

If live reading is unavailable, open the browser's WebRTC internals page and
use **Download the PeerConnection updates and stats data**. Choose the plain
JSON/text export rather than compressed output. Keep it private; raw dumps can
contain IP addresses, URLs, ICE details and session metadata. Supply the path:

```sh
acstats --cdp-active-port "$HOME/Library/Application Support/BraveSoftware/Brave-Browser/DevToolsActivePort" \
  --cdp-target 'https://example.org/webinar' --rtc-dump /path/to/webrtc_internals_dump.txt --tui
```

Replace the file with a newer browser export to refresh it. An export is not a
live subscription. Age uses actual browser sample times when available, with
file modification age as a fallback for older exports. No raw dump contents are
written to the monitor report.

### Hazards of WebRTC checks

- Opening WebRTC internals enables Chromium's own periodic stats gathering and
  graphs for its peer connections. This consumes browser/renderer CPU, memory,
  and scheduling time. On a device already under load, even local stats
  collection and graph rendering may aggravate decode or playback stalls.
- Live monitor reads only previously collected stats, but translating and
  transferring them over the local debugger also costs CPU. The 5-second
  default is conservative; increase to 10–15 seconds if host CPU or playback
  degrades, or omit `--webrtc-live` and close the diagnostics tab. The supported
  read interval is 3–60 seconds. Faster monitor reads do not improve the
  browser's underlying collection cadence.
- Do not turn on audio debug recordings, packet/event recordings or data-channel
  recording during a live production event. They can add I/O and memory
  pressure and expose sensitive media or network metadata.
- Do not create test peer connections, invoke ICE restart, change the sender's
  codec/bitrate, manipulate tracks, force retransmissions, throttle network
  conditions or run a speed test. These can compete for bandwidth, negotiate
  new connections, alter media delivery or interrupt playback. This monitor
  performs none of those operations.
- Browser debugger access is powerful. Enable it only locally and explicitly;
  keep the port private and disable remote debugging when finished. The live
  reader has a fixed allowlist and only evaluates a read-only expression in the
  browser's internal WebRTC diagnostics page, with no application injection.
- Existing media may be HLS or another delivery mechanism. CDP Media properties
  can provide player buffering/resolution/bitrate information, but RTP metrics
  are unavailable if no matching WebRTC receiver exists. HTTP media throughput
  only counts requests CDP classifies as Media; some HLS implementations use
  Fetch/XHR and are not identified by that classifier.

References: [Chromium WebRTC internals data series](https://github.com/chromium/chromium/blob/main/content/browser/webrtc/resources/data_series.js),
[Chromium diagnostics export](https://github.com/chromium/chromium/blob/main/content/browser/webrtc/resources/dump_creator.js),
[CDP Media](https://chromedevtools.github.io/devtools-protocol/tot/Media/).

## 4. TLS, TCP and ICMP checks

### Passive browser observations

Fresh HTTP/1.x or HTTP/2 connections expose CDP resource timing. TLS is
`sslEnd - sslStart` and the browser's pre-TLS connection setup portion is
`sslStart - connectStart`. For plain HTTP, setup uses the connection interval.
The browser timing can include proxy/socket setup, rather than an isolated
SYN/SYN-ACK exchange. Reused connections, service-worker/cache responses and
HTTP/3/QUIC are excluded. A reused connection does not have a new TLS sample.
Measurements refer to the latest observed host and do not imply a media or
origin connection was established. Old handshakes established before debugger
attachment are unavailable.

### Optional active path measurements

To see regular handshake and ICMP samples, explicitly select the probe targets.
For example:

```zsh
read -r 'WEBINAR_URL?Exact existing page URL: '
read -r 'PROBE_HOST?Approved TLS/TCP test hostname: '
read -r 'ICMP_HOST?Approved ICMP test hostname/IP: '
./target/release/acstats \
  --cdp-active-port "$HOME/Library/Application Support/BraveSoftware/Brave-Browser/DevToolsActivePort" \
  --cdp-target "$WEBINAR_URL" --webrtc-live --tui \
  --probe-host "$PROBE_HOST" --probe-port 443 --probe-interval 30s \
  --icmp-host "$ICMP_HOST" --icmp-interval 5s
```

The TCP/TLS probe opens one direct TCP connection, verifies the TLS certificate
and hostname with rustls/WebPKI roots, and drops the connection immediately
after handshake. TLS resumption is disabled to observe a full verified
handshake. No HTTP request, cookies, JWT, WebSocket or application messages are
sent; DNS, TCP and TLS timing are recorded independently. The probe is still an
additional connection to that network destination and server. The default is
one every 30 seconds, with a minimum 15-second interval and bounded timeouts.
Use only a service owner-approved host. Omit `--probe-host` to keep that
measurement passive.

ICMP sends one operating-system echo request every five seconds (minimum
five seconds) and waits for it independently. Lack of an echo reply can reflect
filtering, rate limiting or a local permission failure. ICMP RTT does not
measure WebRTC RTT or a specific TLS/CDN/origin path. Omit `--icmp-host` to keep
all network monitoring passive. ICMP and handshake probes have independent
intervals, and no catch-up bursts are sent.

Host interface counters measure throughput of all traffic on each interface, not
available capacity or webinar-only traffic. VPN and physical interface counters
can overlap. Host TCP retransmit rates are macOS-wide, where OS permission
allows; they cannot establish RTP packet loss. The optional JSONL report aligns
these observations, not causal conclusions.

[CDP ResourceTiming fields](https://chromedevtools.github.io/devtools-protocol/tot/Network/#type-ResourceTiming).

## 5. Install on macOS

Requires Rust 1.90 or newer and the Xcode command line tools.

```sh
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
rustup update stable
cargo build --release --locked
./target/release/acstats --help
```

If the AWS-LC build requests CMake, install it with `brew install cmake`.
Optional installation into Cargo's bin directory: `cargo install --path . --locked`.

Apple Silicon uses `aarch64-apple-darwin`, Intel uses `x86_64-apple-darwin`.
Native builds are recommended. Use `uname -m` and `rustc -vV` to verify.
For explicit targets:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --locked --target aarch64-apple-darwin
cargo build --release --locked --target x86_64-apple-darwin
```

The default release binary is `target/release/acstats`. Explicit target binaries
are under `target/<target>/release/acstats`. Apple Silicon is verified locally;
Intel builds require verification on Intel hardware.

## 6. Advanced active WebSocket mode

The separately configured active monitor measures RFC 6455 control-frame
Ping/Pong RTT on persistent connections; this is useful for signaling transport
troubleshooting. It is distinct from playback health.

**Additional authenticated connections can affect the original session.**
Alocom's duplicate-session policy was not established. A production token or
room parameter may trigger presence, middleware or session replacement. Use
an independently authorized, least-privilege monitoring credential and verify
the server's session policy first. The supplied config defaults to
transport-only, with no namespace CONNECT, room registration, chat or
administrator events.

```sh
cp config.example.toml config.toml
acstats --config config.toml --tui --transport-only
acstats --config config.toml --interval 1s --timeout 3s --window 60s --count 30
acstats --config config.toml --duration 30m --csv results.csv --jsonl results.jsonl --no-color
```

Defaults: one probe per second, three-second deadline, 60-second window, four
outstanding probes, at most four endpoints, five bounded reconnect attempts
with exponential backoff and jitter. TLS verification is enforced. Plaintext
WebSocket connections are restricted to loopback.

Each native Ping carries a random connection nonce plus sequence. Pongs are
correlated independently of Engine.IO text heartbeats. Missing and late Pongs,
unmatched responses and canceled probes are separated. WebSocket timeouts are
not IP packet-loss measurements. Histogram percentiles use three significant
digits, mean/stddev use actual samples, and jitter is a smoothed variation of
consecutive successful RTTs. Engine.IO v4 server text Ping `2` is answered
with `3`; optional namespace CONNECT requires explicit configuration. Incoming
application contents are discarded.

### Credentials and configuration

The example TOML contains two generic Alocom endpoint paths and secret
references. Supply actual query values via hidden prompts
(`${PROMPT:Monitoring JWT}`) or entire environment references
(`${ALOCOM_JWT}`). Query values and custom HTTP headers cannot be literal
secrets. Optional `origin` is a bare HTTP(S) origin, Origin, Cookie,
Authorization and custom headers should be included only if demonstrated.
Namespace and `socket_auth` are opt-in, and auth JSON is processed only for an
explicit namespace. Never place authenticated URLs or JWTs in shell arguments
or configuration files.

To identify requirements, inspect the existing browser Network/Socket
handshake in DevTools rather than reload a live page. Inspect the path,
parameter names, Origin, Cookie and Authorization names and relevant CONNECT
packet shape without recording credential values. An old handshake may not be
visible. Do not send application events or assume an authentication method.

Active CSV/JSONL logs contain timestamp, endpoint ordinal/host, event, probe
sequence, RTT, safe diagnostics and final summary. Rotation is configurable;
existing log files are protected from overwrites. Passing a directory creates
timestamped active logs. Passive `--diagnostic-report` writes UTC-aligned JSONL
snapshots, including WebRTC interval details, browser player and path/host
metrics. It creates a new file and never prints raw app messages, raw peer
configuration or complete authenticated URLs.

## 7. Diagnostic interpretation

A CDN or reverse proxy can terminate TLS and WebSockets or forward native Pings
to an upstream server. The Pong measures the path to its actual responder.
ICMP, TLS, TCP, ICE/RTCP RTT, native WebSocket RTT and Engine.IO heartbeat
timing measure different paths or processing stages. A fast ICMP response
cannot guarantee responsive media. WebRTC media can use UDP directly, TURN,
or another path, and the signaling connection can be healthy during media
impairment. Local scheduling, CPU load, decoder contention, packet loss,
jitter buffer and congestion control may contribute. Attribution to CDN,
origin or a particular segment requires independent evidence.

References: [Engine.IO v4](https://github.com/socketio/engine.io-protocol),
[Socket.IO protocol](https://github.com/socketio/socket.io-protocol),
[RFC 6455](https://www.rfc-editor.org/rfc/rfc6455).

## 8. Local development and verification

All automated network integration tests use loopback only. Start two mocks:

```sh
cargo run --example mock_server -- --listen 127.0.0.1:9001 --latency-ms 5
cargo run --example mock_server -- --listen 127.0.0.1:9002 --latency-ms 150 --jitter-ms 70 --drop-every 7
cargo run -- --config examples/local.toml --tui
```

Additional mock flags simulate spikes, delayed/missing Pongs, malformed packets,
auth rejection, abnormal disconnections and missed heartbeats.

```sh
cargo fmt --all --check
cargo check --all-targets
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo build --release
```

The existing-session WebSocket observer was previously exercised against a live
session with the operator's authorization. New media interval, path timing and
dashboard functionality is tested independently using synthetic browser data
and local mock servers. Live WebRTC internals compatibility varies by Chromium
version; the real production media path is not used for development tests.
