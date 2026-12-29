//! Optional low-rate path probes, independent of the selected application's sockets.
use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::watch,
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, client::Resumption, pki_types::ServerName},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default, Debug, Serialize)]
pub struct Latency {
    pub latest_ms: Option<f64>,
    pub min_ms: Option<f64>,
    pub avg_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub samples: u64,
    pub failures: u64,
    pub updated_utc: Option<String>,
    pub history: VecDeque<u64>,
}
impl Latency {
    pub fn record(&mut self, ms: Option<f64>) {
        self.latest_ms = ms;
        self.updated_utc = Some(chrono::Utc::now().to_rfc3339());
        if let Some(ms) = ms {
            self.samples += 1;
            self.min_ms = Some(self.min_ms.map_or(ms, |v| v.min(ms)));
            self.max_ms = Some(self.max_ms.map_or(ms, |v| v.max(ms)));
            let old = self.avg_ms.unwrap_or(ms);
            self.avg_ms = Some(old + (ms - old) / self.samples as f64);
            if self.history.len() == 120 {
                self.history.pop_front();
            }
            self.history.push_back((ms * 100.0) as u64);
        } else {
            self.failures += 1;
        }
    }
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Handshake {
    pub target: Option<String>,
    pub status: String,
    pub dns: Latency,
    pub tls: Latency,
    pub tcp: Latency,
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct Icmp {
    pub target: Option<String>,
    pub status: String,
    pub rtt: Latency,
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct BrowserTiming {
    pub host: Option<String>,
    pub tls: Latency,
    pub tcp: Latency,
    pub reused_connections: u64,
    pub quic_connections: u64,
}
#[derive(Default)]
pub struct BrowserTimingObserver {
    state: BrowserTiming,
    seen: HashSet<u64>,
}
impl BrowserTimingObserver {
    pub fn process(&mut self, method: &str, p: &Value) {
        if method != "Network.responseReceived" {
            return;
        }
        let response = &p["response"];
        if response["connectionReused"] == true {
            self.state.reused_connections += 1;
            return;
        }
        // Do not infer TCP from QUIC, cached, or service-worker responses.
        if response["fromDiskCache"] == true
            || response["fromServiceWorker"] == true
            || response["fromPrefetchCache"] == true
        {
            return;
        }
        let protocol = response["protocol"].as_str().unwrap_or("");
        if protocol.starts_with("h3") || protocol.starts_with("quic") {
            self.state.quic_connections += 1;
            return;
        }
        if !matches!(protocol, "h2" | "http/1.1" | "http/1.0") {
            return;
        }
        let timing = &response["timing"];
        let n = |name: &str| timing[name].as_f64().filter(|x| x.is_finite() && *x >= 0.0);
        let (Some(start), Some(end)) = (n("connectStart"), n("connectEnd")) else {
            return;
        };
        if end <= start {
            return;
        }
        if let Some(id) = response["connectionId"].as_u64().filter(|v| *v != 0) {
            if self.seen.contains(&id) {
                return;
            }
            if self.seen.len() >= 4096 {
                self.seen.clear();
            }
            self.seen.insert(id);
        }
        let host = response["url"]
            .as_str()
            .and_then(|v| url::Url::parse(v).ok())
            .and_then(|u| u.host_str().map(str::to_owned));
        if self.state.host != host {
            self.state.tcp = Latency::default();
            self.state.tls = Latency::default();
        }
        self.state.host = host;
        let tls = n("sslStart")
            .zip(n("sslEnd"))
            .filter(|(s, e)| *s >= start && *e >= *s && *e <= end);
        if let Some((s, e)) = tls {
            self.state.tls.record(Some(e - s));
            self.state.tcp.record(Some(s - start));
        } else if response["url"]
            .as_str()
            .is_some_and(|v| v.starts_with("http://"))
        {
            self.state.tcp.record(Some(end - start));
        }
    }
    pub fn snapshot(&self) -> BrowserTiming {
        self.state.clone()
    }
}

pub fn validate_host(raw: &str) -> Result<String> {
    if raw.is_empty()
        || raw.len() > 253
        || raw.starts_with('-')
        || raw
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || ".-:[]".contains(c)))
    {
        bail!("probe host must be a bare DNS name or IP address");
    }
    let host = raw.trim_matches(['[', ']']);
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(host.into());
    }
    if !host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }) {
        bail!("invalid probe hostname");
    }
    Ok(host.into())
}
pub async fn handshake_worker(
    host: String,
    port: u16,
    period: Duration,
    stop: CancellationToken,
    tx: watch::Sender<Handshake>,
) {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let Ok(builder) = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions() else {
        return;
    };
    let mut config = builder.with_root_certificates(roots).with_no_client_auth();
    config.resumption = Resumption::disabled();
    let connector = TlsConnector::from(Arc::new(config));
    let Ok(server_name) = ServerName::try_from(host.clone()) else {
        return;
    };
    let mut state = Handshake {
        target: Some(format!("{host}:{port}")),
        status: "waiting".into(),
        ..Handshake::default()
    };
    tx.send_replace(state.clone());
    let mut tick = interval(period);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {_ = stop.cancelled()=>break,_ = tick.tick()=>{}}
        tokio::select! {
            _=stop.cancelled()=>break,
            _=handshake_attempt(&host,port,&connector,server_name.clone(),&mut state)=>{}
        }
        tx.send_replace(state.clone());
    }
}
async fn handshake_attempt(
    host: &str,
    port: u16,
    connector: &TlsConnector,
    name: ServerName<'static>,
    state: &mut Handshake,
) {
    let limit = Duration::from_secs(4);
    let start = Instant::now();
    let dns = timeout(limit, tokio::net::lookup_host((host, port))).await;
    let Ok(Ok(addresses)) = dns else {
        state.dns.record(None);
        state.status = "DNS failed or timed out".into();
        state.tcp.latest_ms = None;
        state.tls.latest_ms = None;
        return;
    };
    let addresses = addresses.collect::<Vec<_>>();
    state
        .dns
        .record(Some(crate::connection::millis(start.elapsed())));
    let start = Instant::now();
    let Ok(Ok(tcp)) = timeout(limit, TcpStream::connect(addresses.as_slice())).await else {
        state.tcp.record(None);
        state.tls.latest_ms = None;
        state.status = "TCP failed or timed out".into();
        return;
    };
    state
        .tcp
        .record(Some(crate::connection::millis(start.elapsed())));
    let start = Instant::now();
    if timeout(limit, connector.connect(name, tcp))
        .await
        .is_ok_and(|r| r.is_ok())
    {
        state
            .tls
            .record(Some(crate::connection::millis(start.elapsed())));
        state.status = "certificate verified; no application data".into();
    } else {
        state.tls.record(None);
        state.status = "TLS failed or timed out".into();
    }
}
pub async fn icmp_worker(
    host: String,
    period: Duration,
    stop: CancellationToken,
    tx: watch::Sender<Icmp>,
) {
    let mut state = Icmp {
        target: Some(host.clone()),
        status: "waiting".into(),
        ..Icmp::default()
    };
    tx.send_replace(state.clone());
    let mut tick = interval(period);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {_ = stop.cancelled()=>break,_ = tick.tick()=>{}}
        tokio::select! {
            _=stop.cancelled()=>break,
            result=ping_once(&host)=>{
                match result{Ok(ms)=>{state.rtt.record(Some(ms));state.status="echo reply".into();},Err(reason)=>{state.rtt.record(None);state.status=reason.into();}}
            }
        }
        tx.send_replace(state.clone());
    }
}
async fn ping_once(host: &str) -> std::result::Result<f64, &'static str> {
    if !cfg!(target_os = "macos") {
        return Err("ICMP unavailable on this platform");
    }
    let program = if host.parse::<std::net::Ipv6Addr>().is_ok() {
        "/sbin/ping6"
    } else {
        "/sbin/ping"
    };
    let output = timeout(
        Duration::from_secs(4),
        tokio::process::Command::new(program)
            .args(["-n", "-c", "1", "-W", "1000", host])
            .env("LC_ALL", "C")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "ICMP deadline")?
    .map_err(|_| "ICMP unavailable")?;
    if let Some(ms) = parse_ping(&String::from_utf8_lossy(&output.stdout)) {
        Ok(ms)
    } else if output.status.code() == Some(2) {
        Err("no ICMP reply")
    } else {
        Err("ICMP unavailable or no reply")
    }
}
fn parse_ping(text: &str) -> Option<f64> {
    text.lines().find_map(|line| {
        let value = line.split_once("time=")?.1.split_whitespace().next()?;
        value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ping_parse_and_host_validation() {
        assert_eq!(
            parse_ping("64 bytes from 127.0.0.1: icmp_seq=0 ttl=64 time=0.315 ms"),
            Some(0.315)
        );
        assert!(validate_host("-c").is_err());
        assert!(validate_host("https://example.org/private").is_err());
        assert_eq!(validate_host("[::1]").unwrap(), "::1");
    }
    #[test]
    fn browser_tls_tcp_separate_and_skip_reused() {
        let mut obs = BrowserTimingObserver::default();
        let mut p = serde_json::json!({"response":{"url":"https://example.org/?token=secret","protocol":"h2","connectionId":3,"connectionReused":false,"timing":{"connectStart":5,"connectEnd":50,"sslStart":20,"sslEnd":50}}});
        obs.process("Network.responseReceived", &p);
        let s = obs.snapshot();
        assert_eq!(s.tls.latest_ms, Some(30.0));
        assert_eq!(s.tcp.latest_ms, Some(15.0));
        obs.process("Network.responseReceived", &p);
        assert_eq!(obs.snapshot().tls.samples, 1);
        p["response"]["protocol"] = serde_json::json!("h3");
        p["response"]["connectionId"] = serde_json::json!(4);
        obs.process("Network.responseReceived", &p);
        assert_eq!(obs.snapshot().tls.samples, 1);
        assert!(
            !serde_json::to_string(&obs.snapshot())
                .unwrap()
                .contains("secret")
        );
    }
}
