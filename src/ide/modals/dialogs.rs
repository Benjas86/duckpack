use duckdb::Connection;
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, List, ListItem, Paragraph},
    Frame,
};

use crate::catalog::{DatabaseInfo, ExplorerMetadata};
use crate::ide::explorer::db_icon;

/// State for the Database Picker modal dialog (F2).
#[derive(Clone, Debug)]
pub(crate) struct DatabasePickerModalState {
    pub(crate) is_open: bool,
    pub(crate) selected_index: usize,
}

impl DatabasePickerModalState {
    pub(crate) fn new() -> Self {
        Self {
            is_open: false,
            selected_index: 0,
        }
    }

    pub(crate) fn open_for_current(&mut self, current_db: &str, databases: &[DatabaseInfo]) {
        self.is_open = true;
        if let Some(pos) = databases.iter().position(|d| d.name == current_db) {
            self.selected_index = pos;
        } else {
            self.selected_index = 0;
        }
    }

    pub(crate) fn next(&mut self, total: usize) {
        if total > 0 {
            self.selected_index = (self.selected_index + 1).min(total.saturating_sub(1));
        }
    }

    pub(crate) fn prev(&mut self) {
        self.selected_index = self.selected_index.saturating_sub(1);
    }

    pub(crate) fn render(&self, f: &mut Frame, databases: &[DatabaseInfo], active_tab_db: &str) {
        let popup_width = 58.min(f.area().width.saturating_sub(4));
        let item_count = databases.len().max(1);
        let popup_height = (item_count + 6).min(f.area().height.saturating_sub(2) as usize) as u16;
        let popup_area = Rect {
            x: (f.area().width.saturating_sub(popup_width)) / 2,
            y: (f.area().height.saturating_sub(popup_height)) / 2,
            width: popup_width,
            height: popup_height,
        };
        f.render_widget(ratatui::widgets::Clear, popup_area);

        let modal_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title(" 🗄️ Switch Attached Database (F2) ")
            .border_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));
        f.render_widget(modal_block.clone(), popup_area);

        let inner = modal_block.inner(popup_area);
        let picker_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // Subtitle / hint
                Constraint::Min(1),    // List of databases
                Constraint::Length(1), // Controls hint
            ])
            .split(inner);

        let sub_hint = Paragraph::new(" Choose target database for current editor tab:")
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(sub_hint, picker_layout[0]);

        let list_items: Vec<ListItem> = databases
            .iter()
            .enumerate()
            .map(|(idx, db)| {
                let is_selected = idx == self.selected_index;
                let is_current = db.name == active_tab_db;
                let icon = db_icon(&db.db_type);
                let current_marker = if is_current { " [Active for Tab]" } else { "" };
                let type_tag = format!("({})", db.db_type);
                let cursor = if is_selected { "▶ " } else { "  " };

                let content = format!(
                    "{}{} {} {} {}",
                    cursor, icon, db.name, type_tag, current_marker
                );
                let style = if is_selected {
                    Style::default()
                        .bg(Color::DarkGray)
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if is_current {
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                ListItem::new(content).style(style)
            })
            .collect();

        let list_widget = List::new(list_items);
        f.render_widget(list_widget, picker_layout[1]);

        let footer_hint =
            Paragraph::new(" ▲/▼ or j/k: Navigate | Enter: Select | Esc: Cancel")
                .alignment(Alignment::Center)
                .style(Style::default().fg(Color::DarkGray));
        f.render_widget(footer_hint, picker_layout[2]);
    }

    /// Processes a keyboard event in the Database Picker modal.
    /// Returns `Some(selected_db_name)` if a database was chosen.
    pub(crate) fn handle_key(
        &mut self,
        key: KeyEvent,
        meta: &mut ExplorerMetadata,
        conn: &Connection,
    ) -> Option<String> {
        if key.code == KeyCode::Esc {
            self.is_open = false;
        } else if key.code == KeyCode::Up || key.code == KeyCode::Char('k') {
            self.prev();
        } else if key.code == KeyCode::Down || key.code == KeyCode::Char('j') {
            self.next(meta.databases.len());
        } else if key.code == KeyCode::Enter {
            let chosen = meta.databases.get(self.selected_index).map(|d| d.name.clone());
            self.is_open = false;
            if let Some(db_name) = chosen {
                let _ = conn.execute(&format!("USE \"{}\";", db_name.replace('"', "\"\"")), []);
                meta.active_database = db_name.clone();
                for db in &mut meta.databases {
                    db.is_active = db.name == db_name;
                }
                return Some(db_name);
            }
        }
        None
    }
}

/// State for the Exit Confirmation modal dialog (Esc).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExitConfirmationModalState {
    pub(crate) is_open: bool,
    pub(crate) confirm_exit: bool,
}

