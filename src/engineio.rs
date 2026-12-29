use serde::Deserialize;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Opening {
    pub sid: String,
    pub upgrades: Vec<String>,
    pub ping_interval: u64,
    pub ping_timeout: u64,
}
impl Opening {
    pub fn parse(packet: &str) -> Option<Self> {
        let open: Self = serde_json::from_str(packet.strip_prefix('0')?).ok()?;
        if open.sid.is_empty()
            || !(1..=3_600_000).contains(&open.ping_interval)
            || !(1..=3_600_000).contains(&open.ping_timeout)
        {
            return None;
        }
        Some(open)
    }
}
pub struct Heartbeat {
    pub open: Opening,
    pub last: Instant,
    pub seen: bool,
}
impl Heartbeat {
    pub fn new(open: Opening, now: Instant) -> Self {
        Self {
            open,
            last: now,
            seen: false,
        }
    }
    pub fn deadline(&self) -> Instant {
        self.last + Duration::from_millis(self.open.ping_interval + self.open.ping_timeout)
    }
    pub fn arrived(&mut self, now: Instant) -> Option<(f64, f64)> {
        let interval = now.duration_since(self.last).as_secs_f64() * 1000.0;
        self.last = now;
        let seen = std::mem::replace(&mut self.seen, true);
        seen.then_some((interval, interval - self.open.ping_interval as f64))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heartbeat_timing() {
        let open = Opening::parse(
            r#"0{"sid":"secret","upgrades":[],"pingInterval":25000,"pingTimeout":5000}"#,
        )
        .unwrap();
        let t = Instant::now();
        let mut hb = Heartbeat::new(open, t);
        assert_eq!(hb.deadline(), t + Duration::from_secs(30));
        assert_eq!(hb.arrived(t + Duration::from_secs(25)), None);
        assert_eq!(
            hb.arrived(t + Duration::from_millis(50100)),
            Some((25100.0, 100.0))
        );
    }
}
