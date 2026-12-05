use anyhow::{Context, Result};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap},
};
use std::path::{Path, PathBuf};

use super::input::{
    delete_char_at_cursor, delete_char_before_cursor, insert_char_at_cursor, paste_single_line,
    render_text_with_cursor,
};
use crate::sql_utils::quote_literal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportFormat {
    Csv,
    Parquet,
    Json,
    Ndjson,
    ClipboardTsv,
}

impl ExportFormat {
    pub(crate) const ALL: [ExportFormat; 5] = [
        ExportFormat::Csv,
        ExportFormat::Parquet,
        ExportFormat::Json,
        ExportFormat::Ndjson,
        ExportFormat::ClipboardTsv,
    ];

    pub(crate) fn label(&self) -> &'static str {
        match self {
            ExportFormat::Csv => "CSV",
            ExportFormat::Parquet => "Parquet",
            ExportFormat::Json => "JSON",
            ExportFormat::Ndjson => "NDJSON",
            ExportFormat::ClipboardTsv => "Clipboard (TSV)",
        }
    }

    pub(crate) fn extension(&self) -> Option<&'static str> {
        match self {
            ExportFormat::Csv => Some("csv"),
            ExportFormat::Parquet => Some("parquet"),
            ExportFormat::Json => Some("json"),
            ExportFormat::Ndjson => Some("jsonl"),
            ExportFormat::ClipboardTsv => None,
        }
    }

    pub(crate) fn next(&self) -> Self {
        let idx = Self::ALL.iter().position(|f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub(crate) fn prev(&self) -> Self {
        let idx = Self::ALL.iter().position(|f| f == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportScope {
    FullQuery,
    CurrentPage,
}

impl ExportScope {
    pub(crate) fn toggle(&self) -> Self {
        match self {
            ExportScope::FullQuery => ExportScope::CurrentPage,
            ExportScope::CurrentPage => ExportScope::FullQuery,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExportRequest {
    pub(crate) format: ExportFormat,
    pub(crate) scope: ExportScope,
    pub(crate) output_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub(crate) struct ExportModalState {
    pub(crate) is_open: bool,
    pub(crate) format: ExportFormat,
    pub(crate) scope: ExportScope,
    pub(crate) can_full_query: bool,
    pub(crate) loaded_row_count: usize,
    pub(crate) active_field: usize, // 0=Format, 1=Scope, 2=Directory, 3=Filename
    pub(crate) directory: String,
    pub(crate) directory_cursor: usize,
    pub(crate) filename: String,
    pub(crate) filename_cursor: usize,
    pub(crate) preset_dirs: Vec<(String, PathBuf)>,
    pub(crate) preset_index: usize,
    // Inline interactive directory picker state
    pub(crate) browsing_dir: bool,
    pub(crate) browse_cwd: PathBuf,
    pub(crate) browse_entries: Vec<(String, PathBuf)>,
    pub(crate) browse_state: ListState,
    pub(crate) show_hidden_dirs: bool,
    pub(crate) error_msg: Option<String>,
}

impl ExportModalState {
    pub(crate) fn new() -> Self {
        Self {
            is_open: false,
            format: ExportFormat::Csv,
            scope: ExportScope::FullQuery,
            can_full_query: false,
            loaded_row_count: 0,
            active_field: 0,
            directory: String::new(),
            directory_cursor: 0,
            filename: String::new(),
            filename_cursor: 0,
            preset_dirs: Vec::new(),
            preset_index: 0,
            browsing_dir: false,
            browse_cwd: PathBuf::from("."),
            browse_entries: Vec::new(),
            browse_state: ListState::default(),
            show_hidden_dirs: false,
            error_msg: None,
        }
    }

    pub(crate) fn open(
        &mut self,
        queries_dir: &Path,
        project_dir: &Path,
        loaded_row_count: usize,
        can_full_query: bool,
    ) {
        self.is_open = true;
        self.loaded_row_count = loaded_row_count;
        self.can_full_query = can_full_query;
        self.scope = if can_full_query {
            ExportScope::FullQuery
        } else {
            ExportScope::CurrentPage
        };
        if self.format == ExportFormat::ClipboardTsv {
            self.scope = ExportScope::CurrentPage;
        }
        self.active_field = 0;
        self.browsing_dir = false;
        self.error_msg = None;

        // Build useful directory presets
        let mut presets: Vec<(String, PathBuf)> = Vec::new();
        let abs_queries = std::fs::canonicalize(queries_dir).unwrap_or_else(|_| queries_dir.to_path_buf());
        presets.push(("queries/".to_string(), abs_queries.clone()));

        let abs_proj = std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
        if abs_proj != abs_queries {
            presets.push(("project root".to_string(), abs_proj));
        }
        if let Ok(cwd) = std::env::current_dir() {
            if !presets.iter().any(|(_, p)| *p == cwd) {
                presets.push(("current dir".to_string(), cwd));
            }
        }
        if let Some(home) = home_dir_path() {
            let downloads = home.join("Downloads");
            if downloads.is_dir() && !presets.iter().any(|(_, p)| *p == downloads) {
                presets.push(("~/Downloads".to_string(), downloads));
            }
            if home.is_dir() && !presets.iter().any(|(_, p)| *p == home) {
                presets.push(("~".to_string(), home));
            }
        }
        self.preset_dirs = presets;
        self.preset_index = 0;

        // Preserve user's last chosen directory if still non-empty; otherwise default to queries_dir
        if self.directory.trim().is_empty() {
            self.directory = abs_queries.to_string_lossy().to_string();
        }
        self.directory_cursor = self.directory.chars().count();

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let ext = self.format.extension().unwrap_or("csv");
        self.filename = format!("export_{}.{}", ts, ext);
        self.filename_cursor = self.filename.chars().count();
    }

    pub(crate) fn close(&mut self) {
        self.is_open = false;
        self.browsing_dir = false;
        self.error_msg = None;
    }

    fn sync_filename_extension(&mut self) {
        let Some(new_ext) = self.format.extension() else {
            return;
        };
        let trimmed = self.filename.trim();
        if trimmed.is_empty() {
            return;
        }
        let stem = trimmed
            .strip_suffix(".csv")
            .or_else(|| trimmed.strip_suffix(".parquet"))
            .or_else(|| trimmed.strip_suffix(".json"))
            .or_else(|| trimmed.strip_suffix(".jsonl"))
            .or_else(|| trimmed.strip_suffix(".ndjson"))
            .unwrap_or(trimmed);
        self.filename = format!("{}.{}", stem, new_ext);
        self.filename_cursor = self.filename.chars().count();
    }

    pub(crate) fn resolved_directory(&self) -> PathBuf {
        expand_tilde_path(self.directory.trim())
    }

    pub(crate) fn resolved_output_path(&self) -> Option<PathBuf> {
        if self.format == ExportFormat::ClipboardTsv {
            return None;
        }
        let fname = self.filename.trim();
        if fname.is_empty() {
            return None;
        }
        let fname_path = Path::new(fname);
        if fname_path.is_absolute() {
            Some(fname_path.to_path_buf())
        } else {
            Some(self.resolved_directory().join(fname))
        }
    }

    pub(crate) fn enter_directory_browser(&mut self) {
        let start = self.resolved_directory();
        let valid_dir = if start.is_dir() {
            std::fs::canonicalize(&start).unwrap_or(start)
        } else if let Some(parent) = start.parent().filter(|p| p.is_dir()) {
            std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf())
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        self.browse_cwd = valid_dir;
        self.refresh_browse_entries();
        self.browsing_dir = true;
        self.error_msg = None;
    }

    fn refresh_browse_entries(&mut self) {
        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        if let Some(parent) = self.browse_cwd.parent() {
            entries.push(("..  (parent directory)".to_string(), parent.to_path_buf()));
        }
        let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
        if let Ok(read_dir) = std::fs::read_dir(&self.browse_cwd) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if !self.show_hidden_dirs && name.starts_with('.') {
                        continue;
                    }
                    subdirs.push((format!("📁 {}/", name), path));
                }
            }
        }
        subdirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        entries.extend(subdirs);
        self.browse_entries = entries;
        if self.browse_entries.is_empty() {
            self.browse_state.select(None);
        } else {
            self.browse_state.select(Some(0));
        }
    }

    pub(crate) fn paste_text(&mut self, text: &str) {
        if self.browsing_dir || self.format == ExportFormat::ClipboardTsv {
            return;
        }
        match self.active_field {
            2 => paste_single_line(&mut self.directory, &mut self.directory_cursor, text),
            3 => paste_single_line(&mut self.filename, &mut self.filename_cursor, text),
            _ => {}
        }
    }

    /// Handles a key event inside the Export modal. Returns `Some(ExportRequest)` when the user
    /// confirms execution, or `None` while navigating/editing/cancelled.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> Option<ExportRequest> {
        self.error_msg = None;

        if self.browsing_dir {
            match key.code {
                KeyCode::Esc => {
                    self.browsing_dir = false;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if let Some(sel) = self.browse_state.selected() {
                        if sel > 0 {
                            self.browse_state.select(Some(sel - 1));
                        }
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if let Some(sel) = self.browse_state.selected() {
                        if sel + 1 < self.browse_entries.len() {
                            self.browse_state.select(Some(sel + 1));
                        }
                    }
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                    if let Some(sel) = self.browse_state.selected() {
                        if let Some((_, target)) = self.browse_entries.get(sel).cloned() {
                            if target.is_dir() {
                                self.browse_cwd =
                                    std::fs::canonicalize(&target).unwrap_or(target);
                                self.refresh_browse_entries();
                            }
                        }
                    }
                }
                KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                    if let Some(parent) = self.browse_cwd.parent() {
                        self.browse_cwd = parent.to_path_buf();
                        self.refresh_browse_entries();
                    }
                }
                KeyCode::Char(' ') | KeyCode::Char('s') | KeyCode::Char('S') => {
                    self.directory = self.browse_cwd.to_string_lossy().to_string();
                    self.directory_cursor = self.directory.chars().count();
                    self.browsing_dir = false;
                    self.active_field = 3; // Move focus smoothly to Filename
                }
                KeyCode::Char('.') => {
                    self.show_hidden_dirs = !self.show_hidden_dirs;
                    self.refresh_browse_entries();
                }
                _ => {}
            }
            return None;
        }

        let max_field = if self.format == ExportFormat::ClipboardTsv {
            0
        } else {
            3
        };

        // Ctrl+B or F2 opens the interactive directory browser from anywhere in the form
        if self.format != ExportFormat::ClipboardTsv
            && ((key.code == KeyCode::Char('b') && key.modifiers.contains(KeyModifiers::CONTROL))
                || key.code == KeyCode::F(2))
        {
            self.enter_directory_browser();
            return None;
        }

        // Ctrl+P cycles quick directory presets (queries/, project root, ~/Downloads, ~)
        if self.format != ExportFormat::ClipboardTsv
            && key.code == KeyCode::Char('p')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && !self.preset_dirs.is_empty()
        {
            self.preset_index = (self.preset_index + 1) % self.preset_dirs.len();
            self.directory = self.preset_dirs[self.preset_index]
                .1
                .to_string_lossy()
                .to_string();
            self.directory_cursor = self.directory.chars().count();
            return None;
        }

        match key.code {
            KeyCode::Esc => {
                self.close();
            }
            KeyCode::Tab | KeyCode::Down => {
                self.active_field = if self.active_field >= max_field {
                    0
                } else {
                    self.active_field + 1
                };
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.active_field = if self.active_field == 0 {
                    max_field
                } else {
                    self.active_field - 1
                };
            }
            KeyCode::Left => match self.active_field {
                0 => {
                    self.format = self.format.prev();
                    if self.format == ExportFormat::ClipboardTsv {
                        self.scope = ExportScope::CurrentPage;
                    }
                    self.sync_filename_extension();
                }
                1 => {
                    if self.can_full_query && self.format != ExportFormat::ClipboardTsv {
                        self.scope = self.scope.toggle();
                    }
                }
                2 => {
                    self.directory_cursor = self.directory_cursor.saturating_sub(1);
                }
                3 => {
                    self.filename_cursor = self.filename_cursor.saturating_sub(1);
                }
                _ => {}
            },
            KeyCode::Right => match self.active_field {
                0 => {
                    self.format = self.format.next();
                    if self.format == ExportFormat::ClipboardTsv {
                        self.scope = ExportScope::CurrentPage;
                    }
                    self.sync_filename_extension();
                }
                1 => {
                    if self.can_full_query && self.format != ExportFormat::ClipboardTsv {
                        self.scope = self.scope.toggle();
                    }
                }
                2 => {
                    let len = self.directory.chars().count();
                    self.directory_cursor = (self.directory_cursor + 1).min(len);
                }
                3 => {
                    let len = self.filename.chars().count();
                    self.filename_cursor = (self.filename_cursor + 1).min(len);
                }
                _ => {}
            },
            KeyCode::Char(' ') if self.active_field <= 1 => match self.active_field {
                0 => {
                    self.format = self.format.next();
                    if self.format == ExportFormat::ClipboardTsv {
                        self.scope = ExportScope::CurrentPage;
                    }
                    self.sync_filename_extension();
                }
                1 => {
                    if self.can_full_query && self.format != ExportFormat::ClipboardTsv {
                        self.scope = self.scope.toggle();
                    }
                }
                _ => {}
            },
            KeyCode::Home => match self.active_field {
                2 => self.directory_cursor = 0,
                3 => self.filename_cursor = 0,
                _ => {}
            },
            KeyCode::End => match self.active_field {
                2 => self.directory_cursor = self.directory.chars().count(),
                3 => self.filename_cursor = self.filename.chars().count(),
                _ => {}
            },
            KeyCode::Backspace => match self.active_field {
                2 => delete_char_before_cursor(&mut self.directory, &mut self.directory_cursor),
                3 => delete_char_before_cursor(&mut self.filename, &mut self.filename_cursor),
                _ => {}
            },
            KeyCode::Delete => match self.active_field {
                2 => delete_char_at_cursor(&mut self.directory, self.directory_cursor),
                3 => delete_char_at_cursor(&mut self.filename, self.filename_cursor),
                _ => {}
            },
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                match self.active_field {
                    2 => insert_char_at_cursor(&mut self.directory, &mut self.directory_cursor, c),
                    3 => insert_char_at_cursor(&mut self.filename, &mut self.filename_cursor, c),
                    _ => {}
                }
            }
            KeyCode::Enter => {
                if self.format == ExportFormat::ClipboardTsv {
                    if self.loaded_row_count == 0 {
                        self.error_msg = Some("No loaded rows to copy to clipboard.".to_string());
                        return None;
                    }
                    self.close();
                    return Some(ExportRequest {
                        format: ExportFormat::ClipboardTsv,
                        scope: ExportScope::CurrentPage,
                        output_path: None,
                    });
                }

                let Some(out_path) = self.resolved_output_path() else {
                    self.error_msg = Some("Filename cannot be empty.".to_string());
                    return None;
                };
                if self.scope == ExportScope::CurrentPage && self.loaded_row_count == 0 {
                    self.error_msg = Some(
                        "Current page has 0 loaded rows — switch scope to Full Query or run a SELECT first."
                            .to_string(),
                    );
                    return None;
                }
                let req = ExportRequest {
                    format: self.format,
                    scope: self.scope,
                    output_path: Some(out_path),
                };
                self.close();
                return Some(req);
            }
            _ => {}
        }
        None
    }

    pub(crate) fn render(&mut self, f: &mut Frame<'_>) {
        let area = f.area();
        let width = area.width.saturating_sub(6).clamp(50, 86);
        let height = if self.browsing_dir {
            area.height.saturating_sub(4).clamp(16, 26)
        } else {
            area.height.saturating_sub(4).clamp(15, 20)
        };
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let modal_rect = Rect::new(x, y, width, height);

        f.render_widget(Clear, modal_rect);

        if self.browsing_dir {
            let title = format!(" 📂 Choose Export Directory — {} ", self.browse_cwd.display());
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(Line::from(title).style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)))
                .title_bottom(
                    Line::from(" ↑/↓: Move | Enter: Open | Backspace: Up | Space/s: Select Here | .: Hidden | Esc: Back ")
                        .alignment(Alignment::Center),
                )
                .border_style(Style::default().fg(Color::Cyan))
                .style(Style::default().bg(Color::Rgb(18, 22, 30)));
            let inner = block.inner(modal_rect);
            f.render_widget(block, modal_rect);

            let items: Vec<ListItem> = if self.browse_entries.is_empty() {
                vec![ListItem::new(Line::from(Span::styled(
                    "  (No subdirectories — press Space or 's' to select this folder)",
                    Style::default().fg(Color::DarkGray),
                )))]
            } else {
                self.browse_entries
                    .iter()
                    .map(|(label, _)| ListItem::new(Line::from(format!("  {}", label))))
                    .collect()
            };

            let list = List::new(items)
                .highlight_style(
                    Style::default()
                        .bg(Color::DarkGray)
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("▶ ");
            f.render_stateful_widget(list, inner, &mut self.browse_state);
            return;
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .padding(Padding::horizontal(1))
            .title(
                Line::from(" 📤 Export Query Results ")
                    .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            )
            .title_bottom(
                Line::from(" Enter: Export | ◄/►: Cycle | Ctrl+B/F2: Browse Folder | Ctrl+P: Presets | Esc: Close ")
                    .alignment(Alignment::Center),
            )
            .border_style(Style::default().fg(Color::Cyan))
            .style(Style::default().bg(Color::Rgb(18, 22, 30)));
        let inner = block.inner(modal_rect);
        f.render_widget(block, modal_rect);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2), // Format
                Constraint::Length(2), // Scope
                Constraint::Length(3), // Directory
                Constraint::Length(3), // Filename
                Constraint::Min(3),    // Preview + error
            ])
            .split(inner);

        // 0. Format selector
        let mut fmt_spans = vec![Span::styled(
            if self.active_field == 0 { "▶ Format:   " } else { "  Format:   " },
            if self.active_field == 0 {
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            },
        )];
        for fmt in ExportFormat::ALL {
            let selected = fmt == self.format;
            fmt_spans.push(Span::styled(
                format!(" {} ", fmt.label()),
                if selected {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                },
            ));
            fmt_spans.push(Span::raw(" "));
        }
        f.render_widget(Paragraph::new(Line::from(fmt_spans)), chunks[0]);

        // 1. Scope selector
        let full_lbl = if self.can_full_query {
            "Full Query (COPY — all rows)"
        } else {
            "Full Query (unavailable)"
        };
        let page_lbl = format!("Current Page ({} rows)", self.loaded_row_count);
        let scope_spans = vec![
            Span::styled(
                if self.active_field == 1 { "▶ Scope:    " } else { "  Scope:    " },
                if self.active_field == 1 {
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Gray)
                },
            ),
            Span::styled(
                format!(" {} ", full_lbl),
                if self.scope == ExportScope::FullQuery && self.format != ExportFormat::ClipboardTsv {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Green)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                },
            ),
            Span::raw("  "),
            Span::styled(
                format!(" {} ", page_lbl),
                if self.scope == ExportScope::CurrentPage || self.format == ExportFormat::ClipboardTsv {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Green)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                },
            ),
        ];
        f.render_widget(Paragraph::new(Line::from(scope_spans)), chunks[1]);

        // 2 & 3. Directory & Filename inputs (hidden for Clipboard TSV)
        if self.format != ExportFormat::ClipboardTsv {
            let dir_border = if self.active_field == 2 {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            let preset_hint = self
                .preset_dirs
                .get(self.preset_index)
                .map(|(lbl, _)| format!(" Directory [Ctrl+B: Browse | Ctrl+P: {}] ", lbl))
                .unwrap_or_else(|| " Directory [Ctrl+B: Browse Folder] ".to_string());
            let dir_line = render_text_with_cursor(
                &self.directory,
                self.directory_cursor,
                self.active_field == 2,
                false,
            );
            f.render_widget(
                Paragraph::new(dir_line).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(preset_hint)
                        .border_style(dir_border),
                ),
                chunks[2],
            );

            let fn_border = if self.active_field == 3 {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            let fn_line = render_text_with_cursor(
                &self.filename,
                self.filename_cursor,
                self.active_field == 3,
                false,
            );
            f.render_widget(
                Paragraph::new(fn_line).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Filename ")
                        .border_style(fn_border),
                ),
                chunks[3],
            );
        }

        // 4. Live Output Preview + Overwrite Warning / Error
        let mut preview_lines = Vec::new();
        if self.format == ExportFormat::ClipboardTsv {
            preview_lines.push(Line::from(vec![
                Span::styled("  Destination: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format!(
                        "System Clipboard (TSV with header — {} loaded rows)",
                        self.loaded_row_count
                    ),
                    Style::default().fg(Color::Green),
                ),
            ]));
        } else if let Some(out_path) = self.resolved_output_path() {
            preview_lines.push(Line::from(vec![
                Span::styled("  Output: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    out_path.display().to_string(),
                    Style::default().fg(Color::Cyan),
                ),
            ]));
            if out_path.exists() {
                preview_lines.push(Line::from(Span::styled(
                    "  ⚠ File already exists and will be overwritten.",
                    Style::default().fg(Color::Yellow),
                )));
            }
        }
        if let Some(ref err) = self.error_msg {
            preview_lines.push(Line::from(Span::styled(
                format!("  ✖ {}", err),
                Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD),
            )));
        }
        f.render_widget(
            Paragraph::new(preview_lines).wrap(Wrap { trim: false }),
            chunks[4],
        );
    }
}

