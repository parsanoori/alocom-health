use crate::{
    config::{Endpoint, Settings},
    connection::{self, Socket, millis},
    engineio::{Heartbeat, Opening},
    logging::Event,
    statistics::{Observation, Snapshot, Statistics},
};
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

pub struct Probes {
    nonce: u64,
    pending: HashMap<u64, Instant>,
    expired: VecDeque<(u64, Instant)>,
}
#[derive(Debug, PartialEq)]
pub enum Pong {
    Timely(u64, f64),
    Late(u64),
    Unknown,
}
impl Probes {
    pub fn new() -> Self {
        Self {
            nonce: rand::random(),
            pending: HashMap::new(),
            expired: VecDeque::new(),
        }
    }
    pub fn insert(&mut self, seq: u64, now: Instant) -> Vec<u8> {
        self.pending.insert(seq, now);
        [self.nonce.to_be_bytes(), seq.to_be_bytes()].concat()
    }
    pub fn expire(&mut self, now: Instant, limit: Duration) -> Vec<u64> {
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, t)| now.saturating_duration_since(**t) >= limit)
            .map(|(seq, _)| *seq)
            .collect();
        for seq in &expired {
            self.pending.remove(seq);
            self.expired.push_back((*seq, now));
        }
        while self.expired.len() > 1024
            || self
                .expired
                .front()
                .is_some_and(|(_, t)| now.saturating_duration_since(*t) > Duration::from_secs(300))
        {
            self.expired.pop_front();
        }
        expired
    }
    pub fn pong(&mut self, payload: &[u8], now: Instant) -> Pong {
        let Ok(bytes) = <[u8; 16]>::try_from(payload) else {
            return Pong::Unknown;
        };
        if bytes[..8] != self.nonce.to_be_bytes() {
            return Pong::Unknown;
        }
        let seq = u64::from_be_bytes(bytes[8..].try_into().unwrap());
        if let Some(sent) = self.pending.remove(&seq) {
            return Pong::Timely(seq, millis(now.saturating_duration_since(sent)));
        }
        if let Some(index) = self.expired.iter().position(|(id, _)| *id == seq) {
            self.expired.remove(index);
            return Pong::Late(seq);
        }
        Pong::Unknown
    }
}
impl Default for Probes {
    fn default() -> Self {
        Self::new()
    }
}

pub fn backoff(settings: &Settings, attempt: u32, fraction: f64) -> Duration {
    let base = settings
        .reconnect_initial
        .saturating_mul(2_u32.saturating_pow(attempt.min(20)));
    base.mul_f64(1.0 + fraction.clamp(0.0, 1.0) * 0.25)
        .min(settings.reconnect_max)
}

