use crate::{
    config::Settings,
    diagnostics::{PlaybackHealth, playback_health, track_health},
    logging::Event,
    passive::PassiveSnapshot,
    path_metrics::Latency,
    statistics::Snapshot,
};
use anyhow::Result;
use crossterm::{
    event::{self, Event as TerminalEvent, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Sparkline, SparklineBar, Wrap},
};
use std::{
    collections::VecDeque,
    io::{self, Stdout},
    time::Duration,
};

pub struct Dashboard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    pub paused: bool,
    graphs: bool,
    logs: bool,
    help: bool,
    selected: usize,
    diagnostics_view: bool,
}
pub enum Action {
    None,
    Quit,
    Reset,
}
fn restore() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
}
impl Dashboard {
    pub fn new() -> Result<Self> {
        terminal::enable_raw_mode()?;
        if let Err(error) = execute!(io::stdout(), EnterAlternateScreen) {
            restore();
            return Err(error.into());
        }
        let terminal = Terminal::new(CrosstermBackend::new(io::stdout()));
        match terminal {
            Ok(terminal) => Ok(Self {
                terminal,
                paused: false,
                graphs: true,
                logs: true,
                help: false,
                selected: 0,
                diagnostics_view: false,
            }),
            Err(error) => {
                restore();
                Err(error.into())
            }
        }
    }
    pub fn install_panic_hook() {
        let old = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            old(info);
        }));
    }
    pub fn input(&mut self, count: usize) -> Result<Action> {
        while event::poll(Duration::ZERO)? {
            match event::read()? {
                TerminalEvent::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Char('q') => return Ok(Action::Quit),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(Action::Quit);
                    }
                    KeyCode::Char('p') => self.paused = !self.paused,
                    KeyCode::Char('r') => return Ok(Action::Reset),
                    KeyCode::Tab => self.selected = (self.selected + 1) % count.max(1),
                    KeyCode::Char('1') => self.selected = 0,
                    KeyCode::Char('2') if count > 1 => self.selected = 1,
                    KeyCode::Char('g') => self.graphs = !self.graphs,
                    KeyCode::Char('l') => self.logs = !self.logs,
                    KeyCode::Char('h') => self.help = !self.help,
                    KeyCode::Char('m') => self.diagnostics_view = !self.diagnostics_view,
                    _ => {}
                },
                TerminalEvent::Resize(_, _) => {
                    self.terminal.clear()?;
                }
                _ => {}
            }
        }
        Ok(Action::None)
    }
    pub fn draw(
        &mut self,
        snapshots: &[Snapshot],
        events: &VecDeque<Event>,
        settings: &Settings,
    ) -> Result<()> {
        let selected = self.selected;
        let graphs = self.graphs;
        let logs = self.logs;
        let help = self.help;
        let paused = self.paused;
        self.terminal.draw(|f| {
            let log_height = if logs && f.area().height >= 30 {
                6
            } else if logs {
                3
            } else {
                0
            };
            let chunks = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(0),
                Constraint::Length(log_height),
                Constraint::Length(1),
            ])
            .split(f.area());
            let header = vec![
                Line::from(vec![
                    Span::styled(
                        " ACSTATS ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("   WEBSOCKET TRANSPORT MONITOR"),
                ]),
                Line::from(format!(
                    " {} endpoints   interval {}   window {}   {}",
                    snapshots.len(),
                    humantime::format_duration(settings.interval),
                    humantime::format_duration(settings.window),
                    if paused { "PAUSED" } else { "LIVE" }
                )),
            ];
            f.render_widget(
                Paragraph::new(header).style(Style::default().fg(Color::Cyan)),
                chunks[0],
            );
            let direction = if f.area().width >= 55 * snapshots.len() as u16 {
                Direction::Horizontal
            } else {
                Direction::Vertical
            };
            let panels = Layout::default()
                .direction(direction)
                .constraints(vec![
                    Constraint::Ratio(1, snapshots.len().max(1) as u32);
                    snapshots.len()
                ])
                .split(chunks[1]);
            for (index, s) in snapshots.iter().enumerate() {
                panel(f, panels[index], s, settings, index == selected, graphs);
            }
            if log_height > 0 {
                let lines = events
                    .iter()
                    .rev()
                    .take(log_height.saturating_sub(2) as usize)
                    .map(|e| {
                        let color = if matches!(e.kind, "timeout" | "disconnect" | "error") {
                            Color::LightRed
                        } else {
                            Color::Magenta
                        };
                        let detail = if let Some(ms) = e.rtt_ms {
                            format!("{ms:.2} ms")
                        } else {
                            e.detail.into()
                        };
                        Line::styled(
                            format!(
                                " {} {}  {} {}",
                                &e.local[11..23],
                                e.endpoint,
                                e.kind,
                                detail
                            ),
                            Style::default().fg(color),
                        )
                    })
                    .collect::<Vec<_>>();
                f.render_widget(
                    Paragraph::new(lines).block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(" Recent events "),
                    ),
                    chunks[2],
                );
            }
            let footer = if help {
                "q/Ctrl+C quit · p freeze · r reset · Tab/1/2 select · g/l toggle · h help"
            } else {
                " q Quit   p Pause   r Reset   Tab Select   g Graphs   l Logs   h Help"
            };
            f.render_widget(
                Paragraph::new(footer)
                    .style(Style::default().fg(Color::Cyan))
                    .wrap(Wrap { trim: true }),
                chunks[3],
            );
        })?;
        Ok(())
    }
    pub fn draw_passive(&mut self, snapshot: &PassiveSnapshot) -> Result<()> {
        let tracks = ordered_tracks(snapshot);
        self.selected = self.selected.min(tracks.len().saturating_sub(1));
        let selected = self.selected;
        let details = self.diagnostics_view;
        let graphs = self.graphs;
        let logs = self.logs;
        let paused = self.paused;
        let help = self.help;
        self.terminal.draw(|f| {
            let size=f.area();
            let log_height=if logs&&size.height>=34 {4}else{0};
            let support_height=if size.height>=36{7}else if size.height>=26{5}else{4};
            let path_height=if size.height>=32{6}else{5};
            let rows=Layout::vertical([Constraint::Length(2),Constraint::Min(0),Constraint::Length(path_height),Constraint::Length(support_height),Constraint::Length(log_height),Constraint::Length(1)]).split(size);
            let d=&snapshot.diagnostics;
            let health=if d.media.players.iter().any(|p|p.buffering==Some(true)){PlaybackHealth::Poor}else{playback_health(&d.rtc,&d.thresholds)};
            let title=Line::from(vec![Span::styled(" ACSTATS ",Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)),Span::styled("  MEDIA HEALTH ",Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),Span::styled(format!(" ● {} ",health.label()),Style::default().fg(health_color(health)).add_modifier(Modifier::BOLD)),Span::raw(" estimated playback status")]);
            let status=Line::from(format!(" {}  •  {:.0}s  •  RTC source: {}  •  age {}s",if paused{"PAUSED"}else{"LIVE"},snapshot.elapsed_s,if d.rtc.source.is_empty(){"unavailable"}else{&d.rtc.source},fmt(d.rtc.age_s)));
            f.render_widget(Paragraph::new(vec![title,status]),rows[0]);
            media_panel(f,rows[1],snapshot,&tracks,selected,details,graphs);
            path_panel(f,rows[2],snapshot,details);
            support_panel(f,rows[3],snapshot);
            if log_height>0 {
                let lines=snapshot.events.iter().rev().take(log_height.saturating_sub(2) as usize).map(|event|Line::styled(event,Style::default().fg(if event.contains("WARNING:"){Color::LightRed}else{Color::Magenta}))).collect::<Vec<_>>();
                f.render_widget(Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" Recent events ")),rows[4]);
            }
            let footer=if help{"q/Ctrl+C detach · p freeze · r reset socket stats · Tab track · m expand intervals · g/l toggle"}else{" q Quit   p Pause   r Reset   Tab Track   m Details   g Graphs   l Logs   h Help"};
            f.render_widget(Paragraph::new(footer).style(Style::default().fg(Color::Cyan)).wrap(Wrap{trim:true}),rows[5]);
        })?;
        Ok(())
    }
}
impl Drop for Dashboard {
    fn drop(&mut self) {
        restore();
    }
}
fn latency_color(ms: f64, settings: &Settings) -> Color {
    if ms < settings.warn_ms {
        Color::Green
    } else if ms < settings.critical_ms {
        Color::Yellow
    } else {
        Color::LightRed
    }
}

