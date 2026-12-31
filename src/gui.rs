//! LogLens desktop GUI (`--gui`), built on eframe/egui with native file
//! dialogs from `rfd`.
//!
//! Modelled on mainstream log viewers (lnav, klogg, LogViewPlus): open a
//! file (picker, typed path, or drag-and-drop), hit **Analyze**, then read
//! summary cards, colour-coded level bars, an hourly histogram and tabbed
//! top-errors / messages / IPs / status-code tables. A filter box re-runs
//! the analysis counting only matching lines, exactly like `--filter`.
//!
//! Analysis runs on a background thread (the library streams / parallelises
//! over byte ranges), so the window stays responsive on huge files.

use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use eframe::egui;
use loglens::{analyze_file, Config, Level, Stats};

/// Launch the GUI. `initial_file` (from `loglens --gui app.log`) is analysed
/// immediately; with no file the window opens on an empty state.
pub fn run(initial_file: Option<String>, config: &Config) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("LogLens")
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([780.0, 540.0]),
        ..Default::default()
    };
    let config = config.clone();
    eframe::run_native(
        "LogLens",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(LogLensApp::new(initial_file, &config)))
        }),
    )
    .map_err(|e| e.to_string())
}

// ------------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Errors,
    Messages,
    Ips,
    Status,
}

/// Owned snapshot of everything the window draws, rebuilt whenever a fresh
/// analysis lands or the top-N setting changes. Keeping it separate from
/// [`Stats`] avoids cloning the full aggregate maps every frame.
struct View {
    file: String,
    filter: Option<String>,
    elapsed: Duration,
    counted: u64,
    scanned: u64,
    bytes: u64,
    errors: u64,
    warns: u64,
    error_rate: f64,
    unique_messages: usize,
    unique_ips: usize,
    levels: [(Level, u64); 5],
    top_errors: Vec<(String, u64)>,
    top_messages: Vec<(String, u64)>,
    top_ips: Vec<(String, u64)>,
    top_status: Vec<(u16, u64)>,
    histogram: Vec<(String, u64)>,
}

impl View {
    fn build(file: &str, filter: Option<String>, elapsed: Duration, stats: &Stats, top_n: usize) -> Self {
        Self {
            file: file.to_string(),
            filter,
            elapsed,
            counted: stats.total_lines,
            scanned: stats.scanned_lines,
            bytes: stats.total_bytes,
            errors: stats.error,
            warns: stats.warn,
            error_rate: stats.error_rate(),
            unique_messages: stats.messages.len(),
            unique_ips: stats.ips.len(),
            levels: Level::ALL.map(|l| (l, stats.level_count(l))),
            top_errors: stats.top_errors(top_n),
            top_messages: stats.top_messages(top_n),
            top_ips: stats.top_ips(top_n),
            top_status: stats.top_status(top_n),
            histogram: stats.histogram.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        }
    }
}

type AnalysisResult = Result<(Stats, Duration), String>;

struct LogLensApp {
    path_input: String,
    filter_input: String,
    top_n: usize,
    stats: Option<Stats>,
    view: Option<View>,
    view_top_n: usize,
    tab: Tab,
    row_search: String,
    status: String,
    error: Option<String>,
    running: Option<Receiver<AnalysisResult>>,
    running_path: String,
    pending_initial: bool,
}

impl LogLensApp {
    fn new(initial_file: Option<String>, config: &Config) -> Self {
        Self {
            pending_initial: initial_file.is_some(),
            path_input: initial_file.unwrap_or_default(),
            filter_input: config.filter.clone().unwrap_or_default(),
            top_n: config.top_n.clamp(1, 100),
            stats: None,
            view: None,
            view_top_n: 0,
            tab: Tab::Errors,
            row_search: String::new(),
            status: "Open a log file to begin.".to_string(),
            error: None,
            running: None,
            running_path: String::new(),
        }
    }

    fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Kick off analysis of `path_input` on a background thread.
    fn start_analysis(&mut self) {
        let path = self.path_input.trim().to_string();
        if path.is_empty() {
            self.error = Some("Choose a log file first (Open file... or drag one in).".into());
            return;
        }
        if self.is_running() {
            return;
        }
        let filter = {
            let f = self.filter_input.trim();
            (!f.is_empty()).then(|| f.to_string())
        };
        let config = Config {
            filter,
            top_n: self.top_n,
            ..Default::default()
        };
        let (tx, rx) = channel();
        self.running_path = path.clone();
        self.running = Some(rx);
        self.error = None;
        self.status = format!("Analysing {path} ...");
        std::thread::spawn(move || {
            let started = Instant::now();
            let result = analyze_file(&path, &config)
                .map(|stats| (stats, started.elapsed()))
                .map_err(|e| format!("cannot analyse {path}: {e}"));
            let _ = tx.send(result);
        });
    }

    /// Collect a finished background analysis, if any.
    fn poll_analysis(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.running else { return };
        match rx.try_recv() {
            Ok(Ok((stats, elapsed))) => {
                let filter = {
                    let f = self.filter_input.trim();
                    (!f.is_empty()).then(|| f.to_string())
                };
                self.view = Some(View::build(
                    &self.running_path.clone(),
                    filter,
                    elapsed,
                    &stats,
                    self.top_n,
                ));
                self.view_top_n = self.top_n;
                self.status = format!(
                    "Analysed {} in {:.2?} — {} lines counted.",
                    self.running_path,
                    elapsed,
                    fmt_count(stats.total_lines)
                );
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                    "LogLens — {}",
                    self.running_path
                )));
                self.stats = Some(stats);
                self.running = None;
            }
            Ok(Err(e)) => {
                self.error = Some(e);
                self.status = "Analysis failed.".to_string();
                self.running = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(60));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.error = Some("analysis thread stopped unexpectedly".into());
                self.running = None;
            }
        }
    }

    fn open_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Open log file")
            .add_filter("Log files", &["log", "txt", "out", "err", "jsonl", "ndjson"])
            .add_filter("All files", &["*"])
            .pick_file()
        {
            self.path_input = path.display().to_string();
            self.start_analysis();
        }
    }

    fn export_json(&mut self) {
        let Some(stats) = &self.stats else { return };
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Export JSON report")
            .set_file_name("loglens-report.json")
            .add_filter("JSON", &["json"])
            .save_file()
        {
            match std::fs::write(&path, stats.to_json(self.top_n)) {
                Ok(()) => {
                    self.error = None;
                    self.status = format!("Exported JSON report to {}", path.display());
                }
                Err(e) => self.error = Some(format!("cannot write {}: {e}", path.display())),
            }
        }
    }
}

// -------------------------------------------------------------------- draw

