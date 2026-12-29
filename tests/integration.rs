use std::time::Duration;
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
};
use tokio_util::sync::CancellationToken;
use acstats::{
    config::{EndpointConfig, Settings},
    mock::{MockOptions, serve},
    monitor::{backoff, spawn},
};

fn settings() -> Settings {
    Settings {
        interval: Duration::from_millis(100),
        timeout: Duration::from_millis(250),
        window: Duration::from_secs(2),
        connect_timeout: Duration::from_secs(1),
        reconnect_initial: Duration::from_millis(50),
        reconnect_max: Duration::from_millis(200),
        reconnect_attempts: 2,
        max_outstanding: 4,
        count: Some(8),
        warn_ms: 100.0,
        critical_ms: 300.0,
        rotation_bytes: 1024,
        rotation_files: 2,
    }
}
async fn run_mock(
    options: MockOptions,
    settings: Settings,
    cancel_after: Option<Duration>,
) -> acstats::statistics::Snapshot {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server_stop = CancellationToken::new();
    let server = tokio::spawn(serve(listener, options, server_stop.clone()));
    let entry: EndpointConfig = toml::from_str(&format!(
        "url = 'ws://127.0.0.1:{port}/socket.io/'\nengine_io = true"
    ))
    .unwrap();
    let endpoint = entry.resolve(false).unwrap();
    let (tx, mut rx) = mpsc::channel(256);
    let (_reset, reset_rx) = watch::channel(0);
    let stop = CancellationToken::new();
    if let Some(delay) = cancel_after {
        let stop = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            stop.cancel();
        });
    }
    let (snapshot, worker) = spawn(endpoint, settings, tx, reset_rx, stop);
    let reader = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap();
    let result = snapshot.borrow().clone();
    reader.await.unwrap();
    server_stop.cancel();
    server.await.unwrap().unwrap();
    result
}

#[tokio::test]
async fn independent_endpoints_and_late_missing_pongs() {
    let (normal, disturbed) = tokio::join!(
        run_mock(MockOptions::default(), settings(), None),
        run_mock(
            MockOptions {
                drop_every: 3,
                delay_every: 2,
                delay_ms: 350,
                ..MockOptions::default()
            },
            settings(),
            None
        )
    );
    assert_eq!(normal.cumulative.pongs, 8);
    assert_eq!(normal.cumulative.timeouts, 0);
    assert!(normal.cumulative.min_ms.unwrap() >= 4.0);
    assert!(normal.heartbeat_interval_ms.is_some());
    assert!(disturbed.cumulative.timeouts >= 4);
    assert!(disturbed.cumulative.late >= 1);
    assert_eq!(disturbed.cumulative.pings, 8);
    assert_eq!(
        disturbed.cumulative.pongs + disturbed.cumulative.timeouts,
        8
    );
}
#[tokio::test]
async fn reconnect_and_shutdown() {
    let mut s = settings();
    s.count = None;
    let result = run_mock(
        MockOptions {
            disconnect_after: 2,
            ..MockOptions::default()
        },
        s,
        Some(Duration::from_secs(2)),
    )
    .await;
    assert!(result.reconnects >= 1);
    assert!(result.disconnects >= 1);
    assert_eq!(result.status, "stopped");
}
#[tokio::test]
async fn reject_and_malformed() {
    let reject = run_mock(
        MockOptions {
            reject: true,
            ..MockOptions::default()
        },
        settings(),
        None,
    )
    .await;
    assert_eq!(reject.reconnects, 0);
    assert_eq!(reject.cumulative.pings, 0);
    let malformed = run_mock(
        MockOptions {
            malformed: true,
            ..MockOptions::default()
        },
        settings(),
        None,
    )
    .await;
    assert_eq!(malformed.reconnects, 0);
    assert_eq!(malformed.cumulative.pings, 0);
}
#[test]
fn bounded_backoff() {
    let s = settings();
    assert_eq!(backoff(&s, 0, 0.0), Duration::from_millis(50));
    assert_eq!(backoff(&s, 1, 0.2), Duration::from_millis(105));
    assert_eq!(backoff(&s, 10, 1.0), s.reconnect_max);
}

#[tokio::test]
async fn missing_heartbeat_disconnects() {
    let mut s = settings();
    s.count = None;
    s.reconnect_attempts = 0;
    let result = run_mock(
        MockOptions {
            heartbeat_ms: 0,
            ..MockOptions::default()
        },
        s,
        None,
    )
    .await;
    assert_eq!(result.heartbeat_status, "missing");
    assert_eq!(result.disconnects, 1);
}

