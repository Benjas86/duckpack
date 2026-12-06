use duckdb::Connection;
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
    Frame,
};
use std::collections::HashMap;
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Instant;

use crate::ide::explorer::column_data_type_style;
use crate::sql_utils::{quote_ident, redact_connection_credentials};

/// Default sample row limit for fast, safe profiling on large/remote/DuckLake tables.
pub(crate) const PROFILER_SAMPLE_LIMIT: usize = 100_000;

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPARK_BARS: &[char] = &['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Identifies the data source being profiled by the Column Profiler modal.
#[derive(Clone, Debug)]
pub(crate) enum ProfilerSource {
    Table {
        label: String,
        from_expr: String,
        target_database: String,
        is_temporary: bool,
        single_column: Option<String>,
    },
    Query {
        label: String,
        base_sql: String,
        target_database: String,
    },
    InMemory {
        label: String,
    },
}

impl ProfilerSource {
    pub(crate) fn label(&self) -> &str {
        match self {
            ProfilerSource::Table { label, .. }
            | ProfilerSource::Query { label, .. }
            | ProfilerSource::InMemory { label } => label,
        }
    }

    pub(crate) fn target_database(&self) -> Option<&str> {
        match self {
            ProfilerSource::Table {
                target_database, ..
            }
            | ProfilerSource::Query {
                target_database, ..
            } => Some(target_database.as_str()),
            ProfilerSource::InMemory { .. } => None,
        }
    }

    pub(crate) fn is_temporary(&self) -> bool {
        matches!(
            self,
            ProfilerSource::Table {
                is_temporary: true,
                ..
            }
        )
    }

    /// Builds a `SELECT ...` relation expression representing this source (sampled or full).
    pub(crate) fn build_relation_sql(&self, sample_mode: bool) -> Option<String> {
        let limit_clause = if sample_mode {
            format!(" LIMIT {}", PROFILER_SAMPLE_LIMIT)
        } else {
            String::new()
        };
        match self {
            ProfilerSource::Table {
                from_expr,
                single_column,
                ..
            } => {
                let proj = match single_column {
                    Some(c) => quote_ident(c),
                    None => "*".to_string(),
                };
                Some(format!("SELECT {} FROM {}{}", proj, from_expr, limit_clause))
            }
            ProfilerSource::Query { base_sql, .. } => {
                let clean = base_sql.trim().trim_end_matches(';').trim();
                if clean.is_empty() {
                    return None;
                }
                Some(format!(
                    "SELECT * FROM ({}) AS __dp_prof{}",
                    clean, limit_clause
                ))
            }
            ProfilerSource::InMemory { .. } => None,
        }
    }

    /// Builds a single-column relation expression (`SELECT <col> AS __v FROM ...`) for distribution queries.
    /// For DuckLake/Parquet tables, projecting only the single requested column enables full column pruning.
    pub(crate) fn build_single_column_from_sql(
        &self,
        col_name: &str,
        sample_mode: bool,
    ) -> Option<String> {
        let limit_clause = if sample_mode {
            format!(" LIMIT {}", PROFILER_SAMPLE_LIMIT)
        } else {
            String::new()
        };
        let qcol = quote_ident(col_name);
        match self {
            ProfilerSource::Table { from_expr, .. } => Some(format!(
                "(SELECT {} AS __v FROM {}{}) AS __dp_col",
                qcol, from_expr, limit_clause
            )),
            ProfilerSource::Query { base_sql, .. } => {
                let clean = base_sql.trim().trim_end_matches(';').trim();
                if clean.is_empty() {
                    return None;
                }
                Some(format!(
                    "(SELECT {} AS __v FROM ({}) AS __dp_prof{}) AS __dp_col",
                    qcol, clean, limit_clause
                ))
            }
            ProfilerSource::InMemory { .. } => None,
        }
    }

    /// Builds an insertable `SUMMARIZE ...;` SQL statement for the `'q'` shortcut.
    pub(crate) fn build_summarize_editor_sql(&self, sample_mode: bool) -> Option<String> {
        let rel = self.build_relation_sql(sample_mode)?;
        Some(format!("SUMMARIZE {};", rel))
    }
}

/// Summary statistics for a single column (from DuckDB `SUMMARIZE` or in-memory results).
#[derive(Clone, Debug)]
pub(crate) struct ColumnSummaryStat {
    pub(crate) name: String,
    pub(crate) col_type: String,
    pub(crate) min: String,
    pub(crate) max: String,
    pub(crate) approx_unique: String,
    pub(crate) avg: String,
    pub(crate) std: String,
    pub(crate) q25: String,
    pub(crate) q50: String,
    pub(crate) q75: String,
    pub(crate) count: u64,
    pub(crate) null_percentage: f64,
}

/// Visual distribution payload for a drilled-down column.
#[derive(Clone, Debug)]
pub(crate) enum ColumnDistribution {
    NumericHistogram {
        bins: Vec<u64>,
        min_label: String,
        max_label: String,
        peak_count: u64,
        non_null_count: u64,
    },
    TopValues {
        entries: Vec<(String, u64)>,
        non_null_count: u64,
    },
    Empty,
}

pub(crate) enum ProfilerBgResult {
    Summary(Result<Vec<ColumnSummaryStat>, String>),
    Distribution {
        col_name: String,
        result: Result<ColumnDistribution, String>,
    },
}

struct ActiveProfilerJob {
    label: String,
    started: Instant,
    interrupt_handle: Arc<duckdb::InterruptHandle>,
    rx: mpsc::Receiver<ProfilerBgResult>,
    handle: Option<JoinHandle<()>>,
}

impl ActiveProfilerJob {
    fn cancel_and_join(mut self) {
        self.interrupt_handle.interrupt();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Action returned by `ProfilerModalState::handle_key`.
pub(crate) enum ProfilerModalAction {
    None,
    Closed,
    InsertSummarizeSql(String),
}

/// State for the interactive Table & Column Stats Profiler modal (`i`).
pub(crate) struct ProfilerModalState {
    pub(crate) is_open: bool,
    pub(crate) source: Option<ProfilerSource>,
    pub(crate) sample_mode: bool,
    pub(crate) stats: Vec<ColumnSummaryStat>,
    pub(crate) table_state: TableState,
    pub(crate) distributions: HashMap<String, ColumnDistribution>,
    pub(crate) error_msg: Option<String>,
    pub(crate) dist_error_msg: Option<String>,
    active_job: Option<ActiveProfilerJob>,
}

impl ProfilerModalState {
    pub(crate) fn new() -> Self {
        Self {
            is_open: false,
            source: None,
            sample_mode: true,
            stats: Vec::new(),
            table_state: TableState::default(),
            distributions: HashMap::new(),
            error_msg: None,
            dist_error_msg: None,
            active_job: None,
        }
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.active_job.is_some()
    }

    pub(crate) fn close(&mut self) {
        if let Some(job) = self.active_job.take() {
            job.cancel_and_join();
        }
        self.is_open = false;
        self.error_msg = None;
        self.dist_error_msg = None;
    }

    pub(crate) fn selected_stat(&self) -> Option<&ColumnSummaryStat> {
        let idx = self.table_state.selected()?;
        self.stats.get(idx)
    }

    /// Opens the profiler for a database table, view, single column, or SQL query.
    pub(crate) fn open_for_source(&mut self, source: ProfilerSource, conn: &Connection) {
        if let Some(job) = self.active_job.take() {
            job.cancel_and_join();
        }
        self.is_open = true;
        self.sample_mode = true;
        self.stats.clear();
        self.table_state.select(None);
        self.distributions.clear();
        self.error_msg = None;
        self.dist_error_msg = None;
        self.source = Some(source);
        self.start_summary_job(conn);
    }

    /// Opens the profiler immediately from already-loaded in-memory Results rows (zero DB queries).
    pub(crate) fn open_from_in_memory(
        &mut self,
        label: String,
        col_names: &[String],
        rows: &[Vec<String>],
    ) {
        if let Some(job) = self.active_job.take() {
            job.cancel_and_join();
        }
        self.is_open = true;
        self.sample_mode = false;
        self.error_msg = None;
        self.dist_error_msg = None;
        self.source = Some(ProfilerSource::InMemory { label });
        let (stats, dists) = compute_in_memory_profile(col_names, rows);
        self.stats = stats;
        self.distributions = dists;
        if !self.stats.is_empty() {
            self.table_state.select(Some(0));
        } else {
            self.table_state.select(None);
        }
    }

    fn start_summary_job(&mut self, conn: &Connection) {
        let Some(source) = self.source.clone() else {
            return;
        };
        if matches!(source, ProfilerSource::InMemory { .. }) {
            return;
        }
        if let Some(job) = self.active_job.take() {
            job.cancel_and_join();
        }
        self.stats.clear();
        self.table_state.select(None);
        self.distributions.clear();
        self.error_msg = None;
        self.dist_error_msg = None;

        let sample_mode = self.sample_mode;
        let auto_dist_col = match &source {
            ProfilerSource::Table { single_column, .. } => single_column.clone(),
            _ => None,
        };

        // Session-scoped TEMP tables live only on the primary connection
        if source.is_temporary() {
            match run_summarize_on_conn(conn, &source, sample_mode) {
                Ok(stats) => {
                    if let Some(ref col) = auto_dist_col {
                        if let Some(st) = stats.first() {
                            if let Ok(dist) =
                                run_column_distribution_on_conn(conn, &source, st, sample_mode)
                            {
                                self.distributions.insert(col.clone(), dist);
                            }
                        }
                    }
                    self.stats = stats;
                    if !self.stats.is_empty() {
                        self.table_state.select(Some(0));
                    }
                }
                Err(e) => {
                    self.error_msg = Some(e);
                }
            }
            return;
        }

        match conn.try_clone() {
            Ok(bg_conn) => {
                let interrupt_handle = bg_conn.interrupt_handle();
                let (tx, rx) = mpsc::channel();
                let label = format!(
                    "Profiling {} ({})",
                    source.label(),
                    if sample_mode { "100k sample" } else { "full exact" }
                );
                let handle = std::thread::spawn(move || {
                    let res = run_summarize_on_conn(&bg_conn, &source, sample_mode);
                    let first_stat_for_auto = match (&res, &auto_dist_col) {
                        (Ok(stats), Some(_)) => stats.first().cloned(),
                        _ => None,
                    };
                    let _ = tx.send(ProfilerBgResult::Summary(res));
                    if let Some(st) = first_stat_for_auto {
                        let dist_res =
                            run_column_distribution_on_conn(&bg_conn, &source, &st, sample_mode);
                        let _ = tx.send(ProfilerBgResult::Distribution {
                            col_name: st.name,
                            result: dist_res,
                        });
                    }
                });
                self.active_job = Some(ActiveProfilerJob {
                    label,
                    started: Instant::now(),
                    interrupt_handle,
                    rx,
                    handle: Some(handle),
                });
            }
            Err(_) => match run_summarize_on_conn(conn, &source, sample_mode) {
                Ok(stats) => {
                    self.stats = stats;
                    if !self.stats.is_empty() {
                        self.table_state.select(Some(0));
                    }
                }
                Err(e) => {
                    self.error_msg = Some(e);
                }
            },
        }
    }

    pub(crate) fn start_distribution_for_selected(&mut self, conn: &Connection) {
        let Some(source) = self.source.clone() else {
            return;
        };
        if matches!(source, ProfilerSource::InMemory { .. }) {
            return;
        }
        let Some(stat) = self.selected_stat().cloned() else {
            return;
        };
        if self.distributions.contains_key(&stat.name) {
            return;
        }
        if let Some(job) = self.active_job.take() {
            job.cancel_and_join();
        }
        self.dist_error_msg = None;
        let sample_mode = self.sample_mode;

        if source.is_temporary() {
            match run_column_distribution_on_conn(conn, &source, &stat, sample_mode) {
                Ok(dist) => {
                    self.distributions.insert(stat.name, dist);
                }
                Err(e) => {
                    self.dist_error_msg = Some(e);
                }
            }
            return;
        }

        match conn.try_clone() {
            Ok(bg_conn) => {
                let interrupt_handle = bg_conn.interrupt_handle();
                let (tx, rx) = mpsc::channel();
                let col_name = stat.name.clone();
                let label = format!("Sampling distribution for '{}'", col_name);
                let handle = std::thread::spawn(move || {
                    let result =
                        run_column_distribution_on_conn(&bg_conn, &source, &stat, sample_mode);
                    let _ = tx.send(ProfilerBgResult::Distribution { col_name, result });
                });
                self.active_job = Some(ActiveProfilerJob {
                    label,
                    started: Instant::now(),
                    interrupt_handle,
                    rx,
                    handle: Some(handle),
                });
            }
            Err(_) => match run_column_distribution_on_conn(conn, &source, &stat, sample_mode) {
                Ok(dist) => {
                    self.distributions.insert(stat.name, dist);
                }
                Err(e) => {
                    self.dist_error_msg = Some(e);
                }
            },
        }
    }

    /// Non-blocking poll called from the main IDE loop to receive background profiler updates.
    pub(crate) fn poll_background(&mut self) {
        let mut disconnect = false;
        if let Some(job) = self.active_job.as_mut() {
            loop {
                match job.rx.try_recv() {
                    Ok(ProfilerBgResult::Summary(res)) => match res {
                        Ok(stats) => {
                            self.stats = stats;
                            self.error_msg = None;
                            if !self.stats.is_empty() {
                                self.table_state.select(Some(0));
                            } else {
                                self.table_state.select(None);
                            }
                        }
                        Err(e) => {
                            self.error_msg = Some(e);
                        }
                    },
                    Ok(ProfilerBgResult::Distribution { col_name, result }) => match result {
                        Ok(dist) => {
                            self.distributions.insert(col_name, dist);
                            self.dist_error_msg = None;
                        }
                        Err(e) => {
                            self.dist_error_msg = Some(e);
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnect = true;
                        break;
                    }
                }
            }
        }
        if disconnect {
            if let Some(mut job) = self.active_job.take() {
                if let Some(h) = job.handle.take() {
                    let _ = h.join();
                }
            }
        }
    }

    pub(crate) fn handle_key(
        &mut self,
        key: KeyEvent,
        conn: &Connection,
    ) -> ProfilerModalAction {
        match key.code {
            KeyCode::Esc => {
                if let Some(job) = self.active_job.take() {
                    job.cancel_and_join();
                    if self.stats.is_empty() {
                        self.is_open = false;
                        return ProfilerModalAction::Closed;
                    }
                    self.dist_error_msg = Some("Cancelled.".to_string());
                    return ProfilerModalAction::None;
                }
                self.close();
                ProfilerModalAction::Closed
            }
            KeyCode::Char('i') | KeyCode::Char('I') => {
                self.close();
                ProfilerModalAction::Closed
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.stats.is_empty() {
                    let cur = self.table_state.selected().unwrap_or(0);
                    let next = (cur + 1).min(self.stats.len().saturating_sub(1));
                    self.table_state.select(Some(next));
                    self.dist_error_msg = None;
                }
                ProfilerModalAction::None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if !self.stats.is_empty() {
                    let cur = self.table_state.selected().unwrap_or(0);
                    self.table_state.select(Some(cur.saturating_sub(1)));
                    self.dist_error_msg = None;
                }
                ProfilerModalAction::None
            }
            KeyCode::PageDown => {
                if !self.stats.is_empty() {
                    let cur = self.table_state.selected().unwrap_or(0);
                    let next = (cur + 8).min(self.stats.len().saturating_sub(1));
                    self.table_state.select(Some(next));
                    self.dist_error_msg = None;
                }
                ProfilerModalAction::None
            }
            KeyCode::PageUp => {
                if !self.stats.is_empty() {
                    let cur = self.table_state.selected().unwrap_or(0);
                    self.table_state.select(Some(cur.saturating_sub(8)));
                    self.dist_error_msg = None;
                }
                ProfilerModalAction::None
            }
            KeyCode::Home => {
                if !self.stats.is_empty() {
                    self.table_state.select(Some(0));
                    self.dist_error_msg = None;
                }
                ProfilerModalAction::None
            }
            KeyCode::End => {
                if !self.stats.is_empty() {
                    self.table_state
                        .select(Some(self.stats.len().saturating_sub(1)));
                    self.dist_error_msg = None;
                }
                ProfilerModalAction::None
            }
            KeyCode::Enter | KeyCode::Char('d') | KeyCode::Char('D') => {
                self.start_distribution_for_selected(conn);
                ProfilerModalAction::None
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                if !matches!(self.source, Some(ProfilerSource::InMemory { .. })) {
                    self.sample_mode = !self.sample_mode;
                    self.start_summary_job(conn);
                }
                ProfilerModalAction::None
            }
            KeyCode::Char('q') | KeyCode::Char('Q') => {
                if let Some(ref src) = self.source {
                    if let Some(sql) = src.build_summarize_editor_sql(self.sample_mode) {
                        self.close();
                        return ProfilerModalAction::InsertSummarizeSql(sql);
                    }
                }
                ProfilerModalAction::None
            }
            _ => ProfilerModalAction::None,
        }
    }

    pub(crate) fn render(&mut self, f: &mut Frame) {
        let area = f.area();
        let width = area.width.saturating_sub(4).clamp(64, 134);
        let height = area.height.saturating_sub(4).clamp(18, 38);
        let popup_area = Rect {
            x: area.x + area.width.saturating_sub(width) / 2,
            y: area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        };
        f.render_widget(Clear, popup_area);

        let src_label = self
            .source
            .as_ref()
            .map(|s| s.label().to_string())
            .unwrap_or_else(|| "Dataset".to_string());
        let mode_badge = if matches!(self.source, Some(ProfilerSource::InMemory { .. })) {
            "Loaded Page".to_string()
        } else if self.sample_mode {
            "100k Sample | 'f' Full".to_string()
        } else {
            "Full Exact | 'f' 100k".to_string()
        };
        let row_count_hint = self
            .stats
            .first()
            .map(|s| format!(" • {} rows, {} cols", format_int_commas(s.count), self.stats.len()))
            .unwrap_or_default();

        let title = format!(
            " 📊 Column Profiler: {} [{}]{} ",
            src_label, mode_badge, row_count_hint
        );
        let footer = if self.active_job.is_some() {
            " Esc: Cancel running profile "
        } else {
            " ↑/↓: Column | Enter: Distribution Chart | f: Toggle Sample/Full | q: Open SUMMARIZE SQL | Esc: Close "
        };

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Cyan))
            .style(Style::default().bg(Color::Rgb(16, 20, 28)))
            .title(Line::from(Span::styled(
                title,
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )))
            .title_bottom(
                Line::from(Span::styled(footer, Style::default().fg(Color::DarkGray)))
                    .alignment(Alignment::Center),
            );
        let inner = block.inner(popup_area);
        f.render_widget(block, popup_area);

        if inner.height < 6 || inner.width < 30 {
            return;
        }

        // Full-modal loading view while initial SUMMARIZE is running
        if self.stats.is_empty() {
            if let Some(ref job) = self.active_job {
                let elapsed = job.started.elapsed();
                let frame = SPINNER_FRAMES[((elapsed.as_millis() / 80) as usize) % SPINNER_FRAMES.len()];
                let msg = vec![
                    Line::from(""),
                    Line::from(""),
                    Line::from(Span::styled(
                        format!("{} {}... ({:.1}s)", frame, job.label, elapsed.as_secs_f64()),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(
                        "Running DuckDB SUMMARIZE in background — press Esc to cancel.",
                        Style::default().fg(Color::DarkGray),
                    )),
                ];
                f.render_widget(Paragraph::new(msg).alignment(Alignment::Center), inner);
                return;
            }
            if let Some(ref err) = self.error_msg {
                let msg = vec![
                    Line::from(""),
                    Line::from(Span::styled(
                        "⚠ Profiling failed",
                        Style::default()
                            .fg(Color::LightRed)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(err.clone(), Style::default().fg(Color::White))),
                ];
                f.render_widget(
                    Paragraph::new(msg)
                        .alignment(Alignment::Center)
                        .wrap(Wrap { trim: false }),
                    inner,
                );
                return;
            }
            f.render_widget(
                Paragraph::new("No columns returned for profiling.")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::DarkGray)),
                inner,
            );
            return;
        }

        let detail_h = if inner.height >= 20 { 10 } else { 8 };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(6), Constraint::Length(detail_h)])
            .split(inner);

        // Top pane: Column overview table
        let header = Row::new(vec![
            Cell::from("Column").style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Cell::from("Type").style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Cell::from("Null %").style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Cell::from("Distinct").style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Cell::from("Min").style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Cell::from("Median (p50)").style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Cell::from("Max").style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        ])
        .bottom_margin(0);

        let rows: Vec<Row> = self
            .stats
            .iter()
            .map(|st| {
                let (bar, null_color) = format_null_bar(st.null_percentage, 6);
                let has_dist = self.distributions.contains_key(&st.name);
                let name_display = if has_dist {
                    format!("● {}", st.name)
                } else {
                    format!("  {}", st.name)
                };
                Row::new(vec![
                    Cell::from(name_display).style(Style::default().fg(Color::White)),
                    Cell::from(truncate_cell(&st.col_type, 13))
                        .style(column_data_type_style(&st.col_type)),
                    Cell::from(format!("{} {:>5.1}%", bar, st.null_percentage))
                        .style(Style::default().fg(null_color)),
                    Cell::from(truncate_cell(&st.approx_unique, 10))
                        .style(Style::default().fg(Color::White)),
                    Cell::from(truncate_cell(&st.min, 16))
                        .style(Style::default().fg(Color::Gray)),
                    Cell::from(truncate_cell(&st.q50, 14))
                        .style(Style::default().fg(Color::Yellow)),
                    Cell::from(truncate_cell(&st.max, 16))
                        .style(Style::default().fg(Color::Gray)),
                ])
            })
            .collect();

        let table = Table::new(
            rows,
            [
                Constraint::Percentage(23),
                Constraint::Length(14),
                Constraint::Length(14),
                Constraint::Length(10),
                Constraint::Percentage(15),
                Constraint::Percentage(12),
                Constraint::Percentage(15),
            ],
        )
        .header(header)
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");

        f.render_stateful_widget(table, chunks[0], &mut self.table_state);

        // Bottom pane: Selected column detail + visual distribution chart
        let selected_stat = self.selected_stat().cloned();
        let detail_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(Line::from(Span::styled(
                selected_stat
                    .as_ref()
                    .map(|s| format!(" Column Detail: {} ({}) ", s.name, s.col_type))
                    .unwrap_or_else(|| " Column Detail ".to_string()),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
        let detail_inner = detail_block.inner(chunks[1]);
        f.render_widget(detail_block, chunks[1]);

        let Some(st) = selected_stat else {
            return;
        };

        let detail_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
            .split(detail_inner);

        // Left: Quantiles & summary stats card
        let (null_bar, null_color) = format_null_bar(st.null_percentage, 10);
        let left_lines = vec![
            Line::from(vec![
                Span::styled("  Rows: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format_int_commas(st.count),
                    Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
                ),
                Span::styled("   Distinct: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    st.approx_unique.clone(),
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Nulls: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format!("{} {:.2}%", null_bar, st.null_percentage),
                    Style::default().fg(null_color),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Min:   ", Style::default().fg(Color::DarkGray)),
                Span::styled(truncate_cell(&st.min, 32), Style::default().fg(Color::White)),
            ]),
            Line::from(vec![
                Span::styled("  Max:   ", Style::default().fg(Color::DarkGray)),
                Span::styled(truncate_cell(&st.max, 32), Style::default().fg(Color::White)),
            ]),
            Line::from(vec![
                Span::styled("  Q25 / Med / Q75: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format!(
                        "{} / {} / {}",
                        truncate_cell(&st.q25, 10),
                        truncate_cell(&st.q50, 10),
                        truncate_cell(&st.q75, 10)
                    ),
                    Style::default().fg(Color::Yellow),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Avg / StdDev:    ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format!(
                        "{} / {}",
                        truncate_cell(&st.avg, 12),
                        truncate_cell(&st.std, 12)
                    ),
                    Style::default().fg(Color::LightGreen),
                ),
            ]),
        ];
        f.render_widget(Paragraph::new(left_lines), detail_cols[0]);

        // Right: Visual Distribution (ASCII Sparkline Histogram or Top-N frequency bars)
        let right_lines: Vec<Line<'static>> = if let Some(dist) = self.distributions.get(&st.name) {
            render_distribution_lines(dist, detail_cols[1].width as usize)
        } else if let Some(ref job) = self.active_job {
            let elapsed = job.started.elapsed();
            let frame =
                SPINNER_FRAMES[((elapsed.as_millis() / 80) as usize) % SPINNER_FRAMES.len()];
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  {} {}... ({:.1}s)", frame, job.label, elapsed.as_secs_f64()),
                    Style::default().fg(Color::Cyan),
                )),
            ]
        } else if let Some(ref derr) = self.dist_error_msg {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  ⚠ {}", truncate_cell(derr, 52)),
                    Style::default().fg(Color::LightRed),
                )),
            ]
        } else {
            vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled("  Press ", Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        "Enter",
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        " to load ASCII histogram / top values",
                        Style::default().fg(Color::DarkGray),
                    ),
                ]),
                Line::from(Span::styled(
                    "  (Single-column pruned query — cached per column)",
                    Style::default().fg(Color::DarkGray),
                )),
            ]
        };
        f.render_widget(Paragraph::new(right_lines), detail_cols[1]);
    }
}

