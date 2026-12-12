use crate::metrics::Metrics;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph},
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
        let _ = run_tui_loop(metrics, listen_addr, target_base);
        let _ = shutdown_tx.send(());
    });
}

fn run_tui_loop(
    metrics: Arc<Metrics>,
    listen_addr: String,
    target_base: String,
) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    loop {
        terminal.draw(|f| {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .margin(1)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Length(9),
                    Constraint::Min(6),
                    Constraint::Length(2),
                ])
                .split(f.area());

            let busy = metrics.gpu_busy.load(Ordering::Relaxed);
            let status_span = if busy {
                Span::styled(
                    " [GPU GENERATING] ",
                    Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled(
                    " [LIVE / IDLE] ",
                    Style::default().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD),
                )
            };

            let header = Paragraph::new(Line::from(vec![
                Span::styled(
                    " SpecMux v1.0 ",
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("| http://{} -> {} | ", listen_addr, target_base)),
                status_span,
            ]))
            .block(Block::default().borders(Borders::ALL).title(" Rust CPU+GPU Acceleration Proxy "));
            f.render_widget(header, chunks[0]);

            let mid_cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(chunks[1]);

            let reqs = metrics.requests.load(Ordering::Relaxed);
            let dedup = metrics.kv_deduped.load(Ordering::Relaxed);
            let aborts = metrics.killswitch_aborts.load(Ordering::Relaxed);
            let ram_hits = metrics.ram_hits.load(Ordering::Relaxed);
            let warmups = metrics.moe_warmups.load(Ordering::Relaxed);

            let left_lines = vec![
                Line::from(vec![
                    Span::raw("  Запросов обработано:      "),
                    Span::styled(reqs.to_string(), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
                ]),
                Line::from(vec![
                    Span::raw("  KV-Mux сжато дублей:      "),
                    Span::styled(dedup.to_string(), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                ]),
                Line::from(vec![
                    Span::raw("  AST Kill-Switch обрывов:  "),
                    Span::styled(aborts.to_string(), Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
                ]),
                Line::from(vec![
                    Span::raw("  RAM-Prefetch попаданий:   "),
                    Span::styled(ram_hits.to_string(), Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
                ]),
                Line::from(vec![
                    Span::raw("  MoE-Warmup прогревов:     "),
                    Span::styled(warmups.to_string(), Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
                ]),
            ];
            let left_card = Paragraph::new(left_lines)
                .block(Block::default().borders(Borders::ALL).title(" CPU Workers Stats "));
            f.render_widget(left_card, mid_cols[0]);

            let saved_sec = metrics.saved_ms.load(Ordering::Relaxed) as f64 / 1000.0;
            let saved_kb = metrics.kv_saved_chars.load(Ordering::Relaxed) as f64 / 1024.0;

            let right_lines = vec![
                Line::from(vec![
                    Span::raw("  Сэкономлено времени GPU:  "),
                    Span::styled(
                        format!("{:.2} сек", saved_sec),
                        Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::raw("  Сжато контекста (KV-Mux): "),
                    Span::styled(
                        format!("{:.1} КБ", saved_kb),
                        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  Активные модули CPU:",
                    Style::default().fg(Color::Gray),
                )),
                Line::from(Span::styled(
                    "  ✓ Tree-Sitter (Py/Rs)  ✓ RAM-Cache  ✓ MoE-Warmup",
                    Style::default().fg(Color::Green),
                )),
            ];
            let right_card = Paragraph::new(right_lines)
                .block(Block::default().borders(Borders::ALL).title(" Acceleration Impact "));
            f.render_widget(right_card, mid_cols[1]);

            let items: Vec<ListItem> = metrics
                .recent_events()
                .into_iter()
                .map(|ev| {
                    let color = if ev.contains("[Kill-Switch]") {
                        Color::Yellow
                    } else if ev.contains("[RAM-Prefetch]") {
                        Color::Green
                    } else if ev.contains("[KV-Mux]") {
                        Color::Cyan
                    } else if ev.contains("[MoE-Warmup]") {
                        Color::Magenta
                    } else {
                        Color::Gray
                    };
                    ListItem::new(Line::from(Span::styled(format!(" {}", ev), Style::default().fg(color))))
                })
                .collect();

            let feed = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(" Live CPU Worker Feed "));
            f.render_widget(feed, chunks[2]);

            let footer = Paragraph::new(Line::from(vec![
                Span::styled(" [q] ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw("Выход   "),
                Span::styled("[r] ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw("Сброс счётчиков   |   JSON API: http://127.0.0.1:8081/v1/specmux/stats"),
            ]));
            f.render_widget(footer, chunks[3]);
        })?;

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => break,
                        KeyCode::Char('r') | KeyCode::Char('R') => metrics.reset(),
                        _ => {}
                    }
                }
            }
        }
    }

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}