#[tokio::test]
async fn passive_cdp_only_enables_network() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("ws://{}/devtools/page/test", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let server_stop = stop.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let command = ws.next().await.unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(command.to_text().unwrap()).unwrap(),
            serde_json::json!({"id":1,"method":"Network.enable"})
        );
        for value in [
            serde_json::json!({"id":1,"result":{}}),
            serde_json::json!({"method":"Network.webSocketCreated","params":{"requestId":"test","url":"wss://example.invalid/?token=SECRET"}}),
            serde_json::json!({"method":"Network.webSocketFrameReceived","params":{"requestId":"test","timestamp":1.0,"response":{"opcode":1,"payloadData":"2"}}}),
        ] {
            ws.send(Message::Text(value.to_string().into()))
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        server_stop.cancel();
        if let Some(Ok(message)) = ws.next().await {
            assert!(message.is_close());
        }
    });
    tokio::time::timeout(Duration::from_secs(2), acstats::passive::run(&address, stop))
        .await
        .unwrap()
        .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn passive_browser_debugger_attaches_only_selected_page() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!(
        "ws://{}/devtools/browser/test",
        listener.local_addr().unwrap()
    );
    let stop = CancellationToken::new();
    let server_stop = stop.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let command: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(
            command,
            json!({"id":2,"method":"Target.getTargets","params":{"filter":[{"type":"page"}]}})
        );
        ws.send(Message::Text(
            json!({"id":2,"result":{"targetInfos":[
                {"targetId":"unrelated","type":"page","url":"https://example.invalid/private"},
                {"targetId":"webinar","type":"page","url":"https://example.invalid/webinar"}
            ]}})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let command: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(
            command,
            json!({"id":3,"method":"Target.attachToTarget","params":{"targetId":"webinar","flatten":true}})
        );
        ws.send(Message::Text(
            json!({"id":3,"result":{"sessionId":"selected-session"}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let command: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(
            command,
            json!({"id":1,"method":"Network.enable","sessionId":"selected-session"})
        );
        for value in [
            json!({"id":1,"result":{},"sessionId":"selected-session"}),
            json!({"sessionId":"unrelated-session","method":"Network.webSocketFrameReceived","params":{"requestId":"unrelated","response":{"opcode":1,"payloadData":"secret"}}}),
            json!({"sessionId":"selected-session","method":"Network.webSocketFrameReceived","params":{"requestId":"test","timestamp":1.0,"response":{"opcode":1,"payloadData":"2"}}}),
        ] {
            ws.send(Message::Text(value.to_string().into()))
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        server_stop.cancel();
        if let Some(Ok(message)) = ws.next().await {
            assert!(message.is_close());
        }
    });
    tokio::time::timeout(
        Duration::from_secs(2),
        acstats::passive::run_target(&address, Some("https://example.invalid/webinar"), stop),
    )
    .await
    .unwrap()
    .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn live_rtc_reads_only_verified_internal_context() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!(
        "ws://{}/devtools/browser/test",
        listener.local_addr().unwrap()
    );
    let stop = CancellationToken::new();
    let server_stop = stop.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let targets = json!({"targetInfos":[
            {"targetId":"webinar","type":"page","url":"https://example.invalid/webinar"},
            {"targetId":"internal","type":"page","url":"chrome://webrtc-internals/"}
        ]});
        for (id, method, result) in [
            (2, "Target.getTargets", targets.clone()),
            (3, "Target.attachToTarget", json!({"sessionId":"app"})),
            (5, "Target.getTargets", targets),
            (6, "Target.attachToTarget", json!({"sessionId":"internal"})),
            (1, "Network.enable", json!({})),
            (4, "Media.enable", json!({})),
            (7, "Runtime.enable", json!({})),
        ] {
            let cmd: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(cmd["method"], method);
            assert_eq!(cmd["id"], id);
            let mut response = json!({"id":id,"result":result});
            if let Some(session) = cmd["sessionId"].as_str() {
                response["sessionId"] = json!(session);
            }
            ws.send(Message::Text(response.to_string().into()))
                .await
                .unwrap();
        }
        let ctx = |session: &str, origin: &str, unique: &str| json!({"sessionId":session,"method":"Runtime.executionContextCreated","params":{"context":{"id":8,"uniqueId":unique,"origin":origin,"auxData":{"isDefault":true}}}});
        for value in [
            ctx("app", "https://example.invalid", "wrong"),
            ctx("internal", "https://example.invalid", "wrong2"),
            ctx("internal", "chrome://webrtc-internals", "verified"),
        ] {
            ws.send(Message::Text(value.to_string().into()))
                .await
                .unwrap();
        }
        let cmd: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(cmd["method"], "Runtime.evaluate");
        assert_eq!(cmd["sessionId"], "internal");
        assert_eq!(cmd["params"]["uniqueContextId"], "verified");
        assert!(
            !cmd["params"]["expression"]
                .as_str()
                .unwrap()
                .contains("getStats(")
        );
        let timestamp = chrono::Utc::now().timestamp_millis();
        let data = json!({"PeerConnections":{"1":{"url":"selected","stats":{
            "track-timestamp":{"statsType":"inbound-rtp","values":[timestamp-1000,timestamp]},
            "track-kind":{"statsType":"inbound-rtp","values":["audio","audio"]},
            "track-bytesReceived":{"statsType":"inbound-rtp","values":[0,12500]},
            "track-packetsReceived":{"statsType":"inbound-rtp","values":[0,100]},
            "track-packetsLost":{"statsType":"inbound-rtp","values":[0,0]},
            "track-jitter":{"statsType":"inbound-rtp","values":[0.01,0.01]},
            "track-concealedSamples":{"statsType":"inbound-rtp","values":[0,0]},
            "track-totalSamplesReceived":{"statsType":"inbound-rtp","values":[0,48000]}
        }}}});
        ws.send(Message::Text(json!({"id":cmd["id"],"sessionId":"internal","result":{"result":{"type":"object","value":data}}}).to_string().into())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1300)).await;
        server_stop.cancel();
        if let Some(Ok(message)) = ws.next().await {
            assert!(message.is_close());
        }
    });
    let path = std::env::temp_dir().join(format!("acstats-test-{}.jsonl", rand::random::<u64>()));
    let options = acstats::passive::DiagnosticOptions {
        webrtc_live: true,
        report: Some(path.clone()),
        ..Default::default()
    };
    tokio::time::timeout(
        Duration::from_secs(7),
        acstats::passive::run_target_diagnostics(
            &address,
            Some("https://example.invalid/webinar"),
            stop,
            false,
            options,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    server.await.unwrap();
    let contents = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let rows: Vec<Value> = contents
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        rows.iter()
            .any(|row| row["snapshot"]["diagnostics"]["rtc"]["tracks"][0]["bitrate_kbps"] == 100.0)
    );
    assert!(!contents.contains("https://example.invalid/webinar"));
}
