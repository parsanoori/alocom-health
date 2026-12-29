use crate::{
    diagnostics::{
        Diagnostics, HealthThresholds, Host, HostSampler, MediaObserver, RtcDump, RtcReader,
    },
    engineio::Opening,
    live_rtc::{LiveRtc, is_internals},
    path_metrics::{BrowserTimingObserver, Handshake, Icmp, handshake_worker, icmp_worker},
    ui::{Action, Dashboard},
};
use anyhow::{Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{IsTerminal, Read},
    path::Path,
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, sync::watch, time::timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use url::Url;

const HISTORY_LIMIT: usize = 120;
const SOCKET_LIMIT: usize = 256;

#[derive(Clone, Default, Debug, serde::Serialize)]
pub struct PassiveSocket {
    pub ordinal: u64,
    pub host: Option<String>,
    pub rx: u64,
    pub tx: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_per_s: f64,
    pub tx_per_s: f64,
    pub rx_bytes_s: f64,
    pub tx_bytes_s: f64,
    pub heartbeat_count: u64,
    pub heartbeat_expected_ms: Option<u64>,
    pub heartbeat_timeout_ms: Option<u64>,
    pub heartbeat_interval_ms: Option<f64>,
    pub heartbeat_variation_ms: Option<f64>,
    pub heartbeat_min_ms: Option<f64>,
    pub heartbeat_max_ms: Option<f64>,
    pub heartbeat_avg_ms: Option<f64>,
    pub response_ms: Option<f64>,
    pub last_frame_age_s: Option<f64>,
    pub heartbeat_age_s: Option<f64>,
    pub errors: u64,
    pub closed: bool,
    pub rx_history: VecDeque<u64>,
    pub tx_history: VecDeque<u64>,
    pub heartbeat_history: VecDeque<u64>,
}
impl PassiveSocket {
    pub fn label(&self) -> String {
        format!(
            "{} #{}",
            self.host.as_deref().unwrap_or("Unknown socket"),
            self.ordinal
        )
    }
}
#[derive(Clone, Default, serde::Serialize)]
pub struct PassiveSnapshot {
    pub sockets: Vec<PassiveSocket>,
    pub elapsed_s: f64,
    pub events: VecDeque<String>,
    pub status: String,
    pub diagnostics: Diagnostics,
}

struct Counters {
    stats: PassiveSocket,
    last_heartbeat: Option<f64>,
    heartbeat_total_ms: f64,
    intervals: u64,
    pending_heartbeat: Option<f64>,
    heartbeat_at: Option<Instant>,
    last_frame: Option<Instant>,
    last_sample: Instant,
    sampled: [u64; 4],
}
impl Counters {
    fn new(ordinal: u64, host: Option<String>, now: Instant) -> Self {
        Self {
            stats: PassiveSocket {
                ordinal,
                host,
                ..PassiveSocket::default()
            },
            last_heartbeat: None,
            heartbeat_total_ms: 0.0,
            intervals: 0,
            pending_heartbeat: None,
            heartbeat_at: None,
            last_frame: None,
            last_sample: now,
            sampled: [0; 4],
        }
    }
    fn frame(
        &mut self,
        incoming: bool,
        opcode: u64,
        payload: &str,
        timestamp: Option<f64>,
        now: Instant,
    ) -> Option<String> {
        self.last_frame = Some(now);
        let size = if opcode == 1 {
            payload.len()
        } else {
            STANDARD.decode(payload).map_or(0, |v| v.len())
        } as u64;
        if incoming {
            self.stats.rx += 1;
            self.stats.rx_bytes += size;
            if opcode == 1
                && let Some(opening) = Opening::parse(payload)
            {
                self.stats.heartbeat_expected_ms = Some(opening.ping_interval);
                self.stats.heartbeat_timeout_ms = Some(opening.ping_timeout);
            }
            if opcode == 1
                && payload == "2"
                && let Some(timestamp) = timestamp.filter(|n| n.is_finite())
            {
                self.stats.heartbeat_count += 1;
                self.heartbeat_at = Some(now);
                self.pending_heartbeat = Some(timestamp);
                if let Some(previous) = self.last_heartbeat.replace(timestamp) {
                    let interval = (timestamp - previous) * 1000.0;
                    if interval >= 0.0 && interval.is_finite() {
                        self.stats.heartbeat_variation_ms = self
                            .stats
                            .heartbeat_interval_ms
                            .map(|p| (interval - p).abs());
                        self.stats.heartbeat_interval_ms = Some(interval);
                        self.stats.heartbeat_min_ms = Some(
                            self.stats
                                .heartbeat_min_ms
                                .map_or(interval, |v| v.min(interval)),
                        );
                        self.stats.heartbeat_max_ms = Some(
                            self.stats
                                .heartbeat_max_ms
                                .map_or(interval, |v| v.max(interval)),
                        );
                        self.intervals += 1;
                        self.heartbeat_total_ms += interval;
                        self.stats.heartbeat_avg_ms =
                            Some(self.heartbeat_total_ms / self.intervals as f64);
                        append_bounded(
                            &mut self.stats.heartbeat_history,
                            (interval * 100.0) as u64,
                        );
                        return Some(format!(
                            "{} possible Engine.IO heartbeat interval {:.2} ms",
                            self.stats.label(),
                            interval
                        ));
                    }
                }
            }
        } else {
            self.stats.tx += 1;
            self.stats.tx_bytes += size;
            if opcode == 1
                && payload == "3"
                && let (Some(sent), Some(received)) = (timestamp, self.pending_heartbeat.take())
            {
                let ms = (sent - received) * 1000.0;
                if ms.is_finite() && (0.0..=60_000.0).contains(&ms) {
                    self.stats.response_ms = Some(ms);
                }
            }
        }
        None
    }
    fn sample(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_sample)
            .as_secs_f64();
        if elapsed >= 0.5 {
            let totals = [
                self.stats.rx,
                self.stats.tx,
                self.stats.rx_bytes,
                self.stats.tx_bytes,
            ];
            let rates = std::array::from_fn::<_, 4, _>(|i| {
                totals[i].saturating_sub(self.sampled[i]) as f64 / elapsed
            });
            [
                self.stats.rx_per_s,
                self.stats.tx_per_s,
                self.stats.rx_bytes_s,
                self.stats.tx_bytes_s,
            ] = rates;
            append_bounded(&mut self.stats.rx_history, (rates[0] * 100.0) as u64);
            append_bounded(&mut self.stats.tx_history, (rates[1] * 100.0) as u64);
            self.sampled = totals;
            self.last_sample = now;
        }
        self.stats.last_frame_age_s = self
            .last_frame
            .map(|t| now.saturating_duration_since(t).as_secs_f64());
        self.stats.heartbeat_age_s = self
            .heartbeat_at
            .map(|t| now.saturating_duration_since(t).as_secs_f64());
    }
    fn reset(&mut self, now: Instant) {
        let mut replacement = Self::new(self.stats.ordinal, self.stats.host.clone(), now);
        replacement.stats.heartbeat_expected_ms = self.stats.heartbeat_expected_ms;
        replacement.stats.heartbeat_timeout_ms = self.stats.heartbeat_timeout_ms;
        replacement.stats.closed = self.stats.closed;
        *self = replacement;
    }
}
fn append_bounded<T>(history: &mut VecDeque<T>, item: T) {
    if history.len() == HISTORY_LIMIT {
        history.pop_front();
    }
    history.push_back(item);
}

