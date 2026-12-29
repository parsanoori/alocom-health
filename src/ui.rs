use crate::{
    config::Settings,
    logging::Event,
    passive::{PassiveSnapshot, PassiveSocket},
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
                        " WSPING ",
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
        self.selected = self.selected.min(snapshot.sockets.len().saturating_sub(1));
        let selected = self.selected;
        let graphs = self.graphs;
        let logs = self.logs;
        let paused = self.paused;
        let help = self.help;
        let diagnostics_view = self.diagnostics_view;
        self.terminal.draw(|f| {
            let log_height = if logs && f.area().height >= 30 {
                6
            } else if logs {
                3
            } else {
                0
            };
            let rows = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Min(0),
                Constraint::Length(log_height),
                Constraint::Length(1),
            ])
            .split(f.area());
            let header = vec![
                Line::from(vec![
                    Span::styled(
                        " WSPING ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "   PASSIVE CDP",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("    Native RTT unavailable"),
                ]),
                Line::from(format!(
                    " {} sockets   elapsed {:.0}s   {}   {}",
                    snapshot.sockets.len(),
                    snapshot.elapsed_s,
                    snapshot.status,
                    if paused { "PAUSED" } else { "LIVE" }
                )),
            ];
            f.render_widget(
                Paragraph::new(header).style(Style::default().fg(Color::Cyan)),
                rows[0],
            );
            let d = &snapshot.diagnostics;
            let top=d.host.interfaces.first();
            let cpu=d.host.cpu_percent.map(f64::from);
            let cpu_color=if cpu.is_some_and(|v|v>=d.thresholds.cpu_percent){Color::LightRed}else{Color::Cyan};
            let mem_color=if d.host.memory_percent.is_some_and(|v|v>=d.thresholds.memory_percent){Color::LightRed}else{Color::Cyan};
            let lines=vec![Line::from(vec![Span::styled(format!(" CPU {}% ",fmt(cpu)),Style::default().fg(cpu_color)),Span::styled(format!("RAM {}%  ",fmt(d.host.memory_percent)),Style::default().fg(mem_color)),Span::styled(top.map_or("Interface unavailable".into(),|n|format!("{} ↓{:.2} ↑{:.2} Mbps",n.name,n.rx_mbps,n.tx_mbps)),Style::default().fg(Color::Green))]),Line::from(format!(" Media players {}   HTTP media {} Mbps   RTP tracks {}   m: details",d.media.players.len(),fmt(d.media.http_media_mbps),d.rtc.tracks.len()))];
            f.render_widget(Paragraph::new(lines).block(Block::default().borders(Borders::BOTTOM)),rows[1]);
            if diagnostics_view {
                diagnostics_panel(f, rows[2], snapshot, graphs);
            } else if snapshot.sockets.is_empty() {
                f.render_widget(
                    Paragraph::new("Waiting for WebSocket frame events from the selected page.")
                        .block(
                            Block::default()
                                .borders(Borders::ALL)
                                .title(" Browser observation "),
                        )
                        .style(Style::default().fg(Color::Gray))
                        .wrap(Wrap { trim: true }),
                    rows[2],
                );
            } else {
                let offset = selected / 2 * 2;
                let sockets = &snapshot.sockets[offset..(offset + 2).min(snapshot.sockets.len())];
                let direction = if f.area().width >= 52 * sockets.len() as u16 {
                    Direction::Horizontal
                } else {
                    Direction::Vertical
                };
                let panels = Layout::default()
                    .direction(direction)
                    .constraints(vec![
                        Constraint::Ratio(1, sockets.len() as u32);
                        sockets.len()
                    ])
                    .split(rows[2]);
                for (index, socket) in sockets.iter().enumerate() {
                    passive_panel(f, panels[index], socket, index + offset == selected, graphs);
                }
            }
            if log_height > 0 {
                let lines = snapshot
                    .events
                    .iter()
                    .rev()
                    .take(log_height.saturating_sub(2) as usize)
                    .map(|event| Line::styled(event, Style::default().fg(if event.contains("WARNING:") {Color::LightRed} else {Color::Magenta})))
                    .collect::<Vec<_>>();
                f.render_widget(
                    Paragraph::new(lines).block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(" Recent events "),
                    ),
                    rows[3],
                );
            }
            let footer = if help {
                "q/Ctrl+C detach · p freeze · r reset · Tab select · m media/network · g/l toggle · h help"
            } else {
                " q Quit   p Pause   r Reset   Tab Select   m Media/Net   g Graphs   l Logs   h Help"
            };
            f.render_widget(
                Paragraph::new(footer)
                    .style(Style::default().fg(Color::Cyan))
                    .wrap(Wrap { trim: true }),
                rows[4],
            );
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

fn diagnostics_panel(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    snapshot: &PassiveSnapshot,
    graphs: bool,
) {
    let d = &snapshot.diagnostics;
    let panels =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).split(area);
    let host_block = Block::default()
        .borders(Borders::ALL)
        .title(" Network & host ");
    let host_area = host_block.inner(panels[0]);
    f.render_widget(host_block, panels[0]);
    let rows = Layout::vertical([
        Constraint::Length((4 + d.host.interfaces.len().min(6)) as u16),
        Constraint::Min(0),
    ])
    .split(host_area);
    let mut lines = vec![
        Line::from(format!(
            " CPU {}%   memory {}%",
            fmt(d.host.cpu_percent.map(f64::from)),
            fmt(d.host.memory_percent)
        )),
        Line::from(format!(
            " Host TCP retransmits/s {}",
            fmt(d.host.tcp_retransmits_per_s)
        )),
        Line::from(" Interface       RX Mbps      TX Mbps    errors"),
    ];
    for n in d.host.interfaces.iter().take(6) {
        lines.push(Line::from(format!(
            " {:<11} {:>10.2} {:>12.2} {:>7}",
            n.name, n.rx_mbps, n.tx_mbps, n.errors
        )));
    }
    lines.push(Line::from(" Throughput, all local traffic"));
    f.render_widget(Paragraph::new(lines), rows[0]);
    if graphs && rows[1].height >= 6 {
        let detailed = rows[1].height >= 12;
        let a = Layout::vertical(vec![
            Constraint::Ratio(1, if detailed { 4 } else { 2 });
            if detailed { 4 } else { 2 }
        ])
        .split(rows[1]);
        spark(
            f,
            a[0],
            &d.host.rx_history.iter().copied().collect::<Vec<_>>(),
            "Busiest interface RX",
            "Mbps",
            |_| Color::Green,
        );
        spark(
            f,
            a[1],
            &d.host.tx_history.iter().copied().collect::<Vec<_>>(),
            "Busiest interface TX",
            "Mbps",
            |_| Color::Cyan,
        );
        if detailed {
            spark(
                f,
                a[2],
                &d.host.cpu_history.iter().copied().collect::<Vec<_>>(),
                "CPU",
                "%",
                |v| {
                    if v >= d.thresholds.cpu_percent {
                        Color::LightRed
                    } else {
                        Color::Green
                    }
                },
            );
            spark(
                f,
                a[3],
                &d.host.memory_history.iter().copied().collect::<Vec<_>>(),
                "Memory",
                "%",
                |v| {
                    if v >= d.thresholds.memory_percent {
                        Color::LightRed
                    } else {
                        Color::Cyan
                    }
                },
            );
        }
    }
    let mut media = vec![Line::from(format!(
        " CDP Media {}   HTTP media {} Mbps",
        if d.media.enabled {
            "enabled"
        } else {
            "unavailable"
        },
        fmt(d.media.http_media_mbps)
    ))];
    for p in &d.media.players {
        let color = if p.errors > 0 || p.buffering == Some(true) {
            Color::LightRed
        } else if p.buffering == Some(false) {
            Color::Green
        } else {
            Color::Gray
        };
        media.push(Line::styled(
            format!(
                " Player #{} {} | {} fps | {} kbps",
                p.number,
                p.resolution.as_deref().unwrap_or("—"),
                fmt(p.fps),
                fmt(p.bitrate_kbps)
            ),
            Style::default().fg(color),
        ));
        media.push(Line::from(format!(
            " Buffer {}   errors {}",
            p.buffering
                .map_or("unknown", |v| if v { "waiting" } else { "ready" }),
            p.errors
        )));
    }
    media.push(Line::from(format!(
        " WebRTC export age {} s",
        fmt(d.rtc.age_s)
    )));
    media.push(Line::from(format!(
        " RTC RTT {} ms   available ↓{} ↑{} Mbps",
        fmt(d.rtc.rtt_ms),
        fmt(d.rtc.available_incoming_mbps),
        fmt(d.rtc.available_outgoing_mbps)
    )));
    if d.rtc.tracks.is_empty() {
        media.push(Line::from(
            " RTP metrics unavailable until a matching dump is supplied.",
        ));
    }
    for t in &d.rtc.tracks {
        let color = if d.rtc.age_s.is_none_or(|v| v > 15.0) {
            Color::DarkGray
        } else if t
            .packet_loss_percent
            .is_some_and(|v| v >= d.thresholds.loss_percent)
            || t.jitter_ms.is_some_and(|v| v >= d.thresholds.jitter_ms)
        {
            Color::LightRed
        } else if t.packet_loss_percent.is_some() && t.jitter_ms.is_some() {
            Color::Green
        } else {
            Color::Gray
        };
        media.push(Line::styled(
            format!(
                " {} {} kbps | loss {}% | jitter {} ms",
                t.kind,
                fmt(t.bitrate_kbps),
                fmt(t.packet_loss_percent),
                fmt(t.jitter_ms)
            ),
            Style::default().fg(color),
        ));
        media.push(Line::from(format!(
            " {} {} fps | drops {} | freezes {} | JB {} ms",
            t.resolution.as_deref().unwrap_or("—"),
            fmt(t.fps),
            fmt(t.dropped_frames),
            fmt(t.freezes),
            fmt(t.jitter_buffer_ms)
        )));
    }
    f.render_widget(
        Paragraph::new(media).wrap(Wrap { trim: true }).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Media diagnostics "),
        ),
        panels[1],
    );
}