impl eframe::App for LogLensApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.pending_initial {
            self.pending_initial = false;
            self.start_analysis();
        }
        self.poll_analysis(ctx);

        // Drag-and-drop a file onto the window (klogg-style).
        let dropped: Vec<_> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(path) = dropped.into_iter().next() {
            self.path_input = path.display().to_string();
            self.start_analysis();
        }
        let hovering_file = ctx.input(|i| !i.raw.hovered_files.is_empty());

        // Keyboard shortcuts.
        let (open_key, analyze_key, export_key) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::O),
                (i.modifiers.command && i.key_pressed(egui::Key::R))
                    || i.key_pressed(egui::Key::F5),
                i.modifiers.command && i.key_pressed(egui::Key::E),
            )
        });
        if open_key {
            self.open_dialog();
        }
        if analyze_key {
            self.start_analysis();
        }
        if export_key {
            self.export_json();
        }

        // Rebuild the snapshot if the top-N slider moved.
        if self.view_top_n != self.top_n {
            if let (Some(view), Some(stats)) = (&self.view, &self.stats) {
                let (file, filter, elapsed) =
                    (view.file.clone(), view.filter.clone(), view.elapsed);
                self.view = Some(View::build(&file, filter, elapsed, stats, self.top_n));
            }
            self.view_top_n = self.top_n;
        }

        let mut open_clicked = false;
        let mut analyze_clicked = false;
        let mut export_clicked = false;
        let mut copy_report = false;
        let mut copy_json = false;

        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("LogLens")
                        .size(20.0)
                        .strong()
                        .color(ACCENT),
                );
                ui.separator();
                if ui.button("Open file...").on_hover_text("Ctrl+O").clicked() {
                    open_clicked = true;
                }
                // Path field fills the middle; Analyze pinned to the right.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if self.is_running() {
                        "Analysing..."
                    } else {
                        "Analyze"
                    };
                    if ui
                        .add_enabled(!self.is_running(), egui::Button::new(label))
                        .on_hover_text("Ctrl+R / F5")
                        .clicked()
                    {
                        analyze_clicked = true;
                    }
                    if self.is_running() {
                        ui.spinner();
                    }
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.path_input)
                            .hint_text("Path to a log file (or drag one into the window)")
                            .desired_width(ui.available_width()),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        analyze_clicked = true;
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label("Filter:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.filter_input)
                        .hint_text("only count lines containing... (case-insensitive)")
                        .desired_width(320.0),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    analyze_clicked = true;
                }
                if ui
                    .add_enabled(!self.filter_input.is_empty(), egui::Button::new("Clear"))
                    .clicked()
                {
                    self.filter_input.clear();
                    analyze_clicked = true;
                }
                ui.separator();
                ui.add(
                    egui::Slider::new(&mut self.top_n, 5..=50)
                        .text("entries per top list"),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new("Ctrl+O open · Ctrl+R analyze · Ctrl+E export JSON")
                        .weak()
                        .small(),
                );
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("statusbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(err) = &self.error {
                    ui.label(egui::RichText::new(err).color(level_color(Level::Error)));
                } else {
                    ui.label(egui::RichText::new(&self.status).weak());
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            if hovering_file {
                ui.label(
                    egui::RichText::new("Drop the file to analyse it")
                        .size(18.0)
                        .strong()
                        .color(ACCENT),
                );
                ui.add_space(8.0);
            }
            match &self.view {
                None => {
                    empty_state(ui, self.is_running(), &mut open_clicked);
                }
                Some(view) => {
                    egui::ScrollArea::vertical()
                        .id_salt("results")
                        .show(ui, |ui| {
                            draw_results(
                                ui,
                                view,
                                &mut self.tab,
                                &mut self.row_search,
                                &mut copy_report,
                                &mut copy_json,
                                &mut export_clicked,
                            );
                        });
                }
            }
        });

        if open_clicked {
            self.open_dialog();
        }
        if analyze_clicked {
            self.start_analysis();
        }
        if export_clicked {
            self.export_json();
        }
        if copy_report {
            if let (Some(stats), Some(view)) = (&self.stats, &self.view) {
                ctx.copy_text(format!(
                    "File: {}\n{}",
                    view.file,
                    stats.to_text(self.top_n, view.filter.as_deref())
                ));
                self.status = "Text report copied to clipboard.".into();
            }
        }
        if copy_json {
            if let Some(stats) = &self.stats {
                ctx.copy_text(stats.to_json(self.top_n));
                self.status = "JSON report copied to clipboard.".into();
            }
        }
    }
}