struct Observer {
    sockets: HashMap<String, Counters>,
    next_ordinal: u64,
    events: VecDeque<String>,
    start: Instant,
    status: String,
}
impl Observer {
    fn new() -> Self {
        Self {
            sockets: HashMap::new(),
            next_ordinal: 1,
            events: VecDeque::new(),
            start: Instant::now(),
            status: "attaching".into(),
        }
    }
    fn socket(&mut self, id: &str, now: Instant) -> Option<&mut Counters> {
        if !self.sockets.contains_key(id) {
            if self.sockets.len() >= SOCKET_LIMIT {
                let closed = self
                    .sockets
                    .iter()
                    .filter(|(_, s)| s.stats.closed)
                    .min_by_key(|(_, s)| s.stats.ordinal)
                    .map(|(key, _)| key.clone())?;
                self.sockets.remove(&closed);
            }
            let ordinal = self.next_ordinal;
            self.next_ordinal += 1;
            self.sockets
                .insert(id.into(), Counters::new(ordinal, None, now));
        }
        self.sockets.get_mut(id)
    }
    fn event(&mut self, detail: String, console: bool) {
        if console {
            println!("{detail}");
        }
        append_bounded(
            &mut self.events,
            format!("[{}] {detail}", chrono::Local::now().format("%H:%M:%S%.3f")),
        );
    }
    fn process(&mut self, method: &str, p: &Value, console: bool) {
        let Some(id) = p["requestId"].as_str() else {
            return;
        };
        let now = Instant::now();
        let detail = match method {
            "Network.webSocketCreated" => self.socket(id, now).map(|c| {
                c.stats.host = p["url"]
                    .as_str()
                    .and_then(|s| Url::parse(s).ok())
                    .and_then(|u| u.host_str().map(str::to_owned));
                format!("{} opened", c.stats.label())
            }),
            "Network.webSocketFrameReceived" | "Network.webSocketFrameSent" => {
                let frame = &p["response"];
                self.socket(id, now).and_then(|c| {
                    c.frame(
                        method.ends_with("Received"),
                        frame["opcode"].as_u64().unwrap_or(0),
                        frame["payloadData"].as_str().unwrap_or(""),
                        p["timestamp"].as_f64(),
                        now,
                    )
                })
            }
            "Network.webSocketClosed" => self.socket(id, now).map(|c| {
                c.stats.closed = true;
                format!("{} closed", c.stats.label())
            }),
            "Network.webSocketFrameError" => self.socket(id, now).map(|c| {
                c.stats.errors += 1;
                format!("{} frame error", c.stats.label())
            }),
            _ => None,
        };
        if let Some(detail) = detail {
            self.event(detail, console);
        }
    }
    fn snapshot(&mut self) -> PassiveSnapshot {
        let now = Instant::now();
        let mut sockets = self
            .sockets
            .values_mut()
            .map(|c| {
                c.sample(now);
                c.stats.clone()
            })
            .collect::<Vec<_>>();
        sockets.sort_by_key(|s| s.ordinal);
        PassiveSnapshot {
            sockets,
            elapsed_s: now.saturating_duration_since(self.start).as_secs_f64(),
            events: self.events.clone(),
            status: self.status.clone(),
            diagnostics: Diagnostics::default(),
        }
    }
    fn reset(&mut self) {
        let now = Instant::now();
        for c in self.sockets.values_mut() {
            c.reset(now);
        }
        self.events.clear();
    }
}
type DebugSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Read only the exact endpoint file explicitly selected by the operator.
pub fn address_from_active_port(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path).map_err(|_| {
        anyhow::anyhow!(
            "cannot open DevToolsActivePort; enable remote debugging and verify the selected file"
        )
    })?;
    let mut contents = String::new();
    file.take(1024)
        .read_to_string(&mut contents)
        .map_err(|_| anyhow::anyhow!("cannot read DevToolsActivePort"))?;
    let mut lines = contents.lines();
    let port = lines
        .next()
        .and_then(|line| line.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .ok_or_else(|| anyhow::anyhow!("invalid DevToolsActivePort port"))?;
    let path = lines
        .next()
        .map(str::trim)
        .ok_or_else(|| anyhow::anyhow!("missing DevToolsActivePort browser path"))?;
    if !valid_path(path, "/devtools/browser/") || lines.any(|s| !s.trim().is_empty()) {
        bail!("invalid DevToolsActivePort browser path");
    }
    Ok(format!("ws://127.0.0.1:{port}{path}"))
}

