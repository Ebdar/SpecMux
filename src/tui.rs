use crate::metrics::Metrics;
use crossterm::{
    event::{self, Event, KeyCode},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
    Terminal,
};
use std::{
    io,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::sync::oneshot;

pub fn spawn_tui(
    metrics: Arc<Metrics>,
    listen_addr: String,
    target_base: String,
    shutdown_tx: oneshot::Sender<()>,
) {
    std::thread::spawn(move || {
        if enable_raw_mode().is_err() {
            let _ = shutdown_tx.send(());
            return;
        }
        let mut stdout = io::stdout();
        if execute!(stdout, EnterAlternateScreen).is_err() {
            let _ = disable_raw_mode();
            let _ = shutdown_tx.send(());
            return;
        }
        let backend = CrosstermBackend::new(stdout);
        let Ok(mut terminal) = Terminal::new(backend) else {
            let _ = disable_raw_mode();
            let _ = shutdown_tx.send(());
            return;
        };

        loop {
            let _ = terminal.draw(|f| {
                let area = f.area();
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Length(10),
                        Constraint::Min(6),
                        Constraint::Length(1),
                    ])
                    .split(area);

                let busy = metrics.gpu_busy.load(Ordering::Relaxed);
                let status_span = if busy {
                    Span::styled(
                        " [LIVE / GPU BUSY] ",
                        Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled(
                        " [LIVE / IDLE] ",
                        Style::default().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD),
                    )
                };

                let header = Paragraph::new(Line::from(vec![
                    Span::styled("SpecMux v1.1", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                    Span::raw(format!(" | http://{} -> {} | ", listen_addr, target_base)),
                    status_span,
                ]))
                .block(Block::default().borders(Borders::ALL).title(" Rust CPU+GPU Co-Processor Proxy "));
                f.render_widget(header, chunks[0]);

                let mid = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .split(chunks[1]);

                let reqs = metrics.requests.load(Ordering::Relaxed);
                let kv = metrics.kv_deduped.load(Ordering::Relaxed);
                let ks = metrics.killswitch_aborts.load(Ordering::Relaxed);
                let lb = metrics.loop_breaks.load(Ordering::Relaxed);
                let ram = metrics.ram_hits.load(Ordering::Relaxed) + metrics.exact_cache_hits.load(Ordering::Relaxed);
                let wu = metrics.moe_warmups.load(Ordering::Relaxed);
                let rmap = metrics.repo_map_injects.load(Ordering::Relaxed);

                let stats_left = Paragraph::new(vec![
                    Line::from(format!("Requests processed:       {}", reqs)),
                    Line::from(format!("KV-Mux / Ctx-Guard:       {}", kv)),
                    Line::from(format!("AST Kill-Switch aborts:   {}", ks)),
                    Line::from(format!("Loop-Breaker catches:     {}", lb)),
                    Line::from(format!("RAM / Exact cache hits:   {}", ram)),
                    Line::from(format!("Repo-Map / MoE-Warmup:    {} / {}", rmap, wu)),
                ])
                .block(Block::default().borders(Borders::ALL).title(" CPU Workers Stats "));
                f.render_widget(stats_left, mid[0]);

                let saved_s = metrics.saved_ms.load(Ordering::Relaxed) as f64 / 1000.0;
                let saved_kb = metrics.kv_saved_chars.load(Ordering::Relaxed) as f64 / 1024.0;

                let stats_right = Paragraph::new(vec![
                    Line::from(vec![
                        Span::raw("Saved GPU compute time:   "),
                        Span::styled(format!("{:.2} s", saved_s), Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
                    ]),
                    Line::from(vec![
                        Span::raw("Context compressed:       "),
                        Span::styled(format!("{:.1} KB", saved_kb), Style::default().fg(Color::Cyan)),
                    ]),
                    Line::from(""),
                    Line::from("Active CPU engines:"),
                    Line::from(Span::styled(
                        "✓ AST-KillSwitch  ✓ Context-Guard  ✓ Loop-Breaker",
                        Style::default().fg(Color::Green),
                    )),
                    Line::from(Span::styled(
                        "✓ Live-RepoMap    ✓ Exact-Cache    ✓ MoE-Warmup",
                        Style::default().fg(Color::Green),
                    )),
                ])
                .block(Block::default().borders(Borders::ALL).title(" Acceleration Impact "));
                f.render_widget(stats_right, mid[1]);

                let log_lines: Vec<Line> = metrics
                    .get_logs()
                    .into_iter()
                    .map(|l| Line::from(l))
                    .collect();
                let feed = Paragraph::new(log_lines)
                    .wrap(Wrap { trim: true })
                    .block(Block::default().borders(Borders::ALL).title(" Live CPU Worker Feed "));
                f.render_widget(feed, chunks[2]);

                let footer = Paragraph::new(Line::from(vec![
                    Span::styled("[q]", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                    Span::raw(" Quit   "),
                    Span::styled("[r]", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                    Span::raw(" Reset stats   |   JSON API: http://"),
                    Span::raw(&listen_addr),
                    Span::raw("/v1/specmux/stats"),
                ]));
                f.render_widget(footer, chunks[3]);
            });

            if event::poll(Duration::from_millis(120)).unwrap_or(false) {
                if let Ok(Event::Key(key)) = event::read() {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Char('Q') => break,
                        KeyCode::Char('r') | KeyCode::Char('R') => metrics.reset(),
                        _ => {}
                    }
                }
            }
        }

        let _ = disable_raw_mode();
        let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
        let _ = terminal.show_cursor();
        let _ = shutdown_tx.send(());
    });
}