fn panel(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    s: &Snapshot,
    settings: &Settings,
    selected: bool,
    graphs: bool,
) {
    let status_color = if s.status == "connected" {
        Color::Green
    } else if s.status == "stopped" {
        Color::LightRed
    } else {
        Color::Magenta
    };
    let title = Line::from(vec![
        Span::raw(format!(" {} ", s.label)),
        Span::styled(
            format!("● {} ", s.status),
            Style::default().fg(status_color),
        ),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(if selected {
            Color::Cyan
        } else {
            Color::DarkGray
        }));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let r = &s.rolling;
    let c = &s.cumulative;
    let current = r.current_ms.or(c.current_ms);
    let color = current.map_or(Color::Cyan, |v| latency_color(v, settings));
    let heartbeat_color = match s.heartbeat_status.as_str() {
        "healthy" => Color::Green,
        "missing" => Color::LightRed,
        _ => Color::Magenta,
    };
    let timeout_color = if c.timeouts > 0 {
        Color::LightRed
    } else {
        Color::Gray
    };
    let info = vec![
        Line::from(vec![
            Span::styled(
                format!(" RTT {} ms ", fmt(current)),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" P95 {}  P99 {}", fmt(r.p95_ms), fmt(r.p99_ms)),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::raw(format!(" Ping {}  Pong {}  ", c.pings, c.pongs)),
            Span::styled(
                format!("Timeout {} ({:.1}%)", c.timeouts, c.timeout_percent),
                Style::default().fg(timeout_color),
            ),
            Span::raw(format!("  Late {}", c.late)),
        ]),
        Line::from(vec![
            Span::styled(
                format!(" Heartbeat {} ", s.heartbeat_status),
                Style::default().fg(heartbeat_color),
            ),
            Span::raw(format!(
                " Δ {} ms  jitter {}",
                fmt(s.heartbeat_deviation_ms),
                fmt(r.jitter_ms)
            )),
        ]),
        Line::from(format!(
            " Window min/avg/max  {} / {} / {} ms",
            fmt(r.min_ms),
            fmt(r.average_ms),
            fmt(r.max_ms)
        )),
        Line::from(format!(
            " Total  min/avg/max  {} / {} / {} ms",
            fmt(c.min_ms),
            fmt(c.average_ms),
            fmt(c.max_ms)
        )),
        Line::from(format!(
            " P50/90/99.9 {} / {} / {}   σ {}",
            fmt(r.p50_ms),
            fmt(r.p90_ms),
            fmt(r.p999_ms),
            fmt(r.stddev_ms)
        )),
        Line::from(format!(
            " RX {:.1}/s {:.0} B/s  TX {:.1}/s {:.0} B/s",
            s.rates.rx_messages_s, s.rates.rx_bytes_s, s.rates.tx_messages_s, s.rates.tx_bytes_s
        )),
        Line::from(format!(
            " Up {}s  total {:.0}s  reconnect {}  disconnect {}",
            fmt(s.uptime_s),
            s.elapsed_s,
            s.reconnects,
            s.disconnects
        )),
        Line::from(format!(
            " Last RX {}s  Pong {}s  close {}",
            fmt(s.last_message_age_s),
            fmt(s.last_pong_age_s),
            s.close_code.map_or("—".into(), |code| code.to_string())
        )),
        Line::from(format!(
            " DNS {}  TCP {}  TLS {}  WS {} ms",
            fmt(s.phases.dns_ms),
            fmt(s.phases.tcp_ms),
            fmt(s.phases.tls_ms),
            fmt(s.phases.upgrade_ms)
        )),
        Line::from(format!(
            " HB interval {} ms  variation {} ms",
            fmt(s.heartbeat_interval_ms),
            fmt(r.variation_ms)
        )),
    ];
    let details_height = if inner.height >= 22 {
        11
    } else {
        8.min(inner.height)
    };
    let rows =
        Layout::vertical([Constraint::Length(details_height), Constraint::Min(0)]).split(inner);
    f.render_widget(
        Paragraph::new(info).style(Style::default().fg(Color::Gray)),
        rows[0],
    );
    if graphs && rows[1].height >= 7 {
        let chart = Layout::vertical([
            Constraint::Ratio(2, 5),
            Constraint::Ratio(2, 5),
            Constraint::Ratio(1, 5),
        ])
        .split(rows[1]);
        spark(f, chart[0], &s.history, "RTT", "ms", |v| {
            latency_color(v, settings)
        });
        spark(f, chart[1], &s.jitter_history, "Jitter", "ms", |_| {
            Color::Magenta
        });
        let total = s.distribution.iter().sum::<u64>().max(1);
        let max_width = ((inner.width as usize).saturating_sub(36) / 5).clamp(1, 8);
        let labels = ["<10", "10–49", "50–99", "100–299", "≥300"];
        let spans = labels
            .into_iter()
            .zip(s.distribution)
            .flat_map(|(label, n)| {
                let bars = if n == 0 {
                    0
                } else {
                    (n * max_width as u64).div_ceil(total) as usize
                };
                [
                    Span::styled(format!(" {label}:"), Style::default().fg(Color::Gray)),
                    Span::styled(
                        format!("{}{}", "▰".repeat(bars), n),
                        Style::default().fg(Color::Cyan),
                    ),
                ]
            })
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(Line::from(spans)), chart[2]);
    }
}

