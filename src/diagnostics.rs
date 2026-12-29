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
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct RtcDump {
    pub age_s: Option<f64>,
    pub tracks: Vec<RtcTrack>,
    pub rtt_ms: Option<f64>,
    pub available_incoming_mbps: Option<f64>,
    pub available_outgoing_mbps: Option<f64>,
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
fn parse_dump(root: &Value, page: &str) -> RtcDump {
    let mut result = RtcDump::default();
    let mut candidates = Vec::new();
    let Some(pcs) = root["PeerConnections"].as_object() else {
        return result;
    };
    for pc in pcs.values().filter(|pc| pc["url"] == page) {
        let Some(stats) = pc["stats"].as_object() else {
            continue;
        };
        let mut groups: HashMap<&str, HashMap<&str, &Value>> = HashMap::new();
        // Match known suffixes so dashes inside a WebRTC report ID remain intact.
        let fields = [
            "kind",
            "mediaType",
            "timestamp",
            "bytesReceived",
            "packetsReceived",
            "packetsLost",
            "jitter",
            "framesPerSecond",
            "frameWidth",
            "frameHeight",
            "framesDropped",
            "freezeCount",
            "jitterBufferDelay",
            "jitterBufferEmittedCount",
            "currentRoundTripTime",
            "availableIncomingBitrate",
            "availableOutgoingBitrate",
            "state",
            "nominated",
        ];
        for (key, item) in stats {
            for field in fields {
                if let Some(id) = key.strip_suffix(&format!("-{field}")) {
                    groups.entry(id).or_default().insert(field, item);
                    break;
                }
            }
        }
        for g in groups.values() {
            let vals = |name: &str| series(g.get(name)?);
            let last = |name: &str| vals(name)?.last().cloned();
            let n = |name: &str| number(&last(name)?);
            let delta = |name: &str| {
                let s = vals(name)?;
                let p = number(s.get(s.len().checked_sub(2)?)?)?;
                let q = number(s.last()?)?;
                (q >= p).then_some(q - p)
            };
            let typ = g
                .values()
                .find_map(|v| v["statsType"].as_str())
                .unwrap_or("");
            if typ == "inbound-rtp" && result.tracks.len() < 16 {
                let kind = last("kind")
                    .or_else(|| last("mediaType"))
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .filter(|s| matches!(s.as_str(), "audio" | "video"))
                    .unwrap_or_else(|| "unknown".into());
                let bitrate_kbps = delta("bytesReceived")
                    .zip(delta("timestamp"))
                    .and_then(|(b, ms)| (ms > 0.0).then_some(b * 8.0 / ms));
                let packet_loss_percent = delta("packetsLost")
                    .zip(delta("packetsReceived"))
                    .and_then(|(l, r)| (l + r > 0.0).then_some(100.0 * l / (l + r)));
                result.tracks.push(RtcTrack {
                    kind,
                    bitrate_kbps,
                    packet_loss_percent,
                    jitter_ms: n("jitter").map(|v| v * 1000.0),
                    fps: n("framesPerSecond"),
                    resolution: n("frameWidth")
                        .zip(n("frameHeight"))
                        .map(|(w, h)| format!("{w:.0}x{h:.0}")),
                    dropped_frames: n("framesDropped"),
                    freezes: n("freezeCount"),
                    jitter_buffer_ms: delta("jitterBufferDelay")
                        .zip(delta("jitterBufferEmittedCount"))
                        .and_then(|(d, c)| (c > 0.0).then_some(d / c * 1000.0)),
                });
            } else if typ == "candidate-pair"
                && last("state").is_some_and(|v| v == "succeeded")
                && last("nominated").is_some_and(|v| v == true || v == "true")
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
}
