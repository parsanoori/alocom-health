use anyhow::{Result, bail};
use clap::Parser;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{HeaderName, HeaderValue, Request},
};
use url::Url;

#[derive(Parser, Debug)]
#[command(version, about = "Conservative RFC 6455 WebSocket RTT monitor")]
pub struct Cli {
    #[arg(long, default_value = "config.toml")]
    pub config: PathBuf,
    #[arg(long)]
    pub tui: bool,
    #[arg(long, value_parser = humantime::parse_duration)]
    pub interval: Option<Duration>,
    #[arg(long, value_parser = humantime::parse_duration)]
    pub timeout: Option<Duration>,
    #[arg(long, value_parser = humantime::parse_duration)]
    pub window: Option<Duration>,
    #[arg(long, value_parser = humantime::parse_duration)]
    pub duration: Option<Duration>,
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub count: Option<u64>,
    #[arg(long)]
    pub transport_only: bool,
    #[arg(long)]
    pub no_color: bool,
    #[arg(long)]
    pub csv: Option<PathBuf>,
    #[arg(long)]
    pub jsonl: Option<PathBuf>,
    /// Explicit loopback CDP page or browser WebSocket URL for passive observation.
    #[arg(long, conflicts_with_all = ["csv", "jsonl", "count"])]
    pub cdp: Option<String>,
    /// Explicit DevToolsActivePort file for a user-enabled Chromium debugger.
    #[arg(long, requires = "cdp_target", conflicts_with_all = ["cdp", "csv", "jsonl", "count"])]
    pub cdp_active_port: Option<PathBuf>,
    /// Exact HTTP(S) page URL to observe when using a browser-level debugger.
    #[arg(long)]
    pub cdp_target: Option<String>,
    /// Optional exported chrome://webrtc-internals JSON dump, refreshed when replaced.
    #[arg(long, requires = "cdp_target")]
    pub rtc_dump: Option<PathBuf>,
    /// Sample browser-owned stats already buffered in an open webrtc-internals tab.
    #[arg(long, requires = "cdp_target", conflicts_with = "rtc_dump")]
    pub webrtc_live: bool,
    #[arg(long, default_value = "5s", value_parser = humantime::parse_duration)]
    pub rtc_interval: Duration,
    /// Optional TCP and verified TLS handshake probes to an explicit host.
    #[arg(long)]
    pub probe_host: Option<String>,
    #[arg(long, default_value_t = 443, value_parser = clap::value_parser!(u16).range(1..))]
    pub probe_port: u16,
    #[arg(long, default_value = "30s", value_parser = humantime::parse_duration)]
    pub probe_interval: Duration,
    /// Optional regular ICMP echo probes to an explicit host.
    #[arg(long)]
    pub icmp_host: Option<String>,
    #[arg(long, default_value = "5s", value_parser = humantime::parse_duration)]
    pub icmp_interval: Duration,
    /// Write timestamped passive diagnostic snapshots as JSONL.
    #[arg(long)]
    pub diagnostic_report: Option<PathBuf>,
    #[arg(long, default_value_t = 85.0)]
    pub health_cpu_percent: f64,
    #[arg(long, default_value_t = 90.0)]
    pub health_memory_percent: f64,
    #[arg(long, default_value_t = 3.0)]
    pub health_loss_percent: f64,
    #[arg(long, default_value_t = 30.0)]
    pub health_jitter_ms: f64,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub interval: String,
    pub timeout: String,
    pub window: String,
    pub connect_timeout: String,
    pub reconnect_initial: String,
    pub reconnect_max: String,
    pub reconnect_attempts: u32,
    pub max_outstanding: usize,
    pub warn_ms: f64,
    pub critical_ms: f64,
    pub rotation_bytes: u64,
    pub rotation_files: usize,
    pub endpoints: Vec<EndpointConfig>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            interval: "1s".into(),
            timeout: "3s".into(),
            window: "60s".into(),
            connect_timeout: "10s".into(),
            reconnect_initial: "5s".into(),
            reconnect_max: "2m".into(),
            reconnect_attempts: 5,
            max_outstanding: 4,
            warn_ms: 100.0,
            critical_ms: 300.0,
            rotation_bytes: 20_000_000,
            rotation_files: 5,
            endpoints: vec![],
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointConfig {
    pub url: String,
    #[serde(default)]
    pub engine_io: bool,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub origin: Option<String>,
    pub namespace: Option<String>,
    pub socket_auth: Option<String>,
}

pub struct Endpoint {
    pub label: String,
    pub host: String,
    pub port: u16,
    pub secure: bool,
    url: SecretString,
    headers: Vec<(HeaderName, SecretString)>,
    pub engine_io: bool,
    pub namespace: Option<String>,
    socket_auth: Option<SecretString>,
}

impl Endpoint {
    pub fn request(&self) -> Result<Request<()>> {
        let mut request = self
            .url
            .expose_secret()
            .into_client_request()
            .map_err(|_| anyhow::anyhow!("invalid WebSocket request"))?;
        for (key, val) in &self.headers {
            request.headers_mut().insert(
                key.clone(),
                HeaderValue::from_str(val.expose_secret())
                    .map_err(|_| anyhow::anyhow!("invalid handshake header value"))?,
            );
        }
        Ok(request)
    }
    pub fn connect_packet(&self) -> Option<String> {
        self.namespace.as_ref().map(|ns| {
            let mut result = "40".to_owned();
            if ns != "/" {
                result.push_str(ns);
                result.push(',');
            }
            if let Some(auth) = &self.socket_auth {
                result.push_str(auth.expose_secret());
            }
            result
        })
    }
}

#[derive(Clone)]
pub struct Settings {
    pub interval: Duration,
    pub timeout: Duration,
    pub window: Duration,
    pub connect_timeout: Duration,
    pub reconnect_initial: Duration,
    pub reconnect_max: Duration,
    pub reconnect_attempts: u32,
    pub max_outstanding: usize,
    pub count: Option<u64>,
    pub warn_ms: f64,
    pub critical_ms: f64,
    pub rotation_bytes: u64,
    pub rotation_files: usize,
}

fn duration(s: &str) -> Result<Duration> {
    humantime::parse_duration(s).map_err(|_| anyhow::anyhow!("invalid configuration duration"))
}

/// Resolve an entire value from an environment variable or a hidden terminal prompt.
fn secret(value: &str) -> Result<SecretString> {
    let Some(key) = value.strip_prefix("${").and_then(|s| s.strip_suffix('}')) else {
        bail!("sensitive values must use an environment reference or hidden prompt");
    };
    if let Some(label) = key.strip_prefix("PROMPT:") {
        if !label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-".contains(c))
            || label.is_empty()
        {
            bail!("invalid prompt label");
        }
        return Ok(rpassword::prompt_password(format!("{label}: "))
            .map_err(|_| anyhow::anyhow!("hidden input unavailable"))?
            .into());
    }
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("invalid environment variable reference");
    }
    std::env::var(key)
        .map(Into::into)
        .map_err(|_| anyhow::anyhow!("required environment variable is unavailable"))
}