struct Worker {
    endpoint: Endpoint,
    settings: Settings,
    stats: Statistics,
    events: mpsc::Sender<Event>,
    snapshots: watch::Sender<Snapshot>,
    reset: watch::Receiver<u64>,
    stop: CancellationToken,
    seq: u64,
}
impl Worker {
    fn emit(
        &mut self,
        kind: &'static str,
        seq: Option<u64>,
        ms: Option<f64>,
        detail: &'static str,
    ) {
        let mut event = Event::new(&self.endpoint.label, kind, seq, ms, detail);
        if kind == "pong" {
            (event.jitter_ms, event.average_ms) = self.stats.live_probe_metrics();
        } else if kind == "heartbeat" {
            event.heartbeat_interval_ms = self.stats.state.heartbeat_interval_ms;
            event.heartbeat_deviation_ms = self.stats.state.heartbeat_deviation_ms;
        } else if kind == "close" {
            event.close_code = self.stats.state.close_code;
        } else if kind == "connected" {
            let phases = &self.stats.state.phases;
            event.dns_ms = phases.dns_ms;
            event.tcp_ms = phases.tcp_ms;
            event.tls_ms = phases.tls_ms;
            event.upgrade_ms = phases.upgrade_ms;
        }
        if self.events.try_send(event).is_err() {
            self.stats.state.dropped_events += 1;
        }
    }
    fn publish(&mut self) {
        self.snapshots
            .send_replace(self.stats.snapshot(Instant::now()));
    }
    fn status(&mut self, status: &str) {
        self.stats.state.status = status.into();
        self.publish();
    }
    fn expired(&mut self, probes: &mut Probes, now: Instant) {
        for seq in probes.expire(now, self.settings.timeout) {
            self.stats.observe(now, Observation::Timeout);
            self.emit("timeout", Some(seq), None, "WebSocket Pong deadline");
        }
    }
    async fn send(&mut self, ws: &mut Socket, message: Message) -> bool {
        let size = message.len();
        if timeout(Duration::from_millis(500), ws.send(message))
            .await
            .is_ok_and(|r| r.is_ok())
        {
            self.stats.traffic(Instant::now(), false, size);
            true
        } else {
            false
        }
    }
    async fn session(&mut self, ws: &mut Socket) -> (&'static str, bool) {
        let mut probes = Probes::new();
        let mut heartbeat: Option<Heartbeat> = None;
        let mut opening_deadline = Instant::now() + self.settings.connect_timeout;
        let mut namespace_pending = false;
        let mut ticks = interval(self.settings.interval);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut housekeeping = interval(Duration::from_millis(25));
        housekeeping.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut refresh = interval(Duration::from_millis(250));
        refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut ready = !self.endpoint.engine_io;
        if ready {
            self.status("connected");
        } else {
            self.status("awaiting Engine.IO");
        }
        let result = loop {
            tokio::select! {
                _ = self.stop.cancelled() => break ("shutdown", true),
                changed = self.reset.changed() => {
                    if changed.is_ok() {
                        probes = Probes::new();
                        self.stats.reset(Instant::now());
                        self.emit("reset", None, None, "statistics reset");
                        self.publish();
                    }
                }
                _ = refresh.tick() => self.publish(),
                _ = housekeeping.tick() => {
                    let now = Instant::now();
                    self.expired(&mut probes, now);
                    if (!ready || namespace_pending) && now >= opening_deadline {
                        break ("Engine.IO or namespace opening timeout", false);
                    }
                    if heartbeat.as_ref().is_some_and(|hb| now >= hb.deadline()) {
                        self.stats.state.heartbeat_status = "missing".into();
                        self.emit("heartbeat_missing", None, None, "Engine.IO heartbeat deadline");
                        break ("Engine.IO heartbeat missing", false);
                    }
                    if self.settings.count.is_some_and(|count| self.seq >= count) && probes.pending.is_empty() {
                        break ("probe count reached", true);
                    }
                }
                _ = ticks.tick(), if ready && !namespace_pending => {
                    if self.settings.count.is_some_and(|count| self.seq >= count) || probes.pending.len() >= self.settings.max_outstanding { continue; }
                    let now = Instant::now();
                    self.expired(&mut probes, now);
                    self.seq += 1;
                    let payload = probes.insert(self.seq, now);
                    self.stats.observe(now, Observation::Ping);
                    self.emit("ping", Some(self.seq), None, "");
                    if !self.send(ws, Message::Ping(payload.into())).await { break ("WebSocket write failed", false); }
                }
                item = ws.next() => {
                    let now = Instant::now();
                    let Some(Ok(message)) = item else { break ("WebSocket receive ended", false); };
                    self.stats.last_message = Some(now);
                    self.stats.traffic(now, true, message.len());
                    match message {
                        Message::Pong(payload) => {
                            self.expired(&mut probes, now);
                            match probes.pong(&payload, now) {
                                Pong::Timely(seq, ms) => {
                                    self.stats.last_pong = Some(now);
                                    self.stats.observe(now, Observation::Pong(ms));
                                    self.emit("pong", Some(seq), Some(ms), "");
                                }
                                Pong::Late(seq) => {
                                    self.stats.observe(now, Observation::Late);
                                    self.emit("late_pong", Some(seq), None, "received after deadline");
                                }
                                Pong::Unknown => {
                                    self.stats.observe(now, Observation::Unsolicited);
                                    self.emit("unmatched_pong", None, None, "");
                                }
                            }
                        }
                        Message::Ping(payload) => {
                            // tungstenite queues the matching Pong before returning the Ping.
                            if !timeout(Duration::from_millis(500), ws.flush()).await.is_ok_and(|r| r.is_ok()) {
                                break ("WebSocket Pong write failed", false);
                            }
                            self.stats.traffic(now, false, payload.len());
                        }
                        Message::Close(frame) => {
                            self.stats.state.close_code = frame.map(|f| u16::from(f.code));
                            let _ = timeout(Duration::from_millis(500), ws.flush()).await;
                            self.emit("close", None, None, "server close frame");
                            break ("server closed WebSocket", matches!(self.stats.state.close_code, Some(1002 | 1003 | 1007 | 1008 | 1009)));
                        }
                        Message::Text(text) if self.endpoint.engine_io => {
                            let packet = text.as_str();
                            if !ready {
                                let Some(open) = Opening::parse(packet) else { break ("invalid Engine.IO opening", true); };
                                self.stats.state.heartbeat_expected_ms = Some(open.ping_interval);
                                self.stats.state.heartbeat_timeout_ms = Some(open.ping_timeout);
                                heartbeat = Some(Heartbeat::new(open, now));
                                self.stats.state.heartbeat_status = "waiting".into();
                                ready = true;
                                if let Some(packet) = self.endpoint.connect_packet() {
                                    namespace_pending = true;
                                    opening_deadline = now + self.settings.connect_timeout;
                                    if !self.send(ws, Message::Text(packet.into())).await { break ("namespace write failed", false); }
                                    self.status("awaiting namespace");
                                } else { self.status("connected"); }
                                self.emit("engine_open", None, None, "Engine.IO v4 opened");
                            } else if packet == "2" {
                                if let Some(hb) = &mut heartbeat {
                                    if now >= hb.deadline() {
                                        self.stats.state.heartbeat_status = "missing".into();
                                        self.emit("heartbeat_missing", None, None, "Engine.IO heartbeat deadline");
                                        break ("Engine.IO heartbeat missing", false);
                                    }
                                    if let Some((interval, deviation)) = hb.arrived(now) {
                                        self.stats.state.heartbeat_interval_ms = Some(interval);
                                        self.stats.state.heartbeat_deviation_ms = Some(deviation);
                                    }
                                    self.stats.state.heartbeat_status = "healthy".into();
                                }
                                if !self.send(ws, Message::Text("3".into())).await { break ("Engine.IO Pong write failed", false); }
                                self.emit("heartbeat", None, None, "Engine.IO ping answered");
                            } else if packet == "1" {
                                break ("server closed Engine.IO", false);
                            } else if packet.starts_with("44") && self.endpoint.namespace.is_some() {
                                break ("Socket.IO namespace rejected", true);
                            } else if packet.starts_with("41") && self.endpoint.namespace.is_some() {
                                break ("Socket.IO namespace disconnected", true);
                            } else if namespace_pending && packet.starts_with("40") {
                                let expected = self.endpoint.namespace.as_deref().unwrap_or("/");
                                let rest = &packet[2..];
                                let matched = if expected == "/" { rest.is_empty() || rest.starts_with('{') }
                                    else { rest.strip_prefix(expected).is_some_and(|s| s.starts_with(',')) };
                                if matched {
                                    namespace_pending = false;
                                    self.status("connected");
                                    self.emit("namespace_open", None, None, "Socket.IO namespace connected");
                                }
                            } else if !packet.starts_with('4') && packet != "6" {
                                self.emit("protocol_error", None, None, "unexpected Engine.IO packet");
                                break ("Engine.IO protocol error", true);
                            }
                        }
                        Message::Binary(_) if !ready => break ("binary before Engine.IO opening", true),
                        _ => {}
                    }
                }
            }
        };
        self.expired(&mut probes, Instant::now());
        for _ in probes.pending {
            self.stats.observe(Instant::now(), Observation::Canceled);
        }
        // Close only the connection owned by this worker.
        let _ = timeout(Duration::from_millis(500), ws.close(None)).await;
        result
    }
    async fn run(mut self) {
        let mut attempt = 0;
        loop {
            if self.stop.is_cancelled() {
                break;
            }
            self.status("connecting");
            self.emit("connecting", None, None, "");
            let result = tokio::select! {
                _ = self.stop.cancelled() => break,
                result = connection::connect(&self.endpoint, self.settings.connect_timeout) => result,
            };
            let (reason, permanent) = match result {
                Ok((mut ws, phases)) => {
                    self.stats.state.phases = phases;
                    self.stats.connected_at = Some(Instant::now());
                    self.stats.last_message = None;
                    self.stats.last_pong = None;
                    self.stats.state.heartbeat_status = "inactive".into();
                    self.stats.state.heartbeat_expected_ms = None;
                    self.stats.state.heartbeat_timeout_ms = None;
                    self.stats.state.heartbeat_interval_ms = None;
                    self.stats.state.heartbeat_deviation_ms = None;
                    self.emit("connected", None, None, "WebSocket upgrade completed");
                    let result = self.session(&mut ws).await;
                    self.stats.state.last_connection_uptime_s = self
                        .stats
                        .connected_at
                        .take()
                        .map(|t| t.elapsed().as_secs_f64());
                    if !result.1 || result.0 != "shutdown" && result.0 != "probe count reached" {
                        self.stats.state.disconnects += 1;
                        self.emit("disconnect", None, None, result.0);
                    }
                    result
                }
                Err(error) => (error.reason, error.permanent),
            };
            if permanent
                || self.stop.is_cancelled()
                || self.settings.count.is_some_and(|n| self.seq >= n)
            {
                self.stats.state.stop_reason = Some(reason.into());
                self.emit("finished", None, None, reason);
                break;
            }
            self.emit("error", None, None, reason);
            if attempt >= self.settings.reconnect_attempts {
                self.stats.state.stop_reason =
                    Some(format!("reconnection budget exhausted: {reason}"));
                self.emit("finished", None, None, "reconnection budget exhausted");
                break;
            }
            let delay = backoff(&self.settings, attempt, rand::random::<f64>());
            attempt += 1;
            self.status("backoff");
            self.emit("backoff", None, None, "waiting before reconnect");
            tokio::select! { _ = self.stop.cancelled() => break, _ = tokio::time::sleep(delay) => {} }
            self.stats.state.reconnects += 1;
        }
        if self.stats.state.stop_reason.is_none() {
            self.stats.state.stop_reason = Some("shutdown".into());
        }
        self.status("stopped");
    }
}

pub fn spawn(
    endpoint: Endpoint,
    settings: Settings,
    events: mpsc::Sender<Event>,
    reset: watch::Receiver<u64>,
    stop: CancellationToken,
) -> (watch::Receiver<Snapshot>, tokio::task::JoinHandle<()>) {
    let mut stats = Statistics::new(endpoint.label.clone(), settings.window);
    let (snapshots, receiver) = watch::channel(stats.snapshot(Instant::now()));
    let worker = Worker {
        endpoint,
        settings,
        stats,
        events,
        snapshots,
        reset,
        stop,
        seq: 0,
    };
    (receiver, tokio::spawn(worker.run()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correlation_and_late() {
        let mut probes = Probes::new();
        let now = Instant::now();
        let a = probes.insert(1, now);
        let b = probes.insert(2, now);
        assert_eq!(
            probes.pong(&b, now + Duration::from_millis(5)),
            Pong::Timely(2, 5.0)
        );
        assert_eq!(
            probes.expire(now + Duration::from_secs(3), Duration::from_secs(3)),
            [1]
        );
        assert_eq!(probes.pong(&a, now + Duration::from_secs(4)), Pong::Late(1));
        assert_eq!(probes.pong(&a, now), Pong::Unknown);
    }
}
