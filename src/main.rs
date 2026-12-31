//! LogLens CLI + TUI + GUI.
//!
//! ```text
//! loglens <file> [--filter TERM] [--top N] [--json]
//! loglens --tui <file> [--filter TERM] [--top N]
//! loglens --gui [file] [--filter TERM] [--top N]
//! loglens -            # stream from stdin
//! ```

mod gui;

use std::io::{self, BufReader};
use std::process::ExitCode;

use loglens::{analyze_file, analyze_reader, bar, Config, Level, Stats};

const HELP: &str = "\
LogLens — fast log analyzer for large files

USAGE:
    loglens <FILE> [--filter TERM] [--top N] [--json]
    loglens --tui <FILE> [--filter TERM] [--top N]
    loglens --gui [FILE] [--filter TERM] [--top N]
    loglens - [--filter TERM] [--json]        read from stdin

OPTIONS:
    --gui           open the desktop GUI (egui); FILE optional, or pick /
                    drag-and-drop a file in the window
    --tui           open the interactive terminal UI
    --filter TERM   only count lines containing TERM (case-insensitive; alias --grep)
    --top N         entries per \"top\" list (default 10)
    --json          machine-readable JSON output
    -h, --help      show this help
    -V, --version   show version

TUI KEYS:
    q / Esc         quit
    ↑/↓ or j/k      scroll the top-errors list
    PgUp/PgDn       scroll by a page

GUI:
    Open file... picker, typed path, or drag-and-drop; Analyze button,
    filter box, level bars, hourly histogram, top errors/messages/IPs/
    status tabs, copy/export JSON. Shortcuts: Ctrl+O open, Ctrl+R / F5
    analyze, Ctrl+E export JSON.
";

struct Args {
    /// `None` only for `--gui` with no file (pick one in the window).
    file: Option<String>,
    gui: bool,
    tui: bool,
    json: bool,
    config: Config,
}

fn parse_args(argv: &[String]) -> Result<Option<Args>, String> {
    let mut file: Option<String> = None;
    let mut gui = false;
    let mut tui = false;
    let mut json = false;
    let mut config = Config::default();
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        let mut value = |name: &str| -> Result<String, String> {
            i += 1;
            argv.get(i)
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("loglens {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--gui" => gui = true,
            "--tui" => tui = true,
            "--json" => json = true,
            "--filter" | "--grep" => config.filter = Some(value("--filter")?),
            "--top" => {
                config.top_n = value("--top")?
                    .parse()
                    .map_err(|_| "--top needs a positive number".to_string())?;
            }
            s if s.starts_with("--filter=") => {
                config.filter = Some(s["--filter=".len()..].to_string())
            }
            s if s.starts_with("--top=") => {
                config.top_n = s["--top=".len()..]
                    .parse()
                    .map_err(|_| "--top needs a positive number".to_string())?;
            }
            s if s.starts_with('-') && s != "-" => return Err(format!("unknown option: {s}")),
            s => {
                if file.is_some() {
                    return Err(format!("unexpected extra argument: {s}"));
                }
                file = Some(s.to_string());
            }
        }
        i += 1;
    }
    if gui && tui {
        return Err("--gui and --tui cannot be combined".to_string());
    }
    if gui && json {
        return Err("--gui and --json cannot be combined (export JSON from the GUI)".to_string());
    }
    if !gui && file.is_none() {
        return Err("missing FILE (try --help)".to_string());
    }
    if tui && file.as_deref() == Some("-") {
        return Err("--tui needs a real file, not stdin".to_string());
    }
    if gui && file.as_deref() == Some("-") {
        return Err("--gui needs a real file, not stdin".to_string());
    }
    Ok(Some(Args {
        file,
        gui,
        tui,
        json,
        config,
    }))
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&argv) {
        Ok(Some(a)) => a,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("loglens: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    if args.gui {
        // The GUI analyses on a background thread; the file is optional.
        return match gui::run(args.file, &args.config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("loglens: GUI failed: {e}");
                ExitCode::FAILURE
            }
        };
    }
    // Non-GUI modes always have a file (enforced in parse_args).
    let file = args.file.as_deref().unwrap_or("-");
    let stats = if file == "-" {
        let stdin = io::stdin();
        analyze_reader(BufReader::with_capacity(64 * 1024, stdin.lock()), &args.config)
    } else {
        analyze_file(file, &args.config)
    };
    let stats = match stats {
        Ok(s) => s,
        Err(e) => {
            eprintln!("loglens: cannot analyse {file}: {e}");
            return ExitCode::FAILURE;
        }
    };
    if args.tui {
        match tui::run(file, &stats, &args.config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("loglens: TUI failed: {e}");
                ExitCode::FAILURE
            }
        }
    } else if args.json {
        print!("{}", stats.to_json(args.config.top_n));
        ExitCode::SUCCESS
    } else {
        println!("File: {file}");
        print!("{}", stats.to_text(args.config.top_n, args.config.filter.as_deref()));
        ExitCode::SUCCESS
    }
}