fn health_color(health: PlaybackHealth) -> Color {
    match health {
        PlaybackHealth::Good => Color::Green,
        PlaybackHealth::Fair => Color::Yellow,
        PlaybackHealth::Poor => Color::LightRed,
        PlaybackHealth::Unknown => Color::Gray,
    }
}
fn ordered_tracks(snapshot: &PassiveSnapshot) -> Vec<&crate::diagnostics::RtcTrack> {
    let mut tracks = snapshot.diagnostics.rtc.tracks.iter().collect::<Vec<_>>();
    tracks.sort_by_key(|t| match t.kind.as_str() {
        "audio" => 0,
        "video" => 1,
        _ => 2,
    });
    tracks
}
fn media_panel(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    snapshot: &PassiveSnapshot,
    tracks: &[&crate::diagnostics::RtcTrack],
    selected: usize,
    details: bool,
    graphs: bool,
) {
    let d = &snapshot.diagnostics;
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 1 · Voice & video playback · inbound RTP ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(
            format!(" ICE RTT {} ms  ", fmt(d.rtc.rtt_ms)),
            Style::default().fg(Color::Cyan),
        ),
        Span::raw(format!(
            "Available bandwidth ↓{} ↑{} Mbps",
            fmt(d.rtc.available_incoming_mbps),
            fmt(d.rtc.available_outgoing_mbps)
        )),
    ]));
    if tracks.is_empty() {
        lines.push(Line::styled(
            " No matching WebRTC tracks. Enable --webrtc-live or import a dump.",
            Style::default().fg(Color::Yellow),
        ));
    }
    let max_tracks = if inner.height >= 14 && !details { 4 } else { 2 };
    let mut visible = tracks
        .iter()
        .enumerate()
        .take(max_tracks)
        .collect::<Vec<_>>();
    if selected >= max_tracks
        && let Some(track) = tracks.get(selected)
    {
        visible.pop();
        visible.push((selected, track));
    }
    for (idx, t) in visible {
        let health = track_health(t, d.rtc.track_age_s(t), &d.thresholds);
        let last = t.intervals.last();
        let active = if idx == selected { "▸" } else { " " };
        lines.push(Line::from(vec![
            Span::styled(
                format!(
                    "{active} #{} {} · {}  ",
                    idx + 1,
                    t.kind.to_uppercase(),
                    health.label()
                ),
                Style::default()
                    .fg(health_color(health))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "{} kbps  loss {}%  jitter {} ms  JB {} ms",
                fmt(t.bitrate_kbps),
                fmt(t.packet_loss_percent),
                fmt(t.jitter_ms),
                fmt(t.jitter_buffer_ms)
            )),
        ]));
        if t.kind == "audio" {
            lines.push(Line::from(format!(
                "   conceal {}%  interruptions {} ({} ms)   discard {} pkts",
                fmt(last.and_then(|i| i.concealment_percent)),
                fmt(last.and_then(|i| i.audio_interruptions)),
                fmt(last.and_then(|i| i.audio_interruption_ms)),
                fmt(last.and_then(|i| i.packets_discarded))
            )));
        } else {
            lines.push(Line::from(format!(
                "   {}  {} fps  drops {}  freezes {} ({} ms)  decode {} ms",
                t.resolution.as_deref().unwrap_or("—"),
                fmt(last.and_then(|i| i.rendered_fps).or(t.fps)),
                fmt(last.and_then(|i| i.dropped_frames)),
                fmt(last.and_then(|i| i.freezes)),
                fmt(last.and_then(|i| i.freeze_ms)),
                fmt(last.and_then(|i| i.decode_ms))
            )));
        }
    }
    let player_limit = if tracks.is_empty() { 3 } else { 1 };
    for p in d.media.players.iter().take(player_limit) {
        lines.push(Line::styled(
            format!(
                "   Browser player #{} {} {} fps | buffer {} | errors {}",
                p.number,
                p.resolution.as_deref().unwrap_or("—"),
                fmt(p.fps),
                p.buffering
                    .map_or("unknown", |v| if v { "WAITING" } else { "ready" }),
                p.errors
            ),
            Style::default().fg(if p.buffering == Some(true) || p.errors > 0 {
                Color::LightRed
            } else {
                Color::Gray
            }),
        ));
    }
    if tracks.is_empty() && d.media.players.is_empty() {
        lines.push(Line::from(
            " Browser player metrics unavailable; playback cannot be rated.",
        ));
    }
    let summary_height = (lines.len() as u16).min(inner.height);
    let sections =
        Layout::vertical([Constraint::Length(summary_height), Constraint::Min(0)]).split(inner);
    f.render_widget(Paragraph::new(lines), sections[0]);
    if let Some(t) = tracks.get(selected) {
        let rest = sections[1];
        if rest.height == 0 {
            return;
        }
        if details {
            let mut detail = vec![
                Line::from(format!(
                    " Track #{} intervals · latest sample age {}s · packets age {}ms",
                    selected + 1,
                    fmt(d.rtc.track_age_s(t)),
                    fmt(t.last_packet_age_ms)
                )),
                Line::from(
                    "      Δt ms   kbps   loss%  jitter ms    JB ms  conceal%  freezes/drops",
                ),
            ];
            for i in t
                .intervals
                .iter()
                .rev()
                .take(rest.height.saturating_sub(2) as usize)
            {
                detail.push(Line::from(format!(
                    " {:>10.0} {:>7} {:>7} {:>9} {:>8} {:>9} {:>8}/{}",
                    i.duration_ms,
                    fmt(i.bitrate_kbps),
                    fmt(i.packet_loss_percent),
                    fmt(i.jitter_ms),
                    fmt(i.jitter_buffer_ms),
                    fmt(i.concealment_percent),
                    fmt(i.freezes),
                    fmt(i.dropped_frames)
                )));
            }
            f.render_widget(
                Paragraph::new(detail).style(Style::default().fg(Color::Gray)),
                rest,
            );
        } else if graphs && rest.height >= 3 {
            let valid = t
                .intervals
                .iter()
                .filter_map(|i| i.bitrate_kbps.map(|v| (v * 100.0) as u64))
                .collect::<Vec<_>>();
            let jitter = t
                .intervals
                .iter()
                .filter_map(|i| i.jitter_ms.map(|v| (v * 100.0) as u64))
                .collect::<Vec<_>>();
            if rest.height >= 6 && rest.width >= 50 {
                let charts =
                    Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                        .split(rest);
                spark(
                    f,
                    charts[0],
                    &valid,
                    "RTP bitrate (valid intervals)",
                    "kbps",
                    |_| Color::Cyan,
                );
                spark(
                    f,
                    charts[1],
                    &jitter,
                    "RTP jitter (valid intervals)",
                    "ms",
                    |v| {
                        if v >= d.thresholds.jitter_ms {
                            Color::LightRed
                        } else {
                            Color::Green
                        }
                    },
                );
            } else {
                spark(f, rest, &valid, "RTP bitrate", "kbps", |_| Color::Cyan);
            }
        }
    }
}
fn latency_line(label: &str, metric: &Latency, details: bool) -> String {
    let age = metric
        .updated_utc
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| {
            (chrono::Utc::now().signed_duration_since(t.with_timezone(&chrono::Utc)))
                .num_seconds()
                .max(0)
        });
    let mut line = format!(
        "{label} {} ms ({} samples",
        fmt(metric.latest_ms),
        metric.samples
    );
    if let Some(age) = age {
        line.push_str(&format!(", {age}s ago"));
    }
    line.push(')');
    if details {
        line.push_str(&format!(
            " min/avg/max {}/{}/{} ms",
            fmt(metric.min_ms),
            fmt(metric.avg_ms),
            fmt(metric.max_ms)
        ));
    }
    line
}
fn path_panel(f: &mut ratatui::Frame<'_>, area: Rect, snapshot: &PassiveSnapshot, details: bool) {
    let d = &snapshot.diagnostics;
    let b = &d.browser_timing;
    let h = &d.handshake;
    let icmp = &d.icmp;
    let mut lines = vec![
        Line::from(format!(
            " TLS handshake  {}   {}",
            latency_line("Browser", &b.tls, details),
            latency_line("Probe", &h.tls, details)
        )),
        Line::from(format!(
            " TCP setup      {}   {}",
            latency_line("Browser", &b.tcp, details),
            latency_line("Probe", &h.tcp, details)
        )),
        Line::from(format!(
            " ICMP echo      {}   {}   {}",
            icmp.target.as_deref().unwrap_or("disabled"),
            latency_line("RTT", &icmp.rtt, details),
            if icmp.status.is_empty() {
                "—"
            } else {
                &icmp.status
            }
        )),
    ];
    if area.height >= 6 {
        lines.push(Line::from(format!(
            " Browser host {} · reused {} · QUIC {} | Probe {} · {}",
            b.host.as_deref().unwrap_or("—"),
            b.reused_connections,
            b.quic_connections,
            h.target.as_deref().unwrap_or("disabled"),
            h.status
        )));
    }
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" 2–4 · TLS · TCP · ICMP · separate from playback "),
        ),
        area,
    );
}
fn support_panel(f: &mut ratatui::Frame<'_>, area: Rect, snapshot: &PassiveSnapshot) {
    let d = &snapshot.diagnostics;
    let sections =
        Layout::horizontal([Constraint::Percentage(48), Constraint::Percentage(52)]).split(area);
    let host = &d.host;
    let mut host_lines = vec![Line::from(format!(
        " CPU {}% · RAM {}% · TCP retrans/s {}",
        fmt(host.cpu_percent.map(f64::from)),
        fmt(host.memory_percent),
        fmt(host.tcp_retransmits_per_s)
    ))];
    for n in host
        .interfaces
        .iter()
        .take(area.height.saturating_sub(3).min(3) as usize)
    {
        host_lines.push(Line::from(format!(
            " {}  ↓{:.2}  ↑{:.2} Mbps  errors {}",
            n.name, n.rx_mbps, n.tx_mbps, n.errors
        )));
    }
    host_lines.push(Line::from(format!(
        " HTTP media {} Mbps · all host traffic above",
        fmt(d.media.http_media_mbps)
    )));
    f.render_widget(
        Paragraph::new(host_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Network & host "),
        ),
        sections[0],
    );
    let mut ws_lines = vec![Line::from(
        " Native WebSocket RTT unavailable in passive mode.",
    )];
    for s in snapshot
        .sockets
        .iter()
        .take(area.height.saturating_sub(3) as usize)
    {
        ws_lines.push(Line::styled(
            format!(
                " {}  HB {} ms  age {}s  RX {:.1}/s  err {}",
                s.label(),
                fmt(s.heartbeat_interval_ms),
                fmt(s.heartbeat_age_s),
                s.rx_per_s,
                s.errors
            ),
            Style::default().fg(if s.closed || s.errors > 0 {
                Color::LightRed
            } else {
                Color::Gray
            }),
        ));
    }
    f.render_widget(
        Paragraph::new(ws_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Signaling · WebSocket "),
        ),
        sections[1],
    );
}

fn spark(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    values: &[u64],
    title: &str,
    units: &str,
    color: impl Fn(f64) -> Color,
) {
    let count = area.width.saturating_sub(2) as usize;
    let values = &values[values.len().saturating_sub(count)..];
    let maximum = values.iter().copied().max().unwrap_or(0).max(1);
    let bars = values
        .iter()
        .map(|&v| SparklineBar::from(v).style(Some(Style::default().fg(color(v as f64 / 100.0)))));
    f.render_widget(
        Sparkline::default()
            .block(Block::default().borders(Borders::ALL).title(format!(
                " {title} · {:.2} {units} peak ",
                maximum as f64 / 100.0
            )))
            .max(maximum)
            .data(bars),
        area,
    );
}
pub fn fmt(v: Option<f64>) -> String {
    v.map_or_else(|| "—".into(), |n| format!("{n:.2}"))
}