fn home_dir_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

pub(crate) fn expand_tilde_path(raw: &str) -> PathBuf {
    if raw == "~" {
        return home_dir_path().unwrap_or_else(|| PathBuf::from("."));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = home_dir_path() {
            return home.join(rest);
        }
    }
    if raw.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(raw)
    }
}

/// Builds a client-side DuckDB `COPY (<query>) TO '<path>' (...)` statement for full-dataset
/// export (runs locally on the client connection while executing only the inner query remotely).
pub(crate) fn build_copy_export_sql(
    base_query: &str,
    out_path: &Path,
    format: ExportFormat,
) -> Result<String> {
    let trimmed = base_query.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        anyhow::bail!("No SQL query available for full-dataset COPY export.");
    }
    let path_lit = quote_literal(&out_path.to_string_lossy());
    let opts = match format {
        ExportFormat::Csv => "FORMAT CSV, HEADER true",
        ExportFormat::Parquet => "FORMAT PARQUET",
        ExportFormat::Json => "FORMAT JSON, ARRAY true",
        ExportFormat::Ndjson => "FORMAT JSON",
        ExportFormat::ClipboardTsv => {
            anyhow::bail!("Clipboard TSV export does not use COPY TO file.")
        }
    };
    Ok(format!("COPY ({}) TO {} ({});", trimmed, path_lit, opts))
}