fn empty_state(ui: &mut egui::Ui, running: bool, open_clicked: &mut bool) {
    ui.vertical_centered(|ui| {
        ui.add_space(60.0);
        ui.label(egui::RichText::new("LogLens").size(36.0).strong().color(ACCENT));
        ui.label("Analyse gigabyte log files without loading them into memory.");
        ui.add_space(16.0);
        if running {
            ui.spinner();
            ui.label("Analysing...");
        } else if ui.button("Open a log file...").clicked() {
            *open_clicked = true;
        }
        ui.add_space(20.0);
        ui.label(
            egui::RichText::new(
                "Streaming + parallel analysis · level counts and error rate ·\n\
                 top errors, messages, IPs and status codes · hourly histogram ·\n\
                 filter box · JSON export. Or drag a file into this window.",
            )
            .weak(),
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_results(
    ui: &mut egui::Ui,
    view: &View,
    tab: &mut Tab,
    row_search: &mut String,
    copy_report: &mut bool,
    copy_json: &mut bool,
    export_clicked: &mut bool,
) {
    // Header line.
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(&view.file).strong().monospace());
        if let Some(f) = &view.filter {
            ui.label(
                egui::RichText::new(format!("filter: {f:?}"))
                    .color(ACCENT)
                    .small(),
            );
        }
        ui.label(
            egui::RichText::new(format!(
                "{} counted / {} scanned · {} · analysed in {:.2?}",
                fmt_count(view.counted),
                fmt_count(view.scanned),
                fmt_bytes(view.bytes),
                view.elapsed
            ))
            .weak()
            .small(),
        );
    });
    ui.add_space(6.0);

    // Summary cards.
    ui.columns(5, |cols| {
        card(&mut cols[0], "Lines", fmt_count(view.counted), ACCENT);
        card(
            &mut cols[1],
            "Errors",
            fmt_count(view.errors),
            level_color(Level::Error),
        );
        card(
            &mut cols[2],
            "Warnings",
            fmt_count(view.warns),
            level_color(Level::Warn),
        );
        card(
            &mut cols[3],
            "Error rate",
            format!("{:.2}%", view.error_rate * 100.0),
            if view.error_rate > 0.05 {
                level_color(Level::Error)
            } else {
                level_color(Level::Info)
            },
        );
        card(
            &mut cols[4],
            "Unique messages",
            fmt_count(view.unique_messages as u64),
            level_color(Level::Debug),
        );
    });
    ui.add_space(8.0);

    // Level bars | hourly histogram.
    ui.columns(2, |cols| {
        draw_levels(&mut cols[0], view);
        draw_histogram(&mut cols[1], view);
    });
    ui.add_space(8.0);

    // Tabbed top lists.
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal(|ui| {
            for (t, label) in [
                (Tab::Errors, format!("Top errors / warnings ({})", view.top_errors.len())),
                (Tab::Messages, format!("Top messages ({})", view.top_messages.len())),
                (Tab::Ips, format!("Top IPs ({})", view.top_ips.len())),
                (Tab::Status, format!("Status codes ({})", view.top_status.len())),
            ] {
                if ui.selectable_label(*tab == t, label).clicked() {
                    *tab = t;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(row_search)
                        .hint_text("Search rows...")
                        .desired_width(180.0),
                );
            });
        });
        ui.separator();
        draw_top_table(ui, view, *tab, row_search);
    });
    ui.add_space(8.0);

    ui.horizontal(|ui| {
        if ui.button("Copy text report").clicked() {
            *copy_report = true;
        }
        if ui.button("Copy JSON").clicked() {
            *copy_json = true;
        }
        if ui.button("Export JSON...").on_hover_text("Ctrl+E").clicked() {
            *export_clicked = true;
        }
        if view.unique_ips > 0 {
            ui.label(
                egui::RichText::new(format!("{} distinct IPs seen", fmt_count(view.unique_ips as u64)))
                    .weak()
                    .small(),
            );
        }
    });
}

fn card(ui: &mut egui::Ui, title: &str, value: String, color: egui::Color32) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(title).weak().small());
            ui.label(egui::RichText::new(value).size(24.0).strong().color(color));
        });
    });
}

fn draw_levels(ui: &mut egui::Ui, view: &View) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(egui::RichText::new("Levels").strong());
        ui.add_space(4.0);
        let max = view.levels.iter().map(|(_, c)| *c).max().unwrap_or(0).max(1);
        for (level, count) in view.levels {
            let pct = if view.counted == 0 {
                0.0
            } else {
                count as f64 * 100.0 / view.counted as f64
            };
            ui.horizontal(|ui| {
                ui.add_sized(
                    [52.0, 16.0],
                    egui::Label::new(
                        egui::RichText::new(level.name())
                            .strong()
                            .color(level_color(level)),
                    ),
                );
                ui.add_sized(
                    [92.0, 16.0],
                    egui::Label::new(format!("{}  {pct:.1}%", fmt_count(count))),
                );
                let w = ui.available_width().max(40.0);
                hbar(ui, w, 14.0, bar_frac(count, max), level_color(level));
            });
        }
    });
}