fn valid_path(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix).is_some_and(|id| {
        !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

fn validated_address(address: &str) -> Result<bool> {
    let url = Url::parse(address).map_err(|_| anyhow::anyhow!("invalid CDP address"))?;
    let browser = valid_path(url.path(), "/devtools/browser/");
    if url.scheme() != "ws"
        || !url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        })
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(browser || valid_path(url.path(), "/devtools/page/"))
    {
        bail!("CDP requires an explicit loopback ws:// IP and page or browser target");
    }
    Ok(browser)
}

async fn send_command(ws: &mut DebugSocket, value: Value) -> Result<()> {
    timeout(
        Duration::from_secs(5),
        ws.send(Message::Text(value.to_string().into())),
    )
    .await
    .map_err(|_| anyhow::anyhow!("CDP command write timeout"))?
    .map_err(|_| anyhow::anyhow!("CDP command write failed"))
}

async fn command_result(ws: &mut DebugSocket, command: Value, id: u64) -> Result<Value> {
    send_command(ws, command).await?;
    timeout(Duration::from_secs(10), async {
        while let Some(item) = ws.next().await {
            match item.map_err(|_| anyhow::anyhow!("CDP receive failed"))? {
                Message::Text(text) => {
                    let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                        continue;
                    };
                    if value["id"] == id {
                        if value.get("error").is_some() {
                            bail!("CDP target command rejected");
                        }
                        return Ok(value["result"].clone());
                    }
                }
                Message::Ping(_) => ws
                    .flush()
                    .await
                    .map_err(|_| anyhow::anyhow!("CDP flush failed"))?,
                Message::Close(_) => break,
                _ => {}
            }
        }
        bail!("CDP closed before target command completed")
    })
    .await
    .map_err(|_| anyhow::anyhow!("CDP target command timeout"))?
}

