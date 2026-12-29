//! Passive host and browser media measurements. No traffic is generated.
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::{Instant, SystemTime},
};
use sysinfo::{Networks, System};

#[derive(Clone, Default, Debug, Serialize)]
pub struct Interface {
    pub name: String,
    pub rx_mbps: f64,
    pub tx_mbps: f64,
    pub errors: u64,
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct Host {
    pub cpu_percent: Option<f32>,
    pub memory_percent: Option<f64>,
    pub interfaces: Vec<Interface>,
    pub tcp_retransmits_per_s: Option<f64>,
    pub rx_history: VecDeque<u64>,
    pub tx_history: VecDeque<u64>,
    pub cpu_history: VecDeque<u64>,
    pub memory_history: VecDeque<u64>,
}
#[derive(Clone, Debug, Serialize)]
pub struct HealthThresholds {
    pub cpu_percent: f64,
    pub memory_percent: f64,
    pub loss_percent: f64,
    pub jitter_ms: f64,
}
impl Default for HealthThresholds {
    fn default() -> Self {
        Self {
            cpu_percent: 85.0,
            memory_percent: 90.0,
            loss_percent: 3.0,
            jitter_ms: 30.0,
        }
    }
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct Diagnostics {
    pub host: Host,
    pub media: Media,
    pub rtc: RtcDump,
    pub thresholds: HealthThresholds,
    pub browser_timing: crate::path_metrics::BrowserTiming,
    pub handshake: crate::path_metrics::Handshake,
    pub icmp: crate::path_metrics::Icmp,
}
pub struct HostSampler {
    system: System,
    networks: Networks,
    last: Instant,
    tcp: Option<(Instant, u64)>,
    tcp_checked: Option<Instant>,
    state: Host,
}
impl Default for HostSampler {
    fn default() -> Self {
        Self::new()
    }
}
impl HostSampler {
    pub fn new() -> Self {
        let mut system = System::new();
        system.refresh_cpu_usage();
        Self {
            system,
            networks: Networks::new_with_refreshed_list(),
            last: Instant::now(),
            tcp: None,
            tcp_checked: None,
            state: Host::default(),
        }
    }
    pub fn sample(&mut self) -> Host {
        let now = Instant::now();
        let seconds = now.duration_since(self.last).as_secs_f64().max(0.001);
        self.last = now;
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.networks.refresh(true);
        self.state.cpu_percent =
            (!self.system.cpus().is_empty()).then(|| self.system.global_cpu_usage());
        if let Some(v) = self.state.cpu_percent {
            push(&mut self.state.cpu_history, (v * 100.0) as u64);
        }
        let total = self.system.total_memory();
        self.state.memory_percent =
            (total > 0).then(|| 100.0 * self.system.used_memory() as f64 / total as f64);
        if let Some(v) = self.state.memory_percent {
            push(&mut self.state.memory_history, (v * 100.0) as u64);
        }
        let mut interfaces = self
            .networks
            .iter()
            .filter(|(name, _)| !name.starts_with("lo"))
            .map(|(name, data)| Interface {
                name: name.clone(),
                rx_mbps: data.received() as f64 * 8.0 / seconds / 1e6,
                tx_mbps: data.transmitted() as f64 * 8.0 / seconds / 1e6,
                errors: data.errors_on_received() + data.errors_on_transmitted(),
            })
            .collect::<Vec<_>>();
        interfaces.sort_by(|a, b| (b.rx_mbps + b.tx_mbps).total_cmp(&(a.rx_mbps + a.tx_mbps)));
        // Plot the busiest interface, avoiding double-counting VPN and physical traffic.
        let top = interfaces.first().cloned().unwrap_or_default();
        push(&mut self.state.rx_history, (top.rx_mbps * 100.0) as u64);
        push(&mut self.state.tx_history, (top.tx_mbps * 100.0) as u64);
        interfaces.truncate(12);
        self.state.interfaces = interfaces;
        if self
            .tcp_checked
            .is_none_or(|t| now.duration_since(t).as_secs() >= 5)
        {
            self.tcp_checked = Some(now);
            self.state.tcp_retransmits_per_s = tcp_retransmits().and_then(|count| {
                let old = self.tcp.replace((now, count));
                old.and_then(|(t, n)| {
                    count
                        .checked_sub(n)
                        .map(|d| d as f64 / now.duration_since(t).as_secs_f64())
                })
            });
        }
        self.state.clone()
    }
}
fn push<T>(queue: &mut VecDeque<T>, value: T) {
    if queue.len() == 120 {
        queue.pop_front();
    }
    queue.push_back(value);
}
fn tcp_retransmits() -> Option<u64> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let output = std::process::Command::new("/usr/sbin/netstat")
        .args(["-s", "-p", "tcp"])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_tcp(&String::from_utf8_lossy(&output.stdout))
}
fn parse_tcp(text: &str) -> Option<u64> {
    text.lines()
        .find(|line| line.contains("data packets") && line.contains("retransmitted"))
        .and_then(|line| line.split_whitespace().next()?.parse().ok())
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Player {
    pub number: usize,
    pub resolution: Option<String>,
    pub fps: Option<f64>,
    pub bitrate_kbps: Option<f64>,
    pub buffering: Option<bool>,
    pub errors: u64,
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct Media {
    pub enabled: bool,
    pub players: Vec<Player>,
    pub http_media_mbps: Option<f64>,
    pub http_media_bytes: u64,
}
#[derive(Default)]
pub struct MediaObserver {
    pub state: Media,
    players: HashMap<String, usize>,
    media_requests: HashMap<String, ()>,
    sampled: u64,
    last: Option<Instant>,
}
impl MediaObserver {
    pub fn process(&mut self, method: &str, p: &Value) {
        if method == "Network.responseReceived"
            && p["type"] == "Media"
            && let Some(id) = p["requestId"].as_str()
            && self.media_requests.len() < 512
        {
            self.media_requests.insert(id.to_owned(), ());
        } else if method == "Network.dataReceived"
            && p["requestId"]
                .as_str()
                .is_some_and(|id| self.media_requests.contains_key(id))
        {
            self.state.http_media_bytes += p["encodedDataLength"].as_u64().unwrap_or(0);
        } else if matches!(method, "Network.loadingFinished" | "Network.loadingFailed")
            && let Some(id) = p["requestId"].as_str()
        {
            self.media_requests.remove(id);
        }
        if !method.starts_with("Media.") {
            return;
        }
        if method == "Media.playersCreated" {
            if let Some(ids) = p["players"].as_array() {
                for id in ids.iter().filter_map(Value::as_str) {
                    self.player(id);
                }
            }
            return;
        }
        let Some(id) = p["playerId"].as_str() else {
            return;
        };
        let Some(player) = self.player(id) else {
            return;
        };
        match method {
            "Media.playerPropertiesChanged" => {
                if let Some(props) = p["properties"].as_array() {
                    for prop in props {
                        let Some(name) = prop["name"].as_str() else {
                            continue;
                        };
                        let Some(value) = prop["value"].as_str() else {
                            continue;
                        };
                        let value = value.trim_matches('"');
                        let n = value
                            .parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite() && *v >= 0.0);
                        match name {
                            "kResolution" => {
                                // Accept only a numeric resolution, never arbitrary properties or URLs.
                                if value.len() < 32
                                    && value
                                        .chars()
                                        .all(|c| c.is_ascii_digit() || "xX ,[]()".contains(c))
                                {
                                    player.resolution = Some(value.to_owned());
                                }
                            }
                            "kBitrate" => player.bitrate_kbps = n.map(|v| v / 1000.0),
                            "kFramerate" | "kFrameRate" | "kEffectivePlaybackFrameRate" => {
                                player.fps = n
                            }
                            _ => {}
                        }
                    }
                }
            }
            "Media.playerErrorsRaised" => {
                player.errors += p["errors"].as_array().map_or(0, |a| a.len() as u64)
            }
            "Media.playerEventsAdded" => {
                if let Some(events) = p["events"].as_array() {
                    for event in events {
                        let Some(raw) = event["value"].as_str() else {
                            continue;
                        };
                        let Ok(v) = serde_json::from_str::<Value>(raw) else {
                            continue;
                        };
                        if v["event"] == "kBufferingStateChanged" {
                            let states = [
                                "audio_buffering_state",
                                "video_buffering_state",
                                "pipeline_buffering_state",
                            ];
                            let vals = states
                                .iter()
                                .filter_map(|key| v[*key]["state"].as_str())
                                .collect::<Vec<_>>();
                            if vals.contains(&"BUFFERING_HAVE_NOTHING") {
                                player.buffering = Some(true);
                            } else if vals.contains(&"BUFFERING_HAVE_ENOUGH") {
                                player.buffering = Some(false);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fn player(&mut self, id: &str) -> Option<&mut Player> {
        if !self.players.contains_key(id) {
            if self.players.len() >= 32 {
                return None;
            }
            let index = self.state.players.len();
            self.players.insert(id.to_owned(), index);
            self.state.players.push(Player {
                number: index + 1,
                ..Player::default()
            });
        }
        self.state.players.get_mut(*self.players.get(id)?)
    }
    pub fn snapshot(&mut self) -> Media {
        let now = Instant::now();
        if let Some(last) = self.last
            && now.duration_since(last).as_secs_f64() >= 0.5
        {
            self.state.http_media_mbps = (self.state.http_media_bytes > 0).then(|| {
                (self.state.http_media_bytes - self.sampled) as f64 * 8.0
                    / now.duration_since(last).as_secs_f64()
                    / 1e6
            });
            self.sampled = self.state.http_media_bytes;
            self.last = Some(now);
        } else if self.last.is_none() {
            self.last = Some(now);
        }
        self.state.clone()
    }
}

/// One interval between two browser RTCStats samples, not between monitor polls.
#[derive(Clone, Default, Debug, Serialize)]
pub struct RtcInterval {
    pub end_ms: f64,
    pub duration_ms: f64,
    pub bitrate_kbps: Option<f64>,
    pub packets_received: Option<f64>,
    pub packets_lost: Option<f64>,
    pub packet_loss_percent: Option<f64>,
    pub packets_discarded: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub jitter_buffer_ms: Option<f64>,
    pub jitter_buffer_target_ms: Option<f64>,
    pub concealment_percent: Option<f64>,
    pub concealment_events: Option<f64>,
    pub audio_interruptions: Option<f64>,
    pub audio_interruption_ms: Option<f64>,
    pub rendered_fps: Option<f64>,
    pub decoded_fps: Option<f64>,
    pub dropped_frames: Option<f64>,
    pub freezes: Option<f64>,
    pub freeze_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub nack_count: Option<f64>,
    pub pli_count: Option<f64>,
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct RtcTrack {
    pub kind: String,
    pub bitrate_kbps: Option<f64>,
    pub packet_loss_percent: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub fps: Option<f64>,
    pub resolution: Option<String>,
    pub dropped_frames: Option<f64>,
    pub freezes: Option<f64>,
    pub jitter_buffer_ms: Option<f64>,
    pub sample_time_ms: Option<f64>,
    pub last_packet_age_ms: Option<f64>,
    pub audio_level: Option<f64>,
    pub intervals: Vec<RtcInterval>,
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct RtcDump {
    pub source: String,
    /// Age of the most recent browser RTCStats timestamp, or export age when unavailable.
    pub age_s: Option<f64>,
    pub sample_time_ms: Option<f64>,
    pub tracks: Vec<RtcTrack>,
    pub rtt_ms: Option<f64>,
    pub available_incoming_mbps: Option<f64>,
    pub available_outgoing_mbps: Option<f64>,
}
impl RtcDump {
    pub fn track_age_s(&self, track: &RtcTrack) -> Option<f64> {
        track
            .sample_time_ms
            .and_then(|t| {
                self.sample_time_ms
                    .zip(self.age_s)
                    .map(|(latest, age)| age + (latest - t).max(0.0) / 1000.0)
            })
            .or(self.age_s)
    }
    pub fn refresh_age(&mut self) {
        if let Some(t) = self.sample_time_ms.filter(|&t| t > 1_000_000_000_000.0) {
            let now = chrono::Utc::now().timestamp_millis() as f64;
            self.age_s = Some(((now - t) / 1000.0).max(0.0));
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum PlaybackHealth {
    Good,
    Fair,
    Poor,
    Unknown,
}
impl PlaybackHealth {
    pub fn label(self) -> &'static str {
        match self {
            Self::Good => "Good",
            Self::Fair => "Fair",
            Self::Poor => "Poor",
            Self::Unknown => "Unknown",
        }
    }
}
pub fn track_health(
    track: &RtcTrack,
    age: Option<f64>,
    thresholds: &HealthThresholds,
) -> PlaybackHealth {
    use PlaybackHealth::*;
    if age.is_none_or(|v| v > 15.0) {
        return Unknown;
    }
    let Some(last) = track.intervals.last() else {
        return Unknown;
    };
    let loss = last.packet_loss_percent;
    let jitter = last.jitter_ms;
    if loss.is_some_and(|v| v >= thresholds.loss_percent)
        || jitter.is_some_and(|v| v >= thresholds.jitter_ms)
        || last
            .concealment_percent
            .is_some_and(|v| v >= thresholds.loss_percent)
        || last.audio_interruptions.is_some_and(|v| v > 0.0)
        || last.freezes.is_some_and(|v| v > 0.0)
        || last.jitter_buffer_ms.is_some_and(|v| v >= 200.0)
    {
        return Poor;
    }
    if loss.is_some_and(|v| v >= thresholds.loss_percent / 2.0)
        || jitter.is_some_and(|v| v >= thresholds.jitter_ms * 2.0 / 3.0)
        || last
            .concealment_percent
            .is_some_and(|v| v >= thresholds.loss_percent / 2.0)
        || last.dropped_frames.is_some_and(|v| v > 0.0)
        || last.jitter_buffer_ms.is_some_and(|v| v >= 100.0)
    {
        return Fair;
    }
    let playback_known = match track.kind.as_str() {
        "audio" => last.concealment_percent.is_some(),
        "video" => last.freezes.is_some(),
        _ => false,
    };
    if loss.is_some()
        && jitter.is_some()
        && playback_known
        && last.packets_received.is_some_and(|v| v > 0.0)
    {
        Good
    } else {
        Unknown
    }
}
pub fn playback_health(rtc: &RtcDump, thresholds: &HealthThresholds) -> PlaybackHealth {
    use PlaybackHealth::*;
    let mut result = Good;
    if rtc.tracks.is_empty() {
        return Unknown;
    }
    for track in &rtc.tracks {
        let age = rtc.track_age_s(track);
        match track_health(track, age, thresholds) {
            Poor => return Poor,
            Fair => result = Fair,
            Unknown if result == Good => result = Unknown,
            _ => {}
        }
    }
    result
}
pub struct RtcReader {
    path: PathBuf,
    page: String,
    modified: Option<SystemTime>,
    snapshot: RtcDump,
}
impl RtcReader {
    pub fn new(path: PathBuf, page: String) -> Self {
        Self {
            path,
            page,
            modified: None,
            snapshot: RtcDump::default(),
        }
    }
    pub fn sample(&mut self) -> RtcDump {
        let modified = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok());
        if modified.is_some()
            && modified != self.modified
            && let Some(parsed) = read_dump(&self.path, &self.page)
        {
            self.snapshot = parsed;
            self.modified = modified;
        }
        self.snapshot.age_s = self
            .modified
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs_f64());
        self.snapshot.refresh_age();
        self.snapshot.clone()
    }
}
fn read_dump(path: &Path, page: &str) -> Option<RtcDump> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 32 * 1024 * 1024 {
        return None;
    }
    let root: Value = serde_json::from_slice(&bytes).ok()?;
    Some(parse_dump(&root, page))
}
fn series(entry: &Value) -> Option<Vec<Value>> {
    let values = &entry["values"];
    if let Some(s) = values.as_str() {
        serde_json::from_str(s).ok()
    } else {
        values.as_array().cloned()
    }
}
fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|f| f.is_finite())
}
#[derive(Default)]
struct Series {
    values: Vec<Value>,
    times: Option<Vec<f64>>,
    end: Option<String>,
}
impl Series {
    fn new(item: &Value) -> Option<Self> {
        let values = series(item)?;
        let times = item["timestamps"]
            .as_array()
            .and_then(|a| a.iter().map(number).collect::<Option<Vec<_>>>())
            .filter(|a| a.len() == values.len());
        Some(Self {
            values,
            times,
            end: item["endTime"].as_str().map(str::to_owned),
        })
    }
}
const RTC_FIELDS: &[&str] = &[
    "kind",
    "mediaType",
    "timestamp",
    "bytesReceived",
    "packetsReceived",
    "packetsLost",
    "packetsDiscarded",
    "jitter",
    "framesPerSecond",
    "frameWidth",
    "frameHeight",
    "framesDropped",
    "framesDecoded",
    "framesRendered",
    "freezeCount",
    "totalFreezesDuration",
    "jitterBufferDelay",
    "jitterBufferTargetDelay",
    "jitterBufferEmittedCount",
    "concealedSamples",
    "totalSamplesReceived",
    "concealmentEvents",
    "interruptionCount",
    "totalInterruptionDuration",
    "totalDecodeTime",
    "nackCount",
    "pliCount",
    "lastPacketReceivedTimestamp",
    "audioLevel",
    "transportId",
    "selectedCandidatePairId",
    "currentRoundTripTime",
    "availableIncomingBitrate",
    "availableOutgoingBitrate",
    "state",
    "nominated",
];
pub fn rtc_fields() -> &'static [&'static str] {
    RTC_FIELDS
}
pub fn parse_dump(root: &Value, page: &str) -> RtcDump {
    let mut result = RtcDump::default();
    let mut candidates = Vec::new();
    let Some(pcs) = root["PeerConnections"].as_object() else {
        return result;
    };
    for pc in pcs.values().filter(|pc| pc["url"] == page) {
        let Some(stats) = pc["stats"].as_object() else {
            continue;
        };
        let mut groups: std::collections::BTreeMap<&str, HashMap<&str, &Value>> =
            std::collections::BTreeMap::new();
        for (key, item) in stats {
            for &field in RTC_FIELDS {
                if let Some(id) = key.strip_suffix(field).and_then(|s| s.strip_suffix('-')) {
                    groups.entry(id).or_default().insert(field, item);
                    break;
                }
            }
        }
        let selected = groups
            .values()
            .filter_map(|g| {
                g.get("selectedCandidatePairId")
                    .and_then(|s| series(s))
                    .and_then(|s| s.last()?.as_str().map(str::to_owned))
            })
            .collect::<std::collections::HashSet<_>>();
        for (id, g) in &groups {
            let typ = g
                .values()
                .find_map(|v| v["statsType"].as_str())
                .unwrap_or("");
            let data: HashMap<_, _> = g
                .iter()
                .filter_map(|(&k, v)| Some((k, Series::new(v)?)))
                .collect();
            let last = |name: &str| data.get(name)?.values.last();
            let n = |name: &str| number(last(name)?);
            if typ == "inbound-rtp" && result.tracks.len() < 16 {
                let kind = last("kind")
                    .or_else(|| last("mediaType"))
                    .and_then(Value::as_str)
                    .filter(|v| matches!(*v, "audio" | "video"))
                    .unwrap_or("unknown")
                    .to_owned();
                let times = data
                    .get("timestamp")
                    .and_then(|s| {
                        s.times
                            .clone()
                            .or_else(|| s.values.iter().map(number).collect::<Option<Vec<_>>>())
                    })
                    .or_else(|| data.get("bytesReceived")?.times.clone());
                let mut track = RtcTrack {
                    kind,
                    resolution: n("frameWidth")
                        .zip(n("frameHeight"))
                        .map(|(w, h)| format!("{w:.0}x{h:.0}")),
                    fps: n("framesPerSecond"),
                    jitter_ms: n("jitter").map(|v| v * 1000.0),
                    dropped_frames: n("framesDropped"),
                    freezes: n("freezeCount"),
                    audio_level: n("audioLevel"),
                    ..RtcTrack::default()
                };
                if let Some(times) = times {
                    track.sample_time_ms = times.last().copied();
                    if let Some(latest) = track.sample_time_ms {
                        result.sample_time_ms =
                            Some(result.sample_time_ms.map_or(latest, |x| x.max(latest)));
                        track.last_packet_age_ms = n("lastPacketReceivedTimestamp")
                            .filter(|t| *t <= latest)
                            .map(|t| latest - t);
                    }
                    let timeline_end = data
                        .get("timestamp")
                        .or_else(|| data.get("bytesReceived"))
                        .and_then(|s| s.end.as_ref());
                    let value = |name: &str, i: usize| -> Option<f64> {
                        let s = data.get(name)?;
                        if let Some(ts) = &s.times {
                            let target = *times.get(i)?;
                            let j = ts.binary_search_by(|v| v.total_cmp(&target)).ok()?;
                            return number(s.values.get(j)?);
                        }
                        // Legacy exports omit per-series timestamps. Require equal lengths and,
                        // when supplied, equal end times to avoid pairing obviously stale series.
                        if s.values.len() != times.len()
                            || s.end
                                .as_ref()
                                .zip(timeline_end)
                                .is_some_and(|(a, b)| a != b)
                        {
                            return None;
                        }
                        number(s.values.get(i)?)
                    };
                    for i in times.len().saturating_sub(60).max(1)..times.len() {
                        let duration = times[i] - times[i - 1];
                        if !(duration > 0.0 && duration.is_finite()) {
                            continue;
                        }
                        let delta = |name: &str| {
                            let a = value(name, i - 1)?;
                            let b = value(name, i)?;
                            (b >= a).then_some(b - a)
                        };
                        let ratio = |a: Option<f64>, b: Option<f64>, scale: f64| {
                            a.zip(b)
                                .and_then(|(a, b)| (b > 0.0).then_some(a / b * scale))
                        };
                        let received = delta("packetsReceived");
                        let lost = delta("packetsLost");
                        let loss = lost
                            .zip(received)
                            .and_then(|(l, r)| (l + r > 0.0).then_some(l / (l + r) * 100.0));
                        let concealment = ratio(
                            delta("concealedSamples"),
                            delta("totalSamplesReceived"),
                            100.0,
                        )
                        .filter(|v| *v <= 100.0);
                        track.intervals.push(RtcInterval {
                            end_ms: times[i],
                            duration_ms: duration,
                            bitrate_kbps: delta("bytesReceived").map(|b| b * 8.0 / duration),
                            packets_received: received,
                            packets_lost: lost,
                            packet_loss_percent: loss,
                            packets_discarded: delta("packetsDiscarded"),
                            jitter_ms: value("jitter", i).map(|n| n * 1000.0),
                            jitter_buffer_ms: ratio(
                                delta("jitterBufferDelay"),
                                delta("jitterBufferEmittedCount"),
                                1000.0,
                            ),
                            jitter_buffer_target_ms: ratio(
                                delta("jitterBufferTargetDelay"),
                                delta("jitterBufferEmittedCount"),
                                1000.0,
                            ),
                            concealment_percent: concealment,
                            concealment_events: delta("concealmentEvents"),
                            audio_interruptions: delta("interruptionCount"),
                            audio_interruption_ms: delta("totalInterruptionDuration")
                                .map(|v| v * 1000.0),
                            rendered_fps: delta("framesRendered").map(|v| v * 1000.0 / duration),
                            decoded_fps: delta("framesDecoded").map(|v| v * 1000.0 / duration),
                            dropped_frames: delta("framesDropped"),
                            freezes: delta("freezeCount"),
                            freeze_ms: delta("totalFreezesDuration").map(|v| v * 1000.0),
                            decode_ms: ratio(
                                delta("totalDecodeTime"),
                                delta("framesDecoded"),
                                1000.0,
                            ),
                            nack_count: delta("nackCount"),
                            pli_count: delta("pliCount"),
                        });
                    }
                    if let Some(i) = track.intervals.last() {
                        track.bitrate_kbps = i.bitrate_kbps;
                        track.packet_loss_percent = i.packet_loss_percent;
                        track.jitter_buffer_ms = i.jitter_buffer_ms;
                        track.jitter_ms = i.jitter_ms;
                    }
                }
                result.tracks.push(track);
            } else if typ == "candidate-pair"
                && last("state").is_some_and(|v| v == "succeeded")
                && (selected.contains(*id)
                    || (selected.is_empty()
                        && last("nominated").is_some_and(|v| v == true || v == "true")))
            {
                candidates.push((
                    n("currentRoundTripTime").map(|v| v * 1000.0),
                    n("availableIncomingBitrate").map(|v| v / 1e6),
                    n("availableOutgoingBitrate").map(|v| v / 1e6),
                ));
            }
        }
    }
    if candidates.len() == 1 {
        (
            result.rtt_ms,
            result.available_incoming_mbps,
            result.available_outgoing_mbps,
        ) = candidates[0];
    }
    result.refresh_age();
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tcp_count() {
        assert_eq!(
            parse_tcp("  42 data packets (200 bytes) retransmitted"),
            Some(42)
        );
    }
    #[test]
    fn media_properties() {
        let mut m = MediaObserver::default();
        m.process("Media.playerPropertiesChanged",&serde_json::json!({"playerId":"a","properties":[{"name":"kResolution","value":"1920x1080"},{"name":"kBitrate","value":"2000000"},{"name":"kFrameUrl","value":"SECRET"}]}));
        assert_eq!(m.state.players[0].bitrate_kbps, Some(2000.0));
        assert!(!serde_json::to_string(&m.state).unwrap().contains("SECRET"));
    }
    #[test]
    fn rtc_dump_matches_page_and_uses_counter_deltas() {
        let mut stats = serde_json::Map::new();
        for (name, values) in [
            ("kind", serde_json::json!(["video", "video"])),
            ("timestamp", serde_json::json!([1000, 2000])),
            ("bytesReceived", serde_json::json!([100, 125100])),
            ("packetsLost", serde_json::json!([1, 3])),
            ("packetsReceived", serde_json::json!([100, 198])),
            ("jitter", serde_json::json!([0.01, 0.02])),
        ] {
            stats.insert(
                format!("report-with-dashes-{name}"),
                serde_json::json!({"statsType":"inbound-rtp","values":values.to_string()}),
            );
        }
        let root = serde_json::json!({"PeerConnections":{"a":{"url":"https://example.org/webinar","stats":stats},"b":{"url":"https://example.org/other","stats":{}}}});
        let dump = parse_dump(&root, "https://example.org/webinar");
        assert_eq!(dump.tracks.len(), 1);
        assert_eq!(dump.tracks[0].bitrate_kbps, Some(1000.0));
        assert_eq!(dump.tracks[0].packet_loss_percent, Some(2.0));
        assert_eq!(dump.tracks[0].jitter_ms, Some(20.0));
        assert!(
            parse_dump(&root, "https://example.org/absent")
                .tracks
                .is_empty()
        );
    }
    #[test]
    fn intervals_use_browser_timestamps_and_reject_resets() {
        let mut stats = serde_json::Map::new();
        let times = serde_json::json!([1000, 2000, 4000]);
        for (name, values) in [
            ("timestamp", serde_json::json!([1000.2, 2000.2, 4000.2])),
            ("kind", serde_json::json!(["audio", "audio", "audio"])),
            ("bytesReceived", serde_json::json!([100, 125100, 125099])),
            ("packetsReceived", serde_json::json!([100, 198, 296])),
            ("packetsLost", serde_json::json!([1, 3, 5])),
            ("jitter", serde_json::json!([0.01, 0.02, 0.04])),
            ("concealedSamples", serde_json::json!([0, 48, 96])),
            ("totalSamplesReceived", serde_json::json!([0, 48000, 96000])),
            ("interruptionCount", serde_json::json!([0, 0, 1])),
            ("totalInterruptionDuration", serde_json::json!([0, 0, 0.2])),
            ("jitterBufferDelay", serde_json::json!([1, 2, 4])),
            (
                "jitterBufferEmittedCount",
                serde_json::json!([100, 200, 400]),
            ),
        ] {
            stats.insert(
                format!("r-{name}"),
                serde_json::json!({"statsType":"inbound-rtp","values":values,"timestamps":times}),
            );
        }
        let root = serde_json::json!({"PeerConnections":{"a":{"url":"https://example.org/room","stats":stats}}});
        let mut rtc = parse_dump(&root, "https://example.org/room");
        rtc.age_s = Some(0.0);
        let track = &rtc.tracks[0];
        assert_eq!(track.intervals.len(), 2);
        assert_eq!(track.intervals[0].bitrate_kbps, Some(1000.0));
        assert_eq!(track.intervals[1].duration_ms, 2000.0);
        assert_eq!(track.intervals[1].bitrate_kbps, None);
        assert_eq!(track.intervals[1].audio_interruption_ms, Some(200.0));
        assert_eq!(track.intervals[1].concealment_percent, Some(0.1));
        assert_eq!(
            playback_health(&rtc, &HealthThresholds::default()),
            PlaybackHealth::Poor
        );
        rtc.age_s = Some(60.0);
        assert_eq!(
            playback_health(&rtc, &HealthThresholds::default()),
            PlaybackHealth::Unknown
        );
    }
}