fn draw_histogram(ui: &mut egui::Ui, view: &View) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(egui::RichText::new("Time histogram (per hour)").strong());
        ui.add_space(4.0);
        if view.histogram.is_empty() {
            ui.label(egui::RichText::new("No parseable timestamps in this file.").weak());
            return;
        }
        let max = view.histogram.iter().map(|(_, c)| *c).max().unwrap_or(1).max(1);
        let width = ui.available_width().max(120.0);
        let height = 118.0;
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let plot = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + 14.0),
            egui::pos2(rect.right(), rect.bottom() - 16.0),
        );
        // Baseline.
        painter.line_segment(
            [plot.left_bottom(), plot.right_bottom()],
            egui::Stroke::new(1.0_f32, egui::Color32::from_gray(90)),
        );
        let n = view.histogram.len() as f32;
        let slot = plot.width() / n;
        let bar_w = (slot * 0.8).max(1.0);
        // Hovered bucket, for highlight + tooltip.
        let hovered = resp.hover_pos().and_then(|pos| {
            if plot.contains(pos) {
                let idx = ((pos.x - plot.left()) / slot) as usize;
                (idx < view.histogram.len()).then_some(idx)
            } else {
                None
            }
        });
        for (i, (_, count)) in view.histogram.iter().enumerate() {
            let h = plot.height() * bar_frac(*count, max);
            let x = plot.left() + i as f32 * slot + (slot - bar_w) / 2.0;
            let bar = egui::Rect::from_min_size(
                egui::pos2(x, plot.bottom() - h),
                egui::vec2(bar_w, h),
            );
            let color = if Some(i) == hovered {
                egui::Color32::WHITE
            } else {
                ACCENT
            };
            painter.rect_filled(bar, 1.0, color);
        }
        let font = egui::FontId::proportional(11.0);
        let weak = egui::Color32::from_gray(160);
        painter.text(
            rect.left_top(),
            egui::Align2::LEFT_TOP,
            format!("peak {}", fmt_count(max)),
            font.clone(),
            weak,
        );
        painter.text(
            egui::pos2(rect.left(), rect.bottom()),
            egui::Align2::LEFT_BOTTOM,
            &view.histogram.first().unwrap().0,
            font.clone(),
            weak,
        );
        painter.text(
            egui::pos2(rect.right(), rect.bottom()),
            egui::Align2::RIGHT_BOTTOM,
            &view.histogram.last().unwrap().0,
            font,
            weak,
        );
        if let Some(i) = hovered {
            let (bucket, count) = &view.histogram[i];
            resp.on_hover_text(format!("{bucket}\n{} lines", fmt_count(*count)));
        }
        let (peak_bucket, _) = view
            .histogram
            .iter()
            .max_by_key(|(_, c)| *c)
            .unwrap();
        ui.label(
            egui::RichText::new(format!(
                "{} hour buckets · peak {} lines at {}",
                view.histogram.len(),
                fmt_count(max),
                peak_bucket
            ))
            .weak()
            .small(),
        );
    });
}

fn draw_top_table(ui: &mut egui::Ui, view: &View, tab: Tab, row_search: &str) {
    // Normalise every tab to (count, value, colour) rows.
    let rows: Vec<(u64, String, egui::Color32)> = match tab {
        Tab::Errors => view
            .top_errors
            .iter()
            .map(|(m, c)| (*c, m.clone(), level_color(Level::Error)))
            .collect(),
        Tab::Messages => view
            .top_messages
            .iter()
            .map(|(m, c)| (*c, m.clone(), ACCENT))
            .collect(),
        Tab::Ips => view
            .top_ips
            .iter()
            .map(|(m, c)| (*c, m.clone(), level_color(Level::Debug)))
            .collect(),
        Tab::Status => view
            .top_status
            .iter()
            .map(|(code, c)| {
                let reason = status_reason(*code);
                let label = if reason.is_empty() {
                    code.to_string()
                } else {
                    format!("{code} {reason}")
                };
                (*c, label, status_color(*code))
            })
            .collect(),
    };
    if rows.is_empty() {
        ui.label(
            egui::RichText::new(match tab {
                Tab::Errors => "No errors or warnings found.",
                Tab::Messages => "No messages found.",
                Tab::Ips => "No IP addresses found in this file.",
                Tab::Status => "No HTTP-like status codes found in this file.",
            })
            .weak(),
        );
        return;
    }
    let needle = row_search.trim().to_ascii_lowercase();
    let shown: Vec<_> = rows
        .iter()
        .filter(|(_, v, _)| needle.is_empty() || v.to_ascii_lowercase().contains(&needle))
        .collect();
    if shown.len() != rows.len() {
        ui.label(
            egui::RichText::new(format!("Showing {} of {} rows", shown.len(), rows.len()))
                .weak()
                .small(),
        );
    }
    let max = rows.iter().map(|(c, _, _)| *c).max().unwrap_or(1).max(1);
    egui::ScrollArea::vertical()
        .id_salt(("top-table", tab as u8))
        .max_height(340.0)
        .show(ui, |ui| {
            egui::Grid::new(("top-grid", tab as u8))
                .num_columns(3)
                .striped(true)
                .spacing([14.0, 5.0])
                .show(ui, |ui| {
                    for (count, value, color) in shown {
                        ui.label(
                            egui::RichText::new(fmt_count(*count))
                                .strong()
                                .color(*color),
                        );
                        hbar(ui, 110.0, 12.0, bar_frac(*count, max), *color);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(value).monospace().size(12.5),
                            )
                            .wrap(),
                        );
                        ui.end_row();
                    }
                });
        });
}