async fn attach_page(ws: &mut DebugSocket, target: &Url) -> Result<String> {
    let result = command_result(
        ws,
        json!({"id": 2, "method": "Target.getTargets", "params": {"filter":[{"type":"page"}]}}),
        2,
    )
    .await?;
    let targets = result["targetInfos"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid CDP target list"))?;
    let mut matches = targets.iter().filter(|entry| {
        entry["type"] == "page"
            && entry["url"]
                .as_str()
                .and_then(|s| Url::parse(s).ok())
                .as_ref()
                == Some(target)
    });
    let entry = matches
        .next()
        .ok_or_else(|| anyhow::anyhow!("requested page is not open in the debugger"))?;
    if matches.next().is_some() {
        bail!("multiple tabs match the requested page; select a unique page target");
    }
    let target_id = entry["targetId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing CDP target identifier"))?;
    let result = command_result(ws, json!({"id": 3, "method": "Target.attachToTarget", "params": {"targetId":target_id,"flatten":true}}), 3).await?;
    result["sessionId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("missing CDP target session"))
}

async fn attach_internals(ws: &mut DebugSocket) -> Result<String> {
    let result = command_result(
        ws,
        json!({"id":5,"method":"Target.getTargets","params":{"filter":[{"type":"page"}]}}),
        5,
    )
    .await?;
    let targets = result["targetInfos"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid target list"))?;
    let mut matches = targets
        .iter()
        .filter(|entry| entry["type"] == "page" && entry["url"].as_str().is_some_and(is_internals));
    let entry = matches
        .next()
        .ok_or_else(|| anyhow::anyhow!("open webrtc-internals first"))?;
    if matches.next().is_some() {
        bail!("open only one webrtc-internals tab");
    }
    let id = entry["targetId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing internal target ID"))?;
    let result = command_result(
        ws,
        json!({"id":6,"method":"Target.attachToTarget","params":{"targetId":id,"flatten":true}}),
        6,
    )
    .await?;
    result["sessionId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("missing internal session"))
}

pub async fn run(address: &str, stop: CancellationToken) -> Result<()> {
    run_target_mode(address, None, stop, false).await
}

pub async fn run_target(address: &str, page: Option<&str>, stop: CancellationToken) -> Result<()> {
    run_target_mode(address, page, stop, false).await
}

pub struct DiagnosticOptions {
    pub rtc_dump: Option<std::path::PathBuf>,
    pub report: Option<std::path::PathBuf>,
    pub thresholds: HealthThresholds,
    pub webrtc_live: bool,
    pub rtc_interval: Duration,
    pub probe_host: Option<String>,
    pub probe_port: u16,
    pub probe_interval: Duration,
    pub icmp_host: Option<String>,
    pub icmp_interval: Duration,
}
impl Default for DiagnosticOptions {
    fn default() -> Self {
        Self {
            rtc_dump: None,
            report: None,
            thresholds: HealthThresholds::default(),
            webrtc_live: false,
            rtc_interval: Duration::from_secs(5),
            probe_host: None,
            probe_port: 443,
            probe_interval: Duration::from_secs(30),
            icmp_host: None,
            icmp_interval: Duration::from_secs(5),
        }
    }
}
pub async fn run_target_mode(
    address: &str,
    page: Option<&str>,
    stop: CancellationToken,
    tui: bool,
) -> Result<()> {
    run_target_diagnostics(address, page, stop, tui, DiagnosticOptions::default()).await
}
pub async fn run_target_diagnostics(
    address: &str,
    page: Option<&str>,
    stop: CancellationToken,
    tui: bool,
    options: DiagnosticOptions,
) -> Result<()> {
    let diagnostics = tui
        || options.report.is_some()
        || options.rtc_dump.is_some()
        || options.webrtc_live
        || options.probe_host.is_some()
        || options.icmp_host.is_some();
    let rtc_page = page.unwrap_or("").to_owned();
    let mut report_file = if let Some(path) = &options.report {
        Some(
            tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .await?,
        )
    } else {
        None
    };
    if tui && (!std::io::stdout().is_terminal() || !std::io::stdin().is_terminal()) {
        bail!("TUI requires an interactive terminal");
    }
    let browser = validated_address(address)?;
    let page = if browser {
        let url = Url::parse(
            page.ok_or_else(|| anyhow::anyhow!("browser-level CDP requires --cdp-target"))?,
        )
        .map_err(|_| anyhow::anyhow!("invalid CDP target URL"))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!(
                "CDP target must be an exact HTTP(S) page URL without credentials, query or fragment"
            );
        }
        Some(url)
    } else {
        if page.is_some() {
            bail!("--cdp-target applies only to browser-level CDP");
        }
        None
    };
    if browser {
        println!(
            "Waiting for local browser debugger authorization; approve the connection in Brave or Chrome if prompted."
        );
    }
    let (mut ws, _) = tokio::select! {
        _ = stop.cancelled() => return Ok(()),
        result = timeout(Duration::from_secs(if browser { 90 } else { 5 }), connect_async(address)) => {
            result.map_err(|_| anyhow::anyhow!("CDP connection timeout"))?.map_err(|_| anyhow::anyhow!("CDP connection failed or authorization denied"))?
        }
    };
    let session = if let Some(page) = &page {
        Some(tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            result = attach_page(&mut ws, page) => result?
        })
    } else {
        None
    };
    let mut live = if options.webrtc_live {
        let page = page
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("live WebRTC sampling requires browser-level CDP"))?;
        let result = tokio::select! {_ = stop.cancelled()=>return Ok(()), result=attach_internals(&mut ws)=>result};
        match result {
            Ok(session) => Some(LiveRtc::new(session, page.as_str(), options.rtc_interval)),
            Err(_) => {
                println!(
                    "Live WebRTC unavailable: open one webrtc-internals tab and restart this monitor."
                );
                None
            }
        }
    } else {
        None
    };
    let mut enable = json!({"id":1,"method":"Network.enable"});
    if let Some(session) = &session {
        enable["sessionId"] = json!(session);
    }
    send_command(&mut ws, enable).await?;
    if diagnostics {
        let mut media = json!({"id":4,"method":"Media.enable"});
        if let Some(session) = &session {
            media["sessionId"] = json!(session);
        }
        send_command(&mut ws, media).await?;
    }
    if let Some(rtc) = &mut live {
        send_command(&mut ws, rtc.enable()).await?;
    }
    println!(
        "Passive CDP observation. Native RTT unavailable. Existing sockets may be unidentified."
    );
    let mut dashboard = if tui {
        Dashboard::install_panic_hook();
        Some(Dashboard::new()?)
    } else {
        None
    };
    let (reset, reset_rx) = watch::channel(0_u64);
    let (snapshots, reader) = watch::channel(PassiveSnapshot::default());
    let worker_stop = stop.clone();
    let (host_tx, host_rx) = watch::channel((Host::default(), RtcDump::default()));
    let sampler_stop = stop.clone();
    let rtc_path = options.rtc_dump;
    let sampler = if diagnostics {
        Some(tokio::task::spawn_blocking(move || {
            let mut host = HostSampler::new();
            let mut rtc = rtc_path.map(|path| RtcReader::new(path, rtc_page));
            while !sampler_stop.is_cancelled() {
                std::thread::sleep(Duration::from_secs(1));
                host_tx.send_replace((
                    host.sample(),
                    rtc.as_mut()
                        .map_or_else(RtcDump::default, RtcReader::sample),
                ));
            }
        }))
    } else {
        None
    };
    let (handshake_tx, handshake_rx) = watch::channel(Handshake::default());
    let (icmp_tx, icmp_rx) = watch::channel(Icmp::default());
    let handshake = options.probe_host.map(|host| {
        tokio::spawn(handshake_worker(
            host,
            options.probe_port,
            options.probe_interval,
            stop.clone(),
            handshake_tx,
        ))
    });
    let icmp = options.icmp_host.map(|host| {
        tokio::spawn(icmp_worker(
            host,
            options.icmp_interval,
            stop.clone(),
            icmp_tx,
        ))
    });
    let worker = tokio::spawn(observe(
        ws,
        session,
        worker_stop,
        snapshots,
        reset_rx,
        !tui,
        Telemetry {
            host: host_rx,
            thresholds: options.thresholds,
            live,
            live_requested: options.webrtc_live,
            handshake: handshake_rx,
            icmp: icmp_rx,
        },
    ));

    let ui_result: Result<()> = async {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut frozen = None;
        let mut report_second = None;
        while !worker.is_finished() {
            tick.tick().await;
            if let Some(file) = &mut report_file {
                use tokio::io::AsyncWriteExt;
                let snapshot = reader.borrow().clone();
                let second = snapshot.elapsed_s as u64;
                if report_second != Some(second) {
                    let mut row = serde_json::to_vec(
                        &json!({"utc":chrono::Utc::now().to_rfc3339(),"snapshot":snapshot}),
                    )?;
                    row.push(b'\n');
                    file.write_all(&row).await?;
                    report_second = Some(second);
                }
            }
            if let Some(ui) = &mut dashboard {
                let count = reader.borrow().diagnostics.rtc.tracks.len();
                match ui.input(count)? {
                    Action::Quit => stop.cancel(),
                    Action::Reset => reset.send_modify(|n| *n += 1),
                    Action::None => {}
                }
                if !ui.paused || frozen.is_none() {
                    frozen = Some(reader.borrow().clone());
                }
                ui.draw_passive(frozen.as_ref().unwrap())?;
            }
        }
        Ok(())
    }
    .await;
    stop.cancel();
    let result = worker.await?;
    if let Some(sampler) = sampler {
        sampler.await?;
    }
    if let Some(handshake) = handshake {
        handshake.await?;
    }
    if let Some(icmp) = icmp {
        icmp.await?;
    }
    if let Some(file) = &mut report_file {
        use tokio::io::AsyncWriteExt;
        file.flush().await?;
    }
    drop(dashboard);
    let final_snapshot = reader.borrow().clone();
    println!("Passive final statistics (native RTT unavailable)");
    if final_snapshot.sockets.is_empty() {
        println!("No WebSocket frame events were observed while attached.");
    }
    for c in &final_snapshot.sockets {
        println!(
            "{} rx={} tx={} rx_bytes={} tx_bytes={} heartbeat_intervals_ms min={} avg={} max={} browser_response_ms={}",
            c.label(),
            c.rx,
            c.tx,
            c.rx_bytes,
            c.tx_bytes,
            crate::ui::fmt(c.heartbeat_min_ms),
            crate::ui::fmt(c.heartbeat_avg_ms),
            crate::ui::fmt(c.heartbeat_max_ms),
            crate::ui::fmt(c.response_ms)
        );
    }
    ui_result?;
    result
}