fn passive_panel(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    s: &PassiveSocket,
    selected: bool,
    graphs: bool,
) {
    let title = Line::from(vec![
        Span::raw(format!(" {} ", s.label())),
        Span::styled(
            if s.closed {
                "● closed "
            } else {
                "● observed "
            },
            Style::default().fg(if s.closed {
                Color::LightRed
            } else {
                Color::Green
            }),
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
    let expected = s
        .heartbeat_expected_ms
        .map_or_else(|| "unknown".into(), |n| format!("{n} ms"));
    let info = vec![
        Line::from(vec![
            Span::styled(
                format!(" RX {:.1}/s  ", s.rx_per_s),
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" TX {:.1}/s", s.tx_per_s),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(format!(
            " Payload {:.0} B/s RX  {:.0} B/s TX",
            s.rx_bytes_s, s.tx_bytes_s
        )),
        Line::from(format!(" Frames received {}   sent {}", s.rx, s.tx)),
        Line::from(format!(
            " Payload received {} B   sent {} B",
            s.rx_bytes, s.tx_bytes
        )),
        Line::from(vec![Span::styled(
            format!(" Heartbeat interval {} ms", fmt(s.heartbeat_interval_ms)),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(format!(
            " Expected {expected}   observed {}",
            s.heartbeat_count
        )),
        Line::from(format!(
            " Interval min/avg/max {} / {} / {} ms",
            fmt(s.heartbeat_min_ms),
            fmt(s.heartbeat_avg_ms),
            fmt(s.heartbeat_max_ms)
        )),
        Line::from(format!(
            " Interval variation {} ms",
            fmt(s.heartbeat_variation_ms)
        )),
        Line::from(format!(" Browser 2→3 response {} ms", fmt(s.response_ms))),
        Line::from(format!(
            " Last frame {}s   last heartbeat {}s",
            fmt(s.last_frame_age_s),
            fmt(s.heartbeat_age_s)
        )),
        Line::from(format!(" Frame errors {}   WebSocket RTT —", s.errors)),
    ];
    let details_height = inner.height.min(11);
    let rows =
        Layout::vertical([Constraint::Length(details_height), Constraint::Min(0)]).split(inner);
    f.render_widget(
        Paragraph::new(info).style(Style::default().fg(Color::Gray)),
        rows[0],
    );
    if graphs && rows[1].height >= 3 {
        if rows[1].height >= 9 {
            let charts = Layout::vertical([
                Constraint::Ratio(1, 3),
                Constraint::Ratio(1, 3),
                Constraint::Ratio(1, 3),
            ])
            .split(rows[1]);
            let rx = s.rx_history.iter().copied().collect::<Vec<_>>();
            let tx = s.tx_history.iter().copied().collect::<Vec<_>>();
            let heartbeat = s.heartbeat_history.iter().copied().collect::<Vec<_>>();
            spark(f, charts[0], &rx, "RX frames", "frames/s", |_| Color::Green);
            spark(f, charts[1], &tx, "TX frames", "frames/s", |_| Color::Cyan);
            spark(f, charts[2], &heartbeat, "Heartbeat interval", "ms", |_| {
                Color::Magenta
            });
        } else {
            let rx = s.rx_history.iter().copied().collect::<Vec<_>>();
            spark(f, rows[1], &rx, "RX frames", "frames/s", |_| Color::Green);
        }
    }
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