/// Formats a visual null-percentage progress bar (`██░░░░`) and severity color.
pub(crate) fn format_null_bar(null_pct: f64, width: usize) -> (String, Color) {
    let clamped = null_pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * (width as f64)).round() as usize;
    let filled = filled.min(width);
    let bar = format!("{}{}", "█".repeat(filled), "░".repeat(width - filled));
    let color = if clamped <= 0.001 {
        Color::Green
    } else if clamped < 50.0 {
        Color::Yellow
    } else {
        Color::LightRed
    };
    (bar, color)
}

/// Renders an array of histogram bucket counts as a crisp Unicode sparkline (`▁▂▄█▇▃▁`).
pub(crate) fn render_sparkline(bins: &[u64]) -> String {
    let max_val = bins.iter().copied().max().unwrap_or(0);
    if max_val == 0 {
        return "·".repeat(bins.len());
    }
    bins.iter()
        .map(|&v| {
            if v == 0 {
                '·'
            } else {
                let idx = (((v as f64) / (max_val as f64)) * ((SPARK_BARS.len() - 1) as f64))
                    .round() as usize;
                SPARK_BARS[idx.min(SPARK_BARS.len() - 1)]
            }
        })
        .collect()
}

fn render_distribution_lines(dist: &ColumnDistribution, avail_width: usize) -> Vec<Line<'static>> {
    match dist {
        ColumnDistribution::NumericHistogram {
            bins,
            min_label,
            max_label,
            peak_count,
            non_null_count,
        } => {
            // Double each bin char for readability if space permits
            let spark_raw = render_sparkline(bins);
            let spark = if avail_width >= 42 {
                spark_raw
                    .chars()
                    .map(|c| format!("{}{}", c, c))
                    .collect::<String>()
            } else {
                spark_raw
            };
            vec![
                Line::from(vec![
                    Span::styled(
                        "  Distribution (16-bin histogram) ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "[{} non-null, peak {}]",
                            format_int_commas(*non_null_count),
                            format_int_commas(*peak_count)
                        ),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        spark,
                        Style::default()
                            .fg(Color::LightCyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("  ▲ ", Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        truncate_cell(min_label, 18),
                        Style::default().fg(Color::Gray),
                    ),
                    Span::styled("  ──▶  ", Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        truncate_cell(max_label, 18),
                        Style::default().fg(Color::Gray),
                    ),
                ]),
            ]
        }
        ColumnDistribution::TopValues {
            entries,
            non_null_count,
        } => {
            let max_cnt = entries.iter().map(|(_, c)| *c).max().unwrap_or(1).max(1);
            let bar_w = if avail_width >= 54 { 14 } else { 10 };
            let mut lines = vec![Line::from(vec![
                Span::styled(
                    "  Top Values ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("({} non-null)", format_int_commas(*non_null_count)),
                    Style::default().fg(Color::DarkGray),
                ),
            ])];
            for (val, cnt) in entries.iter().take(6) {
                let filled = (((*cnt as f64) / (max_cnt as f64)) * (bar_w as f64))
                    .round()
                    .max(1.0) as usize;
                let filled = filled.min(bar_w);
                let pct = if *non_null_count > 0 {
                    (*cnt as f64) * 100.0 / (*non_null_count as f64)
                } else {
                    0.0
                };
                let bar = format!("{}{}", "█".repeat(filled), "░".repeat(bar_w - filled));
                let val_w = avail_width.saturating_sub(bar_w + 22).max(8);
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(bar, Style::default().fg(Color::LightBlue)),
                    Span::raw(" "),
                    Span::styled(
                        format!("{:<width$}", truncate_cell(val, val_w), width = val_w),
                        Style::default().fg(Color::White),
                    ),
                    Span::styled(
                        format!(" {:>6} ({:>4.1}%)", format_compact_int(*cnt), pct),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]));
            }
            lines
        }
        ColumnDistribution::Empty => vec![
            Line::from(""),
            Line::from(Span::styled(
                "  All values are NULL (no distribution to chart).",
                Style::default().fg(Color::DarkGray),
            )),
        ],
    }
}

