use crate::connection::Phases;
use hdrhistogram::Histogram;
use serde::Serialize;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Default, Debug, Serialize)]
pub struct Summary {
    pub current_ms: Option<f64>,
    pub min_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub average_ms: Option<f64>,
    pub stddev_ms: Option<f64>,
    pub variation_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub p50_ms: Option<f64>,
    pub p90_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub p999_ms: Option<f64>,
    pub pings: u64,
    pub pongs: u64,
    pub timeouts: u64,
    pub late: u64,
    pub unsolicited: u64,
    pub canceled: u64,
    pub timeout_percent: f64,
}

#[derive(Clone, Copy)]
pub enum Observation {
    Ping,
    Pong(f64),
    Timeout,
    Late,
    Unsolicited,
    Canceled,
}

struct Accumulator {
    summary: Summary,
    histogram: Histogram<u64>,
    mean: f64,
    m2: f64,
}
impl Accumulator {
    fn new() -> Self {
        Self {
            summary: Summary::default(),
            histogram: Histogram::new_with_bounds(1, 60_000_000, 3).unwrap(),
            mean: 0.0,
            m2: 0.0,
        }
    }
    fn push(&mut self, event: Observation) {
        let s = &mut self.summary;
        match event {
            Observation::Ping => s.pings += 1,
            Observation::Timeout => s.timeouts += 1,
            Observation::Late => s.late += 1,
            Observation::Unsolicited => s.unsolicited += 1,
            Observation::Canceled => s.canceled += 1,
            Observation::Pong(ms) => {
                s.pongs += 1;
                let delta = ms - self.mean;
                self.mean += delta / s.pongs as f64;
                self.m2 += delta * (ms - self.mean);
                s.min_ms = Some(s.min_ms.map_or(ms, |v| v.min(ms)));
                s.max_ms = Some(s.max_ms.map_or(ms, |v| v.max(ms)));
                if let Some(previous) = s.current_ms {
                    let variation = (ms - previous).abs();
                    s.variation_ms = Some(variation);
                    let jitter = s.jitter_ms.unwrap_or(0.0);
                    s.jitter_ms = Some(jitter + (variation - jitter) / 16.0);
                } else {
                    s.jitter_ms = Some(0.0);
                }
                s.current_ms = Some(ms);
                let _ = self
                    .histogram
                    .record((ms * 1000.0).round().clamp(1.0, 60_000_000.0) as u64);
            }
        }
    }
    fn summary(&self) -> Summary {
        let mut s = self.summary.clone();
        let completed = s.pongs + s.timeouts;
        if completed != 0 {
            s.timeout_percent = 100.0 * s.timeouts as f64 / completed as f64;
        }
        if s.pongs > 0 {
            s.average_ms = Some(self.mean);
            s.stddev_ms = Some((self.m2 / s.pongs as f64).max(0.0).sqrt());
            let percentile = |q| Some(self.histogram.value_at_quantile(q) as f64 / 1000.0);
            s.p50_ms = percentile(0.5);
            s.p90_ms = percentile(0.9);
            s.p95_ms = percentile(0.95);
            s.p99_ms = percentile(0.99);
            s.p999_ms = percentile(0.999);
        }
        s
    }
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Traffic {
    pub incoming_messages: u64,
    pub outgoing_messages: u64,
    pub incoming_bytes: u64,
    pub outgoing_bytes: u64,
}
impl Traffic {
    fn add(&mut self, other: &Self) {
        self.incoming_messages += other.incoming_messages;
        self.outgoing_messages += other.outgoing_messages;
        self.incoming_bytes += other.incoming_bytes;
        self.outgoing_bytes += other.outgoing_bytes;
    }
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct Rates {
    pub rx_messages_s: f64,
    pub tx_messages_s: f64,
    pub rx_bytes_s: f64,
    pub tx_bytes_s: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub label: String,
    pub status: String,
    pub stop_reason: Option<String>,
    pub rolling: Summary,
    pub cumulative: Summary,
    pub rates: Rates,
    pub cumulative_rates: Rates,
    pub rolling_traffic: Traffic,
    pub traffic: Traffic,
    pub elapsed_s: f64,
    pub uptime_s: Option<f64>,
    pub last_connection_uptime_s: Option<f64>,
    pub disconnects: u64,
    pub reconnects: u64,
    pub close_code: Option<u16>,
    pub heartbeat_status: String,
    pub heartbeat_expected_ms: Option<u64>,
    pub heartbeat_timeout_ms: Option<u64>,
    pub heartbeat_interval_ms: Option<f64>,
    pub heartbeat_deviation_ms: Option<f64>,
    pub last_message_age_s: Option<f64>,
    pub last_pong_age_s: Option<f64>,
    pub phases: Phases,
    pub dropped_events: u64,
    #[serde(skip)]
    pub history: Vec<u64>,
    #[serde(skip)]
    pub jitter_history: Vec<u64>,
    #[serde(skip)]
    pub distribution: [u64; 5],
}

pub struct Statistics {
    pub state: Snapshot,
    start: Instant,
    reset_at: Instant,
    pub connected_at: Option<Instant>,
    pub last_message: Option<Instant>,
    pub last_pong: Option<Instant>,
    window: Duration,
    observations: VecDeque<(Instant, Observation)>,
    cumulative: Accumulator,
    buckets: VecDeque<(u64, Traffic)>,
    unmatched: VecDeque<(u64, u64)>,
}
impl Statistics {
    pub fn new(label: String, window: Duration) -> Self {
        let now = Instant::now();
        Self {
            state: Snapshot {
                label,
                status: "waiting".into(),
                stop_reason: None,
                rolling: Summary::default(),
                cumulative: Summary::default(),
                rates: Rates::default(),
                cumulative_rates: Rates::default(),
                rolling_traffic: Traffic::default(),
                traffic: Traffic::default(),
                elapsed_s: 0.0,
                uptime_s: None,
                last_connection_uptime_s: None,
                disconnects: 0,
                reconnects: 0,
                close_code: None,
                heartbeat_status: "inactive".into(),
                heartbeat_expected_ms: None,
                heartbeat_timeout_ms: None,
                heartbeat_interval_ms: None,
                heartbeat_deviation_ms: None,
                last_message_age_s: None,
                last_pong_age_s: None,
                phases: Phases::default(),
                dropped_events: 0,
                history: vec![],
                jitter_history: vec![],
                distribution: [0; 5],
            },
            start: now,
            reset_at: now,
            window,
            connected_at: None,
            last_message: None,
            last_pong: None,
            observations: VecDeque::new(),
            cumulative: Accumulator::new(),
            buckets: VecDeque::new(),
            unmatched: VecDeque::new(),
        }
    }
    pub fn observe(&mut self, now: Instant, event: Observation) {
        self.cumulative.push(event);
        if matches!(event, Observation::Unsolicited) {
            let second = now.saturating_duration_since(self.start).as_secs();
            if let Some((t, count)) = self.unmatched.back_mut()
                && *t == second
            {
                *count += 1;
            } else {
                self.unmatched.push_back((second, 1));
            }
        } else {
            self.observations.push_back((now, event));
        }
        self.expire(now);
    }
    fn expire(&mut self, now: Instant) {
        while self
            .observations
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= self.window)
        {
            self.observations.pop_front();
        }
        let second = now.saturating_duration_since(self.start).as_secs();
        while self
            .unmatched
            .front()
            .is_some_and(|(t, _)| second.saturating_sub(*t) >= self.window.as_secs())
        {
            self.unmatched.pop_front();
        }
        while self
            .buckets
            .front()
            .is_some_and(|(t, _)| second.saturating_sub(*t) >= self.window.as_secs())
        {
            self.buckets.pop_front();
        }
    }
    pub fn traffic(&mut self, now: Instant, incoming: bool, bytes: usize) {
        let data = if incoming {
            Traffic {
                incoming_messages: 1,
                incoming_bytes: bytes as u64,
                ..Traffic::default()
            }
        } else {
            Traffic {
                outgoing_messages: 1,
                outgoing_bytes: bytes as u64,
                ..Traffic::default()
            }
        };
        self.state.traffic.add(&data);
        let second = now.saturating_duration_since(self.start).as_secs();
        if let Some((t, bucket)) = self.buckets.back_mut()
            && *t == second
        {
            bucket.add(&data);
        } else {
            self.buckets.push_back((second, data));
        }
        self.expire(now);
    }
    pub fn snapshot(&mut self, now: Instant) -> Snapshot {
        self.expire(now);
        let mut rolling = Accumulator::new();
        let mut history = Vec::new();
        let mut jitter = Vec::new();
        let mut distribution = [0; 5];
        for (_, obs) in &self.observations {
            rolling.push(*obs);
            if let Observation::Pong(ms) = obs {
                history.push((ms * 100.0) as u64);
                jitter.push((rolling.summary.jitter_ms.unwrap_or(0.0) * 100.0) as u64);
                let bin = if *ms < 10.0 {
                    0
                } else if *ms < 50.0 {
                    1
                } else if *ms < 100.0 {
                    2
                } else if *ms < 300.0 {
                    3
                } else {
                    4
                };
                distribution[bin] += 1;
            }
        }
        let mut traffic = Traffic::default();
        for (_, bucket) in &self.buckets {
            traffic.add(bucket);
        }
        let elapsed = now.saturating_duration_since(self.reset_at).as_secs_f64();
        let rate_seconds = elapsed.min(self.window.as_secs_f64()).max(1.0);
        let s = &mut self.state;
        s.rolling = rolling.summary();
        s.rolling.unsolicited = self.unmatched.iter().map(|(_, count)| count).sum();
        s.cumulative = self.cumulative.summary();
        s.history = history;
        s.jitter_history = jitter;
        s.distribution = distribution;
        s.elapsed_s = now.saturating_duration_since(self.start).as_secs_f64();
        s.uptime_s = self
            .connected_at
            .map(|t| now.saturating_duration_since(t).as_secs_f64());
        s.last_message_age_s = self
            .last_message
            .map(|t| now.saturating_duration_since(t).as_secs_f64());
        s.last_pong_age_s = self
            .last_pong
            .map(|t| now.saturating_duration_since(t).as_secs_f64());
        s.rolling_traffic = traffic.clone();
        let cumulative_seconds = elapsed.max(1.0);
        s.cumulative_rates = Rates {
            rx_messages_s: s.traffic.incoming_messages as f64 / cumulative_seconds,
            tx_messages_s: s.traffic.outgoing_messages as f64 / cumulative_seconds,
            rx_bytes_s: s.traffic.incoming_bytes as f64 / cumulative_seconds,
            tx_bytes_s: s.traffic.outgoing_bytes as f64 / cumulative_seconds,
        };
        s.rates = Rates {
            rx_messages_s: traffic.incoming_messages as f64 / rate_seconds,
            tx_messages_s: traffic.outgoing_messages as f64 / rate_seconds,
            rx_bytes_s: traffic.incoming_bytes as f64 / rate_seconds,
            tx_bytes_s: traffic.outgoing_bytes as f64 / rate_seconds,
        };
        s.clone()
    }
    pub fn live_probe_metrics(&self) -> (Option<f64>, Option<f64>) {
        (
            self.cumulative.summary.jitter_ms,
            (self.cumulative.summary.pongs > 0).then_some(self.cumulative.mean),
        )
    }
    pub fn reset(&mut self, now: Instant) {
        self.observations.clear();
        self.buckets.clear();
        self.unmatched.clear();
        self.cumulative = Accumulator::new();
        self.state.traffic = Traffic::default();
        self.state.disconnects = 0;
        self.state.reconnects = 0;
        self.state.close_code = None;
        self.state.dropped_events = 0;
        self.reset_at = now;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rolling_and_cumulative_metrics() {
        let mut stats = Statistics::new("local".into(), Duration::from_secs(2));
        let t = Instant::now();
        for ms in [10.0, 20.0, 30.0] {
            stats.observe(t, Observation::Ping);
            stats.observe(t, Observation::Pong(ms));
        }
        stats.observe(t, Observation::Timeout);
        let s = stats.snapshot(t);
        assert_eq!(s.rolling.average_ms, Some(20.0));
        assert_eq!(s.rolling.variation_ms, Some(10.0));
        assert_eq!(s.rolling.jitter_ms, Some(1.2109375));
        assert!((s.rolling.p50_ms.unwrap() - 20.0).abs() < 0.03);
        assert!((s.rolling.p99_ms.unwrap() - 30.0).abs() < 0.04);
        assert!((s.rolling.stddev_ms.unwrap() - 8.1649658).abs() < 0.001);
        assert_eq!(s.rolling.timeout_percent, 25.0);
        let s = stats.snapshot(t + Duration::from_secs(2));
        assert_eq!(s.rolling.pongs, 0);
        assert_eq!(s.cumulative.pongs, 3);
    }
}