/// Formats a single row as a tab-separated line (Excel / Google Sheets paste friendly).
pub(crate) fn format_row_as_tsv(row: &[String]) -> String {
    row.iter()
        .map(|c| c.replace('\t', " ").replace(['\r', '\n'], " "))
        .collect::<Vec<_>>()
        .join("\t")
}

/// Formats column headers + rows as TSV for clipboard export.
pub(crate) fn format_results_as_tsv(cols: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    if !cols.is_empty() {
        out.push_str(&format_row_as_tsv(cols));
        out.push('\n');
    }
    for row in rows {
        out.push_str(&format_row_as_tsv(row));
        out.push('\n');
    }
    out
}

/// Writes currently loaded results (Current Page) directly to CSV, JSON, NDJSON, or Parquet.
pub(crate) fn write_current_page_export(
    cols: &[String],
    rows: &[Vec<String>],
    out_path: &Path,
    format: ExportFormat,
) -> Result<usize> {
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create export directory '{}'", parent.display())
            })?;
        }
    }

    match format {
        ExportFormat::Csv => {
            let mut csv_content = String::new();
            let escaped_hdr: Vec<String> = cols
                .iter()
                .map(|c| {
                    if c.contains(',') || c.contains('"') || c.contains('\n') {
                        format!("\"{}\"", c.replace('"', "\"\""))
                    } else {
                        c.clone()
                    }
                })
                .collect();
            csv_content.push_str(&escaped_hdr.join(","));
            csv_content.push('\n');
            for row in rows {
                let escaped_row: Vec<String> = row
                    .iter()
                    .map(|c| {
                        if c.contains(',') || c.contains('"') || c.contains('\n') {
                            format!("\"{}\"", c.replace('"', "\"\""))
                        } else {
                            c.clone()
                        }
                    })
                    .collect();
                csv_content.push_str(&escaped_row.join(","));
                csv_content.push('\n');
            }
            std::fs::write(out_path, csv_content)
                .with_context(|| format!("Failed to write CSV to '{}'", out_path.display()))?;
        }
        ExportFormat::Json => {
            let mut out = String::from("[\n");
            for (r_idx, row) in rows.iter().enumerate() {
                out.push_str("  {");
                for (i, col) in cols.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&json_escape_string(col));
                    out.push_str(": ");
                    let val = row.get(i).map(|s| s.as_str()).unwrap_or("");
                    if val == "NULL" {
                        out.push_str("null");
                    } else {
                        out.push_str(&json_escape_string(val));
                    }
                }
                out.push('}');
                if r_idx + 1 < rows.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str("]\n");
            std::fs::write(out_path, out)
                .with_context(|| format!("Failed to write JSON to '{}'", out_path.display()))?;
        }
        ExportFormat::Ndjson => {
            let mut out = String::new();
            for row in rows {
                out.push('{');
                for (i, col) in cols.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&json_escape_string(col));
                    out.push_str(": ");
                    let val = row.get(i).map(|s| s.as_str()).unwrap_or("");
                    if val == "NULL" {
                        out.push_str("null");
                    } else {
                        out.push_str(&json_escape_string(val));
                    }
                }
                out.push_str("}\n");
            }
            std::fs::write(out_path, out)
                .with_context(|| format!("Failed to write NDJSON to '{}'", out_path.display()))?;
        }
        ExportFormat::Parquet => {
            let mem = duckdb::Connection::open_in_memory()
                .context("Failed to open in-memory DuckDB for Parquet page export")?;
            crate::engine::ensure_extension_loaded(&mem, "parquet")?;
            let col_defs: Vec<String> = cols
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let name = if c.is_empty() {
                        format!("col_{}", i)
                    } else {
                        c.clone()
                    };
                    format!("\"{}\" VARCHAR", name.replace('"', "\"\""))
                })
                .collect();
            mem.execute_batch(&format!(
                "CREATE TABLE _dp_export ({});",
                col_defs.join(", ")
            ))?;
            if !rows.is_empty() {
                let placeholders = vec!["?"; cols.len()].join(", ");
                let insert_sql = format!("INSERT INTO _dp_export VALUES ({});", placeholders);
                let mut stmt = mem.prepare(&insert_sql)?;
                for row in rows {
                    let params: Vec<Option<&str>> = (0..cols.len())
                        .map(|i| {
                            row.get(i)
                                .map(|s| s.as_str())
                                .filter(|s| *s != "NULL")
                        })
                        .collect();
                    stmt.execute(duckdb::params_from_iter(params.iter()))?;
                }
            }
            let copy_sql = build_copy_export_sql("SELECT * FROM _dp_export", out_path, ExportFormat::Parquet)?;
            mem.execute_batch(&copy_sql)
                .with_context(|| format!("Failed to write Parquet to '{}'", out_path.display()))?;
        }
        ExportFormat::ClipboardTsv => {
            anyhow::bail!("Clipboard TSV does not write to disk.");
        }
    }

    Ok(rows.len())
}

fn json_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