fn is_numeric_sql_type(col_type: &str) -> bool {
    let up = col_type.trim().to_ascii_uppercase();
    let base = up
        .split(|c: char| c == '(' || c == '[' || c.is_whitespace())
        .next()
        .unwrap_or(&up);
    matches!(
        base,
        "TINYINT"
            | "INT1"
            | "SMALLINT"
            | "INT2"
            | "INTEGER"
            | "INT"
            | "INT4"
            | "BIGINT"
            | "INT8"
            | "HUGEINT"
            | "UTINYINT"
            | "USMALLINT"
            | "UINTEGER"
            | "UBIGINT"
            | "UHUGEINT"
            | "FLOAT"
            | "FLOAT4"
            | "REAL"
            | "DOUBLE"
            | "FLOAT8"
            | "DECIMAL"
            | "NUMERIC"
    )
}

fn is_temporal_sql_type(col_type: &str) -> bool {
    let up = col_type.trim().to_ascii_uppercase();
    let base = up
        .split(|c: char| c == '(' || c == '[' || c.is_whitespace())
        .next()
        .unwrap_or(&up);
    matches!(
        base,
        "DATE" | "TIMESTAMP" | "TIMESTAMPTZ" | "TIMESTAMP_S" | "TIMESTAMP_MS" | "TIMESTAMP_NS"
    )
}

