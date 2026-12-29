use clap::Parser;
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use acstats::mock::{MockOptions, serve};

#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "127.0.0.1:9001")]
    listen: SocketAddr,
    #[arg(long, default_value_t = 5)]
    latency_ms: u64,
    #[arg(long, default_value_t = 0)]
    jitter_ms: u64,
    #[arg(long, default_value_t = 0)]
    spike_every: u64,
    #[arg(long, default_value_t = 500)]
    spike_ms: u64,
    #[arg(long, default_value_t = 0)]
    drop_every: u64,
    #[arg(long, default_value_t = 0)]
    delay_every: u64,
    #[arg(long, default_value_t = 1500)]
    delay_ms: u64,
    #[arg(long, default_value_t = 1000)]
    heartbeat_ms: u64,
    #[arg(long, default_value_t = 0)]
    disconnect_after: u64,
    #[arg(long)]
    reject: bool,
    #[arg(long)]
    malformed: bool,
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    anyhow::ensure!(
        args.listen.ip().is_loopback(),
        "mock server requires loopback"
    );
    let listener = TcpListener::bind(args.listen).await?;
    println!("Local mock listening on {}", listener.local_addr()?);
    let stop = CancellationToken::new();
    let signal = stop.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        signal.cancel();
    });
    serve(
        listener,
        MockOptions {
            latency_ms: args.latency_ms,
            jitter_ms: args.jitter_ms,
            spike_every: args.spike_every,
            spike_ms: args.spike_ms,
            drop_every: args.drop_every,
            delay_every: args.delay_every,
            delay_ms: args.delay_ms,
            heartbeat_ms: args.heartbeat_ms,
            disconnect_after: args.disconnect_after,
            reject: args.reject,
            malformed: args.malformed,
        },
        stop,
    )
    .await
}