// ------------------------------------------------------------------- TUI

mod tui {
    use super::*;
    use crossterm::event::{self, Event, KeyCode, KeyEventKind};
    use crossterm::terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
    };
    use crossterm::ExecutableCommand;
    use ratatui::layout::{Constraint, Direction, Layout, Rect};
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
    use ratatui::{Frame, Terminal};

    pub fn run(file: &str, stats: &Stats, config: &Config) -> io::Result<()> {
        let mut stdout = io::stdout();
        enable_raw_mode()?;
        stdout.execute(EnterAlternateScreen)?;
        let backend = ratatui::backend::CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        let result = event_loop(&mut terminal, file, stats, config);
        disable_raw_mode()?;
        terminal.backend_mut().execute(LeaveAlternateScreen)?;
        terminal.show_cursor()?;
        result
    }

    fn event_loop(
        terminal: &mut Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
        file: &str,
        stats: &Stats,
        config: &Config,
    ) -> io::Result<()> {
        let errors = stats.top_errors(config.top_n.max(50));
        let mut state = ListState::default();
        if !errors.is_empty() {
            state.select(Some(0));
        }
        loop {
            terminal.draw(|f| draw(f, file, stats, config, &errors, &mut state))?;
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                let sel = state.selected().unwrap_or(0);
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Down | KeyCode::Char('j') if !errors.is_empty() => {
                        state.select(Some((sel + 1).min(errors.len() - 1)));
                    }
                    KeyCode::Up | KeyCode::Char('k') if !errors.is_empty() => {
                        state.select(Some(sel.saturating_sub(1)));
                    }
                    KeyCode::PageDown if !errors.is_empty() => {
                        state.select(Some((sel + 10).min(errors.len() - 1)));
                    }
                    KeyCode::PageUp if !errors.is_empty() => {
                        state.select(Some(sel.saturating_sub(10)));
                    }
                    KeyCode::Home if !errors.is_empty() => state.select(Some(0)),
                    KeyCode::End if !errors.is_empty() => {
                        state.select(Some(errors.len() - 1))
                    }
                    _ => {}
                }
            }
        }
    }

    fn level_color(level: Level) -> Color {
        match level {
            Level::Error => Color::Red,
            Level::Warn => Color::Yellow,
            Level::Info => Color::Green,
            Level::Debug => Color::Blue,
            Level::Other => Color::Gray,
        }
    }

    fn draw(
        f: &mut Frame,
        file: &str,
        stats: &Stats,
        config: &Config,
        errors: &[(String, u64)],
        state: &mut ListState,
    ) {
        let area = f.area();
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // header
                Constraint::Min(8),    // body
                Constraint::Length(1), // footer
            ])
            .split(area);

        // Header
        let filter = config
            .filter
            .as_deref()
            .map(|t| format!("  filter={t:?}"))
            .unwrap_or_default();
        let header = Paragraph::new(Line::from(vec![
            Span::styled(
                " LogLens ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                " {file}{filter}   {} lines   error rate {:.2}%   {} bytes",
                stats.total_lines,
                stats.error_rate() * 100.0,
                stats.total_bytes
            )),
        ]))
        .block(Block::default().borders(Borders::ALL).title(" log analyzer "));
        f.render_widget(header, rows[0]);

        // Body: left = levels + histogram, right = top errors + tops
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(rows[1]);
        let left = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(9), Constraint::Min(4)])
            .split(cols[0]);

        draw_levels(f, left[0], stats);
        draw_histogram(f, left[1], stats);
        draw_right(f, cols[1], stats, config, errors, state);

        let footer = Paragraph::new(Span::styled(
            " q quit · ↑/↓ or j/k scroll top errors · PgUp/PgDn page · Home/End ",
            Style::default().fg(Color::DarkGray),
        ));
        f.render_widget(footer, rows[2]);
    }

    fn draw_levels(f: &mut Frame, area: Rect, stats: &Stats) {
        let max = Level::ALL
            .iter()
            .map(|l| stats.level_count(*l))
            .max()
            .unwrap_or(0)
            .max(1);
        let bar_w = (area.width as usize).saturating_sub(24).max(5);
        let lines: Vec<Line> = Level::ALL
            .iter()
            .map(|l| {
                let c = stats.level_count(*l);
                let pct = if stats.total_lines == 0 {
                    0.0
                } else {
                    c as f64 * 100.0 / stats.total_lines as f64
                };
                Line::from(vec![
                    Span::styled(
                        format!(" {:<5}", l.name()),
                        Style::default().fg(level_color(*l)).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!(" {c:>8} {pct:>5.1}% ")),
                    Span::styled(bar(c, max, bar_w), Style::default().fg(level_color(*l))),
                ])
            })
            .collect();
        f.render_widget(
            Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).title(" Levels ")),
            area,
        );
    }

    fn draw_histogram(f: &mut Frame, area: Rect, stats: &Stats) {
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Time histogram (per hour) ");
        if stats.histogram.is_empty() {
            f.render_widget(
                Paragraph::new(" no parseable timestamps").block(block),
                area,
            );
            return;
        }
        let max = *stats.histogram.values().max().unwrap_or(&1);
        let bar_w = (area.width as usize).saturating_sub(28).max(5);
        let visible = (area.height as usize).saturating_sub(2);
        // Show the most recent buckets that fit.
        let skip = stats.histogram.len().saturating_sub(visible.max(1));
        let lines: Vec<Line> = stats
            .histogram
            .iter()
            .skip(skip)
            .map(|(bucket, c)| {
                Line::from(vec![
                    Span::raw(format!(" {bucket} {c:>7} ")),
                    Span::styled(bar(*c, max, bar_w), Style::default().fg(Color::Cyan)),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_right(
        f: &mut Frame,
        area: Rect,
        stats: &Stats,
        config: &Config,
        errors: &[(String, u64)],
        state: &mut ListState,
    ) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area);

        let items: Vec<ListItem> = if errors.is_empty() {
            vec![ListItem::new(" (no errors or warnings)")]
        } else {
            errors
                .iter()
                .map(|(msg, c)| {
                    ListItem::new(Line::from(vec![
                        Span::styled(format!("{c:>7}  "), Style::default().fg(Color::Red)),
                        Span::raw(msg.clone()),
                    ]))
                })
                .collect()
        };
        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Top errors / warnings (↑/↓) "),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        f.render_stateful_widget(list, rows[0], state);

        // Bottom-right: top IPs / status codes / messages, whichever exist.
        let mut lines: Vec<Line> = Vec::new();
        let ips = stats.top_ips(5);
        if !ips.is_empty() {
            lines.push(Line::from(Span::styled(
                " Top IPs",
                Style::default().add_modifier(Modifier::BOLD),
            )));
            for (ip, c) in ips {
                lines.push(Line::raw(format!("   {c:>7}  {ip}")));
            }
        }
        let status = stats.top_status(5);
        if !status.is_empty() {
            lines.push(Line::from(Span::styled(
                " Status codes",
                Style::default().add_modifier(Modifier::BOLD),
            )));
            for (code, c) in status {
                lines.push(Line::raw(format!("   {c:>7}  {code}")));
            }
        }
        if lines.is_empty() {
            for (msg, c) in stats.top_messages(config.top_n.min(8)) {
                lines.push(Line::raw(format!(" {c:>7}  {msg}")));
            }
        }
        f.render_widget(
            Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).title(" Top IPs / status ")),
            rows[1],
        );
    }
}