/// Runs DuckDB `SUMMARIZE` on `source` (using `LIMIT 100000` in sample mode) and parses all 12 metrics.
pub(crate) fn run_summarize_on_conn(
    conn: &Connection,
    source: &ProfilerSource,
    sample_mode: bool,
) -> Result<Vec<ColumnSummaryStat>, String> {
    if let Some(db) = source.target_database() {
        if !db.is_empty() {
            let _ = conn.execute_batch(&format!("USE {};", quote_ident(db)));
        }
    }
    let rel = source
        .build_relation_sql(sample_mode)
        .ok_or_else(|| "Unable to construct profile query for source.".to_string())?;
    let sql = format!(
        "SELECT \
            CAST(column_name AS VARCHAR), \
            CAST(column_type AS VARCHAR), \
            CAST(min AS VARCHAR), \
            CAST(max AS VARCHAR), \
            CAST(approx_unique AS VARCHAR), \
            CAST(avg AS VARCHAR), \
            CAST(std AS VARCHAR), \
            CAST(q25 AS VARCHAR), \
            CAST(q50 AS VARCHAR), \
            CAST(q75 AS VARCHAR), \
            COALESCE(TRY_CAST(count AS BIGINT), 0), \
            COALESCE(TRY_CAST(REPLACE(CAST(null_percentage AS VARCHAR), '%', '') AS DOUBLE), 0.0) \
         FROM (SUMMARIZE {rel})"
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| redact_connection_credentials(&e.to_string()))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| redact_connection_credentials(&e.to_string()))?;

    let mut stats = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| redact_connection_credentials(&e.to_string()))?
    {
        let cell = |idx: usize| -> String {
            row.get::<_, Option<String>>(idx)
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        let clean_opt = |s: String| -> String {
            if s == "NULL" || s.is_empty() {
                "—".to_string()
            } else {
                s
            }
        };
        let count = row.get::<_, i64>(10).unwrap_or(0).max(0) as u64;
        let null_percentage = row.get::<_, f64>(11).unwrap_or(0.0);

        stats.push(ColumnSummaryStat {
            name: cell(0),
            col_type: cell(1),
            min: clean_opt(cell(2)),
            max: clean_opt(cell(3)),
            approx_unique: clean_opt(cell(4)),
            avg: clean_opt(cell(5)),
            std: clean_opt(cell(6)),
            q25: clean_opt(cell(7)),
            q50: clean_opt(cell(8)),
            q75: clean_opt(cell(9)),
            count,
            null_percentage,
        });
    }
    Ok(stats)
}