impl EndpointConfig {
    pub fn resolve(self, transport_only: bool) -> Result<Endpoint> {
        let mut url =
            Url::parse(&self.url).map_err(|_| anyhow::anyhow!("invalid base WebSocket URL"))?;
        let secure = match url.scheme() {
            "wss" => true,
            "ws" => false,
            _ => bail!("expected ws or wss URL"),
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!("base URL must omit credentials, query and fragment");
        }
        let host = url
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("missing WebSocket host"))?
            .trim_matches(['[', ']'])
            .to_owned();
        if !secure
            && !host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
            && host != "localhost"
        {
            bail!("plaintext WebSockets are restricted to loopback for local testing");
        }
        let port = url
            .port_or_known_default()
            .ok_or_else(|| anyhow::anyhow!("missing port"))?;
        let mut query = self.query;
        if self.engine_io {
            query.insert("EIO".into(), "4".into());
            query.insert("transport".into(), "websocket".into());
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                if (key == "EIO" && value == "4") || (key == "transport" && value == "websocket") {
                    pairs.append_pair(&key, &value);
                } else {
                    pairs.append_pair(&key, secret(&value)?.expose_secret());
                }
            }
        }
        let mut headers = Vec::new();
        for (key, value) in self.headers {
            let name = HeaderName::from_bytes(key.as_bytes())
                .map_err(|_| anyhow::anyhow!("invalid custom header name"))?;
            if matches!(
                name.as_str(),
                "host" | "connection" | "upgrade" | "content-length" | "transfer-encoding"
            ) || name.as_str().starts_with("sec-websocket-")
            {
                bail!("reserved WebSocket handshake header");
            }
            headers.push((name, secret(&value)?));
        }
        if let Some(origin) = self.origin {
            let parsed = Url::parse(&origin).map_err(|_| anyhow::anyhow!("invalid Origin"))?;
            if !matches!(parsed.scheme(), "http" | "https")
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
                || parsed.path() != "/"
            {
                bail!("Origin must be a bare HTTP(S) origin");
            }
            headers.push((
                HeaderName::from_static("origin"),
                parsed.origin().ascii_serialization().into(),
            ));
        }
        let namespace = if transport_only { None } else { self.namespace };
        if let Some(ns) = &namespace
            && (!self.engine_io
                || !ns.starts_with('/')
                || ns.contains(',')
                || ns.chars().any(char::is_control))
        {
            bail!("invalid Socket.IO namespace");
        }
        let socket_auth = if namespace.is_some() {
            self.socket_auth.as_deref().map(secret).transpose()?
        } else {
            None
        };
        if let Some(auth) = &socket_auth
            && !serde_json::from_str::<serde_json::Value>(auth.expose_secret())
                .is_ok_and(|v| v.is_object())
        {
            bail!("Socket.IO auth must be a JSON object");
        }
        let endpoint = Endpoint {
            label: host.clone(),
            host,
            port,
            secure,
            url: url.to_string().into(),
            headers,
            engine_io: self.engine_io,
            namespace,
            socket_auth,
        };
        endpoint.request()?;
        Ok(endpoint)
    }
}

