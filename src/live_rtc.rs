//! Optional read-only sampling of Chromium's own webrtc-internals page.
//! The expression is bound to a verified unique WebUI execution context,
//! never the application's execution context.
use crate::diagnostics::{RtcDump, parse_dump, rtc_fields};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub fn is_internals(url: &str) -> bool {
    url::Url::parse(url).ok().is_some_and(|u| {
        matches!(u.scheme(), "chrome" | "brave")
            && u.host_str() == Some("webrtc-internals")
            && matches!(u.path(), "" | "/")
            && u.query().is_none()
            && u.fragment().is_none()
    })
}

pub struct LiveRtc {
    session: String,
    context: Option<(u64, String)>,
    expression: String,
    interval: Duration,
    next: Instant,
    pending: Option<(u64, Instant)>,
    sequence: u64,
    pub snapshot: RtcDump,
}
impl LiveRtc {
    pub fn new(session: String, page: &str, interval: Duration) -> Self {
        let page_json = serde_json::to_string(page).expect("serialize string");
        let fields = serde_json::to_string(rtc_fields()).expect("serialize known fields");
        // Only use browser-created data already buffered by the internal diagnostics
        // UI. Do not call getStats, click recording controls, or access unrelated peers.
        let expression = format!(
            r#"(() => {{
              if (!['chrome:', 'brave:'].includes(location.protocol) || location.hostname !== 'webrtc-internals') return null;
              const store = window.peerConnectionDataStore;
              if (!store || typeof store !== 'object') return null;
              const allowed = {fields};
              const output = {{PeerConnections: {{}}}};
              let pcIndex = 0, budget = 512;
              for (const peer of Object.values(store)) {{
                const record = peer?.record_;
                if (!record || record.url !== {page_json} || pcIndex >= 8) continue;
                const stats = {{}};
                for (const [key, item] of Object.entries(record.stats || {{}})) {{
                  if (budget <= 0) break;
                  if (!['inbound-rtp', 'candidate-pair', 'transport'].includes(item?.statsType_)) continue;
                  if (!allowed.some(name => key.endsWith('-' + name))) continue;
                  const points = item.dataPoints_;
                  if (!Array.isArray(points) || !points.length) continue;
                  const tail = points.slice(-61);
                  stats[key] = {{statsType: item.statsType_, values: tail.map(p => p.value),
                    timestamps: tail.map(p => Number(p.time))}};
                  budget--;
                }}
                output.PeerConnections[++pcIndex] = {{url:'selected', stats}};
              }}
              return output;
            }})()"#
        );
        Self {
            session,
            context: None,
            expression,
            interval,
            next: Instant::now(),
            pending: None,
            sequence: 1000,
            snapshot: RtcDump {
                source: "live: awaiting WebUI context".into(),
                ..RtcDump::default()
            },
        }
    }

    pub fn enable(&self) -> Value {
        json!({"id":7,"method":"Runtime.enable","sessionId":self.session})
    }
    /// Consume only events from the explicitly attached diagnostic page.
    pub fn handle(&mut self, value: &Value) -> bool {
        if value["method"] == "Target.detachedFromTarget"
            && value["params"]["sessionId"] == self.session
        {
            self.context = None;
            self.pending = None;
            self.snapshot.source = "live: diagnostic page detached".into();
            return true;
        }
        if value["sessionId"] != self.session {
            return false;
        }
        match value["method"].as_str() {
            Some("Runtime.executionContextCreated") => {
                let c = &value["params"]["context"];
                let valid_origin = c["origin"].as_str().is_some_and(|origin| {
                    is_internals(&format!("{}/", origin.trim_end_matches('/')))
                });
                if c["auxData"]["isDefault"] == true
                    && valid_origin
                    && let (Some(id), Some(unique)) = (c["id"].as_u64(), c["uniqueId"].as_str())
                    && !unique.is_empty()
                {
                    self.context = Some((id, unique.into()));
                    self.next = Instant::now();
                }
            }
            Some("Runtime.executionContextsCleared") => {
                self.context = None;
                self.pending = None;
            }
            Some("Runtime.executionContextDestroyed") => {
                if self.context.as_ref().is_some_and(|(id, unique)| {
                    value["params"]["executionContextId"] == *id
                        || value["params"]["executionContextUniqueId"] == *unique
                }) {
                    self.context = None;
                    self.pending = None;
                }
            }
            _ => {}
        }
        if value["id"] == 7 && value.get("error").is_some() {
            self.snapshot.source = "live: Runtime unavailable".into();
        }
        if self.pending.is_some_and(|(id, _)| value["id"] == id) {
            self.pending = None;
            if value.get("error").is_some() || value["result"].get("exceptionDetails").is_some() {
                self.snapshot.source = "live: diagnostic read unavailable".into();
            } else if let Some(data) = value["result"]["result"]
                .get("value")
                .filter(|v| v.is_object())
            {
                let mut snapshot = parse_dump(data, "selected");
                snapshot.source = if snapshot.tracks.is_empty() {
                    "live: no matching inbound tracks"
                } else {
                    "live WebRTC internals"
                }
                .into();
                self.snapshot = snapshot;
            } else {
                self.snapshot.source = "live: browser data store unavailable".into();
            }
        }
        true
    }
    /// One pending evaluation at a time, and never evaluate without a verified
    /// unique context ID. A navigation invalidates that context even in a race.
    pub fn command(&mut self, now: Instant) -> Option<Value> {
        if let Some((_, sent)) = self.pending {
            if now.duration_since(sent) < self.interval.saturating_mul(2) {
                return None;
            }
            self.pending = None;
            self.snapshot.source = "live: diagnostic query timed out".into();
        }
        let (_, context) = self.context.as_ref()?;
        if now < self.next {
            return None;
        }
        self.next = now + self.interval;
        self.sequence += 1;
        self.pending = Some((self.sequence, now));
        Some(
            json!({"id":self.sequence,"method":"Runtime.evaluate","sessionId":self.session,"params":{
                "expression":self.expression,"uniqueContextId":context,"returnByValue":true,"silent":true,"userGesture":false
            }}),
        )
    }
    pub fn snapshot(&mut self) -> RtcDump {
        self.snapshot.refresh_age();
        self.snapshot.clone()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_verified_context_and_invalidates_on_navigation() {
        let mut live = LiveRtc::new(
            "rtc".into(),
            "https://example.org/room",
            Duration::from_secs(5),
        );
        assert!(live.command(Instant::now()).is_none());
        let context = |origin: &str, session: &str| json!({"sessionId":session,"method":"Runtime.executionContextCreated","params":{"context":{"id":1,"uniqueId":"trusted","origin":origin,"auxData":{"isDefault":true}}}});
        live.handle(&context("https://example.org", "rtc"));
        live.handle(&context("chrome://webrtc-internals", "other"));
        assert!(live.command(Instant::now()).is_none());
        live.handle(&context("chrome://webrtc-internals", "rtc"));
        let cmd = live.command(Instant::now()).unwrap();
        assert_eq!(cmd["params"]["uniqueContextId"], "trusted");
        assert_eq!(cmd["sessionId"], "rtc");
        assert!(
            !cmd["params"]["expression"]
                .as_str()
                .unwrap()
                .contains("getStats(")
        );
        assert!(live.command(Instant::now()).is_none());
        live.handle(&json!({"sessionId":"rtc","method":"Runtime.executionContextsCleared"}));
        assert!(
            live.command(Instant::now() + Duration::from_secs(10))
                .is_none()
        );
    }
}