/// Computes a single-column visual distribution (16-bin numeric/temporal histogram or Top-6 frequency bars).
pub(crate) fn run_column_distribution_on_conn(
    conn: &Connection,
    source: &ProfilerSource,
    stat: &ColumnSummaryStat,
    sample_mode: bool,
) -> Result<ColumnDistribution, String> {
    if let Some(db) = source.target_database() {
        if !db.is_empty() {
            let _ = conn.execute_batch(&format!("USE {};", quote_ident(db)));
        }
    }
    let from_single = source
        .build_single_column_from_sql(&stat.name, sample_mode)
        .ok_or_else(|| "Unable to build single-column distribution query.".to_string())?;

    let distinct_est = stat.approx_unique.trim().parse::<u64>().unwrap_or(0);
    let use_histogram = (is_numeric_sql_type(&stat.col_type) || is_temporal_sql_type(&stat.col_type))
        && distinct_est > 8;

    if use_histogram {
        let val_expr = if is_temporal_sql_type(&stat.col_type) {
            "EPOCH(TRY_CAST(__v AS TIMESTAMP))"
        } else {
            "TRY_CAST(__v AS DOUBLE)"
        };
        let sql = format!(
            "WITH __src AS (SELECT {val_expr} AS v FROM {from_single} WHERE __v IS NOT NULL), \
             __bounds AS (SELECT MIN(v) AS lo, MAX(v) AS hi, COUNT(*)::BIGINT AS n FROM __src WHERE v IS NOT NULL) \
             SELECT CASE WHEN b.hi <= b.lo THEN 0 \
                         ELSE LEAST(15, GREATEST(0, CAST(FLOOR((s.v - b.lo) / (b.hi - b.lo) * 16) AS INTEGER))) \
                    END AS bin_idx, \
                    COUNT(*)::BIGINT AS cnt, b.n \
             FROM __src s, __bounds b \
             WHERE s.v IS NOT NULL \
             GROUP BY bin_idx, b.n \
             ORDER BY bin_idx",
        );

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| redact_connection_credentials(&e.to_string()))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| redact_connection_credentials(&e.to_string()))?;

        let mut bins = vec![0u64; 16];
        let mut non_null_count = 0u64;
        let mut peak_count = 0u64;
        while let Some(row) = rows
            .next()
            .map_err(|e| redact_connection_credentials(&e.to_string()))?
        {
            let idx = row.get::<_, i64>(0).unwrap_or(0).clamp(0, 15) as usize;
            let cnt = row.get::<_, i64>(1).unwrap_or(0).max(0) as u64;
            let tot = row.get::<_, i64>(2).unwrap_or(0).max(0) as u64;
            bins[idx] = cnt;
            peak_count = peak_count.max(cnt);
            non_null_count = tot;
        }
        if non_null_count == 0 {
            return Ok(ColumnDistribution::Empty);
        }
        return Ok(ColumnDistribution::NumericHistogram {
            bins,
            min_label: stat.min.clone(),
            max_label: stat.max.clone(),
            peak_count,
            non_null_count,
        });
    }

    let sql = format!(
        "WITH __src AS (SELECT CAST(__v AS VARCHAR) AS v FROM {from_single} WHERE __v IS NOT NULL), \
         __tot AS (SELECT COUNT(*)::BIGINT AS n FROM __src) \
         SELECT s.v, COUNT(*)::BIGINT AS cnt, t.n \
         FROM __src s, __tot t \
         GROUP BY s.v, t.n \
         ORDER BY cnt DESC, s.v ASC \
         LIMIT 6",
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| redact_connection_credentials(&e.to_string()))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| redact_connection_credentials(&e.to_string()))?;

    let mut entries = Vec::new();
    let mut non_null_count = 0u64;
    while let Some(row) = rows
        .next()
        .map_err(|e| redact_connection_credentials(&e.to_string()))?
    {
        let val = row.get::<_, String>(0).unwrap_or_default();
        let cnt = row.get::<_, i64>(1).unwrap_or(0).max(0) as u64;
        let tot = row.get::<_, i64>(2).unwrap_or(0).max(0) as u64;
        entries.push((val, cnt));
        non_null_count = tot;
    }
    if entries.is_empty() {
        Ok(ColumnDistribution::Empty)
    } else {
        Ok(ColumnDistribution::TopValues {
            entries,
            non_null_count,
        })
    }
}

