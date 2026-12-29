use anyhow::Result;
use clap::Parser;
use std::{collections::VecDeque, io::IsTerminal, time::Duration};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use acstats::{
    config::{Cli, Config},
    logging::{Event, Logs},
    monitor, passive,
    ui::{Action, Dashboard, fmt},
};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let stop = CancellationToken::new();
    let signal = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    let debug_address = match (&cli.cdp, &cli.cdp_active_port) {
        (Some(address), None) => Some(address.clone()),
        (None, Some(path)) => Some(passive::address_from_active_port(path)?),
        _ => None,
    };
    if let Some(address) = debug_address {
        start_deadline(cli.duration, &stop);
        let thresholds = acstats::diagnostics::HealthThresholds {
            cpu_percent: cli.health_cpu_percent,
            memory_percent: cli.health_memory_percent,
            loss_percent: cli.health_loss_percent,
            jitter_ms: cli.health_jitter_ms,
        };
        anyhow::ensure!(
            (0.0..=100.0).contains(&thresholds.cpu_percent)
                && (0.0..=100.0).contains(&thresholds.memory_percent)
                && (0.0..=100.0).contains(&thresholds.loss_percent)
                && thresholds.jitter_ms.is_finite()
                && thresholds.jitter_ms > 0.0,
            "invalid health thresholds"
        );
        anyhow::ensure!(
            (Duration::from_secs(3)..=Duration::from_secs(60)).contains(&cli.rtc_interval),
            "RTC interval must be 3–60 seconds"
        );
        anyhow::ensure!(
            (Duration::from_secs(15)..=Duration::from_secs(3600)).contains(&cli.probe_interval),
            "handshake probe interval must be 15 seconds–1 hour"
        );
        anyhow::ensure!(
            (Duration::from_secs(5)..=Duration::from_secs(3600)).contains(&cli.icmp_interval),
            "ICMP interval must be 5 seconds–1 hour"
        );
        let probe_host = cli
            .probe_host
            .as_deref()
            .map(acstats::path_metrics::validate_host)
            .transpose()?;
        let icmp_host = cli
            .icmp_host
            .as_deref()
            .map(acstats::path_metrics::validate_host)
            .transpose()?;
        let options = passive::DiagnosticOptions {
            rtc_dump: cli.rtc_dump.clone(),
            report: cli.diagnostic_report.clone(),
            thresholds,
            webrtc_live: cli.webrtc_live,
            rtc_interval: cli.rtc_interval,
            probe_host,
            probe_port: cli.probe_port,
            probe_interval: cli.probe_interval,
            icmp_host,
            icmp_interval: cli.icmp_interval,
        };
        return passive::run_target_diagnostics(
            &address,
            cli.cdp_target.as_deref(),
            stop,
            cli.tui,
            options,
        )
        .await;
    }
    if cli.cdp_target.is_some()
        || cli.rtc_dump.is_some()
        || cli.diagnostic_report.is_some()
        || cli.webrtc_live
        || cli.probe_host.is_some()
        || cli.icmp_host.is_some()
    {
        anyhow::bail!("--cdp-target requires --cdp or --cdp-active-port");
    }
    let (settings, endpoints) = Config::load(&cli)?;
    let mut logs = Logs::new(
        cli.csv.as_deref(),
        cli.jsonl.as_deref(),
        settings.rotation_bytes,
        settings.rotation_files,
    )?;
    let mut dashboard = if cli.tui {
        if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
            anyhow::bail!("TUI requires an interactive terminal");
        }
        Dashboard::install_panic_hook();
        Some(Dashboard::new()?)
    } else {
        None
    };
    start_deadline(cli.duration, &stop);
    let color = !cli.no_color && std::io::stdout().is_terminal();
    let (sender, mut receiver) = mpsc::channel(2048);
    let (reset, reset_rx) = watch::channel(0_u64);
    let mut snapshots = Vec::new();
    let mut workers = Vec::new();
    for endpoint in endpoints {
        let (snapshot, worker) = monitor::spawn(
            endpoint,
            settings.clone(),
            sender.clone(),
            reset_rx.clone(),
            stop.clone(),
        );
        snapshots.push(snapshot);
        workers.push(worker);
    }
    drop(sender);
    let mut recent = VecDeque::with_capacity(100);
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut frozen = None;
    let mut frozen_events = VecDeque::new();
    let processing: Result<()> = async {
        loop {
            tokio::select! {
                event = receiver.recv() => {
                    let Some(event) = event else { break; };
                    logs.event(&event)?;
                    if dashboard.is_none() {
                        print_event(&event, color, settings.warn_ms, settings.critical_ms);
                    }
                    if event.kind != "ping" && event.kind != "pong" || event.rtt_ms.is_some_and(|r| r >= settings.critical_ms) {
                        if recent.len() == 100 { recent.pop_front(); }
                        recent.push_back(event);
                    }
                }
                _ = tick.tick() => {
                    if let Some(ui) = &mut dashboard {
                        match ui.input(snapshots.len())? {
                            Action::Quit => stop.cancel(),
                            Action::Reset => { reset.send_modify(|n| *n += 1); }
                            Action::None => {}
                        }
                        if !ui.paused || frozen.is_none() {
                            frozen = Some(snapshots.iter().map(|s| s.borrow().clone()).collect::<Vec<_>>());
                            frozen_events.clone_from(&recent);
                        }
                        ui.draw(frozen.as_ref().unwrap(), &frozen_events, &settings)?;
                    }
                    if workers.iter().all(|w| w.is_finished()) && receiver.is_empty() { break; }
                }
            }
        }
        Ok(())
    }.await;
    stop.cancel();
    for worker in workers {
        worker.await?;
    }
    drop(dashboard);
    while let Ok(event) = receiver.try_recv() {
        logs.event(&event)?;
    }
    let final_stats = snapshots
        .iter()
        .map(|s| s.borrow().clone())
        .collect::<Vec<_>>();
    println!(
        "\nFinal statistics\n{}",
        serde_json::to_string_pretty(&final_stats)?
    );
    let report = logs.summary(&final_stats);
    processing?;
    report
}
fn start_deadline(duration: Option<Duration>, stop: &CancellationToken) {
    if let Some(duration) = duration {
        let deadline = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            deadline.cancel();
        });
    }
}
fn print_event(event: &Event, color: bool, warn: f64, critical: f64) {
    if event.kind == "ping" {
        return;
    }
    let line = if let Some(ms) = event.rtt_ms {
        let jitter = event.jitter_ms;
        let average = event.average_ms;
        format!(
            "seq={} RTT={ms:.2}ms jitter={}ms avg={}ms",
            event.seq.unwrap_or(0),
            fmt(jitter),
            fmt(average)
        )
    } else if let Some(code) = event.close_code {
        format!("CLOSE code={code} {}", event.detail)
    } else {
        format!(
            "{} {} {}",
            event.seq.map(|n| format!("seq={n}")).unwrap_or_default(),
            event.kind.to_uppercase(),
            event.detail
        )
    };
    let code = match event.rtt_ms {
        Some(ms) if ms < warn => 32,
        Some(ms) if ms < critical => 33,
        Some(_) => 31,
        None if matches!(event.kind, "timeout" | "disconnect" | "error") => 91,
        None => 35,
    };
    if color {
        println!(
            "[{}] {}  \x1b[{code}m{line}\x1b[0m",
            &event.local[11..23],
            event.endpoint
        );
    } else {
        println!("[{}] {}  {line}", &event.local[11..23], event.endpoint);
    }
}