struct Telemetry {
    host: watch::Receiver<(Host, RtcDump)>,
    thresholds: HealthThresholds,
    live: Option<LiveRtc>,
    live_requested: bool,
    handshake: watch::Receiver<Handshake>,
    icmp: watch::Receiver<Icmp>,
}
impl Telemetry {
    fn snapshot(
        &mut self,
        media: &mut MediaObserver,
        browser: &BrowserTimingObserver,
    ) -> Diagnostics {
        let (host, mut rtc) = self.host.borrow().clone();
        if let Some(live) = &mut self.live {
            rtc = live.snapshot();
        } else if self.live_requested {
            rtc.source = "live: open webrtc-internals, then restart monitor".into();
        }
        Diagnostics {
            host,
            rtc,
            media: media.snapshot(),
            thresholds: self.thresholds.clone(),
            browser_timing: browser.snapshot(),
            handshake: self.handshake.borrow().clone(),
            icmp: self.icmp.borrow().clone(),
        }
    }
}
async fn observe(
    mut ws: DebugSocket,
    session: Option<String>,
    stop: CancellationToken,
    snapshots: watch::Sender<PassiveSnapshot>,
    mut reset: watch::Receiver<u64>,
    console: bool,
    mut telemetry: Telemetry,
) -> Result<()> {
    let mut browser_timing = BrowserTimingObserver::default();
    let mut media = MediaObserver::default();
    let mut observer = Observer::new();
    let mut active_alerts = HashSet::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut report = tokio::time::interval(Duration::from_secs(5));
    report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let result = loop {
        tokio::select! {
            _ = stop.cancelled() => break Ok(()),
            changed = reset.changed() => {
                if changed.is_ok() { observer.reset(); observer.event("statistics reset".into(), console); }
            }
            _ = tick.tick() => { let mut snapshot = observer.snapshot();
                if let Some(live)=&mut telemetry.live && let Some(command)=live.command(Instant::now()) && send_command(&mut ws,command).await.is_err() {
                    observer.event("WebRTC diagnostic read write failed".into(),console);
                }
                snapshot.diagnostics = telemetry.snapshot(&mut media,&browser_timing);
                let alerts = health_alerts(&snapshot);
                for alert in alerts.difference(&active_alerts) { observer.event(format!("WARNING: {alert}"), console); }
                for alert in active_alerts.difference(&alerts) { observer.event(format!("No longer flagged: {alert}"), console); }
                active_alerts = alerts;
                snapshot.events = observer.events.clone();
                snapshots.send_replace(snapshot); }
            _ = report.tick(), if console => {
                if observer.sockets.is_empty() { println!("Waiting for WebSocket frame events from the selected page."); }
                let mut sockets = observer.sockets.values().map(|c| &c.stats).collect::<Vec<_>>();
                sockets.sort_by_key(|s| s.ordinal);
                for c in sockets { println!("{} rx={} tx={} rx_bytes={} tx_bytes={}", c.label(), c.rx, c.tx, c.rx_bytes, c.tx_bytes); }
            }
            item = ws.next() => {
                let Some(Ok(message)) = item else { break Err(anyhow::anyhow!("CDP connection ended")); };
                let text = match message {
                    Message::Text(text) => text,
                    Message::Ping(_) => {
                        if !timeout(Duration::from_millis(500), ws.flush()).await.is_ok_and(|r| r.is_ok()) { break Err(anyhow::anyhow!("CDP write failed")); }
                        continue;
                    }
                    Message::Close(_) => break Ok(()),
                    _ => continue,
                };
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else { continue; };
                if value["method"] == "Target.detachedFromTarget" && session.as_deref().is_some_and(|id| value["params"]["sessionId"] == id) {
                    observer.event("Selected page debugger detached".into(), console);
                    break Ok(());
                }
                if telemetry.live.as_mut().is_some_and(|live|live.handle(&value)){continue;}
                if session.as_deref() != value["sessionId"].as_str() { continue; }
                if value["id"] == 4 { media.state.enabled = value.get("error").is_none(); }
                if value["id"] == 1 {
                    if value.get("error").is_some() { break Err(anyhow::anyhow!("CDP Network.enable rejected")); }
                    observer.status = "observing".into();
                    observer.event("Network observation enabled".into(), console);
                }
                if value["method"] == "Inspector.detached" { break Ok(()); }
                if let Some(method) = value["method"].as_str() { browser_timing.process(method,&value["params"]); media.process(method, &value["params"]); observer.process(method, &value["params"], console); }
            }
        }
    };
    observer.status = "stopped".into();
    let mut snapshot = observer.snapshot();
    snapshot.diagnostics = telemetry.snapshot(&mut media, &browser_timing);
    snapshots.send_replace(snapshot);
    let _ = timeout(Duration::from_millis(500), ws.close(None)).await;
    result
}