impl ExitConfirmationModalState {
    pub(crate) fn new() -> Self {
        Self {
            is_open: false,
            confirm_exit: false,
        }
    }

    pub(crate) fn open(&mut self) {
        self.is_open = true;
        self.confirm_exit = false; // default to safe cancel
    }

    pub(crate) fn close(&mut self) {
        self.is_open = false;
        self.confirm_exit = false;
    }

    pub(crate) fn toggle(&mut self) {
        self.confirm_exit = !self.confirm_exit;
    }

    pub(crate) fn render(&self, f: &mut Frame, dirty_tab_count: usize) -> Rect {
        let warning_line = if dirty_tab_count == 0 {
            None
        } else if dirty_tab_count == 1 {
            Some("⚠️ 1 tab has unsaved changes!".to_string())
        } else {
            Some(format!("⚠️ {} tabs have unsaved changes!", dirty_tab_count))
        };
        self.render_with_warning(
            f,
            " ⚠️ Exit DuckPack IDE ",
            "Are you sure you want to exit DuckPack?",
            warning_line.as_deref(),
        )
    }

    pub(crate) fn render_with_warning(
        &self,
        f: &mut Frame,
        title: &str,
        question_str: &str,
        warning_line: Option<&str>,
    ) -> Rect {
        let has_warning = warning_line.is_some();
        let popup_width = 58.min(f.area().width.saturating_sub(4));
        let popup_height = if has_warning { 9 } else { 7 };
        let popup_area = Rect {
            x: (f.area().width.saturating_sub(popup_width)) / 2,
            y: (f.area().height.saturating_sub(popup_height)) / 2,
            width: popup_width,
            height: popup_height,
        };
        f.render_widget(ratatui::widgets::Clear, popup_area);

        let modal_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title(title)
            .border_style(Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD));
        f.render_widget(modal_block.clone(), popup_area);

        let inner = modal_block.inner(popup_area);
        let exit_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints(if has_warning {
                vec![
                    Constraint::Length(1), // Question
                    Constraint::Length(1), // Warning
                    Constraint::Min(1),    // Spacer
                    Constraint::Length(1), // Buttons
                ]
            } else {
                vec![
                    Constraint::Length(1), // Question
                    Constraint::Min(1),    // Spacer
                    Constraint::Length(1), // Buttons
                ]
            })
            .split(inner);

        let question = Paragraph::new(question_str)
            .alignment(Alignment::Center)
            .style(Style::default().fg(Color::White).add_modifier(Modifier::BOLD));
        f.render_widget(question, exit_layout[0]);

        if let Some(warning_text) = warning_line {
            let warning = Paragraph::new(warning_text)
                .alignment(Alignment::Center)
                .style(Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD));
            f.render_widget(warning, exit_layout[1]);
        }

        let btn_idx = if has_warning { 3 } else { 2 };
        let yes_style = if self.confirm_exit {
            Style::default()
                .bg(Color::Red)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };
        let cancel_style = if !self.confirm_exit {
            Style::default()
                .bg(Color::Cyan)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };

        let buttons = Line::from(vec![
            Span::styled(" [y] Yes, Exit ", yes_style),
            Span::raw("    "),
            Span::styled(" [n / Esc] Cancel ", cancel_style),
        ]);
        f.render_widget(
            Paragraph::new(buttons).alignment(Alignment::Center),
            exit_layout[btn_idx],
        );

        popup_area
    }

    /// Processes a keyboard event in the Exit Confirmation modal.
    /// Returns `Some(true)` if the user confirmed exit, `Some(false)` if cancelled, `None` if navigating.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> Option<bool> {
        if key.code == KeyCode::Char('y') || key.code == KeyCode::Char('Y') {
            Some(true)
        } else if key.code == KeyCode::Char('n')
            || key.code == KeyCode::Char('N')
            || key.code == KeyCode::Esc
        {
            self.close();
            Some(false)
        } else if key.code == KeyCode::Left
            || key.code == KeyCode::Right
            || key.code == KeyCode::Tab
            || key.code == KeyCode::BackTab
            || key.code == KeyCode::Char('h')
            || key.code == KeyCode::Char('l')
        {
            self.toggle();
            None
        } else if key.code == KeyCode::Enter {
            if self.confirm_exit {
                Some(true)
            } else {
                self.close();
                Some(false)
            }
        } else {
            None
        }
    }
}

fn help_section_header(title: &str, color: Color) -> Line<'static> {
    Line::from(Span::styled(
        format!(" ▸ {}", title),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    ))
}

fn help_row(key: &str, desc: &str, key_color: Color) -> Line<'static> {
    // Fixed 14-char key column + 2-space gutter so keys never collide with descriptions.
    Line::from(vec![
        Span::styled(
            format!("   {:<14}", key),
            Style::default().fg(key_color).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(desc.to_string(), Style::default().fg(Color::White)),
    ])
}

