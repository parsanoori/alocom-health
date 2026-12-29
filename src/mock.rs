//! Loopback-only test server. After the HTTP handshake, handle raw frames so
//! tungstenite cannot automatically respond to client Ping frames.
use anyhow::{Result, bail};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::handshake::server::{ErrorResponse, Request, Response},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct MockOptions {
    pub latency_ms: u64,
    pub jitter_ms: u64,
    pub spike_every: u64,
    pub spike_ms: u64,
    pub drop_every: u64,
    pub delay_every: u64,
    pub delay_ms: u64,
    pub heartbeat_ms: u64,
    pub disconnect_after: u64,
    pub reject: bool,
    pub malformed: bool,
}
impl Default for MockOptions {
    fn default() -> Self {
        Self {
            latency_ms: 5,
            jitter_ms: 0,
            spike_every: 0,
            spike_ms: 0,
            drop_every: 0,
            delay_every: 0,
            delay_ms: 0,
            heartbeat_ms: 250,
            disconnect_after: 0,
            reject: false,
            malformed: false,
        }
    }
}
fn every(n: u64, factor: u64) -> bool {
    factor != 0 && n.is_multiple_of(factor)
}

async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<(u8, Vec<u8>)> {
    let first = reader.read_u8().await?;
    let second = reader.read_u8().await?;
    let opcode = first & 15;
    if first & 128 == 0 || second & 128 == 0 {
        bail!("expected final masked client frame");
    }
    let length = match second & 127 {
        126 => reader.read_u16().await? as u64,
        127 => reader.read_u64().await?,
        n => n as u64,
    };
    if length > 1024 * 1024 {
        bail!("mock frame too big");
    }
    let mut mask = [0; 4];
    reader.read_exact(&mut mask).await?;
    let mut payload = vec![0; length as usize];
    reader.read_exact(&mut payload).await?;
    for (i, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[i % 4];
    }
    Ok((opcode, payload))
}
async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    opcode: u8,
    bytes: &[u8],
) -> Result<()> {
    writer.write_u8(128 | opcode).await?;
    if bytes.len() <= 125 {
        writer.write_u8(bytes.len() as u8).await?;
    } else {
        writer.write_u8(126).await?;
        writer.write_u16(bytes.len() as u16).await?;
    }
    writer.write_all(bytes).await?;
    writer.flush().await?;
    Ok(())
}
async fn handle(stream: TcpStream, options: MockOptions, stop: CancellationToken) -> Result<()> {
    let reject = options.reject;
    let socket = accept_hdr_async(stream, move |_: &Request, response: Response| {
        if reject {
            let mut error = ErrorResponse::new(Some("mock rejected".into()));
            *error.status_mut() = 401.try_into().unwrap();
            Err(error)
        } else {
            Ok(response)
        }
    })
    .await?;
    let (mut reader, mut writer) = socket.into_inner().into_split();
    let opening = if options.malformed {
        "0malformed".to_owned()
    } else {
        format!(
            r#"0{{"sid":"local-mock","upgrades":[],"pingInterval":{},"pingTimeout":1000}}"#,
            options.heartbeat_ms.max(1)
        )
    };
    write_frame(&mut writer, 1, opening.as_bytes()).await?;
    let (tx, mut rx) = mpsc::channel::<(u8, Vec<u8>)>(128);
    let child_stop = stop.child_token();
    let write_stop = child_stop.clone();
    let writer_task = tokio::spawn(async move {
        let mut heartbeat =
            tokio::time::interval(Duration::from_millis(options.heartbeat_ms.max(1)));
        heartbeat.tick().await;
        loop {
            tokio::select! {
                _ = write_stop.cancelled() => break,
                _ = heartbeat.tick(), if options.heartbeat_ms > 0 => {
                    if write_frame(&mut writer, 1, b"2").await.is_err() { break; }
                }
                frame = rx.recv() => {
                    let Some((opcode, data)) = frame else { break; };
                    if write_frame(&mut writer, opcode, &data).await.is_err() || opcode == 8 { break; }
                }
            }
        }
    });
    let mut count = 0;
    loop {
        let frame = tokio::select! { _ = child_stop.cancelled() => break, frame = read_frame(&mut reader) => frame };
        let Ok((opcode, payload)) = frame else {
            break;
        };
        match opcode {
            9 => {
                count += 1;
                if options.disconnect_after > 0 && count >= options.disconnect_after {
                    break;
                }
                if every(count, options.drop_every) {
                    continue;
                }
                let delay = options.latency_ms
                    + if options.jitter_ms > 0 {
                        rand::random_range(0..=options.jitter_ms)
                    } else {
                        0
                    }
                    + if every(count, options.spike_every) {
                        options.spike_ms
                    } else {
                        0
                    }
                    + if every(count, options.delay_every) {
                        options.delay_ms
                    } else {
                        0
                    };
                let tx = tx.clone();
                let stop = child_stop.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = stop.cancelled() => {}
                        _ = tokio::time::sleep(Duration::from_millis(delay)) => { let _ = tx.send((10, payload)).await; }
                    }
                });
            }
            8 => {
                let _ = tx.send((8, payload)).await;
                break;
            }
            1 if payload.starts_with(b"40") => {
                let _ = tx.send((1, b"40{\"sid\":\"mock\"}".to_vec())).await;
            }
            _ => {}
        }
    }
    child_stop.cancel();
    let _ = writer_task.await;
    Ok(())
}

pub async fn serve(
    listener: TcpListener,
    options: MockOptions,
    stop: CancellationToken,
) -> Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        bail!("mock server must bind to loopback");
    }
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            result = listener.accept(), if tasks.len() < 16 => {
                let (stream, _) = result?;
                let options = options.clone();
                let stop = stop.clone();
                tasks.spawn(async move { let _ = handle(stream, options, stop).await; });
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
    stop.cancel();
    while tasks.join_next().await.is_some() {}
    Ok(())
}
