use crate::config::Endpoint;
use serde::Serialize;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Error, protocol::WebSocketConfig},
};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type Socket = WebSocketStream<Box<dyn Io>>;

#[derive(Clone, Default, Debug, Serialize)]
pub struct Phases {
    pub dns_ms: Option<f64>,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub upgrade_ms: Option<f64>,
}
pub fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[derive(Debug)]
pub struct Failure {
    pub reason: &'static str,
    pub permanent: bool,
}
fn failure(reason: &'static str) -> Failure {
    Failure {
        reason,
        permanent: false,
    }
}

pub async fn connect(endpoint: &Endpoint, limit: Duration) -> Result<(Socket, Phases), Failure> {
    let mut phases = Phases::default();
    let start = Instant::now();
    let addresses = timeout(
        limit,
        tokio::net::lookup_host((endpoint.host.as_str(), endpoint.port)),
    )
    .await
    .map_err(|_| failure("DNS timeout"))?
    .map_err(|_| failure("DNS failure"))?
    .collect::<Vec<_>>();
    phases.dns_ms = Some(millis(start.elapsed()));
    let start = Instant::now();
    let tcp = timeout(limit, TcpStream::connect(addresses.as_slice()))
        .await
        .map_err(|_| failure("TCP timeout"))?
        .map_err(|_| failure("TCP failure"))?;
    phases.tcp_ms = Some(millis(start.elapsed()));
    tcp.set_nodelay(true)
        .map_err(|_| failure("TCP setup failure"))?;
    let stream: Box<dyn Io> = if endpoint.secure {
        let start = Instant::now();
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| Failure {
            reason: "TLS configuration failed",
            permanent: true,
        })?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let server_name = ServerName::try_from(endpoint.host.clone()).map_err(|_| Failure {
            reason: "invalid TLS server name",
            permanent: true,
        })?;
        let tls = timeout(
            limit,
            TlsConnector::from(Arc::new(config)).connect(server_name, tcp),
        )
        .await
        .map_err(|_| failure("TLS timeout"))?
        .map_err(|_| Failure {
            reason: "TLS handshake or certificate verification failed",
            permanent: true,
        })?;
        phases.tls_ms = Some(millis(start.elapsed()));
        Box::new(tls)
    } else {
        Box::new(tcp)
    };
    let start = Instant::now();
    let request = endpoint.request().map_err(|_| Failure {
        reason: "invalid handshake request",
        permanent: true,
    })?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(4 * 1024 * 1024))
        .max_frame_size(Some(4 * 1024 * 1024));
    let (ws, _) = timeout(
        limit,
        client_async_with_config(request, stream, Some(config)),
    )
    .await
    .map_err(|_| failure("WebSocket upgrade timeout"))?
    .map_err(|error| match error {
        Error::Http(response) if response.status().is_client_error() => Failure {
            reason: match response.status().as_u16() {
                400 => "WebSocket upgrade rejected (HTTP 400)",
                401 => "WebSocket upgrade rejected (HTTP 401)",
                403 => "WebSocket upgrade rejected (HTTP 403)",
                404 => "WebSocket upgrade rejected (HTTP 404)",
                429 => "WebSocket upgrade rejected (HTTP 429)",
                _ => "WebSocket upgrade rejected (HTTP 4xx)",
            },
            permanent: true,
        },
        _ => failure("WebSocket upgrade failed"),
    })?;
    phases.upgrade_ms = Some(millis(start.elapsed()));
    Ok((ws, phases))
}