/// Renders the redesigned, colour-coded, scrollable Help overlay popup and returns `max_help_scroll`.
/// Uses a clean two-column layout on wide terminals (>= 108 cols) and a scrollable single-column
/// layout on narrower terminals so shortcut keys and descriptions never collide.
pub(crate) fn render_help_modal(f: &mut Frame, help_scroll: u16) -> u16 {
    let area = f.area();
    let two_col = area.width >= 108;
    let width = if two_col {
        area.width.saturating_sub(6).clamp(102, 128)
    } else {
        area.width.saturating_sub(4).clamp(56, 86)
    };
    let height = area.height.saturating_sub(4).clamp(18, 36);
    let popup_area = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup_area);

    let left_lines: Vec<Line<'static>> = vec![
        help_section_header("Navigation & Tabs", Color::Cyan),
        help_row("Alt+1 / 2 / 3", "Focus Explorer (1) / Editor (2) / Results (3)", Color::Cyan),
        help_row("Alt+◄/►/▲/▼", "Directional pane focus (Tab cycles non-Editor)", Color::Cyan),
        help_row("F2", "Switch attached DB for active tab", Color::Cyan),
        help_row("Ctrl+T / W", "Open new tab / close active tab", Color::Cyan),
        help_row("Ctrl+N / P", "Switch to next / previous tab", Color::Cyan),
        help_row("Esc", "Dismiss popup, cancel query [y/N], or quit", Color::Cyan),
        help_row("?", "Toggle this Help menu", Color::Cyan),
        Line::from(""),
        help_section_header("Query Execution & Editor", Color::Green),
        help_row("F5 / Ctrl+E", "Run all / highlighted selection in background", Color::Green),
        help_row("F9 / Alt+Ent", "Run statement at cursor (multi-stmt, CTE-safe)", Color::Green),
        help_row("Ctrl+O", "Export Results (CSV/Parquet/JSON/TSV + Dir)", Color::Green),
        help_row("Ctrl+S", "Save active query or project file", Color::Green),
        help_row("Tab / S-Tab", "4-space indent / unindent (+ block & Enter auto)", Color::Green),
        help_row("Ctrl+F", "Auto-format SQL in editor (4-space indent)", Color::Green),
        help_row("Ctrl+Space", "SQL IntelliSense popup (Tab accept, Alt+I auto)", Color::Green),
        help_row("F8 / Alt+.", "Jump to live SQL error / Quick-Fix typo", Color::Green),
        help_row("Alt+L", "Toggle live pre-execution SQL diagnostics", Color::Green),
        help_row("Ctrl+C / V", "Copy / paste in editor", Color::Green),
        help_row("-- @remote", "Run statement directly on remote Quack", Color::Green),
        Line::from(""),
        help_section_header("Results Grid", Color::LightMagenta),
        help_row("↑ / ↓ / PgUp", "Scroll rows vertically", Color::LightMagenta),
        help_row("◄ / ►", "Scroll columns (Shift+◄/► fast)", Color::LightMagenta),
        help_row("Home / End", "Jump to first / last column", Color::LightMagenta),
        help_row("n / p / l", "Next/Prev page, 'l' cycle limit (500..All)", Color::LightMagenta),
        help_row("i", "Column Stats Profiler (null bars, histograms)", Color::LightMagenta),
        help_row("y / Ctrl+C", "Copy selected row as TSV to clipboard", Color::LightMagenta),
    ];

    let right_lines: Vec<Line<'static>> = vec![
        help_section_header("Explorer & Catalogs", Color::Yellow),
        help_row("F3 / 1", "Database Catalog view", Color::Yellow),
        help_row("F4 / 2", "Project Files view (with Git status)", Color::Yellow),
        help_row("Enter / Space", "Expand, open file, connect lazy, or retry", Color::Yellow),
        help_row("Shift+E / c,C", "Expand all groups / Collapse all trees", Color::Yellow),
        help_row("q / s", "Query table or DuckLake snapshot", Color::Yellow),
        help_row("i", "Profile table, view, or single column (stats)", Color::Yellow),
        help_row("t", "DuckLake Time-Travel & snapshot diff", Color::Yellow),
        help_row("r / Shift+R", "Refresh selected catalog (r) or ALL (R)", Color::Yellow),
        help_row("Shift+A", "Connect all lazy workspace catalogs", Color::Yellow),
        help_row("d / Del", "Detach DB, drop secret, or remove bucket", Color::Yellow),
        help_row("W / +/- / [/]", "Resize Explorer pane (or Alt+W / Alt+[/])", Color::Yellow),
        help_row("◄ / ► / h / l", "Scroll Explorer horizontally (Home reset)", Color::Yellow),
        Line::from(""),
        help_section_header("Connections, RBAC & Declarative Project", Color::LightBlue),
        help_row("Ctrl+A", "Attach DB (DuckDB, DuckLake, Quack, PG...)", Color::LightBlue),
        help_row("Ctrl+K", "Cloud Secrets & S3/R2/MinIO Buckets", Color::LightBlue),
        help_row("Ctrl+U", "Quack RBAC Users, Sessions & Break-Glass", Color::LightBlue),
        help_row("Ctrl+G", "Schema Visualizer + Mermaid ERD copy", Color::LightBlue),
        help_row("a / n", "Add Project Asset / Secret / Bucket", Color::LightBlue),
        help_row("e", "Edit selected Secret or Cloud Bucket", Color::LightBlue),
        help_row("Ctrl+B / v", "Validate project syntax (Shadow DB)", Color::LightBlue),
        help_row("F6 / Ctrl+D", "In-IDE Declarative Diff & Apply", Color::LightBlue),
        Line::from(""),
        help_section_header("Mouse", Color::Gray),
        help_row("Click / Wheel", "Focus panes, switch tabs, copy Status bar", Color::Gray),
    ];

    let inner_height = popup_area.height.saturating_sub(2) as usize;
    let max_scroll = if two_col {
        let tallest = left_lines.len().max(right_lines.len());
        tallest.saturating_sub(inner_height) as u16
    } else {
        let total = left_lines.len() + 1 + right_lines.len();
        total.saturating_sub(inner_height) as u16
    };
    let clamped_scroll = help_scroll.min(max_scroll);

    let title = if max_scroll > 0 {
        format!(" 🦆 DuckPack Help & Shortcuts (Scroll {}/{}) ", clamped_scroll, max_scroll)
    } else {
        " 🦆 DuckPack Help & Shortcuts ".to_string()
    };
    let footer = if max_scroll > 0 {
        " ↑/↓ or j/k / PgUp/PgDn: Scroll  |  Esc / q / ?: Close "
    } else {
        " Esc / q / ?: Close "
    };

    let outer_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(Line::from(title).style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)))
        .title_bottom(
            Line::from(footer)
                .style(Style::default().fg(Color::DarkGray))
                .alignment(Alignment::Center),
        )
        .border_style(Style::default().fg(Color::Cyan))
        .style(Style::default().bg(Color::Rgb(18, 22, 30)));
    let inner = outer_block.inner(popup_area);
    f.render_widget(outer_block, popup_area);

    if two_col {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(49),
                Constraint::Length(2),
                Constraint::Percentage(49),
            ])
            .split(inner);

        f.render_widget(
            Paragraph::new(left_lines)
                .alignment(Alignment::Left)
                .scroll((clamped_scroll, 0)),
            cols[0],
        );
        // Subtle vertical divider between columns
        let divider_lines: Vec<Line> = (0..cols[1].height)
            .map(|_| Line::from(Span::styled("│", Style::default().fg(Color::DarkGray))))
            .collect();
        f.render_widget(Paragraph::new(divider_lines), cols[1]);
        f.render_widget(
            Paragraph::new(right_lines)
                .alignment(Alignment::Left)
                .scroll((clamped_scroll, 0)),
            cols[2],
        );
    } else {
        let mut combined = left_lines;
        combined.push(Line::from(""));
        combined.extend(right_lines);
        f.render_widget(
            Paragraph::new(combined)
                .alignment(Alignment::Left)
                .scroll((clamped_scroll, 0)),
            inner,
        );
    }

    max_scroll
}

/// Renders the Schema Visualizer popup and returns `max_schema_scroll`.
pub(crate) fn render_schema_visualizer_modal(
    f: &mut Frame,
    schema_ascii_tree: &str,
    schema_scroll: u16,
) -> u16 {
    let popup_area = Rect {
        x: f.area().width / 8,
        y: f.area().height / 8,
        width: (f.area().width * 3) / 4,
        height: (f.area().height * 3) / 4,
    };
    f.render_widget(ratatui::widgets::Clear, popup_area);

    let lines: Vec<Line> = schema_ascii_tree
        .lines()
        .map(|l| Line::from(l.to_string()))
        .collect();
    let max_schema_scroll =
        lines.len().saturating_sub((popup_area.height as usize).saturating_sub(2)) as u16;

    let tree_paragraph = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " Schema Visualizer (Scroll: {}/{}) ",
                    schema_scroll, max_schema_scroll
                ))
                .border_style(Style::default().fg(Color::Cyan)),
        )
        .alignment(Alignment::Left)
        .scroll((schema_scroll, 0));
    f.render_widget(tree_paragraph, popup_area);

    max_schema_scroll
}