/// Computes column stats and distributions purely in-memory from loaded Results grid rows.
pub(crate) fn compute_in_memory_profile(
    col_names: &[String],
    rows: &[Vec<String>],
) -> (Vec<ColumnSummaryStat>, HashMap<String, ColumnDistribution>) {
    let total = rows.len() as u64;
    let mut stats = Vec::with_capacity(col_names.len());
    let mut dists = HashMap::new();

    for (ci, name) in col_names.iter().enumerate() {
        let mut nulls = 0u64;
        let mut freq: HashMap<&str, u64> = HashMap::new();
        let mut nums: Vec<f64> = Vec::new();
        let mut all_numeric = true;
        let mut min_str: Option<&str> = None;
        let mut max_str: Option<&str> = None;

        for r in rows {
            let val = r.get(ci).map(|s| s.as_str()).unwrap_or("NULL");
            if val == "NULL" || val.is_empty() {
                nulls += 1;
                continue;
            }
            *freq.entry(val).or_insert(0) += 1;
            min_str = Some(match min_str {
                Some(m) if val < m => val,
                Some(m) => m,
                None => val,
            });
            max_str = Some(match max_str {
                Some(m) if val > m => val,
                Some(m) => m,
                None => val,
            });
            if all_numeric {
                if let Ok(v) = val.parse::<f64>() {
                    if v.is_finite() {
                        nums.push(v);
                    } else {
                        all_numeric = false;
                    }
                } else {
                    all_numeric = false;
                }
            }
        }

        let non_null = total.saturating_sub(nulls);
        let null_percentage = if total > 0 {
            (nulls as f64) * 100.0 / (total as f64)
        } else {
            0.0
        };
        let distinct = freq.len() as u64;

        let (col_type, min, max, avg, std, q25, q50, q75, dist) =
            if all_numeric && !nums.is_empty() {
                nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let lo = nums[0];
                let hi = nums[nums.len() - 1];
                let mean = nums.iter().sum::<f64>() / (nums.len() as f64);
                let var = nums
                    .iter()
                    .map(|x| (x - mean).powi(2))
                    .sum::<f64>()
                    / (nums.len() as f64);
                let sd = var.sqrt();
                let p = |q: f64| -> f64 {
                    let idx = ((nums.len().saturating_sub(1)) as f64 * q).round() as usize;
                    nums[idx.min(nums.len() - 1)]
                };
                let dist = if distinct > 8 && hi > lo {
                    let mut bins = vec![0u64; 16];
                    let mut peak = 0u64;
                    for &v in &nums {
                        let bi = (((v - lo) / (hi - lo)) * 16.0).floor() as i64;
                        let bi = bi.clamp(0, 15) as usize;
                        bins[bi] += 1;
                        peak = peak.max(bins[bi]);
                    }
                    ColumnDistribution::NumericHistogram {
                        bins,
                        min_label: format_float_short(lo),
                        max_label: format_float_short(hi),
                        peak_count: peak,
                        non_null_count: non_null,
                    }
                } else {
                    let mut entries: Vec<(String, u64)> =
                        freq.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    entries.truncate(6);
                    ColumnDistribution::TopValues {
                        entries,
                        non_null_count: non_null,
                    }
                };
                (
                    "NUMERIC".to_string(),
                    format_float_short(lo),
                    format_float_short(hi),
                    format_float_short(mean),
                    format_float_short(sd),
                    format_float_short(p(0.25)),
                    format_float_short(p(0.50)),
                    format_float_short(p(0.75)),
                    dist,
                )
            } else {
                let mut entries: Vec<(String, u64)> =
                    freq.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                entries.truncate(6);
                let dist = if entries.is_empty() {
                    ColumnDistribution::Empty
                } else {
                    ColumnDistribution::TopValues {
                        entries,
                        non_null_count: non_null,
                    }
                };
                (
                    "VARCHAR".to_string(),
                    min_str.unwrap_or("—").to_string(),
                    max_str.unwrap_or("—").to_string(),
                    "—".to_string(),
                    "—".to_string(),
                    "—".to_string(),
                    "—".to_string(),
                    "—".to_string(),
                    dist,
                )
            };

        dists.insert(name.clone(), dist);
        stats.push(ColumnSummaryStat {
            name: name.clone(),
            col_type,
            min,
            max,
            approx_unique: distinct.to_string(),
            avg,
            std,
            q25,
            q50,
            q75,
            count: total,
            null_percentage,
        });
    }

    (stats, dists)
}

fn format_float_short(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        format!("{:.2}", v)
    }
}

fn format_int_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_compact_int(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", (n as f64) / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{:.1}k", (n as f64) / 1_000.0)
    } else {
        format_int_commas(n)
    }
}

fn truncate_cell(s: &str, max_chars: usize) -> String {
    let clean = s.replace('\n', " ");
    if clean.chars().count() > max_chars && max_chars > 1 {
        format!(
            "{}…",
            clean.chars().take(max_chars - 1).collect::<String>()
        )
    } else {
        clean
    }
}