/// Horizontal bar: track + filled portion proportional to `frac` (0..=1).
fn hbar(ui: &mut egui::Ui, width: f32, height: f32, frac: f32, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3.0, egui::Color32::from_gray(45));
    let filled = egui::Rect::from_min_size(
        rect.min,
        egui::vec2(rect.width() * frac.clamp(0.0, 1.0), rect.height()),
    );
    if filled.width() > 0.5 {
        painter.rect_filled(filled, 3.0, color);
    }
}

// ----------------------------------------------------------------- helpers

const ACCENT: egui::Color32 = egui::Color32::from_rgb(56, 189, 248);

fn level_color(level: Level) -> egui::Color32 {
    match level {
        Level::Error => egui::Color32::from_rgb(248, 113, 113),
        Level::Warn => egui::Color32::from_rgb(250, 204, 21),
        Level::Info => egui::Color32::from_rgb(74, 222, 128),
        Level::Debug => egui::Color32::from_rgb(96, 165, 250),
        Level::Other => egui::Color32::from_rgb(156, 163, 175),
    }
}

fn status_color(code: u16) -> egui::Color32 {
    match code {
        200..=299 => level_color(Level::Info),
        300..=399 => ACCENT,
        400..=499 => level_color(Level::Warn),
        500..=599 => level_color(Level::Error),
        _ => level_color(Level::Other),
    }
}

/// Reason phrase for common HTTP status codes ("" when unknown).
fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// Bar fill fraction for `value` against `max`, clamped to `0.0..=1.0`.
fn bar_frac(value: u64, max: u64) -> f32 {
    if max == 0 {
        0.0
    } else {
        (value as f32 / max as f32).clamp(0.0, 1.0)
    }
}

/// `1234567` -> `"1,234,567"`.
fn fmt_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Human-readable byte size, e.g. `1.50 GiB`.
fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_helpers() {
        assert_eq!(fmt_count(0), "0");
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1_234_567), "1,234,567");
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(1536), "1.50 KiB");
        assert_eq!(fmt_bytes(1 << 30), "1.00 GiB");
    }

    #[test]
    fn bar_fractions_clamp() {
        assert_eq!(bar_frac(0, 10), 0.0);
        assert_eq!(bar_frac(5, 10), 0.5);
        assert_eq!(bar_frac(20, 10), 1.0);
        assert_eq!(bar_frac(5, 0), 0.0);
    }

    #[test]
    fn status_colours_and_reasons() {
        assert_eq!(status_color(200), level_color(Level::Info));
        assert_eq!(status_color(404), level_color(Level::Warn));
        assert_eq!(status_color(503), level_color(Level::Error));
        assert_eq!(status_reason(404), "Not Found");
        assert_eq!(status_reason(599), "");
        // Every level gets a distinct colour.
        let colours: Vec<_> = Level::ALL.iter().map(|l| level_color(*l)).collect();
        for i in 0..colours.len() {
            for j in i + 1..colours.len() {
                assert_ne!(colours[i], colours[j]);
            }
        }
    }
}