fn health_alerts(snapshot: &PassiveSnapshot) -> HashSet<String> {
    let d = &snapshot.diagnostics;
    let mut alerts = HashSet::new();
    if d.host
        .cpu_percent
        .is_some_and(|v| v as f64 >= d.thresholds.cpu_percent)
    {
        alerts.insert("Host CPU exceeds threshold".into());
    }
    if d.host
        .memory_percent
        .is_some_and(|v| v >= d.thresholds.memory_percent)
    {
        alerts.insert("Host memory exceeds threshold".into());
    }
    for socket in &snapshot.sockets {
        if !socket.closed
            && let Some(age) = socket.heartbeat_age_s
        {
            if let Some((interval, timeout)) = socket
                .heartbeat_expected_ms
                .zip(socket.heartbeat_timeout_ms)
            {
                if age * 1000.0 > (interval + timeout) as f64 {
                    alerts.insert(format!("{} heartbeat deadline exceeded", socket.label()));
                }
            } else if socket
                .heartbeat_avg_ms
                .is_some_and(|v| age * 1000.0 > v + 5000.0)
            {
                alerts.insert(format!(
                    "{} heartbeat late vs observed interval",
                    socket.label()
                ));
            }
        }
    }
    for p in &d.media.players {
        if p.buffering == Some(true) {
            alerts.insert(format!("Player #{} reports buffering", p.number));
        }
    }
    if d.rtc.age_s.is_some_and(|age| age <= 15.0) {
        for (i, t) in d.rtc.tracks.iter().enumerate() {
            if d.rtc.track_age_s(t).is_none_or(|v| v > 15.0) {
                continue;
            }
            if crate::diagnostics::track_health(t, d.rtc.track_age_s(t), &d.thresholds)
                == crate::diagnostics::PlaybackHealth::Poor
            {
                alerts.insert(format!("RTP track #{} playback estimate poor", i + 1));
            }
            if t.packet_loss_percent
                .is_some_and(|v| v >= d.thresholds.loss_percent)
            {
                alerts.insert(format!("RTP track #{} loss exceeds threshold", i + 1));
            }
            if t.jitter_ms.is_some_and(|v| v >= d.thresholds.jitter_ms) {
                alerts.insert(format!("RTP track #{} jitter exceeds threshold", i + 1));
            }
        }
    }
    alerts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_heartbeat_and_socket_labels() {
        let mut observer = Observer::new();
        let frame = |id: &str, timestamp: f64, payload: &str| {
            json!({
                "requestId":id, "timestamp":timestamp, "response":{"opcode":1,"payloadData":payload}
            })
        };
        observer.process(
            "Network.webSocketFrameReceived",
            &frame("one", 1.0, "2"),
            false,
        );
        observer.process(
            "Network.webSocketFrameSent",
            &frame("one", 1.02, "3"),
            false,
        );
        observer.process(
            "Network.webSocketFrameReceived",
            &frame("two", 2.0, "42"),
            false,
        );
        observer.process(
            "Network.webSocketFrameReceived",
            &frame("one", 26.01, "2"),
            false,
        );
        observer.process(
            "Network.webSocketFrameSent",
            &frame("one", 26.04, "3"),
            false,
        );
        observer.process(
            "Network.webSocketFrameReceived",
            &frame("two", 30.0, "42"),
            false,
        );
        let snapshot = observer.snapshot();
        assert_eq!(snapshot.sockets[0].label(), "Unknown socket #1");
        assert_eq!(snapshot.sockets[1].label(), "Unknown socket #2");
        assert_eq!(snapshot.sockets[0].heartbeat_count, 2);
        assert!((snapshot.sockets[0].heartbeat_interval_ms.unwrap() - 25_010.0).abs() < 0.001);
        assert!((snapshot.sockets[0].response_ms.unwrap() - 30.0).abs() < 0.001);
        assert_eq!(snapshot.sockets[1].heartbeat_interval_ms, None);
        observer.reset();
        let snapshot = observer.snapshot();
        assert_eq!(snapshot.sockets[0].label(), "Unknown socket #1");
        assert_eq!(snapshot.sockets[0].rx, 0);
        assert_eq!(snapshot.sockets[0].heartbeat_count, 0);
    }
}