impl Config {
    pub fn load(cli: &Cli) -> Result<(Settings, Vec<Endpoint>)> {
        let raw = std::fs::read_to_string(&cli.config)
            .map_err(|_| anyhow::anyhow!("cannot read configuration file"))?;
        let config: Self = toml::from_str(&raw).map_err(|_| {
            anyhow::anyhow!("invalid TOML configuration (details suppressed for credential safety)")
        })?;
        let settings = Settings {
            interval: cli.interval.unwrap_or(duration(&config.interval)?),
            timeout: cli.timeout.unwrap_or(duration(&config.timeout)?),
            window: cli.window.unwrap_or(duration(&config.window)?),
            connect_timeout: duration(&config.connect_timeout)?,
            reconnect_initial: duration(&config.reconnect_initial)?,
            reconnect_max: duration(&config.reconnect_max)?,
            reconnect_attempts: config.reconnect_attempts,
            max_outstanding: config.max_outstanding,
            count: cli.count,
            warn_ms: config.warn_ms,
            critical_ms: config.critical_ms,
            rotation_bytes: config.rotation_bytes,
            rotation_files: config.rotation_files,
        };
        if !(Duration::from_millis(250)..=Duration::from_secs(3600)).contains(&settings.interval)
            || !(Duration::from_millis(250)..=Duration::from_secs(60)).contains(&settings.timeout)
            || !(Duration::from_secs(1)..=Duration::from_secs(3600)).contains(&settings.window)
            || !(Duration::from_secs(1)..=Duration::from_secs(60))
                .contains(&settings.connect_timeout)
            || settings.reconnect_initial < Duration::from_secs(2)
            || settings.reconnect_max < settings.reconnect_initial
            || settings.reconnect_max > Duration::from_secs(3600)
            || settings.reconnect_attempts > 20
            || !(1..=16).contains(&settings.max_outstanding)
            || !settings.warn_ms.is_finite()
            || !settings.critical_ms.is_finite()
            || settings.warn_ms <= 0.0
            || settings.critical_ms <= settings.warn_ms
            || settings.rotation_bytes < 1024
            || !(1..=100).contains(&settings.rotation_files)
        {
            bail!("configuration outside safe bounds; see README");
        }
        if !(1..=4).contains(&config.endpoints.len()) {
            bail!("configure between one and four endpoints");
        }
        let mut endpoints = Vec::new();
        for (index, entry) in config.endpoints.into_iter().enumerate() {
            let mut endpoint = entry.resolve(cli.transport_only)?;
            endpoint.label = format!("{} #{}", endpoint.host, index + 1);
            endpoints.push(endpoint);
        }
        Ok((settings, endpoints))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_are_rejected_without_echo() {
        let entry: EndpointConfig =
            toml::from_str("url = 'wss://example.org/?token=SUPERSECRET'").unwrap();
        let error = entry.resolve(false).err().unwrap().to_string();
        assert!(!error.contains("SUPERSECRET"));
    }
    #[test]
    fn config_and_namespace() {
        let entry: EndpointConfig = toml::from_str(
            "url = 'ws://127.0.0.1:9000/socket.io/'\nengine_io = true\nnamespace = '/test'",
        )
        .unwrap();
        let endpoint = entry.resolve(false).unwrap();
        assert_eq!(endpoint.connect_packet().as_deref(), Some("40/test,"));
        assert!(
            endpoint
                .request()
                .unwrap()
                .uri()
                .query()
                .unwrap()
                .contains("EIO=4")
        );
    }
}
