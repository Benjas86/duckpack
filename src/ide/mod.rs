pub mod editor;
pub mod execution;
pub mod explorer;
pub mod intellisense;
pub mod modals;

pub use crate::catalog::*;
pub use crate::query::*;
pub(crate) use editor::{
    EDITOR_INDENT_WIDTH, EditorTab, FocusPane, dedent_editor, generate_schema_visualizer,
    indent_editor, insert_auto_indented_newline,
};
#[cfg(test)]
pub(crate) use editor::{build_paginated_sql, extract_explicit_sql_limit, format_duckdb_value};
pub use editor::{
    calculate_status_height, get_clipboard_text, handle_sql_error_position, set_clipboard_text,
};
pub(crate) use explorer::{
    ExplorerColumnCache, ExplorerMode, NodeType, PendingAttachState, PendingWorkspaceNode,
    collapse_all_explorer_nodes, collapse_all_project_groups, compute_ide_diff_for_catalog,
    db_icon, expand_all_explorer_groups, expand_all_project_groups, get_git_branch_and_status,
    insert_failed_workspace_nodes, insert_pending_workspace_nodes,
    rebuild_explorer_nodes_with_mode, rebuild_project_nodes, render_explorer_node_line,
    selected_catalog_for_explorer_node,
};
#[cfg(test)]
pub(crate) use explorer::{
    ExplorerNode, ProjectCategory, apply_ide_diff, column_data_type_style, compute_ide_diff,
    format_column_display, generate_asset_boilerplate, get_asset_file_path,
    rebuild_explorer_nodes,
};
pub(crate) use modals::{
    AddBucketModalState, AttachModalState, DatabasePickerModalState, ExitConfirmationModalState,
    ExportFormat, ExportModalState, ExportScope, InIdeDiffModalState, NewAssetModalState,
    ProfilerModalAction, ProfilerModalState, ProfilerSource, QuackAuthModalState, SecretModalState,
    TimeTravelModalState, build_copy_export_sql, format_results_as_tsv, format_row_as_tsv,
    populate_secret_modal_for_edit, render_help_modal, render_schema_visualizer_modal,
    write_current_page_export,
};
#[cfg(test)]
pub(crate) use modals::{
    AttachProvider, CloudProvider, DuckLakeBackend, QuackAuthTab, TimeTravelMode,
};

use anyhow::Result;
use duckdb::Connection;
use ratatui::{
    Terminal,
    crossterm::event::{self, Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Row,
        Table, Tabs, Wrap,
    },
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(test)]
use tui_textarea::TextArea;

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Formats the animated spinner headline for a frame index, label, and elapsed duration.
pub(crate) fn format_loading_spinner_line(
    frame_idx: usize,
    label: &str,
    elapsed: Duration,
    cancelling: bool,
) -> String {
    let frame = SPINNER_FRAMES[frame_idx % SPINNER_FRAMES.len()];
    let secs = elapsed.as_secs_f64();
    if cancelling {
        format!("{} Cancelling {}... ({:.1}s)", frame, label.to_lowercase(), secs)
    } else {
        format!("{} {}... ({:.1}s)", frame, label, secs)
    }
}

/// Computes a centered floating modal rect clamped safely within `bounds`.
#[cfg(test)]
pub(crate) fn centered_loading_rect(bounds: Rect, max_width: u16, height: u16) -> Rect {
    let w = max_width.min(bounds.width.saturating_sub(2)).max(1);
    let h = height.min(bounds.height).max(1);
    let x = bounds.x + bounds.width.saturating_sub(w) / 2;
    let y = bounds.y + bounds.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

/// Outcome of pressing a key while the "Cancel running query? [y/N]" confirmation is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelConfirmAction {
    ConfirmCancel,
    KeepRunning,
    Ignore,
}

/// Pure key handler for the `[y/N]` query-cancellation confirmation prompt.
pub(crate) fn handle_cancel_confirm_key(code: KeyCode) -> CancelConfirmAction {
    match code {
        KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
            CancelConfirmAction::ConfirmCancel
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            CancelConfirmAction::KeepRunning
        }
        _ => CancelConfirmAction::Ignore,
    }
}

/// Tracks an active background SQL query executing on a cloned DuckDB connection so the rest
/// of the IDE (Editor, Tabs, Project Explorer, Help) stays responsive while only the Results
/// pane displays the animated loading state.
struct ActiveBackgroundQuery {
    tab_index: usize,
    label: String,
    started: Instant,
    confirming_cancel: bool,
    cancelling: bool,
    interrupt_handle: Arc<duckdb::InterruptHandle>,
    rx: std::sync::mpsc::Receiver<execution::BackgroundQueryOutcome>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ActiveBackgroundQuery {
    fn cancel_and_join(mut self) {
        self.interrupt_handle.interrupt();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Renders ONLY the Results pane as an animated loading / `[y/N]` cancel-confirmation pane
/// without touching Explorer, Tabs, or Editor.
#[allow(clippy::too_many_arguments)]
fn render_results_loading_pane(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    label: &str,
    elapsed: Duration,
    frame_idx: usize,
    can_cancel: bool,
    confirming_cancel: bool,
    cancelling: bool,
    tab_badge: Option<&str>,
) {
    if area.width < 6 || area.height < 3 {
        return;
    }
    f.render_widget(Clear, area);

    let accent = if confirming_cancel || cancelling {
        Color::Yellow
    } else {
        Color::Cyan
    };

    let tab_suffix = tab_badge
        .map(|b| format!(" ({})", b))
        .unwrap_or_default();
    let title = if cancelling {
        format!(" Results{} [Cancelling... {:.1}s] ", tab_suffix, elapsed.as_secs_f64())
    } else if confirming_cancel {
        format!(" Results{} [Cancel Query? y/N] ", tab_suffix)
    } else {
        format!(" Results{} [Running... {:.1}s] ", tab_suffix, elapsed.as_secs_f64())
    };

    let bottom_hint = if cancelling {
        " Interrupt sent — waiting for DuckDB to unwind... "
    } else if confirming_cancel {
        " [y / Enter] Yes, cancel  |  [n / Esc] Keep running "
    } else if can_cancel {
        " Esc: Cancel Query  |  [?] Help "
    } else {
        " Please wait... "
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(title).style(Style::default().fg(accent).add_modifier(Modifier::BOLD)))
        .title_bottom(Line::from(bottom_hint).alignment(Alignment::Right))
        .border_style(Style::default().fg(accent).add_modifier(Modifier::BOLD));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let headline = format_loading_spinner_line(frame_idx, label, elapsed, cancelling);
    let mut lines: Vec<Line> = Vec::new();
    let content_height: u16 = if confirming_cancel { 3 } else { 3 };
    let top_pad = inner.height.saturating_sub(content_height) / 2;
    for _ in 0..top_pad {
        lines.push(Line::from(""));
    }

    if cancelling {
        lines.push(Line::from(Span::styled(
            headline,
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Interrupt sent — waiting for DuckDB to unwind...",
            Style::default().fg(Color::DarkGray),
        )));
    } else if confirming_cancel {
        lines.push(Line::from(Span::styled(
            format!("⚠ Cancel running query? ({:.1}s elapsed)", elapsed.as_secs_f64()),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(
                "[y / Enter]",
                Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" Yes, cancel query     "),
            Span::styled(
                "[n / Esc]",
                Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" Keep running"),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            headline,
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
        if can_cancel {
            lines.push(Line::from(Span::styled(
                "You can keep editing SQL, switching tabs, or browsing Project files. Press Esc to cancel.",
                Style::default().fg(Color::DarkGray),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                "Please wait...",
                Style::default().fg(Color::DarkGray),
            )));
        }
    }

    let para = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: false });
    f.render_widget(para, inner);
}

/// Runs a synchronous operation on the caller thread (used only for session-scoped TEMP/USE/SET
/// queries and catalog refreshes that cannot run on a cloned connection) while animating ONLY
/// the Results pane and Status bar over the captured Ratatui frame snapshot (zero screen blanking!).
fn run_with_loading_overlay<T, F>(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    base_buf: Option<ratatui::buffer::Buffer>,
    results_rect: Rect,
    status_rect: Rect,
    label: &str,
    interrupt_handle: Option<Arc<duckdb::InterruptHandle>>,
    op: F,
) -> T
where
    F: FnOnce() -> T,
{
    let done = Arc::new(AtomicBool::new(false));
    let done_ui = Arc::clone(&done);
    let label_owned = label.to_string();
    let can_cancel = interrupt_handle.is_some();

    std::thread::scope(|s| {
        let ui_handle = s.spawn(move || {
            let started = Instant::now();
            let grace = Duration::from_millis(120);
            let tick = Duration::from_millis(80);
            let mut frame_idx: usize = 0;
            let mut confirming_cancel = false;
            let mut cancelling = false;

            while !done_ui.load(Ordering::Acquire) {
                if event::poll(tick).unwrap_or(false) {
                    if let Ok(ev) = event::read() {
                        if let Event::Key(key) = ev {
                            if can_cancel && !cancelling {
                                if confirming_cancel {
                                    match handle_cancel_confirm_key(key.code) {
                                        CancelConfirmAction::ConfirmCancel => {
                                            if let Some(ref handle) = interrupt_handle {
                                                handle.interrupt();
                                                cancelling = true;
                                                confirming_cancel = false;
                                            }
                                        }
                                        CancelConfirmAction::KeepRunning => {
                                            confirming_cancel = false;
                                        }
                                        CancelConfirmAction::Ignore => {}
                                    }
                                } else if key.code == KeyCode::Esc {
                                    confirming_cancel = true;
                                }
                            }
                        }
                    }
                }

                if done_ui.load(Ordering::Acquire) {
                    break;
                }

                let elapsed = started.elapsed();
                if elapsed < grace && !confirming_cancel && !cancelling {
                    continue;
                }

                let headline =
                    format_loading_spinner_line(frame_idx, &label_owned, elapsed, cancelling);
                let accent = if confirming_cancel || cancelling {
                    Color::Yellow
                } else {
                    Color::Cyan
                };

                let _ = terminal.draw(|f| {
                    if let Some(ref snap) = base_buf {
                        let dst = f.buffer_mut();
                        if dst.area == snap.area {
                            *dst = snap.clone();
                        }
                    }

                    // Update ONLY the Results pane (leaving Explorer, Tabs, and Editor intact!)
                    if results_rect.width >= 10 && results_rect.height >= 4 {
                        render_results_loading_pane(
                            f,
                            results_rect,
                            &label_owned,
                            elapsed,
                            frame_idx,
                            can_cancel,
                            confirming_cancel,
                            cancelling,
                            None,
                        );
                    }

                    // Animate the bottom Status bar as well
                    if status_rect.width >= 10 && status_rect.height >= 3 {
                        f.render_widget(Clear, status_rect);
                        let status_block = Block::default()
                            .borders(Borders::ALL)
                            .border_type(BorderType::Rounded)
                            .padding(Padding::horizontal(1))
                            .border_style(Style::default().fg(accent).add_modifier(Modifier::BOLD))
                            .title(
                                Line::from(if cancelling {
                                    " Status [Cancelling...] "
                                } else if confirming_cancel {
                                    " Status [Cancel Query? y/N] "
                                } else {
                                    " Status [Busy] "
                                })
                                .style(Style::default().fg(accent).add_modifier(Modifier::BOLD)),
                            );
                        let status_line = if confirming_cancel {
                            "Cancel running query? Press [y/Enter] to cancel or [n/Esc] to keep running.".to_string()
                        } else if can_cancel && !cancelling {
                            format!("{}  •  Esc to cancel", headline)
                        } else {
                            headline.clone()
                        };
                        let status_para = Paragraph::new(status_line)
                            .block(status_block)
                            .style(Style::default().fg(Color::White))
                            .wrap(Wrap { trim: false });
                        f.render_widget(status_para, status_rect);
                    }
                });

                frame_idx = frame_idx.wrapping_add(1);
            }
        });

        let result = op();
        done.store(true, Ordering::Release);
        let _ = ui_handle.join();
        result
    })
}

/// Helper to open or focus a file path in the tab bar, reusing an empty untitled tab if available.
fn open_or_focus_file_in_tabs(
    tabs: &mut Vec<EditorTab>,
    active_tab_index: &mut usize,
    path: PathBuf,
) -> bool {
    if let Some(i) = tabs
        .iter()
        .position(|tab| tab.active_file.as_ref() == Some(&path))
    {
        *active_tab_index = i;
        return true;
    }
    if let Ok(content) = std::fs::read_to_string(&path) {
        if !tabs[*active_tab_index].is_untitled_empty() {
            let db = tabs[*active_tab_index].target_database.clone();
            tabs.push(EditorTab::new(db));
            *active_tab_index = tabs.len() - 1;
        }
        tabs[*active_tab_index].load_content(&content, Some(path));
        return true;
    }
    false
}

/// Helper to load an ad-hoc query into the active tab (or a new tab if the current tab is non-empty).
fn open_query_in_tabs(
    tabs: &mut Vec<EditorTab>,
    active_tab_index: &mut usize,
    query: String,
    target_db: Option<String>,
) {
    let db = target_db.unwrap_or_else(|| tabs[*active_tab_index].target_database.clone());
    if !tabs[*active_tab_index].is_untitled_empty() {
        tabs.push(EditorTab::new(db));
        *active_tab_index = tabs.len() - 1;
    } else {
        tabs[*active_tab_index].target_database = db;
    }
    tabs[*active_tab_index].load_content(&query, None);
}

#[allow(clippy::too_many_arguments)]
fn build_db_explorer_items(
    meta: &ExplorerMetadata,
    expanded_groups: &HashSet<String>,
    expanded_tables: &HashSet<String>,
    conn: &Connection,
    is_quack: bool,
    pending_attachments: &[PendingWorkspaceNode],
    failed_attachments: &[crate::workspace::FailedAttachment],
    ws_spinner_frame: usize,
    column_cache: &mut ExplorerColumnCache,
    refreshing_catalogs: &HashSet<String>,
) -> Vec<explorer::ExplorerNode> {
    let force_multi_db = !pending_attachments.is_empty() || !failed_attachments.is_empty();
    let mut items = rebuild_explorer_nodes_with_mode(
        meta,
        expanded_groups,
        expanded_tables,
        conn,
        is_quack,
        force_multi_db,
        column_cache,
        refreshing_catalogs,
    );
    insert_pending_workspace_nodes(&mut items, pending_attachments, ws_spinner_frame);
    insert_failed_workspace_nodes(&mut items, failed_attachments);
    items
}

/// Ensures `meta.active_database` and `DatabaseInfo::is_active` match the main connection's active catalog
/// even when metadata was refreshed on a cloned background connection.
fn sync_active_database_marker(meta: &mut ExplorerMetadata, active_db: &str) {
    if meta
        .databases
        .iter()
        .any(|d| d.name.eq_ignore_ascii_case(active_db))
    {
        meta.active_database = active_db.to_string();
        for db in &mut meta.databases {
            db.is_active = db.name.eq_ignore_ascii_case(active_db);
        }
        meta.databases.sort_by(|a, b| {
            if a.is_active && !b.is_active {
                std::cmp::Ordering::Less
            } else if !a.is_active && b.is_active {
                std::cmp::Ordering::Greater
            } else {
                a.name.cmp(&b.name)
            }
        });
        refresh_active_flat_lists(meta);
    }
}

/// Accepts the currently highlighted SQL IntelliSense suggestion into `tab`, replacing
/// `intellisense.replace_len` chars before the cursor and positioning the cursor inside `()`
/// for functions or snippets. Returns an optional status message (e.g. for non-insertable hints).
fn accept_intellisense_selection(
    tab: &mut EditorTab,
    intellisense: &mut intellisense::IntellisenseState,
) -> Option<String> {
    let item = intellisense.selected_item()?.clone();
    let replace_len = intellisense.replace_len;
    intellisense.close();

    if item.is_hint {
        return Some(item.footer);
    }

    for _ in 0..replace_len {
        tab.textarea.delete_char();
    }
    tab.textarea.insert_str(&item.insert_text);
    for _ in 0..item.cursor_back {
        tab.textarea.move_cursor(tui_textarea::CursorMove::Back);
    }
    tab.is_dirty = true;
    None
}

/// Ensures a DuckLake database's snapshots are loaded on-demand (e.g. before opening Time-Travel `t`).
fn ensure_ducklake_snapshots_loaded(
    meta: &mut ExplorerMetadata,
    db_name: &str,
    conn: &Connection,
    is_quack: bool,
) {
    if let Some(db) = meta
        .databases
        .iter_mut()
        .find(|d| d.name.eq_ignore_ascii_case(db_name))
    {
        if !db.snapshots_loaded && db.db_type.eq_ignore_ascii_case("ducklake") {
            db.snapshots = load_ducklake_snapshots(conn, &db.name, is_quack);
            db.snapshots_loaded = true;
            refresh_active_flat_lists(meta);
        }
    }
}

/// Enqueues a single workspace catalog (lazy or failed) onto the background attach worker so
/// connecting or retrying never blocks the TUI. Falls back synchronously if cloning fails.
#[allow(clippy::too_many_arguments)]
fn enqueue_single_workspace_attach(
    entry: crate::workspace::WorkspaceAttachment,
    reload_env_and_secrets: bool,
    ws_attach_worker: &mut Option<execution::WorkspaceAttachWorker>,
    ws_attach_in_flight: &mut bool,
    pending_attachments: &mut Vec<PendingWorkspaceNode>,
    failed_attachments: &mut Vec<crate::workspace::FailedAttachment>,
    conn: &Connection,
    project_dir: &std::path::Path,
    env_profile: Option<&str>,
    is_quack: bool,
) -> String {
    let alias = entry.alias.clone();
    if ws_attach_worker.is_none() {
        if let Ok(w) = execution::WorkspaceAttachWorker::spawn(
            conn,
            project_dir.to_path_buf(),
            env_profile.map(String::from),
            is_quack,
        ) {
            *ws_attach_worker = Some(w);
        }
    }

    if let Some(worker) = ws_attach_worker.as_ref() {
        failed_attachments.retain(|f| !f.alias.eq_ignore_ascii_case(&alias));
        let next_state = if *ws_attach_in_flight {
            PendingAttachState::Waiting
        } else {
            PendingAttachState::Connecting
        };
        if let Some(existing) = pending_attachments
            .iter_mut()
            .find(|p| p.entry.alias.eq_ignore_ascii_case(&alias))
        {
            existing.state = next_state;
        } else {
            pending_attachments.push(PendingWorkspaceNode {
                entry: entry.clone(),
                state: next_state,
            });
        }
        *ws_attach_in_flight = true;
        if worker.send(execution::WorkspaceAttachCmd::AttachSingle {
            entry: entry.clone(),
            reload_env_and_secrets,
            select_as_active: true,
        }) {
            return format!("⏳ Connecting workspace catalog '{}' in background...", alias);
        }
    }

    // Synchronous fallback only if connection cloning is unavailable
    let mut tmp_failed = vec![crate::workspace::FailedAttachment {
        alias: alias.clone(),
        attach_type: entry.attach_type.clone(),
        kind: crate::workspace::AttachmentIssueKind::ConnectionFailed(String::new()),
        entry,
    }];
    let (ok, msg) = retry_failed_workspace_attachment(
        &alias,
        &mut tmp_failed,
        conn,
        project_dir,
        env_profile,
    );
    pending_attachments.retain(|p| !p.entry.alias.eq_ignore_ascii_case(&alias));
    failed_attachments.retain(|f| !f.alias.eq_ignore_ascii_case(&alias));
    if !ok {
        failed_attachments.extend(tmp_failed);
    }
    msg
}

fn retry_failed_workspace_attachment(
    alias: &str,
    failed_attachments: &mut Vec<crate::workspace::FailedAttachment>,
    conn: &Connection,
    project_dir: &std::path::Path,
    env_profile: Option<&str>,
) -> (bool, String) {
    let Some(pos) = failed_attachments
        .iter()
        .position(|f| f.alias.eq_ignore_ascii_case(alias))
    else {
        return (false, format!("Attachment '{}' is not in the retry queue.", alias));
    };
    crate::engine::load_env_files(project_dir, env_profile);
    let _ = crate::workspace::apply_workspace_secrets(conn, project_dir, env_profile);
    let entry = failed_attachments[pos].entry.clone();
    match crate::workspace::attach_single_workspace_entry(conn, &entry, project_dir, env_profile) {
        Ok(()) => {
            failed_attachments.remove(pos);
            (
                true,
                format!("✓ Reconnected workspace catalog '{}' successfully!", alias),
            )
        }
        Err(kind) => {
            failed_attachments[pos].kind = kind;
            let detail = failed_attachments[pos].detail_message();
            (false, format!("⚠️ {}", detail))
        }
    }
}

/// The main execution loop for the IDE/Explorer feature.
/// Handles rendering the UI layout, capturing keyboard/mouse events, managing tabs,
/// and securely executing raw DuckDB queries from the active text buffer.
pub fn run_ide_loop(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    conn: &Connection,
    project_dir: &PathBuf,
    db_path: &str,
    quack_disable_ssl: bool,
) -> Result<()> {
    run_ide_loop_with_workspace(
        terminal,
        conn,
        project_dir,
        db_path,
        quack_disable_ssl,
        None,
        None,
    )
}

/// Workspace-aware IDE entrypoint supporting `--env <profile>` persistence and resilient
/// offline/missing-env placeholder nodes in Explorer.
pub fn run_ide_loop_with_workspace(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    conn: &Connection,
    project_dir: &PathBuf,
    db_path: &str,
    quack_disable_ssl: bool,
    env_profile: Option<&str>,
    workspace_report: Option<crate::workspace::WorkspaceApplyReport>,
) -> Result<()> {
    run_ide_loop_with_deferred_workspace(
        terminal,
        conn,
        project_dir,
        db_path,
        quack_disable_ssl,
        env_profile,
        workspace_report,
        None,
    )
}

/// Fast-boot IDE entrypoint that opens the TUI immediately and attaches declarative workspace
/// `[[secrets]]` and `[[attach]]` catalogs asynchronously in the background (with live
/// connecting / waiting / lazy status indicators in the Explorer sidebar).
#[allow(clippy::too_many_arguments)]
pub fn run_ide_loop_with_deferred_workspace(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    conn: &Connection,
    project_dir: &PathBuf,
    db_path: &str,
    quack_disable_ssl: bool,
    env_profile: Option<&str>,
    workspace_report: Option<crate::workspace::WorkspaceApplyReport>,
    deferred_workspace: Option<crate::workspace::DeferredWorkspacePlan>,
) -> Result<()> {
    let is_quack = db_path.starts_with("quack:");
    let is_remote_db = is_quack || db_path.starts_with("md:") || db_path.starts_with("motherduck:") || db_path.starts_with("ducklake:");

    let local_duckdb_version: String = conn
        .query_row("SELECT version();", [], |r| r.get(0))
        .unwrap_or_else(|_| "unknown".to_string());

    let remote_duckdb_version: Option<String> = if is_quack {
        conn.query_row(
            "SELECT * FROM target_db.query('SELECT version()');",
            [],
            |r| r.get(0),
        )
        .ok()
    } else if is_remote_db {
        conn.query_row("SELECT version();", [], |r| r.get(0)).ok()
    } else {
        None
    };

    let mut failed_attachments: Vec<crate::workspace::FailedAttachment> = workspace_report
        .as_ref()
        .map(|r| r.failed_attachments.clone())
        .unwrap_or_default();
    let initial_ws_summary = workspace_report
        .as_ref()
        .and_then(|r| r.status_summary());

    let workspace_catalog_entries: Vec<crate::workspace::WorkspaceAttachment> =
        deferred_workspace
            .as_ref()
            .map(|p| p.config.attachments.clone())
            .unwrap_or_default();
    let mut pending_attachments: Vec<PendingWorkspaceNode> = Vec::new();
    let mut ws_attach_worker: Option<execution::WorkspaceAttachWorker> = None;
    let mut ws_attach_total: usize = 0;
    let mut ws_attach_done: usize = 0;
    let mut ws_attach_connected: usize = 0;
    let mut ws_attach_in_flight: bool = false;
    let mut ws_snapshots_in_flight: usize = 0;
    let mut ws_functions_in_flight: bool = false;
    let mut duckdb_functions: Vec<FunctionMeta> = Vec::new();
    let mut intellisense = intellisense::IntellisenseState::new();
    let mut column_value_cache = intellisense::ColumnValueCache::new();
    let mut sampling_value_keys: HashSet<(String, String, String, String)> = HashSet::new();
    let mut live_lint_enabled: bool = true;
    let mut lint_generation: u64 = 0;
    let mut lint_dirty_since: Option<Instant> = None;
    let mut lint_in_flight_gen: Option<u64> = None;
    let mut active_diagnostic: Option<(usize, intellisense::SqlDiagnostic)> = None;
    let mut last_lint_context: (usize, String) = (0, String::new());
    let mut refreshing_catalogs: HashSet<String> = HashSet::new();
    let mut ws_spinner_frame: usize = 0;
    let mut column_cache = ExplorerColumnCache::new();
    let mut ws_secret_warnings: Vec<String> = Vec::new();
    let preferred_catalog: Option<String> = deferred_workspace
        .as_ref()
        .and_then(|p| p.requested_catalog.clone());
    let mut user_selected_db = false;
    let mut default_catalog_applied = false;
    let mut startup_status_override: Option<String> = None;
    let is_deferred_startup = deferred_workspace.is_some();

    if let Some(plan) = deferred_workspace {
        let mut startup_queue: Vec<crate::workspace::WorkspaceAttachment> = Vec::new();
        for entry in &plan.config.attachments {
            if entry.lazy {
                pending_attachments.push(PendingWorkspaceNode {
                    entry: entry.clone(),
                    state: PendingAttachState::Lazy,
                });
            } else {
                let missing =
                    crate::workspace::check_missing_env_vars(entry, project_dir, env_profile);
                if !missing.is_empty() {
                    failed_attachments.push(crate::workspace::FailedAttachment {
                        alias: entry.alias.clone(),
                        attach_type: entry.attach_type.clone(),
                        kind: crate::workspace::AttachmentIssueKind::MissingEnv(missing),
                        entry: entry.clone(),
                    });
                } else {
                    // Up to 6 catalogs attach in parallel immediately once extensions pre-load
                    let state = if startup_queue.len() < 6 {
                        PendingAttachState::Connecting
                    } else {
                        PendingAttachState::Waiting
                    };
                    pending_attachments.push(PendingWorkspaceNode {
                        entry: entry.clone(),
                        state,
                    });
                    startup_queue.push(entry.clone());
                }
            }
        }

        let lazy_count = pending_attachments
            .iter()
            .filter(|p| p.state == PendingAttachState::Lazy)
            .count();

        if !startup_queue.is_empty() || !plan.config.secrets.is_empty() {
            ws_attach_total = startup_queue.len();
            if let Ok(worker) = execution::WorkspaceAttachWorker::spawn(
                conn,
                project_dir.clone(),
                env_profile.map(String::from),
                is_quack,
            ) {
                if worker.send(execution::WorkspaceAttachCmd::AttachStartup {
                    secrets_config: plan.config,
                    entries: startup_queue,
                }) {
                    ws_attach_in_flight = true;
                    ws_attach_worker = Some(worker);
                    if ws_attach_total > 1 {
                        startup_status_override = Some(format!(
                            "⏳ Connecting {} workspace catalogs in parallel...",
                            ws_attach_total
                        ));
                    } else if ws_attach_total == 1 {
                        let first_alias = pending_attachments
                            .iter()
                            .find(|p| p.state == PendingAttachState::Connecting)
                            .map(|p| p.entry.alias.as_str())
                            .unwrap_or("catalog");
                        startup_status_override =
                            Some(format!("⏳ Connecting '{}'...", first_alias));
                    } else {
                        startup_status_override =
                            Some("⏳ Loading workspace secrets in background...".to_string());
                    }
                }
            } else {
                // Fallback if cloning connection ever fails: apply synchronously
                pending_attachments.retain(|p| p.state == PendingAttachState::Lazy);
                let _ = crate::workspace::apply_workspace_secrets_from_config(
                    conn,
                    &plan.config,
                    project_dir,
                    env_profile,
                );
                for entry in &startup_queue {
                    if let Err(kind) = crate::workspace::attach_single_workspace_entry(
                        conn,
                        entry,
                        project_dir,
                        env_profile,
                    ) {
                        failed_attachments.push(crate::workspace::FailedAttachment {
                            alias: entry.alias.clone(),
                            attach_type: entry.attach_type.clone(),
                            kind,
                            entry: entry.clone(),
                        });
                    }
                }
            }
        } else if lazy_count > 0 || !failed_attachments.is_empty() {
            let mut bits = Vec::new();
            if lazy_count > 0 {
                bits.push(format!("{} lazy (Enter to connect)", lazy_count));
            }
            if !failed_attachments.is_empty() {
                bits.push(format!("⚠️ {} skipped", failed_attachments.len()));
            }
            startup_status_override = Some(format!("Workspace ready: {}", bits.join(" | ")));
        }
    }

    let mut meta = load_explorer_metadata_with_options(
        conn,
        project_dir,
        is_quack,
        false,
        !is_deferred_startup,
    );

    // Warm live DuckDB + extension functions asynchronously in background for SQL IntelliSense
    if ws_attach_worker.is_none() {
        if let Ok(w) = execution::WorkspaceAttachWorker::spawn(
            conn,
            project_dir.clone(),
            env_profile.map(String::from),
            is_quack,
        ) {
            ws_attach_worker = Some(w);
        }
    }
    if let Some(worker) = ws_attach_worker.as_ref() {
        if worker.send(execution::WorkspaceAttachCmd::LoadFunctions) {
            ws_functions_in_flight = true;
        }
    }
    let mut tabs: Vec<EditorTab> = vec![EditorTab::new(meta.active_database.clone())];
    let mut active_tab_index: usize = 0;
    let mut db_picker_modal = DatabasePickerModalState::new();
    let mut exit_confirm_modal = ExitConfirmationModalState::new();

    let mut focus = FocusPane::Editor;
    let mut status_msg = startup_status_override
        .or(initial_ws_summary)
        .unwrap_or_else(|| {
            String::from(
                "Ready. Alt+1/2/3 or Alt+Arrows to switch panes. Tab indents in Editor. '?' for Help.",
            )
        });

    let multi_db_ui =
        meta.databases.len() > 1 || !pending_attachments.is_empty() || !failed_attachments.is_empty();
    let mut expanded_groups: HashSet<String> = if multi_db_ui {
        let mut set = HashSet::new();
        for db in &meta.databases {
            set.insert(format!("db:{}", db.name));
            set.insert(format!("{}:Tables", db.name));
        }
        set.insert("Macros".to_string());
        set.insert("Queries".to_string());
        set
    } else {
        vec![
            "Tables",
            "Views",
            "Macros",
            "Queries",
            "Secrets & Cloud Buckets",
        ]
        .into_iter()
        .map(|s| s.to_string())
        .collect()
    };
    let mut expanded_tables: HashSet<String> = HashSet::new();
    let mut attach_modal = AttachModalState::new();
    let mut secret_modal = SecretModalState::new();
    let mut add_bucket_modal = AddBucketModalState::new();

    let queries_dir = project_dir.join("queries");

    let mut explorer_mode = ExplorerMode::Database;
    // Lazy-loaded when switching to Project mode (F4) to avoid spawning git subprocesses at startup
    let (mut git_branch, mut git_status): (Option<String>, std::collections::HashMap<PathBuf, String>) =
        (None, std::collections::HashMap::new());
    let mut expanded_project_groups: HashSet<String> = vec![
        "proj:schemas",
        "proj:sequences",
        "proj:tables",
        "proj:views",
        "proj:macros",
        "proj:triggers",
        "proj:queries",
        "proj:seeds",
    ]
    .into_iter()
    .map(|s| s.to_string())
    .collect();

    let mut new_asset_modal = NewAssetModalState::new();
    let mut in_ide_diff_modal = InIdeDiffModalState::new();
    let mut time_travel_modal = TimeTravelModalState::new();
    let mut quack_auth_modal = QuackAuthModalState::new();
    let mut export_modal = ExportModalState::new();
    let mut profiler_modal = ProfilerModalState::new();

    let mut explorer_state = ListState::default();
    let mut explorer_horizontal_scroll: usize = 0;
    let mut explorer_width_percent: u16 = 25;
    let mut explorer_items = build_db_explorer_items(
        &meta,
        &expanded_groups,
        &expanded_tables,
        conn,
        is_quack,
        &pending_attachments,
        &failed_attachments,
        ws_spinner_frame,
        &mut column_cache,
        &refreshing_catalogs,
    );

    if !explorer_items.is_empty() {
        explorer_state.select(Some(0));
    }

    let mut current_editor_rect = Rect::default();
    let mut current_diag_strip_rect = Rect::default();
    let mut current_editor_run_stmt_cols: Option<(u16, u16)> = None;
    let mut current_editor_run_all_cols: (u16, u16) = (0, 0);
    let mut current_explorer_rect = Rect::default();
    let mut current_explorer_expand_rect = Rect::default();
    let mut current_explorer_collapse_rect = Rect::default();
    let mut current_explorer_list_rect = Rect::default();
    let mut current_tabs_rect = Rect::default();
    let mut current_results_rect = Rect::default();
    let mut current_status_rect = Rect::default();
    let mut current_exit_dialog_rect = Rect::default();
    let mut show_help = false;
    let mut help_scroll: u16 = 0;
    let mut max_help_scroll: u16 = 0;
    let mut show_schema_visualizer = false;
    let mut schema_ascii_tree = String::new();
    let mut schema_scroll = 0;
    let mut max_schema_scroll = 0;
    // Lazy-initialized on first copy/paste to avoid Wayland/X11 IPC handshake at startup
    let mut os_clipboard: Option<arboard::Clipboard> = None;
    let mut active_bg_query: Option<ActiveBackgroundQuery> = None;
    let mut last_rendered_buf: Option<ratatui::buffer::Buffer> = None;
    let mut deferred_explorer_refresh = false;

    loop {
        // 1. Poll active background query completion (non-blocking)
        if profiler_modal.is_open {
            profiler_modal.poll_background();
        }
        if let Some(bg) = active_bg_query.as_mut() {
            match bg.rx.try_recv() {
                Ok(outcome) => {
                    if let Some(h) = bg.handle.take() {
                        let _ = h.join();
                    }
                    active_bg_query = None;
                    let tab_idx = outcome.tab_index.min(tabs.len().saturating_sub(1));
                    let target_tab = &mut tabs[tab_idx];
                    if !outcome.preserve_results {
                        target_tab.column_names = outcome.column_names;
                        target_tab.query_results = outcome.query_results;
                        target_tab.is_paginated = outcome.is_paginated;
                        target_tab.horizontal_scroll = 0;
                        if !target_tab.query_results.is_empty() {
                            target_tab.results_state.select(Some(0));
                        } else {
                            target_tab.results_state.select(None);
                        }
                    }
                    if let Some(ref err_str) = outcome.error_for_highlight {
                        handle_sql_error_position(&mut target_tab.textarea, err_str);
                    } else if active_diagnostic
                        .as_ref()
                        .map(|(ti, _)| *ti == tab_idx)
                        .unwrap_or(false)
                    {
                        active_diagnostic = None;
                    }
                    status_msg = if tab_idx != active_tab_index {
                        format!("[Tab {}] {}", tab_idx + 1, outcome.status_msg)
                    } else {
                        outcome.status_msg
                    };
                    if outcome.trigger_explorer_refresh {
                        deferred_explorer_refresh = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if let Some(h) = bg.handle.take() {
                        let _ = h.join();
                    }
                    active_bg_query = None;
                    status_msg = "Execution Error: Background query worker terminated unexpectedly.".to_string();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        // 1b. Poll background workspace attach events (non-blocking)
        let mut ws_ui_dirty = false;
        let mut drained_ws_events: Vec<execution::WorkspaceAttachEvent> = Vec::new();
        if let Some(worker) = ws_attach_worker.as_ref() {
            while let Ok(ev) = worker.ev_rx.try_recv() {
                drained_ws_events.push(ev);
            }
        }
        for ev in drained_ws_events {
            match ev {
                execution::WorkspaceAttachEvent::SecretsApplied {
                    loaded_count,
                    warnings,
                    secrets,
                    cloud_buckets,
                } => {
                    ws_secret_warnings = warnings;
                    meta.secrets = secrets;
                    meta.cloud_buckets = cloud_buckets;
                    if ws_attach_total == 0 && active_bg_query.is_none() {
                        if !ws_secret_warnings.is_empty() {
                            status_msg = format!(
                                "Loaded {} secret(s) | ⚠️ {} warning(s)",
                                loaded_count,
                                ws_secret_warnings.len()
                            );
                        } else if loaded_count > 0 {
                            status_msg =
                                format!("✓ Loaded {} workspace secret(s).", loaded_count);
                        }
                    }
                    ws_ui_dirty = true;
                }
                execution::WorkspaceAttachEvent::Connecting { alias } => {
                    for p in &mut pending_attachments {
                        if p.entry.alias.eq_ignore_ascii_case(&alias) {
                            p.state = PendingAttachState::Connecting;
                        }
                    }
                    if active_bg_query.is_none() {
                        if ws_attach_total > 1 {
                            let active_count = pending_attachments
                                .iter()
                                .filter(|p| p.state == PendingAttachState::Connecting)
                                .count();
                            status_msg = format!(
                                "⏳ Connecting {} catalog(s) in parallel ({}/{} done)...",
                                active_count.max(1),
                                ws_attach_done,
                                ws_attach_total
                            );
                        } else {
                            status_msg = format!("⏳ Connecting '{}'...", alias);
                        }
                    }
                    ws_ui_dirty = true;
                }
                execution::WorkspaceAttachEvent::Connected {
                    alias,
                    is_default,
                    select_as_active,
                    db_info,
                } => {
                    pending_attachments.retain(|p| !p.entry.alias.eq_ignore_ascii_case(&alias));
                    failed_attachments.retain(|f| !f.alias.eq_ignore_ascii_case(&alias));
                    ws_attach_done = ws_attach_done.saturating_add(1);
                    ws_attach_connected = ws_attach_connected.saturating_add(1);
                    expanded_groups.insert(format!("db:{}", alias));
                    expanded_groups.insert(format!("{}:Tables", alias));

                    merge_database_into_metadata(&mut meta, *db_info);

                    let matches_preferred = preferred_catalog
                        .as_deref()
                        .map(|p| p.eq_ignore_ascii_case(&alias))
                        .unwrap_or(false);
                    let should_activate = select_as_active
                        || (!user_selected_db
                            && (matches_preferred
                                || (preferred_catalog.is_none()
                                    && (is_default || !default_catalog_applied))));

                    if should_activate {
                        if active_bg_query.is_none() {
                            let _ = conn.execute_batch(&format!(
                                "USE {};",
                                crate::sql_utils::quote_ident(&alias)
                            ));
                        }
                        if select_as_active {
                            tabs[active_tab_index].target_database = alias.clone();
                            user_selected_db = true;
                        } else {
                            for t in &mut tabs {
                                if t.target_database.is_empty() || t.target_database == "memory" {
                                    t.target_database = alias.clone();
                                }
                            }
                            if tabs[active_tab_index].target_database.is_empty()
                                || tabs[active_tab_index].target_database == "memory"
                                || is_default
                                || matches_preferred
                            {
                                tabs[active_tab_index].target_database = alias.clone();
                            }
                        }
                        if is_default || matches_preferred || !default_catalog_applied {
                            default_catalog_applied = true;
                        }
                    }

                    sync_active_database_marker(
                        &mut meta,
                        &tabs[active_tab_index].target_database,
                    );

                    if active_bg_query.is_none() {
                        if select_as_active {
                            status_msg = format!("✓ Connected workspace catalog '{}'!", alias);
                        } else if ws_attach_done < ws_attach_total {
                            status_msg = format!(
                                "✓ Connected '{}' ({}/{})...",
                                alias, ws_attach_done, ws_attach_total
                            );
                        }
                    }
                    if live_lint_enabled {
                        lint_dirty_since = Some(Instant::now());
                    }
                    ws_ui_dirty = true;
                }
                execution::WorkspaceAttachEvent::ColumnsWarmed {
                    db_name,
                    terms,
                    columns,
                    foreign_keys,
                } => {
                    merge_dictionary_terms(&mut meta, terms);
                    merge_column_metadata(&mut meta, &db_name, columns);
                    merge_foreign_keys(&mut meta, &db_name, foreign_keys);
                    if live_lint_enabled && active_diagnostic.is_some() {
                        lint_dirty_since = Some(Instant::now());
                    }
                }
                execution::WorkspaceAttachEvent::FunctionsLoaded { functions } => {
                    duckdb_functions = functions;
                    ws_functions_in_flight = false;
                }
                execution::WorkspaceAttachEvent::SqlValidated {
                    generation,
                    tab_index,
                    stmt_start_row,
                    error,
                } => {
                    if generation == lint_generation {
                        lint_in_flight_gen = None;
                        if tab_index == active_tab_index && live_lint_enabled {
                            if let Some(err_str) = error {
                                let diag = intellisense::parse_duckdb_diagnostic(
                                    &err_str,
                                    stmt_start_row,
                                    tabs[tab_index].textarea.lines(),
                                    &meta,
                                    &duckdb_functions,
                                    &tabs[tab_index].target_database,
                                );
                                active_diagnostic = Some((tab_index, diag));
                            } else {
                                active_diagnostic = None;
                            }
                        }
                    }
                }
                execution::WorkspaceAttachEvent::ColumnValuesSampled { cache_key, values } => {
                    sampling_value_keys.remove(&cache_key);
                    column_value_cache.insert(cache_key, values);
                    // Live-refresh open IntelliSense popup if the user is still inside IN (...)
                    if focus == FocusPane::Editor && intellisense.is_open {
                        let cursor = tabs[active_tab_index].textarea.cursor();
                        let lines: Vec<String> = tabs[active_tab_index].textarea.lines().to_vec();
                        let target_db = tabs[active_tab_index].target_database.clone();
                        let _ = intellisense.update(
                            &lines,
                            cursor.0,
                            cursor.1,
                            &meta,
                            &duckdb_functions,
                            &target_db,
                            &pending_attachments,
                            &failed_attachments,
                            &column_value_cache,
                            true,
                        );
                    }
                }
                execution::WorkspaceAttachEvent::CatalogRefreshed { alias, db_info } => {
                    refreshing_catalogs.remove(&alias.to_ascii_lowercase());
                    if let Some(info) = db_info {
                        let tbl_count = info.tables.len();
                        let view_count = info.views.len();
                        merge_database_into_metadata(&mut meta, *info);
                        sync_active_database_marker(
                            &mut meta,
                            &tabs[active_tab_index].target_database,
                        );
                        if active_bg_query.is_none() {
                            status_msg = format!(
                                "✓ Refreshed catalog '{}' ({} table(s), {} view(s)).",
                                alias, tbl_count, view_count
                            );
                        }
                    } else if active_bg_query.is_none() {
                        status_msg = format!("Refreshed catalog '{}'.", alias);
                    }
                    ws_ui_dirty = true;
                }
                execution::WorkspaceAttachEvent::SnapshotsLoaded { alias, snapshots } => {
                    ws_snapshots_in_flight = ws_snapshots_in_flight.saturating_sub(1);
                    let count = snapshots.len();
                    if let Some(db) = meta
                        .databases
                        .iter_mut()
                        .find(|d| d.name.eq_ignore_ascii_case(&alias))
                    {
                        db.snapshots = snapshots;
                        db.snapshots_loaded = true;
                    }
                    refresh_active_flat_lists(&mut meta);
                    if active_bg_query.is_none() {
                        status_msg = format!(
                            "Loaded {} DuckLake snapshot(s) for '{}'.",
                            count, alias
                        );
                    }
                    ws_ui_dirty = true;
                }
                execution::WorkspaceAttachEvent::Failed { failed } => {
                    let detail = failed.detail_message();
                    let failed_alias = failed.alias.clone();
                    pending_attachments
                        .retain(|p| !p.entry.alias.eq_ignore_ascii_case(&failed_alias));
                    failed_attachments.retain(|f| !f.alias.eq_ignore_ascii_case(&failed_alias));
                    failed_attachments.push(failed);
                    ws_attach_done = ws_attach_done.saturating_add(1);
                    if active_bg_query.is_none() && ws_attach_total <= 1 {
                        status_msg = format!("⚠️ {}", detail);
                    }
                    ws_ui_dirty = true;
                }
                execution::WorkspaceAttachEvent::BatchIdle => {
                    ws_attach_in_flight = false;
                    // Any leftover Connecting nodes (e.g. cancelled) drop back to Waiting
                    for p in &mut pending_attachments {
                        if p.state == PendingAttachState::Connecting {
                            p.state = PendingAttachState::Waiting;
                        }
                    }
                    if ws_attach_total > 0 && active_bg_query.is_none() {
                        let lazy_count = pending_attachments
                            .iter()
                            .filter(|p| p.state == PendingAttachState::Lazy)
                            .count();
                        let mut parts = Vec::new();
                        if ws_attach_connected > 0 {
                            parts.push(format!("{} connected", ws_attach_connected));
                        }
                        if !failed_attachments.is_empty() {
                            let locked = failed_attachments
                                .iter()
                                .filter(|f| {
                                    matches!(
                                        f.kind,
                                        crate::workspace::AttachmentIssueKind::MissingEnv(_)
                                    )
                                })
                                .count();
                            let offline = failed_attachments.len() - locked;
                            let mut fail_bits = Vec::new();
                            if offline > 0 {
                                fail_bits.push(format!("{} offline", offline));
                            }
                            if locked > 0 {
                                fail_bits.push(format!("{} missing env", locked));
                            }
                            parts.push(format!("⚠️ {}", fail_bits.join(", ")));
                        }
                        if lazy_count > 0 {
                            parts.push(format!("{} lazy (Enter / Shift+A)", lazy_count));
                        }
                        if !ws_secret_warnings.is_empty() {
                            parts.push(format!(
                                "{} secret warning(s)",
                                ws_secret_warnings.len()
                            ));
                        }
                        if !parts.is_empty() {
                            status_msg = format!("✓ Workspace ready: {}", parts.join(" | "));
                        }
                    }
                    ws_attach_total = 0;
                    ws_attach_done = 0;
                    ws_attach_connected = 0;
                    // Refresh DuckDB functions once after attachments finish so extension functions
                    // (ducklake_snapshots, mssql_scan, quack_*, etc.) appear in IntelliSense!
                    if let Some(worker) = ws_attach_worker.as_ref() {
                        if worker.send(execution::WorkspaceAttachCmd::LoadFunctions) {
                            ws_functions_in_flight = true;
                        }
                    }
                    ws_ui_dirty = true;
                }
            }
        }

        if ws_ui_dirty && explorer_mode == ExplorerMode::Database {
            let prev_key = explorer_state
                .selected()
                .and_then(|idx| explorer_items.get(idx))
                .map(|n| n.name.clone());
            let prev_idx = explorer_state.selected();
            explorer_items = build_db_explorer_items(
                &meta,
                &expanded_groups,
                &expanded_tables,
                conn,
                is_quack,
                &pending_attachments,
                &failed_attachments,
                ws_spinner_frame,
                &mut column_cache,
                &refreshing_catalogs,
            );
            if let Some(ref key) = prev_key {
                if let Some(found) = explorer_items.iter().position(|n| n.name == *key) {
                    explorer_state.select(Some(found));
                } else if let Some(sel) = prev_idx {
                    explorer_state.select(Some(sel.min(explorer_items.len().saturating_sub(1))));
                }
            } else if !explorer_items.is_empty() {
                explorer_state.select(Some(0));
            }
        }

        // 1c. Detect any tab or target-database switch (F2, Explorer DB click, tab click, Ctrl+A, etc.)
        //     and immediately clear stale diagnostics + trigger a fast re-validate on the new context.
        let current_lint_ctx = (
            active_tab_index,
            tabs[active_tab_index].target_database.clone(),
        );
        if current_lint_ctx != last_lint_context {
            last_lint_context = current_lint_ctx;
            active_diagnostic = None;
            lint_generation = lint_generation.wrapping_add(1);
            lint_in_flight_gen = None;
            if live_lint_enabled {
                lint_dirty_since = Some(
                    Instant::now()
                        .checked_sub(Duration::from_millis(350))
                        .unwrap_or_else(Instant::now),
                );
            }
        }

        // 1d. Debounced (~400ms idle) live SQL syntax & binder diagnostics via background conn.prepare()
        if live_lint_enabled
            && active_bg_query.is_none()
            && lint_dirty_since
                .map(|t| t.elapsed() >= Duration::from_millis(400))
                .unwrap_or(false)
        {
            lint_dirty_since = None;
            let cur = tabs[active_tab_index].textarea.cursor();
            let lines = tabs[active_tab_index].textarea.lines();
            if let Some(span) = intellisense::statement_span_at_cursor(lines, cur.0, cur.1) {
                if intellisense::is_safe_for_live_prepare(
                    &span.sql,
                    &pending_attachments,
                    &failed_attachments,
                ) {
                    if let Some(worker) = ws_attach_worker.as_ref() {
                        lint_generation = lint_generation.wrapping_add(1);
                        lint_in_flight_gen = Some(lint_generation);
                        let _ = worker.send(execution::WorkspaceAttachCmd::ValidateSql {
                            generation: lint_generation,
                            tab_index: active_tab_index,
                            target_database: tabs[active_tab_index].target_database.clone(),
                            stmt_start_row: span.start_row,
                            sql: span.sql,
                        });
                    }
                } else {
                    active_diagnostic = None;
                }
            } else {
                active_diagnostic = None;
            }
        }

        // Apply any deferred catalog refresh once the background worker has finished
        if deferred_explorer_refresh && active_bg_query.is_none() {
            deferred_explorer_refresh = false;
            let prev_selected = explorer_state.selected();
            if explorer_mode == ExplorerMode::Project {
                let (b, st) = get_git_branch_and_status(project_dir);
                git_branch = b;
                git_status = st;
                explorer_items =
                    rebuild_project_nodes(project_dir, &expanded_project_groups, &git_status);
            } else {
                column_cache.clear();
                column_value_cache.clear();
                meta = load_explorer_metadata_with_options(conn, project_dir, is_quack, false, true);
                sync_active_database_marker(&mut meta, &tabs[active_tab_index].target_database);
                explorer_items = build_db_explorer_items(
                    &meta,
                    &expanded_groups,
                    &expanded_tables,
                    conn,
                    is_quack,
                    &pending_attachments,
                    &failed_attachments,
                    ws_spinner_frame,
                    &mut column_cache,
                    &refreshing_catalogs,
                );
            }
            if let Some(sel) = prev_selected {
                explorer_state.select(Some(sel.min(explorer_items.len().saturating_sub(1))));
            } else if !explorer_items.is_empty() {
                explorer_state.select(Some(0));
            }
        }

        // Only sync session USE on the primary connection when no background query is running
        if active_bg_query.is_none() {
            let current_target = &tabs[active_tab_index].target_database;
            if !current_target.is_empty() && meta.active_database != *current_target {
                let _ = conn.execute(
                    &format!("USE \"{}\";", current_target.replace('"', "\"\"")),
                    [],
                );
                meta.active_database = current_target.clone();
                for db in &mut meta.databases {
                    db.is_active = db.name == *current_target;
                }
            }
        }

        terminal.draw(|f| {
            let main_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(0)].as_ref())
                .split(f.area());

            let ssh_prefix = if std::env::var("SSH_CLIENT").is_ok() {
                "[SSH Remote] "
            } else {
                ""
            };
            let version_badge = if let Some(ref r_ver) = remote_duckdb_version {
                format!(" (Remote: {} | Local: {})", r_ver, local_duckdb_version)
            } else {
                format!(" ({})", local_duckdb_version)
            };
            let top_header = Paragraph::new("").block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .title_top(
                        Line::from(format!(
                            " Target DB: {}{}{} ",
                            ssh_prefix, db_path, version_badge
                        ))
                        .alignment(Alignment::Right)
                        .style(Style::default().fg(Color::Cyan)),
                    )
                    .title_top(
                        Line::from(format!(" DuckPack v{} ", crate::engine::duckpack_version()))
                            .alignment(Alignment::Center)
                            .style(Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
                    ),
            );
            f.render_widget(top_header, main_chunks[0]);

            let exp_pct = explorer_width_percent.clamp(15, 60);
            let right_pct = 100 - exp_pct;
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints(
                    [
                        Constraint::Percentage(exp_pct),
                        Constraint::Percentage(right_pct),
                    ]
                    .as_ref(),
                )
                .split(main_chunks[1]);

            let is_error_status = status_msg.contains("Error")
                || status_msg.contains("⚠️")
                || status_msg.contains("Failed");
            let status_height =
                calculate_status_height(&status_msg, chunks[1].width as usize, chunks[1].height);

            let right_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints(
                    [
                        Constraint::Length(3),
                        Constraint::Min(8),
                        Constraint::Percentage(45),
                        Constraint::Length(status_height),
                    ]
                    .as_ref(),
                )
                .split(chunks[1]);

            let max_item_width = explorer_items
                .iter()
                .map(|item| {
                    let indent = item.level * 2;
                    let expand_indicator = if item.is_expandable { 2 } else { 0 };
                    indent + expand_indicator + item.display.chars().count()
                })
                .max()
                .unwrap_or(0);

            let explorer_inner_width = chunks[0].width.saturating_sub(2) as usize;
            let max_scroll = max_item_width.saturating_sub(explorer_inner_width);
            if explorer_horizontal_scroll > max_scroll {
                explorer_horizontal_scroll = max_scroll;
            }

            // Explorer Pane
            let mut list_items = Vec::new();
            for item in &explorer_items {
                list_items.push(ListItem::new(render_explorer_node_line(
                    item,
                    explorer_horizontal_scroll,
                )));
            }

            let explorer_border_style = if focus == FocusPane::Explorer {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default()
            };

            let explorer_title = match explorer_mode {
                ExplorerMode::Database => {
                    let ws_badge = if ws_attach_in_flight && ws_attach_total > 0 {
                        format!(
                            " [⏳ {}/{}]",
                            (ws_attach_done + 1).min(ws_attach_total),
                            ws_attach_total
                        )
                    } else if ws_attach_in_flight {
                        " [⏳ Connecting...]".to_string()
                    } else {
                        String::new()
                    };
                    if focus == FocusPane::Explorer {
                        format!(
                            " [F3: DB* | F4: Project] Database ({}%){} [W: Width | +/-: Resize | q: Query] ",
                            exp_pct, ws_badge
                        )
                    } else {
                        format!(
                            " [F3: DB* | F4: Project] Database ({}%){} ",
                            exp_pct, ws_badge
                        )
                    }
                }
                ExplorerMode::Project => {
                    let git_tag = if let Some(ref b) = git_branch {
                        format!(" ({})", b)
                    } else {
                        String::new()
                    };
                    if focus == FocusPane::Explorer {
                        format!(
                            " [F3: DB | F4: Project*] Project{} ({}%) [a: New | Enter: Open | F6: Diff] ",
                            git_tag, exp_pct
                        )
                    } else {
                        format!(" [F3: DB | F4: Project*] Project{} ({}%) ", git_tag, exp_pct)
                    }
                }
            };

            let explorer_block = Block::default()
                .borders(Borders::ALL)
                .title(explorer_title)
                .border_style(explorer_border_style);
            let explorer_inner = explorer_block.inner(chunks[0]);
            f.render_widget(explorer_block, chunks[0]);
            current_explorer_rect = chunks[0];

            let exp_inner_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(explorer_inner);
            let toolbar_area = exp_inner_chunks[0];
            let list_area = exp_inner_chunks[1];
            current_explorer_list_rect = list_area;

            let toolbar_btns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(50),
                    Constraint::Length(1),
                    Constraint::Percentage(50),
                ])
                .split(toolbar_area);
            current_explorer_expand_rect = toolbar_btns[0];
            current_explorer_collapse_rect = toolbar_btns[2];

            let expand_label = if toolbar_btns[0].width >= 14 {
                "[▼ Expand (E)]"
            } else {
                "[▼ Exp(E)]"
            };
            let collapse_label = if toolbar_btns[2].width >= 16 {
                "[▶ Collapse (C)]"
            } else {
                "[▶ Col(C)]"
            };
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    expand_label,
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )))
                .alignment(Alignment::Center),
                toolbar_btns[0],
            );
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "│",
                    Style::default().fg(Color::DarkGray),
                ))),
                toolbar_btns[1],
            );
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    collapse_label,
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )))
                .alignment(Alignment::Center),
                toolbar_btns[2],
            );

            let explorer_list = List::new(list_items).highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            );
            f.render_stateful_widget(explorer_list, list_area, &mut explorer_state);

            // Tabs Pane
            let tab_titles: Vec<Line> = tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| {
                    let name = if let Some(ref path) = tab.active_file {
                        path.file_name()
                            .unwrap_or(std::ffi::OsStr::new("unknown"))
                            .to_string_lossy()
                            .to_string()
                    } else {
                        format!("New Query {}", i + 1)
                    };
                    let dirty = if tab.is_dirty { " *" } else { "" };
                    let busy_icon = if active_bg_query
                        .as_ref()
                        .map(|bg| bg.tab_index == i)
                        .unwrap_or(false)
                    {
                        " ⏳"
                    } else {
                        ""
                    };
                    let db_badge = if !tab.target_database.is_empty() {
                        format!(" ({})", tab.target_database)
                    } else {
                        String::new()
                    };
                    let style = if i == active_tab_index {
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::DarkGray)
                    };
                    Line::from(vec![Span::styled(
                        format!(" {}{}{}{} ", name, db_badge, dirty, busy_icon),
                        style,
                    )])
                })
                .collect();

            let tabs_widget = Tabs::new(tab_titles)
                .block(Block::default().borders(Borders::ALL).title(" Open Tabs "))
                .select(active_tab_index)
                .highlight_style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::REVERSED),
                );
            f.render_widget(tabs_widget, right_chunks[0]);
            current_tabs_rect = right_chunks[0];

            // Editor Pane
            let active_tab = &mut tabs[active_tab_index];
            let file_display = if let Some(ref path) = active_tab.active_file {
                path.file_name()
                    .unwrap_or(std::ffi::OsStr::new("unknown"))
                    .to_string_lossy()
                    .to_string()
            } else {
                format!("New Query {}", active_tab_index + 1)
            };
            let dirty = if active_tab.is_dirty { " *" } else { "" };
            let (icon, db_type_tag) = if let Some(d) = meta
                .databases
                .iter()
                .find(|d| d.name == active_tab.target_database)
            {
                (db_icon(&d.db_type), format!(" ({})", d.db_type))
            } else {
                ("📁", String::new())
            };
            let editor_title = if !active_tab.target_database.is_empty() {
                format!(
                    " Editor [{}{}] ── DB: {} {}{} [F2: Switch DB] ",
                    file_display, dirty, icon, active_tab.target_database, db_type_tag
                )
            } else {
                format!(" Editor [{}{}] [F2: Switch DB] ", file_display, dirty)
            };

            let tab_diag = active_diagnostic
                .as_ref()
                .filter(|(ti, _)| *ti == active_tab_index)
                .map(|(_, d)| d);
            let (editor_area, diag_area_opt) = if tab_diag.is_some() && right_chunks[1].height >= 6 {
                let split = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(5), Constraint::Length(1)])
                    .split(right_chunks[1]);
                (split[0], Some(split[1]))
            } else {
                (right_chunks[1], None)
            };

            let sql_keywords = SQL_KEYWORD_PATTERN;
            if active_tab.textarea.is_selecting() {
                active_tab.textarea.set_search_pattern("a^").unwrap_or(());
            } else if let Some(tok) = tab_diag.and_then(|d| d.bad_token.as_deref()) {
                let pat = format!(r"(?i)\b{}\b", regex::escape(tok));
                active_tab.textarea.set_search_pattern(&pat).unwrap_or(());
                active_tab.textarea.set_search_style(
                    Style::default()
                        .fg(Color::Red)
                        .add_modifier(Modifier::UNDERLINED | Modifier::BOLD),
                );
            } else {
                active_tab
                    .textarea
                    .set_search_pattern(sql_keywords)
                    .unwrap_or(());
                active_tab.textarea.set_search_style(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                );
            }

            let editor_border_style = if focus == FocusPane::Editor {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default()
            };

            let editor_cursor = active_tab.textarea.cursor();
            let stmt_span_for_bar = intellisense::statement_span_at_cursor(
                active_tab.textarea.lines(),
                editor_cursor.0,
                editor_cursor.1,
            );
            let run_right_line = if let Some(ref sp) = stmt_span_for_bar {
                if sp.total > 1 {
                    let stmt_btn = format!(" ▶ Stmt {}/{} (F9) ", sp.index, sp.total);
                    let sep = "|";
                    let all_btn = " ▶ Run All (F5) ";
                    let right_edge = editor_area.right().saturating_sub(1);
                    let all_w = all_btn.chars().count() as u16;
                    let sep_w = sep.chars().count() as u16;
                    let stmt_w = stmt_btn.chars().count() as u16;
                    let all_start = right_edge.saturating_sub(all_w);
                    let stmt_end = all_start.saturating_sub(sep_w);
                    let stmt_start = stmt_end.saturating_sub(stmt_w);
                    current_editor_run_all_cols = (all_start, right_edge);
                    current_editor_run_stmt_cols = Some((stmt_start, stmt_end));
                    Line::from(vec![
                        Span::styled(
                            stmt_btn,
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(sep, Style::default().fg(Color::DarkGray)),
                        Span::raw(all_btn),
                    ])
                    .alignment(Alignment::Right)
                } else {
                    let run_btn = " ▶ Run (F5) ";
                    let right_edge = editor_area.right().saturating_sub(1);
                    let run_w = run_btn.chars().count() as u16;
                    current_editor_run_all_cols = (right_edge.saturating_sub(run_w), right_edge);
                    current_editor_run_stmt_cols = None;
                    Line::from(run_btn).alignment(Alignment::Right)
                }
            } else {
                let run_btn = " ▶ Run (F5) ";
                let right_edge = editor_area.right().saturating_sub(1);
                let run_w = run_btn.chars().count() as u16;
                current_editor_run_all_cols = (right_edge.saturating_sub(run_w), right_edge);
                current_editor_run_stmt_cols = None;
                Line::from(run_btn).alignment(Alignment::Right)
            };

            active_tab.textarea.set_block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(editor_title)
                    .title_bottom(
                        Line::from(
                            " ➕ New (Ctrl+T)  |  ❌ Close (Ctrl+W)  |  💾 Save (Ctrl+S)  |  ✨ Format (Ctrl+F)  |  🗄️ DB (F2) ",
                        )
                        .alignment(Alignment::Left),
                    )
                    .title_bottom(run_right_line)
                    .border_style(editor_border_style),
            );
            f.render_widget(&active_tab.textarea, editor_area);
            current_editor_rect = editor_area;

            if let (Some(diag), Some(diag_area)) = (tab_diag, diag_area_opt) {
                let right_hint = if let Some(first_fix) = diag.fixes.first() {
                    format!("  |  🔧 Fix (Alt+.): {}  |  Jump (F8) ", first_fix)
                } else {
                    "  |  Jump (F8) ".to_string()
                };
                let prefix = format!(" ⚠ Ln {}:{} — ", diag.row + 1, diag.col + 1);
                let avail_msg = (diag_area.width as usize)
                    .saturating_sub(prefix.chars().count() + right_hint.chars().count());
                let msg_trunc: String = if diag.message.chars().count() > avail_msg {
                    if avail_msg > 1 {
                        format!(
                            "{}…",
                            diag.message
                                .chars()
                                .take(avail_msg.saturating_sub(1))
                                .collect::<String>()
                        )
                    } else {
                        String::new()
                    }
                } else {
                    diag.message.clone()
                };
                let diag_line = Line::from(vec![
                    Span::styled(
                        prefix,
                        Style::default()
                            .fg(Color::LightRed)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(msg_trunc, Style::default().fg(Color::White)),
                    Span::styled(
                        right_hint,
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]);
                f.render_widget(
                    Paragraph::new(diag_line).style(Style::default().bg(Color::Rgb(55, 18, 18))),
                    diag_area,
                );
                current_diag_strip_rect = diag_area;
            } else {
                current_diag_strip_rect = Rect::default();
            }

            // Results Pane
            let results_border_style = if focus == FocusPane::Results {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default()
            };

            let active_tab = &mut tabs[active_tab_index];

            if let Some(ref bg) = active_bg_query {
                let elapsed = bg.started.elapsed();
                let frame_idx = (elapsed.as_millis() / 80) as usize;
                let other_tab_badge = if bg.tab_index != active_tab_index {
                    Some(format!("Tab {}", bg.tab_index + 1))
                } else {
                    None
                };
                render_results_loading_pane(
                    f,
                    right_chunks[2],
                    &bg.label,
                    elapsed,
                    frame_idx,
                    true,
                    bg.confirming_cancel,
                    bg.cancelling,
                    other_tab_badge.as_deref(),
                );
            } else if active_tab.query_results.is_empty() && active_tab.column_names.is_empty() {
                let results_block = Block::default()
                    .borders(Borders::ALL)
                    .title(" Results ")
                    .title_bottom(Line::from(" [?] Help ").alignment(Alignment::Right))
                    .border_style(results_border_style);
                f.render_widget(
                    Paragraph::new("No results.").block(results_block),
                    right_chunks[2],
                );
            } else {
                let total_cols = active_tab.column_names.len();
                let total_rows = active_tab.query_results.len();

                if total_cols > 0 && active_tab.horizontal_scroll >= total_cols {
                    active_tab.horizontal_scroll = total_cols.saturating_sub(1);
                }

                let avail_width = (right_chunks[2].width.saturating_sub(2) as usize).max(10);

                let mut visible_indices = Vec::new();
                let mut widths = Vec::new();
                let mut used_width: usize = 0;

                for col_idx in active_tab.horizontal_scroll..total_cols {
                    let col_name = &active_tab.column_names[col_idx];
                    let mut max_len = col_name.len();
                    for row in active_tab.query_results.iter().take(50) {
                        if let Some(cell) = row.get(col_idx) {
                            max_len = max_len.max(cell.len());
                        }
                    }
                    let col_w = (max_len + 2).clamp(6, 30);

                    if visible_indices.is_empty() || used_width + col_w <= avail_width {
                        used_width += col_w;
                        widths.push(Constraint::Length(col_w as u16));
                        visible_indices.push(col_idx);
                    } else {
                        break;
                    }
                }

                let (start_col, end_col) = if visible_indices.is_empty() {
                    (0, 0)
                } else {
                    (
                        visible_indices[0] + 1,
                        visible_indices.last().unwrap() + 1,
                    )
                };

                let row_info = if active_tab.is_paginated {
                    let offset = active_tab.pagination_offset;
                    format!(
                        "Rows {} - {} | Page Limit: {}",
                        offset + 1,
                        offset + total_rows,
                        active_tab.pagination_limit_label()
                    )
                } else {
                    format!(
                        "{} rows | Page Limit: {}",
                        total_rows,
                        active_tab.pagination_limit_label()
                    )
                };

                let col_info = if total_cols > 0 {
                    format!(" [Cols {}-{} of {}]", start_col, end_col, total_cols)
                } else {
                    String::new()
                };

                let title = format!(" Results ({}{}) ", row_info, col_info);

                let nav_hint = if total_cols > visible_indices.len() {
                    format!(
                        " ◄/► Cols | [n/p] Page | [l] Limit ({}) | [y] Copy Row | [Ctrl+O] Export | [?] Help ",
                        active_tab.pagination_limit_label()
                    )
                } else {
                    format!(
                        " [n/p] Page | [l] Limit ({}) | [y] Copy Row | [Ctrl+O] Export | [?] Help ",
                        active_tab.pagination_limit_label()
                    )
                };

                let results_block = Block::default()
                    .borders(Borders::ALL)
                    .title(title)
                    .title_bottom(Line::from(nav_hint).alignment(Alignment::Right))
                    .border_style(results_border_style);

                let header = Row::new(
                    visible_indices
                        .iter()
                        .map(|&i| active_tab.column_names[i].as_str()),
                )
                .style(Style::default().add_modifier(Modifier::BOLD));

                let rows: Vec<Row> = active_tab
                    .query_results
                    .iter()
                    .map(|r| {
                        let display_cells: Vec<&str> = visible_indices
                            .iter()
                            .map(|&i| r.get(i).map(|s| s.as_str()).unwrap_or(""))
                            .collect();
                        Row::new(display_cells)
                    })
                    .collect();

                let table = Table::new(rows, widths)
                    .header(header)
                    .block(results_block)
                    .row_highlight_style(
                        Style::default()
                            .bg(Color::DarkGray)
                            .add_modifier(Modifier::BOLD),
                    );
                f.render_stateful_widget(table, right_chunks[2], &mut active_tab.results_state);
            }
            current_results_rect = right_chunks[2];

            // Floating SQL IntelliSense dropdown (anchored to Editor cursor, underneath global modals)
            if focus == FocusPane::Editor && intellisense.is_open {
                let cursor = tabs[active_tab_index].textarea.cursor();
                intellisense::render_intellisense_popup(
                    f,
                    &mut intellisense,
                    current_editor_rect,
                    cursor.0,
                    cursor.1,
                );
            }

            // Modal overlays
            if exit_confirm_modal.is_open {
                let dirty_count = tabs.iter().filter(|t| t.is_dirty).count();
                current_exit_dialog_rect = exit_confirm_modal.render(f, dirty_count);
            } else if show_help {
                max_help_scroll = render_help_modal(f, help_scroll);
            } else if show_schema_visualizer {
                max_schema_scroll =
                    render_schema_visualizer_modal(f, &schema_ascii_tree, schema_scroll);
            } else if db_picker_modal.is_open {
                db_picker_modal.render(
                    f,
                    &meta.databases,
                    &tabs[active_tab_index].target_database,
                );
            } else if attach_modal.is_open {
                attach_modal.render(f);
            } else if secret_modal.is_open {
                secret_modal.render(f);
            } else if add_bucket_modal.is_open {
                add_bucket_modal.render(f);
            } else if new_asset_modal.is_open {
                new_asset_modal.render(f, project_dir);
            } else if in_ide_diff_modal.is_open {
                in_ide_diff_modal.render(f);
            } else if time_travel_modal.is_open {
                time_travel_modal.render(f);
            } else if quack_auth_modal.is_open {
                quack_auth_modal.render(f);
            } else if export_modal.is_open {
                export_modal.render(f);
            } else if profiler_modal.is_open {
                profiler_modal.render(f);
            }

            // Status Bar
            let status_title = if status_msg.starts_with("📋 [Copied] ") {
                " Status [Copied to clipboard! 📋] "
            } else if is_error_status {
                " Status / Error [Click box to copy 📋] "
            } else {
                " Status [Click box to copy 📋] "
            };

            let bg_status_override: Option<(String, Color, String)> =
                active_bg_query.as_ref().map(|bg| {
                    let elapsed = bg.started.elapsed();
                    let frame_idx = (elapsed.as_millis() / 80) as usize;
                    let headline =
                        format_loading_spinner_line(frame_idx, &bg.label, elapsed, bg.cancelling);
                    if bg.cancelling {
                        (
                            " Status [Cancelling...] ".to_string(),
                            Color::Yellow,
                            headline,
                        )
                    } else if bg.confirming_cancel {
                        (
                            " Status [Cancel Query? y/N] ".to_string(),
                            Color::Yellow,
                            "Cancel running query? Press [y/Enter] to cancel or [n/Esc] to keep running.".to_string(),
                        )
                    } else {
                        (
                            " Status [Busy — Esc to cancel] ".to_string(),
                            Color::Cyan,
                            if status_msg.starts_with("Query ") || status_msg.starts_with("Cannot ") {
                                format!("{}  •  {}", headline, status_msg)
                            } else {
                                format!("{}  •  Esc to cancel", headline)
                            },
                        )
                    }
                });

            let (status_title_owned, status_border_color, status_text_owned) =
                if let Some((t, c, txt)) = bg_status_override {
                    (t, c, txt)
                } else {
                    (
                        status_title.to_string(),
                        if is_error_status {
                            Color::LightRed
                        } else {
                            Color::DarkGray
                        },
                        status_msg.clone(),
                    )
                };

            let status_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .padding(Padding::horizontal(1))
                .border_style(if is_error_status || active_bg_query.is_some() {
                    Style::default()
                        .fg(status_border_color)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                })
                .title(Line::from(status_title_owned).style(if is_error_status {
                    Style::default()
                        .fg(Color::LightRed)
                        .add_modifier(Modifier::BOLD)
                } else if active_bg_query.is_some() {
                    Style::default()
                        .fg(status_border_color)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Cyan)
                }));

            let status = Paragraph::new(status_text_owned)
                .block(status_block)
                .style(if is_error_status && active_bg_query.is_none() {
                    Style::default().fg(Color::LightRed)
                } else {
                    Style::default().fg(Color::White)
                })
                .wrap(Wrap { trim: false });
            f.render_widget(status, right_chunks[3]);
            current_status_rect = right_chunks[3];
            // Capture the freshly rendered frame BEFORE swap_buffers() resets current_buffer_mut()
            last_rendered_buf = Some(f.buffer_mut().clone());
        })?;

        let mut execute_query = false;
        let mut execute_current_statement = false;
        let mut save_query = false;
        let mut export_query = false;
        let mut format_query = false;
        let mut new_tab = false;
        let mut close_tab = false;
        let mut trigger_explorer_action = false;
        let mut trigger_explorer_refresh = false;
        let mut trigger_expand_all = false;
        let mut trigger_collapse_all = false;
        let mut trigger_pagination: Option<i32> = None;

        let has_connecting_workspace = pending_attachments
            .iter()
            .any(|p| p.state == PendingAttachState::Connecting);
        let ev = if active_bg_query.is_some()
            || ws_attach_in_flight
            || has_connecting_workspace
            || ws_snapshots_in_flight > 0
            || ws_functions_in_flight
            || !refreshing_catalogs.is_empty()
            || !sampling_value_keys.is_empty()
            || lint_dirty_since.is_some()
            || lint_in_flight_gen.is_some()
            || profiler_modal.is_loading()
        {
            if event::poll(Duration::from_millis(80))? {
                event::read()?
            } else {
                if has_connecting_workspace && explorer_mode == ExplorerMode::Database {
                    ws_spinner_frame = ws_spinner_frame.wrapping_add(1);
                    for node in &mut explorer_items {
                        if let NodeType::PendingAttachment {
                            alias,
                            state: PendingAttachState::Connecting,
                            ..
                        } = &node.node_type
                        {
                            if let Some(p) = pending_attachments
                                .iter()
                                .find(|p| p.entry.alias.eq_ignore_ascii_case(alias))
                            {
                                node.display = p.explorer_display(ws_spinner_frame);
                            }
                        }
                    }
                }
                continue;
            }
        } else {
            event::read()?
        };

        match ev {
            Event::Mouse(mouse) => {
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    // Click inside floating SQL IntelliSense popup accepts the clicked suggestion immediately
                    if focus == FocusPane::Editor && intellisense.is_open {
                        if mouse.row >= intellisense.list_rect.top()
                            && mouse.row < intellisense.list_rect.bottom()
                            && mouse.column >= intellisense.list_rect.left()
                            && mouse.column < intellisense.list_rect.right()
                        {
                            let clicked_idx = (mouse.row - intellisense.list_rect.top()) as usize
                                + intellisense.scroll_offset;
                            if clicked_idx < intellisense.items.len() {
                                intellisense.selected_index = clicked_idx;
                                if let Some(msg) = accept_intellisense_selection(
                                    &mut tabs[active_tab_index],
                                    &mut intellisense,
                                ) {
                                    status_msg = msg;
                                } else {
                                    active_diagnostic = None;
                                    if live_lint_enabled {
                                        lint_dirty_since = Some(Instant::now());
                                    }
                                }
                            }
                            continue;
                        } else if mouse.row < intellisense.popup_rect.top()
                            || mouse.row >= intellisense.popup_rect.bottom()
                            || mouse.column < intellisense.popup_rect.left()
                            || mouse.column >= intellisense.popup_rect.right()
                        {
                            intellisense.close();
                        } else {
                            continue;
                        }
                    }

                    if exit_confirm_modal.is_open {
                        if mouse.row == current_exit_dialog_rect.bottom().saturating_sub(2) {
                            let center_x = current_exit_dialog_rect.left()
                                + current_exit_dialog_rect.width / 2;
                            if mouse.column >= current_exit_dialog_rect.left()
                                && mouse.column < center_x
                            {
                                if let Some(bg) = active_bg_query.take() {
                                    bg.cancel_and_join();
                                }
                                break;
                            } else if mouse.column >= center_x
                                && mouse.column <= current_exit_dialog_rect.right()
                            {
                                exit_confirm_modal.close();
                                status_msg = "Exit cancelled".to_string();
                            }
                        } else if mouse.row < current_exit_dialog_rect.top()
                            || mouse.row >= current_exit_dialog_rect.bottom()
                            || mouse.column < current_exit_dialog_rect.left()
                            || mouse.column >= current_exit_dialog_rect.right()
                        {
                            exit_confirm_modal.close();
                            status_msg = "Exit cancelled".to_string();
                        }
                    } else if mouse.row >= current_status_rect.top()
                        && mouse.row < current_status_rect.bottom()
                        && mouse.column >= current_status_rect.left()
                        && mouse.column < current_status_rect.right()
                    {
                        let clean_text =
                            if let Some(stripped) = status_msg.strip_prefix("📋 [Copied] ") {
                                stripped.to_string()
                            } else {
                                status_msg.clone()
                            };
                        if !clean_text.is_empty() {
                            if set_clipboard_text(&clean_text, &mut os_clipboard) {
                                if !status_msg.starts_with("📋 [Copied] ") {
                                    status_msg = format!("📋 [Copied] {}", status_msg);
                                }
                            }
                        }
                    } else if current_diag_strip_rect.height > 0
                        && mouse.row >= current_diag_strip_rect.top()
                        && mouse.row < current_diag_strip_rect.bottom()
                        && mouse.column >= current_diag_strip_rect.left()
                        && mouse.column < current_diag_strip_rect.right()
                    {
                        if let Some((_, diag)) = active_diagnostic
                            .as_ref()
                            .filter(|(ti, _)| *ti == active_tab_index)
                        {
                            focus = FocusPane::Editor;
                            if !diag.fixes.is_empty() {
                                let end_col = diag.col
                                    + diag
                                        .bad_token
                                        .as_deref()
                                        .map(|s| s.chars().count())
                                        .unwrap_or(0);
                                tabs[active_tab_index]
                                    .textarea
                                    .move_cursor(tui_textarea::CursorMove::Jump(
                                        diag.row as u16,
                                        end_col as u16,
                                    ));
                                intellisense.open_quick_fixes(diag);
                            } else {
                                tabs[active_tab_index]
                                    .textarea
                                    .move_cursor(tui_textarea::CursorMove::Jump(
                                        diag.row as u16,
                                        diag.col as u16,
                                    ));
                            }
                            status_msg = format!(
                                "⚠ Ln {}:{} — {}",
                                diag.row + 1,
                                diag.col + 1,
                                diag.message
                            );
                        }
                    } else if mouse.row == current_editor_rect.bottom().saturating_sub(1) {
                        if let Some((stmt_start, stmt_end)) = current_editor_run_stmt_cols {
                            if mouse.column >= stmt_start && mouse.column < stmt_end {
                                execute_current_statement = true;
                            }
                        }
                        if !execute_current_statement
                            && mouse.column >= current_editor_run_all_cols.0
                            && mouse.column <= current_editor_run_all_cols.1
                        {
                            execute_query = true;
                        }
                        if mouse.column >= current_editor_rect.left()
                            && mouse.column <= current_editor_rect.left() + 18
                        {
                            new_tab = true;
                        }
                        if mouse.column > current_editor_rect.left() + 18
                            && mouse.column <= current_editor_rect.left() + 40
                        {
                            close_tab = true;
                        }
                        if mouse.column > current_editor_rect.left() + 40
                            && mouse.column <= current_editor_rect.left() + 61
                        {
                            save_query = true;
                        }
                        if mouse.column > current_editor_rect.left() + 61
                            && mouse.column <= current_editor_rect.left() + 85
                        {
                            format_query = true;
                        }
                        if mouse.column > current_editor_rect.left() + 85
                            && mouse.column <= current_editor_rect.left() + 105
                        {
                            db_picker_modal.open_for_current(
                                &tabs[active_tab_index].target_database,
                                &meta.databases,
                            );
                        }
                    } else if mouse.row == current_results_rect.bottom().saturating_sub(1) {
                        if mouse.column >= current_results_rect.right().saturating_sub(10)
                            && mouse.column <= current_results_rect.right()
                        {
                            show_help = !show_help;
                        }
                    } else if mouse.row >= current_editor_rect.top()
                        && mouse.row < current_editor_rect.bottom()
                    {
                        if mouse.column >= current_editor_rect.left()
                            && mouse.column <= current_editor_rect.right()
                        {
                            focus = FocusPane::Editor;
                        }
                    }

                    // Explorer Click
                    if mouse.row == current_explorer_rect.top() {
                        if mouse.column >= current_explorer_rect.left() + 1
                            && mouse.column <= current_explorer_rect.left() + 8
                        {
                            explorer_mode = ExplorerMode::Database;
                            explorer_items = build_db_explorer_items(
                                &meta,
                                &expanded_groups,
                                &expanded_tables,
                                conn,
                                is_quack,
                                &pending_attachments,
                                &failed_attachments,
                                ws_spinner_frame,
                                &mut column_cache,
                                &refreshing_catalogs,
                            );
                            explorer_state.select(Some(0));
                            status_msg = "Switched to Database Catalog view".to_string();
                        } else if mouse.column >= current_explorer_rect.left() + 9
                            && mouse.column <= current_explorer_rect.left() + 22
                        {
                            explorer_mode = ExplorerMode::Project;
                            let (b, st) = get_git_branch_and_status(project_dir);
                            git_branch = b;
                            git_status = st;
                            explorer_items = rebuild_project_nodes(
                                project_dir,
                                &expanded_project_groups,
                                &git_status,
                            );
                            explorer_state.select(Some(0));
                            status_msg = "Switched to Project Files view".to_string();
                        } else if explorer_mode == ExplorerMode::Project
                            && mouse.column >= current_explorer_rect.right().saturating_sub(20)
                            && mouse.column <= current_explorer_rect.right()
                        {
                            new_asset_modal.reset();
                        } else if explorer_mode == ExplorerMode::Database
                            && mouse.column >= current_explorer_rect.right().saturating_sub(18)
                            && mouse.column <= current_explorer_rect.right()
                        {
                            attach_modal.reset();
                        }
                    } else if mouse.row >= current_explorer_expand_rect.top()
                        && mouse.row < current_explorer_expand_rect.bottom()
                        && mouse.column >= current_explorer_expand_rect.left()
                        && mouse.column < current_explorer_expand_rect.right()
                    {
                        focus = FocusPane::Explorer;
                        trigger_expand_all = true;
                    } else if mouse.row >= current_explorer_collapse_rect.top()
                        && mouse.row < current_explorer_collapse_rect.bottom()
                        && mouse.column >= current_explorer_collapse_rect.left()
                        && mouse.column < current_explorer_collapse_rect.right()
                    {
                        focus = FocusPane::Explorer;
                        trigger_collapse_all = true;
                    } else if mouse.row >= current_explorer_list_rect.top()
                        && mouse.row < current_explorer_list_rect.bottom()
                        && mouse.column >= current_explorer_list_rect.left()
                        && mouse.column < current_explorer_list_rect.right()
                    {
                        let list_offset = explorer_state.offset();
                        let clicked_idx = (mouse.row - current_explorer_list_rect.top()) as usize
                            + list_offset;
                        if clicked_idx < explorer_items.len() {
                            focus = FocusPane::Explorer;
                            explorer_state.select(Some(clicked_idx));
                            trigger_explorer_action = true;
                        }
                    }

                    // Tabs Click
                    if mouse.row == current_tabs_rect.top() + 1
                        && mouse.column >= current_tabs_rect.left() + 1
                        && mouse.column < current_tabs_rect.right() - 1
                    {
                        let mut current_x = current_tabs_rect.left() + 1;
                        for (i, tab) in tabs.iter().enumerate() {
                            let tab_name = if let Some(ref path) = tab.active_file {
                                path.file_name()
                                    .unwrap_or(std::ffi::OsStr::new("unknown"))
                                    .to_string_lossy()
                                    .to_string()
                            } else {
                                format!("New Query {}", i + 1)
                            };
                            let dirty = if tab.is_dirty { " *" } else { "" };
                            let db_badge = if !tab.target_database.is_empty() {
                                format!(" ({})", tab.target_database)
                            } else {
                                String::new()
                            };
                            let tab_width = (tab_name.chars().count()
                                + db_badge.chars().count()
                                + dirty.chars().count()
                                + 2) as u16;
                            let display_width = tab_width + 3; // Ratatui divider " | "
                            if mouse.column >= current_x && mouse.column < current_x + display_width
                            {
                                active_tab_index = i;
                                focus = FocusPane::Editor;
                                break;
                            }
                            current_x += display_width;
                        }
                    }
                } else if mouse.kind == MouseEventKind::ScrollDown {
                    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                        if mouse.row >= current_explorer_rect.top()
                            && mouse.row <= current_explorer_rect.bottom()
                            && mouse.column >= current_explorer_rect.left()
                            && mouse.column <= current_explorer_rect.right()
                        {
                            explorer_horizontal_scroll += 4;
                        } else if mouse.row >= current_results_rect.top()
                            && mouse.row <= current_results_rect.bottom()
                            && mouse.column >= current_results_rect.left()
                            && mouse.column <= current_results_rect.right()
                        {
                            let max_col =
                                tabs[active_tab_index].column_names.len().saturating_sub(1);
                            if tabs[active_tab_index].horizontal_scroll < max_col {
                                tabs[active_tab_index].horizontal_scroll += 1;
                            }
                        } else if mouse.row >= current_editor_rect.top()
                            && mouse.row <= current_editor_rect.bottom()
                            && mouse.column >= current_editor_rect.left()
                            && mouse.column <= current_editor_rect.right()
                        {
                            tabs[active_tab_index].textarea.scroll((0, 1));
                        }
                    } else if mouse.row >= current_explorer_rect.top()
                        && mouse.row <= current_explorer_rect.bottom()
                        && mouse.column >= current_explorer_rect.left()
                        && mouse.column <= current_explorer_rect.right()
                    {
                        if let Some(selected) = explorer_state.selected() {
                            if selected < explorer_items.len().saturating_sub(1) {
                                explorer_state.select(Some(selected + 1));
                            }
                        } else if !explorer_items.is_empty() {
                            explorer_state.select(Some(0));
                        }
                    } else if mouse.row >= current_results_rect.top()
                        && mouse.row <= current_results_rect.bottom()
                        && mouse.column >= current_results_rect.left()
                        && mouse.column <= current_results_rect.right()
                    {
                        let active_tab = &mut tabs[active_tab_index];
                        if let Some(selected) = active_tab.results_state.selected() {
                            if selected < active_tab.query_results.len().saturating_sub(1) {
                                active_tab.results_state.select(Some(selected + 1));
                            }
                        } else if !active_tab.query_results.is_empty() {
                            active_tab.results_state.select(Some(0));
                        }
                    } else if mouse.row >= current_editor_rect.top()
                        && mouse.row <= current_editor_rect.bottom()
                        && mouse.column >= current_editor_rect.left()
                        && mouse.column <= current_editor_rect.right()
                    {
                        tabs[active_tab_index].textarea.scroll((1, 0));
                    }
                } else if mouse.kind == MouseEventKind::ScrollUp {
                    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                        if mouse.row >= current_explorer_rect.top()
                            && mouse.row <= current_explorer_rect.bottom()
                            && mouse.column >= current_explorer_rect.left()
                            && mouse.column <= current_explorer_rect.right()
                        {
                            explorer_horizontal_scroll =
                                explorer_horizontal_scroll.saturating_sub(4);
                        } else if mouse.row >= current_results_rect.top()
                            && mouse.row <= current_results_rect.bottom()
                            && mouse.column >= current_results_rect.left()
                            && mouse.column <= current_results_rect.right()
                        {
                            let active_tab = &mut tabs[active_tab_index];
                            if active_tab.horizontal_scroll > 0 {
                                active_tab.horizontal_scroll -= 1;
                            }
                        } else if mouse.row >= current_editor_rect.top()
                            && mouse.row <= current_editor_rect.bottom()
                            && mouse.column >= current_editor_rect.left()
                            && mouse.column <= current_editor_rect.right()
                        {
                            tabs[active_tab_index].textarea.scroll((0, -1));
                        }
                    } else if mouse.row >= current_explorer_rect.top()
                        && mouse.row <= current_explorer_rect.bottom()
                        && mouse.column >= current_explorer_rect.left()
                        && mouse.column <= current_explorer_rect.right()
                    {
                        if let Some(selected) = explorer_state.selected() {
                            if selected > 0 {
                                explorer_state.select(Some(selected - 1));
                            }
                        }
                    } else if mouse.row >= current_results_rect.top()
                        && mouse.row <= current_results_rect.bottom()
                        && mouse.column >= current_results_rect.left()
                        && mouse.column <= current_results_rect.right()
                    {
                        let active_tab = &mut tabs[active_tab_index];
                        if let Some(selected) = active_tab.results_state.selected() {
                            if selected > 0 {
                                active_tab.results_state.select(Some(selected - 1));
                            }
                        }
                    } else if mouse.row >= current_editor_rect.top()
                        && mouse.row <= current_editor_rect.bottom()
                        && mouse.column >= current_editor_rect.left()
                        && mouse.column <= current_editor_rect.right()
                    {
                        tabs[active_tab_index].textarea.scroll((-1, 0));
                    }
                } else if mouse.kind == MouseEventKind::ScrollLeft {
                    if mouse.row >= current_explorer_rect.top()
                        && mouse.row <= current_explorer_rect.bottom()
                        && mouse.column >= current_explorer_rect.left()
                        && mouse.column <= current_explorer_rect.right()
                    {
                        explorer_horizontal_scroll = explorer_horizontal_scroll.saturating_sub(4);
                    } else if mouse.row >= current_results_rect.top()
                        && mouse.row <= current_results_rect.bottom()
                        && mouse.column >= current_results_rect.left()
                        && mouse.column <= current_results_rect.right()
                    {
                        let active_tab = &mut tabs[active_tab_index];
                        if active_tab.horizontal_scroll > 0 {
                            active_tab.horizontal_scroll -= 1;
                        }
                    } else if mouse.row >= current_editor_rect.top()
                        && mouse.row <= current_editor_rect.bottom()
                        && mouse.column >= current_editor_rect.left()
                        && mouse.column <= current_editor_rect.right()
                    {
                        tabs[active_tab_index].textarea.scroll((0, -1));
                    }
                } else if mouse.kind == MouseEventKind::ScrollRight {
                    if mouse.row >= current_explorer_rect.top()
                        && mouse.row <= current_explorer_rect.bottom()
                        && mouse.column >= current_explorer_rect.left()
                        && mouse.column <= current_explorer_rect.right()
                    {
                        explorer_horizontal_scroll += 4;
                    } else if mouse.row >= current_results_rect.top()
                        && mouse.row <= current_results_rect.bottom()
                        && mouse.column >= current_results_rect.left()
                        && mouse.column <= current_results_rect.right()
                    {
                        let max_col = tabs[active_tab_index].column_names.len().saturating_sub(1);
                        if tabs[active_tab_index].horizontal_scroll < max_col {
                            tabs[active_tab_index].horizontal_scroll += 1;
                        }
                    } else if mouse.row >= current_editor_rect.top()
                        && mouse.row <= current_editor_rect.bottom()
                        && mouse.column >= current_editor_rect.left()
                        && mouse.column <= current_editor_rect.right()
                    {
                        tabs[active_tab_index].textarea.scroll((0, 1));
                    }
                }

                // Forward mouse events to textarea if inside editor bounds
                if mouse.row >= current_editor_rect.top()
                    && mouse.row < current_editor_rect.bottom() - 1
                    && mouse.column >= current_editor_rect.left()
                    && mouse.column <= current_editor_rect.right()
                    && focus == FocusPane::Editor
                {
                    tabs[active_tab_index].textarea.input(ev.clone());
                }
            }
            Event::Paste(pasted_text) => {
                if attach_modal.is_open {
                    attach_modal.paste_text(&pasted_text);
                } else if secret_modal.is_open {
                    secret_modal.paste_text(&pasted_text);
                } else if quack_auth_modal.is_open {
                    quack_auth_modal.paste_text(&pasted_text);
                } else if export_modal.is_open {
                    export_modal.paste_text(&pasted_text);
                } else if focus == FocusPane::Editor {
                    tabs[active_tab_index].textarea.insert_str(&pasted_text);
                    tabs[active_tab_index].is_dirty = true;
                    active_diagnostic = None;
                    if live_lint_enabled {
                        lint_dirty_since = Some(Instant::now());
                    }
                }
            }
            Event::Key(key) => {
                if let Some(ref mut bg) = active_bg_query {
                    if bg.confirming_cancel {
                        match handle_cancel_confirm_key(key.code) {
                            CancelConfirmAction::ConfirmCancel => {
                                bg.interrupt_handle.interrupt();
                                bg.cancelling = true;
                                bg.confirming_cancel = false;
                                status_msg = "Cancelling running query...".to_string();
                            }
                            CancelConfirmAction::KeepRunning => {
                                bg.confirming_cancel = false;
                                status_msg = "Cancel aborted — query still running.".to_string();
                            }
                            CancelConfirmAction::Ignore => {}
                        }
                        continue;
                    }
                }
                if exit_confirm_modal.is_open {
                    match exit_confirm_modal.handle_key(key) {
                        Some(true) => {
                            if let Some(bg) = active_bg_query.take() {
                                bg.cancel_and_join();
                            }
                            break;
                        }
                        Some(false) => status_msg = "Exit cancelled".to_string(),
                        None => {}
                    }
                } else if new_asset_modal.is_open {
                    if let Some(created_path) = new_asset_modal.handle_key(key, project_dir) {
                        open_or_focus_file_in_tabs(
                            &mut tabs,
                            &mut active_tab_index,
                            created_path.clone(),
                        );
                        focus = FocusPane::Editor;
                        trigger_explorer_refresh = true;
                        status_msg = format!(
                            "Created and opened {}",
                            created_path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                        );
                    }
                } else if in_ide_diff_modal.is_open {
                    let tab_cat = tabs
                        .get(active_tab_index)
                        .map(|t| t.target_database.clone())
                        .filter(|c| !c.is_empty() && c != "memory");
                    if let Some(msg) =
                        in_ide_diff_modal.handle_key(key, project_dir, conn, tab_cat.as_deref())
                    {
                        status_msg = msg;
                        trigger_explorer_refresh = true;
                    }
                } else if attach_modal.is_open {
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(text) = get_clipboard_text(&mut os_clipboard) {
                            attach_modal.paste_text(&text);
                        }
                    } else if let Some(alias) = attach_modal.handle_key(key, conn) {
                        tabs[active_tab_index].target_database = alias.clone();
                        let save_note = if attach_modal.save_to_toml {
                            match attach_modal.persist_to_workspace(&alias, project_dir, env_profile) {
                                Ok(msg) => format!(" ({})", msg),
                                Err(e) => format!(" (⚠️ save to duckpack.toml failed: {})", e),
                            }
                        } else {
                            String::new()
                        };
                        status_msg = format!(
                            "Attached database '{}' successfully and switched active tab context.{}",
                            alias, save_note
                        );
                        trigger_explorer_refresh = true;
                    }
                } else if secret_modal.is_open {
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(text) = get_clipboard_text(&mut os_clipboard) {
                            secret_modal.paste_text(&text);
                        }
                    } else if let Some(msg) =
                        secret_modal.handle_key_with_env(key, conn, project_dir, env_profile)
                    {
                        status_msg = msg;
                        trigger_explorer_refresh = true;
                    }
                } else if add_bucket_modal.is_open {
                    if let Some(msg) =
                        add_bucket_modal.handle_key(key, project_dir, &mut expanded_groups)
                    {
                        status_msg = msg;
                        trigger_explorer_refresh = true;
                    }
                } else if db_picker_modal.is_open {
                    if let Some(db_name) = db_picker_modal.handle_key(key, &mut meta, conn) {
                        tabs[active_tab_index].target_database = db_name.clone();
                        user_selected_db = true;
                        status_msg =
                            format!("Target database switched to '{}' for active tab.", db_name);
                    }
                } else if time_travel_modal.is_open {
                    if let Some((db_name, sql)) = time_travel_modal.handle_key(key) {
                        open_query_in_tabs(
                            &mut tabs,
                            &mut active_tab_index,
                            sql,
                            Some(db_name.clone()),
                        );
                        focus = FocusPane::Editor;
                        execute_query = true;
                        status_msg =
                            format!("Executed DuckLake time-travel query on '{}'", db_name);
                    }
                } else if quack_auth_modal.is_open {
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(text) = get_clipboard_text(&mut os_clipboard) {
                            quack_auth_modal.paste_text(&text);
                        }
                    } else if let Some(msg) = quack_auth_modal.handle_key(key, conn, project_dir) {
                        status_msg = msg;
                        if !quack_auth_modal.is_open && explorer_mode == ExplorerMode::Project {
                            trigger_explorer_refresh = true;
                        }
                    }
                } else if profiler_modal.is_open {
                    match profiler_modal.handle_key(key, conn) {
                        ProfilerModalAction::InsertSummarizeSql(sql) => {
                            let db = profiler_modal
                                .source
                                .as_ref()
                                .and_then(|s| s.target_database().map(String::from));
                            open_query_in_tabs(&mut tabs, &mut active_tab_index, sql, db);
                            focus = FocusPane::Editor;
                            status_msg = "Opened SUMMARIZE query in Editor.".to_string();
                        }
                        ProfilerModalAction::Closed => {
                            status_msg = "Closed Column Profiler.".to_string();
                        }
                        ProfilerModalAction::None => {}
                    }
                } else if export_modal.is_open {
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(text) = get_clipboard_text(&mut os_clipboard) {
                            export_modal.paste_text(&text);
                        }
                    } else if let Some(req) = export_modal.handle_key(key) {
                        let tab_idx = active_tab_index;
                        let active_tab = &tabs[tab_idx];
                        match req.format {
                            ExportFormat::ClipboardTsv => {
                                let tsv = format_results_as_tsv(
                                    &active_tab.column_names,
                                    &active_tab.query_results,
                                );
                                if set_clipboard_text(&tsv, &mut os_clipboard) {
                                    status_msg = format!(
                                        "Copied {} row(s) as TSV to clipboard.",
                                        active_tab.query_results.len()
                                    );
                                } else {
                                    status_msg =
                                        "Export Error: Could not access system clipboard."
                                            .to_string();
                                }
                            }
                            fmt => {
                                if let Some(out_path) = req.output_path {
                                    let in_queries = out_path.starts_with(&queries_dir);
                                    match req.scope {
                                        ExportScope::CurrentPage => {
                                            match write_current_page_export(
                                                &active_tab.column_names,
                                                &active_tab.query_results,
                                                &out_path,
                                                fmt,
                                            ) {
                                                Ok(n) => {
                                                    status_msg = format!(
                                                        "Exported {} loaded row(s) ({}) to {}",
                                                        n,
                                                        fmt.label(),
                                                        out_path.display()
                                                    );
                                                    if in_queries {
                                                        trigger_explorer_refresh = true;
                                                    }
                                                }
                                                Err(e) => {
                                                    status_msg = format!("Export Error: {}", e);
                                                }
                                            }
                                        }
                                        ExportScope::FullQuery => {
                                            let base_q = active_tab
                                                .base_query
                                                .clone()
                                                .unwrap_or_else(|| {
                                                    active_tab.textarea.lines().join("\n")
                                                });
                                            let dir_res = out_path
                                                .parent()
                                                .filter(|p| !p.as_os_str().is_empty())
                                                .map(std::fs::create_dir_all)
                                                .transpose();
                                            if let Err(e) = dir_res {
                                                status_msg = format!(
                                                    "Export Error: failed to create directory: {}",
                                                    e
                                                );
                                            } else {
                                                match build_copy_export_sql(&base_q, &out_path, fmt)
                                                {
                                                    Ok(copy_sql) => {
                                                        let label =
                                                            format!("Exporting {}", fmt.label());
                                                        let bg_conn_opt =
                                                            if execution::can_run_query_in_background(
                                                                conn, &base_q,
                                                            ) {
                                                                conn.try_clone().ok()
                                                            } else {
                                                                None
                                                            };
                                                        if let Some(bg_conn) = bg_conn_opt {
                                                            let interrupt_handle =
                                                                bg_conn.interrupt_handle();
                                                            let (tx, rx) =
                                                                std::sync::mpsc::channel();
                                                            let target_db =
                                                                active_tab.target_database.clone();
                                                            let fmt_lbl = fmt.label();
                                                            let handle = std::thread::spawn(
                                                                move || {
                                                                    let outcome = execution::execute_background_copy_export(
                                                                        bg_conn,
                                                                        tab_idx,
                                                                        target_db,
                                                                        is_quack,
                                                                        copy_sql,
                                                                        out_path,
                                                                        fmt_lbl,
                                                                        in_queries,
                                                                    );
                                                                    let _ = tx.send(outcome);
                                                                },
                                                            );
                                                            active_bg_query =
                                                                Some(ActiveBackgroundQuery {
                                                                    tab_index: tab_idx,
                                                                    label,
                                                                    started: Instant::now(),
                                                                    confirming_cancel: false,
                                                                    cancelling: false,
                                                                    interrupt_handle,
                                                                    rx,
                                                                    handle: Some(handle),
                                                                });
                                                        } else {
                                                            let interrupt_handle =
                                                                conn.interrupt_handle();
                                                            let res = run_with_loading_overlay(
                                                                terminal,
                                                                last_rendered_buf.clone(),
                                                                current_results_rect,
                                                                current_status_rect,
                                                                &label,
                                                                Some(interrupt_handle),
                                                                || conn.execute_batch(&copy_sql),
                                                            );
                                                            match res {
                                                                Ok(()) => {
                                                                    status_msg = format!(
                                                                        "Exported full query ({}) to {}",
                                                                        fmt.label(),
                                                                        out_path.display()
                                                                    );
                                                                    if in_queries {
                                                                        trigger_explorer_refresh =
                                                                            true;
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    let err_s = crate::sql_utils::redact_connection_credentials(&e.to_string());
                                                                    if err_s.contains("INTERRUPT Error")
                                                                        || err_s.contains("Interrupted!")
                                                                    {
                                                                        let _ = std::fs::remove_file(&out_path);
                                                                        status_msg = "Export cancelled by user.".to_string();
                                                                    } else {
                                                                        status_msg = format!("Export Error: {}", err_s);
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                    Err(e) => {
                                                        status_msg = format!("Export Error: {}", e);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if key.code == KeyCode::Char('a')
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    if active_bg_query.is_some() {
                        status_msg = "Query running — press Esc to cancel before attaching a database.".to_string();
                    } else {
                        attach_modal.reset();
                    }
                } else if key.code == KeyCode::Char('k')
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    if active_bg_query.is_some() {
                        status_msg = "Query running — press Esc to cancel before managing secrets.".to_string();
                    } else {
                        secret_modal.reset();
                    }
                } else if key.code == KeyCode::Char('u')
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    if active_bg_query.is_some() {
                        status_msg = "Query running — press Esc to cancel before opening Quack RBAC.".to_string();
                    } else {
                        let tab_cat = tabs
                            .get(active_tab_index)
                            .map(|t| t.target_database.as_str())
                            .filter(|c| !c.is_empty() && *c != "memory");
                        quack_auth_modal.open_with_env(conn, project_dir, tab_cat, env_profile);
                    }
                } else if show_help || show_schema_visualizer {
                    if key.code == KeyCode::Esc
                        || key.code == KeyCode::Char('q')
                        || key.code == KeyCode::Char('?')
                    {
                        show_help = false;
                        show_schema_visualizer = false;
                    } else if show_help {
                        if key.code == KeyCode::Down || key.code == KeyCode::Char('j') {
                            help_scroll = (help_scroll + 1).min(max_help_scroll);
                        } else if key.code == KeyCode::Up || key.code == KeyCode::Char('k') {
                            help_scroll = help_scroll.saturating_sub(1);
                        } else if key.code == KeyCode::PageDown {
                            help_scroll = (help_scroll + 6).min(max_help_scroll);
                        } else if key.code == KeyCode::PageUp {
                            help_scroll = help_scroll.saturating_sub(6);
                        } else if key.code == KeyCode::Home {
                            help_scroll = 0;
                        } else if key.code == KeyCode::End {
                            help_scroll = max_help_scroll;
                        }
                    } else if show_schema_visualizer {
                        if key.code == KeyCode::Down || key.code == KeyCode::Char('j') {
                            schema_scroll = (schema_scroll + 1).min(max_schema_scroll);
                        } else if key.code == KeyCode::Up || key.code == KeyCode::Char('k') {
                            schema_scroll = schema_scroll.saturating_sub(1);
                        }
                    }
                } else {
                    if key.code == KeyCode::F(2) {
                        if active_bg_query.is_some() {
                            status_msg = "Query running — press Esc to cancel before switching databases.".to_string();
                            continue;
                        }
                        db_picker_modal.open_for_current(
                            &tabs[active_tab_index].target_database,
                            &meta.databases,
                        );
                        continue;
                    }

                    if key.code == KeyCode::Char('?') {
                        show_help = true;
                        help_scroll = 0;
                        continue;
                    }

                    if key.code == KeyCode::Char('g')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if active_bg_query.is_some() {
                            status_msg = "Query running — press Esc to cancel before generating schema diagram.".to_string();
                            continue;
                        }
                        show_schema_visualizer = true;
                        schema_scroll = 0;
                        schema_ascii_tree =
                            generate_schema_visualizer(conn, &mut os_clipboard, is_quack)
                                .unwrap_or_else(|e| {
                                    format!("Failed to generate schema visualizer: {}", e)
                                });
                        continue;
                    }

                    if key.code == KeyCode::F(3) {
                        if active_bg_query.is_some() {
                            status_msg = "Query running — stay in Project view or press Esc to cancel first.".to_string();
                            continue;
                        }
                        explorer_mode = ExplorerMode::Database;
                        explorer_items = build_db_explorer_items(
                            &meta,
                            &expanded_groups,
                            &expanded_tables,
                            conn,
                            is_quack,
                            &pending_attachments,
                            &failed_attachments,
                            ws_spinner_frame,
                            &mut column_cache,
                            &refreshing_catalogs,
                        );
                        explorer_state.select(Some(0));
                        status_msg = "Switched to Database Catalog view".to_string();
                        continue;
                    }

                    if key.code == KeyCode::F(4) {
                        explorer_mode = ExplorerMode::Project;
                        let (b, st) = get_git_branch_and_status(project_dir);
                        git_branch = b;
                        git_status = st;
                        explorer_items = rebuild_project_nodes(
                            project_dir,
                            &expanded_project_groups,
                            &git_status,
                        );
                        explorer_state.select(Some(0));
                        status_msg = "Switched to Project Files view".to_string();
                        continue;
                    }

                    if key.code == KeyCode::F(6)
                        || (key.code == KeyCode::Char('d')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                    {
                        if active_bg_query.is_some() {
                            status_msg = "Query running — press Esc to cancel before running schema diff.".to_string();
                            continue;
                        }
                        let tab_cat = tabs
                            .get(active_tab_index)
                            .map(|t| t.target_database.as_str())
                            .filter(|c| !c.is_empty() && *c != "memory");
                        match compute_ide_diff_for_catalog(project_dir, conn, tab_cat) {
                            Ok(diff) => {
                                in_ide_diff_modal.reset();
                                in_ide_diff_modal.diff_result = Some(diff);
                                in_ide_diff_modal.is_open = true;
                            }
                            Err(e) => {
                                let err_str = e.to_string();
                                status_msg = format!("⚠️ Diff Failed: {}", err_str);
                                handle_sql_error_position(
                                    &mut tabs[active_tab_index].textarea,
                                    &err_str,
                                );
                            }
                        }
                        continue;
                    }

                    if key.code == KeyCode::Char('b')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        match crate::engine::build_shadow_db(project_dir) {
                            Ok(_) => {
                                status_msg =
                                    "✓ Project validated successfully (0 syntax or schema errors)."
                                        .to_string();
                            }
                            Err(e) => {
                                let err_str = e.to_string();
                                status_msg = format!("⚠️ Validation Error: {}", err_str);
                                handle_sql_error_position(
                                    &mut tabs[active_tab_index].textarea,
                                    &err_str,
                                );
                            }
                        }
                        continue;
                    }

                    if key.code == KeyCode::F(5)
                        || (key.code == KeyCode::Char('e')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                    {
                        intellisense.close();
                        execute_query = true;
                    }
                    if key.code == KeyCode::F(9) {
                        intellisense.close();
                        execute_current_statement = true;
                    }
                    if key.code == KeyCode::F(8) {
                        if let Some((_, diag)) = active_diagnostic
                            .as_ref()
                            .filter(|(ti, _)| *ti == active_tab_index)
                        {
                            focus = FocusPane::Editor;
                            intellisense.close();
                            tabs[active_tab_index]
                                .textarea
                                .move_cursor(tui_textarea::CursorMove::Jump(
                                    diag.row as u16,
                                    diag.col as u16,
                                ));
                            status_msg = if let Some(first_fix) = diag.fixes.first() {
                                format!(
                                    "⚠ Ln {}:{} — {} (Alt+. to quick-fix → {})",
                                    diag.row + 1,
                                    diag.col + 1,
                                    diag.message,
                                    first_fix
                                )
                            } else {
                                format!(
                                    "⚠ Ln {}:{} — {}",
                                    diag.row + 1,
                                    diag.col + 1,
                                    diag.message
                                )
                            };
                        } else {
                            status_msg = "✓ No active SQL diagnostics in this tab.".to_string();
                        }
                        continue;
                    }

                    // Global Alt shortcuts for explorer resizing & IntelliSense/Diagnostics
                    if key.modifiers.contains(KeyModifiers::ALT) {
                        if key.code == KeyCode::Char('w') || key.code == KeyCode::Char('W') {
                            explorer_width_percent = match explorer_width_percent {
                                p if p < 30 => 35,
                                p if p < 45 => 50,
                                _ => 25,
                            };
                            status_msg =
                                format!("Explorer width preset: {}%", explorer_width_percent);
                            continue;
                        } else if key.code == KeyCode::Char(']')
                            || key.code == KeyCode::Char('+')
                            || key.code == KeyCode::Char('=')
                        {
                            explorer_width_percent = (explorer_width_percent + 5).min(60);
                            status_msg = format!("Explorer width: {}%", explorer_width_percent);
                            continue;
                        } else if key.code == KeyCode::Char('[') || key.code == KeyCode::Char('-') {
                            explorer_width_percent =
                                explorer_width_percent.saturating_sub(5).max(15);
                            status_msg = format!("Explorer width: {}%", explorer_width_percent);
                            continue;
                        } else if key.code == KeyCode::Enter {
                            intellisense.close();
                            execute_current_statement = true;
                        } else if key.code == KeyCode::Char('.') {
                            if let Some((_, diag)) = active_diagnostic
                                .as_ref()
                                .filter(|(ti, _)| *ti == active_tab_index)
                            {
                                focus = FocusPane::Editor;
                                if !diag.fixes.is_empty() {
                                    let end_col = diag.col
                                        + diag
                                            .bad_token
                                            .as_deref()
                                            .map(|s| s.chars().count())
                                            .unwrap_or(0);
                                    tabs[active_tab_index]
                                        .textarea
                                        .move_cursor(tui_textarea::CursorMove::Jump(
                                            diag.row as u16,
                                            end_col as u16,
                                        ));
                                    intellisense.open_quick_fixes(diag);
                                    status_msg = format!(
                                        "🔧 Quick-fix for '{}' — press Enter/Tab to apply",
                                        diag.bad_token.as_deref().unwrap_or("error")
                                    );
                                } else {
                                    tabs[active_tab_index]
                                        .textarea
                                        .move_cursor(tui_textarea::CursorMove::Jump(
                                            diag.row as u16,
                                            diag.col as u16,
                                        ));
                                    status_msg = format!(
                                        "⚠ Ln {}:{} — {} (no automatic fix available)",
                                        diag.row + 1,
                                        diag.col + 1,
                                        diag.message
                                    );
                                }
                            } else {
                                status_msg = "✓ No active SQL diagnostics to fix.".to_string();
                            }
                            continue;
                        } else if key.code == KeyCode::Char('l') || key.code == KeyCode::Char('L') {
                            live_lint_enabled = !live_lint_enabled;
                            if !live_lint_enabled {
                                active_diagnostic = None;
                                lint_dirty_since = None;
                                lint_in_flight_gen = None;
                            } else {
                                lint_dirty_since = Some(Instant::now());
                            }
                            status_msg = if live_lint_enabled {
                                "Live SQL diagnostics: ON (Alt+L to toggle)".to_string()
                            } else {
                                "Live SQL diagnostics: OFF (Alt+L to toggle)".to_string()
                            };
                            continue;
                        } else if key.code == KeyCode::Char('1') {
                            intellisense.close();
                            focus = FocusPane::Explorer;
                            continue;
                        } else if key.code == KeyCode::Char('2') {
                            focus = FocusPane::Editor;
                            continue;
                        } else if key.code == KeyCode::Char('3') {
                            intellisense.close();
                            focus = FocusPane::Results;
                            continue;
                        } else if key.code == KeyCode::Left {
                            intellisense.close();
                            focus = FocusPane::Explorer;
                            continue;
                        } else if key.code == KeyCode::Right {
                            if focus == FocusPane::Explorer {
                                focus = FocusPane::Editor;
                            }
                            continue;
                        } else if key.code == KeyCode::Up {
                            focus = FocusPane::Editor;
                            continue;
                        } else if key.code == KeyCode::Down {
                            intellisense.close();
                            focus = FocusPane::Results;
                            continue;
                        } else if key.code == KeyCode::Char('i') || key.code == KeyCode::Char('I') {
                            intellisense.auto_enabled = !intellisense.auto_enabled;
                            if !intellisense.auto_enabled {
                                intellisense.close();
                            }
                            status_msg = if intellisense.auto_enabled {
                                "IntelliSense auto-trigger: ON (Alt+I to toggle)".to_string()
                            } else {
                                "IntelliSense auto-trigger: OFF (Ctrl+Space still works | Alt+I to toggle)"
                                    .to_string()
                            };
                            continue;
                        }
                    }

                    // Global Esc: dismiss IntelliSense first; if a query is running, prompt [y/N]
                    // to cancel it instead of quitting immediately; otherwise open exit prompt.
                    if key.code == KeyCode::Esc {
                        if intellisense.is_open {
                            intellisense.close();
                        } else if let Some(ref mut bg) = active_bg_query {
                            if !bg.cancelling {
                                bg.confirming_cancel = true;
                            } else {
                                exit_confirm_modal.open();
                            }
                        } else {
                            exit_confirm_modal.open();
                        }
                        continue;
                    }

                    // Tab: in Editor accepts IntelliSense when open, otherwise inserts 4-space indent
                    // (or indents selected block). In Explorer / Results cycles panes forward.
                    if key.code == KeyCode::Tab {
                        if focus == FocusPane::Editor {
                            if intellisense.is_open {
                                if let Some(msg) = accept_intellisense_selection(
                                    &mut tabs[active_tab_index],
                                    &mut intellisense,
                                ) {
                                    status_msg = msg;
                                } else {
                                    active_diagnostic = None;
                                    if live_lint_enabled {
                                        lint_dirty_since = Some(Instant::now());
                                    }
                                }
                            } else if indent_editor(&mut tabs[active_tab_index].textarea) {
                                tabs[active_tab_index].is_dirty = true;
                                active_diagnostic = None;
                                if live_lint_enabled {
                                    lint_dirty_since = Some(Instant::now());
                                }
                            }
                            continue;
                        }
                        intellisense.close();
                        focus = match focus {
                            FocusPane::Explorer => FocusPane::Editor,
                            FocusPane::Editor => FocusPane::Results,
                            FocusPane::Results => FocusPane::Explorer,
                        };
                        continue;
                    }

                    // Shift+Tab (BackTab): in Editor unindents current line / selected block;
                    // in Explorer / Results cycles panes backward.
                    if key.code == KeyCode::BackTab {
                        intellisense.close();
                        if focus == FocusPane::Editor {
                            if dedent_editor(&mut tabs[active_tab_index].textarea) {
                                tabs[active_tab_index].is_dirty = true;
                                active_diagnostic = None;
                                if live_lint_enabled {
                                    lint_dirty_since = Some(Instant::now());
                                }
                            }
                            continue;
                        }
                        focus = match focus {
                            FocusPane::Explorer => FocusPane::Results,
                            FocusPane::Editor => FocusPane::Explorer,
                            FocusPane::Results => FocusPane::Editor,
                        };
                        continue;
                    }

                    if key.code == KeyCode::Char('s')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        save_query = true;
                    }
                    if key.code == KeyCode::Char('o')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        export_query = true;
                    }
                    if key.code == KeyCode::Char('f')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        intellisense.close();
                        format_query = true;
                    }
                    if key.code == KeyCode::Char('t')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        intellisense.close();
                        new_tab = true;
                    }
                    if key.code == KeyCode::Char('w')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        intellisense.close();
                        if let Some(ref bg) = active_bg_query {
                            if bg.tab_index == active_tab_index {
                                status_msg = "Cannot close tab while its query is running — press Esc to cancel first.".to_string();
                                continue;
                            }
                        }
                        tabs.remove(active_tab_index);
                        if let Some(ref mut bg) = active_bg_query {
                            if active_tab_index < bg.tab_index {
                                bg.tab_index = bg.tab_index.saturating_sub(1);
                            }
                        }
                        if tabs.is_empty() {
                            tabs.push(EditorTab::new(meta.active_database.clone()));
                        }
                        if active_tab_index >= tabs.len() {
                            active_tab_index = tabs.len() - 1;
                        }
                        status_msg = "Closed tab".to_string();
                    }
                    if key.code == KeyCode::Char('n')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        intellisense.close();
                        active_tab_index = (active_tab_index + 1) % tabs.len();
                        active_diagnostic = None;
                        if live_lint_enabled {
                            lint_dirty_since = Some(Instant::now());
                        }
                    }
                    if key.code == KeyCode::Char('p')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        intellisense.close();
                        if active_tab_index == 0 {
                            active_tab_index = tabs.len() - 1;
                        } else {
                            active_tab_index -= 1;
                        }
                        active_diagnostic = None;
                        if live_lint_enabled {
                            lint_dirty_since = Some(Instant::now());
                        }
                    }

                    // Copy to OS Clipboard
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                        && focus == FocusPane::Editor
                    {
                        let active_tab = &mut tabs[active_tab_index];
                        let text_to_copy = if active_tab.textarea.selection_range().is_some() {
                            active_tab.textarea.copy();
                            active_tab.textarea.yank_text().to_string()
                        } else {
                            let cursor = active_tab.textarea.cursor();
                            if cursor.0 < active_tab.textarea.lines().len() {
                                format!("{}\n", active_tab.textarea.lines()[cursor.0])
                            } else {
                                active_tab.textarea.copy();
                                active_tab.textarea.yank_text().to_string()
                            }
                        };
                        if !text_to_copy.is_empty()
                            && set_clipboard_text(&text_to_copy, &mut os_clipboard)
                        {
                            status_msg = "Copied to clipboard".to_string();
                        }
                        continue;
                    }

                    // Paste from OS Clipboard
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                        && focus == FocusPane::Editor
                    {
                        if let Some(text) = get_clipboard_text(&mut os_clipboard) {
                            let active_tab = &mut tabs[active_tab_index];
                            active_tab.textarea.insert_str(&text);
                            active_tab.is_dirty = true;
                            active_diagnostic = None;
                            if live_lint_enabled {
                                lint_dirty_since = Some(Instant::now());
                            }
                            status_msg = "Pasted from clipboard".to_string();
                        }
                        continue;
                    }

                    // Pane-specific events (skip editor input when a global execute shortcut fired)
                    if !execute_query && !execute_current_statement {
                    match focus {
                        FocusPane::Explorer => {
                            if key.code == KeyCode::Up {
                                if let Some(selected) = explorer_state.selected() {
                                    if selected > 0 {
                                        explorer_state.select(Some(selected - 1));
                                    }
                                }
                            } else if key.code == KeyCode::Down {
                                if let Some(selected) = explorer_state.selected() {
                                    if selected < explorer_items.len().saturating_sub(1) {
                                        explorer_state.select(Some(selected + 1));
                                    }
                                }
                            } else if key.code == KeyCode::Left || key.code == KeyCode::Char('h') {
                                if key.modifiers.contains(KeyModifiers::SHIFT) {
                                    explorer_horizontal_scroll =
                                        explorer_horizontal_scroll.saturating_sub(10);
                                } else {
                                    explorer_horizontal_scroll =
                                        explorer_horizontal_scroll.saturating_sub(4);
                                }
                            } else if key.code == KeyCode::Right || key.code == KeyCode::Char('l') {
                                if key.modifiers.contains(KeyModifiers::SHIFT) {
                                    explorer_horizontal_scroll += 10;
                                } else {
                                    explorer_horizontal_scroll += 4;
                                }
                            } else if key.code == KeyCode::Home {
                                explorer_horizontal_scroll = 0;
                            } else if key.code == KeyCode::Char('w')
                                || key.code == KeyCode::Char('W')
                            {
                                explorer_width_percent = match explorer_width_percent {
                                    p if p < 30 => 35,
                                    p if p < 45 => 50,
                                    _ => 25,
                                };
                                status_msg =
                                    format!("Explorer width preset: {}%", explorer_width_percent);
                            } else if key.code == KeyCode::Char('+')
                                || key.code == KeyCode::Char('=')
                                || key.code == KeyCode::Char(']')
                            {
                                explorer_width_percent = (explorer_width_percent + 5).min(60);
                                status_msg = format!("Explorer width: {}%", explorer_width_percent);
                            } else if key.code == KeyCode::Char('-')
                                || key.code == KeyCode::Char('[')
                            {
                                explorer_width_percent =
                                    explorer_width_percent.saturating_sub(5).max(15);
                                status_msg = format!("Explorer width: {}%", explorer_width_percent);
                            } else if key.code == KeyCode::Enter || key.code == KeyCode::Char(' ') {
                                trigger_explorer_action = true;
                            } else if key.code == KeyCode::Char('1') {
                                if active_bg_query.is_some() {
                                    status_msg = "Query running — stay in Project view or press Esc to cancel first.".to_string();
                                    continue;
                                }
                                explorer_mode = ExplorerMode::Database;
                                explorer_items = build_db_explorer_items(
                                    &meta,
                                    &expanded_groups,
                                    &expanded_tables,
                                    conn,
                                    is_quack,
                                    &pending_attachments,
                                    &failed_attachments,
                                    ws_spinner_frame,
                                    &mut column_cache,
                                    &refreshing_catalogs,
                                );
                                explorer_state.select(Some(0));
                                status_msg = "Switched to Database Catalog view".to_string();
                            } else if key.code == KeyCode::Char('2') {
                                explorer_mode = ExplorerMode::Project;
                                let (b, st) = get_git_branch_and_status(project_dir);
                                git_branch = b;
                                git_status = st;
                                explorer_items = rebuild_project_nodes(
                                    project_dir,
                                    &expanded_project_groups,
                                    &git_status,
                                );
                                explorer_state.select(Some(0));
                                status_msg = "Switched to Project Files view".to_string();
                            } else if key.code == KeyCode::Char('A') {
                                if explorer_mode == ExplorerMode::Project {
                                    let selected_node = explorer_state
                                        .selected()
                                        .and_then(|idx| explorer_items.get(idx));
                                    new_asset_modal.open_for_node(selected_node);
                                } else if active_bg_query.is_some() {
                                    status_msg = "Query running — press Esc to cancel before connecting lazy catalogs.".to_string();
                                } else {
                                    let lazy_entries: Vec<crate::workspace::WorkspaceAttachment> =
                                        pending_attachments
                                            .iter()
                                            .filter(|p| p.state == PendingAttachState::Lazy)
                                            .map(|p| p.entry.clone())
                                            .collect();
                                    if lazy_entries.is_empty() {
                                        status_msg = "No lazy workspace catalogs waiting (press 'a' or Ctrl+A to attach a new DB).".to_string();
                                    } else {
                                        if ws_attach_worker.is_none() {
                                            if let Ok(w) = execution::WorkspaceAttachWorker::spawn(
                                                conn,
                                                project_dir.clone(),
                                                env_profile.map(String::from),
                                                is_quack,
                                            ) {
                                                ws_attach_worker = Some(w);
                                            }
                                        }
                                        let mut batch_to_send = Vec::new();
                                        let mut connecting_slots = 0usize;
                                        for entry in lazy_entries {
                                            let missing = crate::workspace::check_missing_env_vars(
                                                &entry,
                                                project_dir,
                                                env_profile,
                                            );
                                            if !missing.is_empty() {
                                                pending_attachments.retain(|p| {
                                                    !p.entry.alias.eq_ignore_ascii_case(&entry.alias)
                                                });
                                                failed_attachments.push(
                                                    crate::workspace::FailedAttachment {
                                                        alias: entry.alias.clone(),
                                                        attach_type: entry.attach_type.clone(),
                                                        kind: crate::workspace::AttachmentIssueKind::MissingEnv(missing),
                                                        entry,
                                                    },
                                                );
                                            } else {
                                                if let Some(p) = pending_attachments
                                                    .iter_mut()
                                                    .find(|p| p.entry.alias.eq_ignore_ascii_case(&entry.alias))
                                                {
                                                    p.state = if connecting_slots < 6 {
                                                        connecting_slots += 1;
                                                        PendingAttachState::Connecting
                                                    } else {
                                                        PendingAttachState::Waiting
                                                    };
                                                }
                                                batch_to_send.push(entry);
                                            }
                                        }
                                        if !batch_to_send.is_empty() {
                                            let batch_len = batch_to_send.len();
                                            if let Some(worker) = ws_attach_worker.as_ref() {
                                                if worker.send(execution::WorkspaceAttachCmd::AttachBatch {
                                                    entries: batch_to_send,
                                                }) {
                                                    ws_attach_in_flight = true;
                                                    ws_attach_total =
                                                        ws_attach_total.saturating_add(batch_len);
                                                    status_msg = format!(
                                                        "⏳ Connecting {} lazy catalog(s) in parallel...",
                                                        batch_len
                                                    );
                                                }
                                            }
                                        } else {
                                            status_msg = "⚠️ Lazy catalogs are missing required environment variables.".to_string();
                                        }
                                        explorer_items = build_db_explorer_items(
                                            &meta,
                                            &expanded_groups,
                                            &expanded_tables,
                                            conn,
                                            is_quack,
                                            &pending_attachments,
                                            &failed_attachments,
                                            ws_spinner_frame,
                                            &mut column_cache,
                                            &refreshing_catalogs,
                                        );
                                    }
                                }
                            } else if key.code == KeyCode::Char('a')
                                || key.code == KeyCode::Char('n')
                            {
                                if explorer_mode == ExplorerMode::Project {
                                    let selected_node = explorer_state
                                        .selected()
                                        .and_then(|idx| explorer_items.get(idx));
                                    new_asset_modal.open_for_node(selected_node);
                                } else if active_bg_query.is_some() {
                                    status_msg = "Query running — press Esc to cancel before modifying attachments or secrets.".to_string();
                                } else if let Some(selected) = explorer_state.selected() {
                                    if selected < explorer_items.len() {
                                        match &explorer_items[selected].node_type {
                                            NodeType::Group
                                                if explorer_items[selected].name
                                                    == "Secrets & Cloud Buckets" =>
                                            {
                                                secret_modal.reset();
                                            }
                                            NodeType::AddSecretAction
                                            | NodeType::CloudSecret { .. } => {
                                                secret_modal.reset();
                                            }
                                            NodeType::AddBucketAction
                                            | NodeType::CloudBucket { .. }
                                            | NodeType::CloudFile { .. } => {
                                                add_bucket_modal.reset();
                                            }
                                            _ => {
                                                attach_modal.reset();
                                            }
                                        }
                                    } else {
                                        attach_modal.reset();
                                    }
                                } else {
                                    attach_modal.reset();
                                }
                            } else if key.code == KeyCode::Char('v')
                                || key.code == KeyCode::Char('V')
                            {
                                if explorer_mode == ExplorerMode::Project {
                                    match crate::engine::build_shadow_db(project_dir) {
                                        Ok(_) => {
                                            status_msg = "✓ Project validated successfully (0 syntax or schema errors).".to_string();
                                        }
                                        Err(e) => {
                                            let err_str = e.to_string();
                                            status_msg =
                                                format!("⚠️ Validation Error: {}", err_str);
                                            handle_sql_error_position(
                                                &mut tabs[active_tab_index].textarea,
                                                &err_str,
                                            );
                                        }
                                    }
                                }
                            } else if key.code == KeyCode::Char('r')
                                || key.code == KeyCode::Char('R')
                            {
                                let force_full_refresh = key.code == KeyCode::Char('R');
                                if explorer_mode == ExplorerMode::Project {
                                    let (b, st) = get_git_branch_and_status(project_dir);
                                    git_branch = b;
                                    git_status = st;
                                    explorer_items = rebuild_project_nodes(
                                        project_dir,
                                        &expanded_project_groups,
                                        &git_status,
                                    );
                                    status_msg =
                                        "Project files and git status refreshed.".to_string();
                                } else if active_bg_query.is_some() {
                                    status_msg = "Query running — press Esc to cancel before refreshing database catalog.".to_string();
                                } else {
                                    let selected_ws_retry = if force_full_refresh {
                                        None
                                    } else {
                                        explorer_state
                                            .selected()
                                            .and_then(|idx| explorer_items.get(idx))
                                            .and_then(|node| match &node.node_type {
                                                NodeType::FailedAttachment { alias, .. } => {
                                                    failed_attachments
                                                        .iter()
                                                        .find(|f| f.alias.eq_ignore_ascii_case(alias))
                                                        .map(|f| (f.entry.clone(), true))
                                                }
                                                NodeType::PendingAttachment {
                                                    alias,
                                                    state: PendingAttachState::Lazy,
                                                    ..
                                                } => pending_attachments
                                                    .iter()
                                                    .find(|p| p.entry.alias.eq_ignore_ascii_case(alias))
                                                    .map(|p| (p.entry.clone(), false)),
                                                _ => None,
                                            })
                                    };
                                    let scoped_db = if force_full_refresh || selected_ws_retry.is_some() {
                                        None
                                    } else {
                                        explorer_state
                                            .selected()
                                            .and_then(|idx| {
                                                selected_catalog_for_explorer_node(&explorer_items, idx)
                                            })
                                            .and_then(|alias| {
                                                meta.databases
                                                    .iter()
                                                    .find(|d| d.name.eq_ignore_ascii_case(&alias))
                                                    .map(|d| (d.name.clone(), d.db_type.clone(), d.snapshots_loaded))
                                            })
                                    };

                                    if let Some((entry, reload_env)) = selected_ws_retry {
                                        status_msg = enqueue_single_workspace_attach(
                                            entry,
                                            reload_env,
                                            &mut ws_attach_worker,
                                            &mut ws_attach_in_flight,
                                            &mut pending_attachments,
                                            &mut failed_attachments,
                                            conn,
                                            project_dir,
                                            env_profile,
                                            is_quack,
                                        );
                                        explorer_items = build_db_explorer_items(
                                            &meta,
                                            &expanded_groups,
                                            &expanded_tables,
                                            conn,
                                            is_quack,
                                            &pending_attachments,
                                            &failed_attachments,
                                            ws_spinner_frame,
                                            &mut column_cache,
                                            &refreshing_catalogs,
                                        );
                                    } else if let Some((alias, db_type, include_snapshots)) = scoped_db {
                                        // Scoped async per-catalog refresh (`r`) — leaves sibling catalogs untouched!
                                        column_cache.retain(|(db, _, _), _| {
                                            !db.eq_ignore_ascii_case(&alias)
                                        });
                                        column_value_cache.retain(|(db, _, _, _), _| {
                                            !db.eq_ignore_ascii_case(&alias)
                                        });
                                        if ws_attach_worker.is_none() {
                                            if let Ok(w) = execution::WorkspaceAttachWorker::spawn(
                                                conn,
                                                project_dir.clone(),
                                                env_profile.map(String::from),
                                                is_quack,
                                            ) {
                                                ws_attach_worker = Some(w);
                                            }
                                        }
                                        if let Some(worker) = ws_attach_worker.as_ref() {
                                            if worker.send(execution::WorkspaceAttachCmd::RefreshCatalog {
                                                alias: alias.clone(),
                                                db_type,
                                                include_snapshots,
                                            }) {
                                                refreshing_catalogs.insert(alias.to_ascii_lowercase());
                                                status_msg = format!(
                                                    "⏳ Refreshing '{}' in background... (Shift+R refreshes all)",
                                                    alias
                                                );
                                                explorer_items = build_db_explorer_items(
                                                    &meta,
                                                    &expanded_groups,
                                                    &expanded_tables,
                                                    conn,
                                                    is_quack,
                                                    &pending_attachments,
                                                    &failed_attachments,
                                                    ws_spinner_frame,
                                                    &mut column_cache,
                                                    &refreshing_catalogs,
                                                );
                                            } else {
                                                refresh_attached_catalog(conn, db_path, quack_disable_ssl);
                                                trigger_explorer_refresh = true;
                                                status_msg = "Explorer refreshed.".to_string();
                                            }
                                        } else {
                                            refresh_attached_catalog(conn, db_path, quack_disable_ssl);
                                            trigger_explorer_refresh = true;
                                            status_msg = "Explorer refreshed.".to_string();
                                        }
                                    } else {
                                        refresh_attached_catalog(conn, db_path, quack_disable_ssl);
                                        trigger_explorer_refresh = true;
                                        status_msg = if force_full_refresh {
                                            "All attached catalogs refreshed.".to_string()
                                        } else {
                                            "Explorer refreshed.".to_string()
                                        };
                                    }
                                }
                            } else if key.code == KeyCode::Char('q')
                                || key.code == KeyCode::Char('s')
                            {
                                if active_bg_query.is_some() {
                                    status_msg = "Query already running — press Esc to cancel first.".to_string();
                                } else if let Some(selected) = explorer_state.selected() {
                                    if selected < explorer_items.len() {
                                        let item_type = &explorer_items[selected].node_type;
                                        let item_name = &explorer_items[selected].name;
                                        match item_type {
                                            NodeType::Table {
                                                database,
                                                schema,
                                                is_temporary,
                                            }
                                            | NodeType::View {
                                                database,
                                                schema,
                                                is_temporary,
                                            } => {
                                                let db_name = database
                                                    .as_deref()
                                                    .unwrap_or(&meta.active_database);
                                                let schema_name =
                                                    schema.as_deref().unwrap_or("main");

                                                let quote_part = |s: &str| -> String {
                                                    if s.chars()
                                                        .any(|c| !c.is_alphanumeric() && c != '_')
                                                    {
                                                        format!("\"{}\"", s.replace('"', "\"\""))
                                                    } else {
                                                        s.to_string()
                                                    }
                                                };
                                                let quote_schema_path = |s: &str| -> String {
                                                    s.split('.')
                                                        .map(quote_part)
                                                        .collect::<Vec<_>>()
                                                        .join(".")
                                                };
                                                let quoted_item = quote_part(item_name);
                                                let quoted_schema = quote_schema_path(schema_name);
                                                let quoted_db = quote_part(db_name);

                                                let qualified_sql = if *is_temporary {
                                                    format!("SELECT * FROM {};", quoted_item)
                                                } else if is_quack
                                                    && db_name != meta.active_database
                                                    && db_name != "memory"
                                                    && db_name != "target_db"
                                                {
                                                    if schema_name == "main" {
                                                        format!(
                                                            "-- @remote\nSELECT * FROM {}.{};",
                                                            quoted_db, quoted_item
                                                        )
                                                    } else {
                                                        format!(
                                                            "-- @remote\nSELECT * FROM {}.{}.{};",
                                                            quoted_db, quoted_schema, quoted_item
                                                        )
                                                    }
                                                } else if meta.databases.len() > 1 {
                                                    if schema_name == "main" {
                                                        format!(
                                                            "SELECT * FROM {}.{};",
                                                            quoted_db, quoted_item
                                                        )
                                                    } else {
                                                        format!(
                                                            "SELECT * FROM {}.{}.{};",
                                                            quoted_db, quoted_schema, quoted_item
                                                        )
                                                    }
                                                } else if db_name == meta.active_database
                                                    && schema_name == "main"
                                                {
                                                    format!("SELECT * FROM {};", quoted_item)
                                                } else if schema_name == "main" {
                                                    format!(
                                                        "SELECT * FROM {}.{};",
                                                        quoted_db, quoted_item
                                                    )
                                                } else {
                                                    format!(
                                                        "SELECT * FROM {}.{}.{};",
                                                        quoted_db, quoted_schema, quoted_item
                                                    )
                                                };

                                                open_query_in_tabs(
                                                    &mut tabs,
                                                    &mut active_tab_index,
                                                    qualified_sql,
                                                    Some(db_name.to_string()),
                                                );
                                                focus = FocusPane::Editor;
                                                execute_query = true;
                                                let display_table = if schema_name == "main" {
                                                    item_name.clone()
                                                } else {
                                                    format!("{}.{}", schema_name, item_name)
                                                };
                                                status_msg =
                                                    format!("Queried table '{}'", display_table);
                                            }
                                            NodeType::CloudFile { path, is_dir } if !*is_dir => {
                                                let query = execution::build_cloud_file_select_sql(path);
                                                open_query_in_tabs(
                                                    &mut tabs,
                                                    &mut active_tab_index,
                                                    query,
                                                    None,
                                                );
                                                focus = FocusPane::Editor;
                                                execute_query = true;
                                                let fname = path.split('/').last().unwrap_or(path);
                                                status_msg =
                                                    format!("Queried cloud file '{}'", fname);
                                            }
                                            NodeType::CloudSecret { name, .. } => {
                                                let query = format!(
                                                    "SELECT * FROM duckdb_secrets() WHERE name = '{}';",
                                                    name.replace('\'', "''")
                                                );
                                                open_query_in_tabs(
                                                    &mut tabs,
                                                    &mut active_tab_index,
                                                    query,
                                                    None,
                                                );
                                                focus = FocusPane::Editor;
                                                execute_query = true;
                                                status_msg =
                                                    format!("Inspecting secret '{}'", name);
                                            }
                                            NodeType::Snapshot {
                                                database,
                                                snapshot_id,
                                                ..
                                            } => {
                                                let safe_db = database.replace('\'', "''");
                                                let query = format!(
                                                    "SELECT * FROM ducklake_snapshots('{}') WHERE snapshot_id = {};",
                                                    safe_db, snapshot_id
                                                );
                                                open_query_in_tabs(
                                                    &mut tabs,
                                                    &mut active_tab_index,
                                                    query,
                                                    Some(database.clone()),
                                                );
                                                focus = FocusPane::Editor;
                                                execute_query = true;
                                                status_msg = format!(
                                                    "Inspecting DuckLake '{}' snapshot v{}",
                                                    database, snapshot_id
                                                );
                                            }
                                            NodeType::Group
                                                if item_name == "Snapshots"
                                                    || item_name.ends_with(":Snapshots") =>
                                            {
                                                let db_name = item_name
                                                    .strip_suffix(":Snapshots")
                                                    .unwrap_or(&meta.active_database);
                                                let safe_db = db_name.replace('\'', "''");
                                                let query = format!(
                                                    "SELECT * FROM ducklake_snapshots('{}') ORDER BY snapshot_id DESC LIMIT 50;",
                                                    safe_db
                                                );
                                                open_query_in_tabs(
                                                    &mut tabs,
                                                    &mut active_tab_index,
                                                    query,
                                                    Some(db_name.to_string()),
                                                );
                                                focus = FocusPane::Editor;
                                                execute_query = true;
                                                status_msg = format!(
                                                    "Queried DuckLake snapshots for '{}'",
                                                    db_name
                                                );
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            } else if key.code == KeyCode::Char('t') {
                                if let Some(selected) = explorer_state.selected() {
                                    if selected < explorer_items.len() {
                                        let item_type = &explorer_items[selected].node_type;
                                        let item_name = &explorer_items[selected].name;
                                        match item_type {
                                            NodeType::Table {
                                                database,
                                                schema,
                                                is_temporary,
                                            } => {
                                                let db_name = database
                                                    .as_deref()
                                                    .unwrap_or(&meta.active_database);
                                                let schema_name =
                                                    schema.as_deref().unwrap_or("main");
                                                if *is_temporary {
                                                    status_msg = "⚠️ Time-Travel ('t') is not available for temporary tables.".to_string();
                                                } else {
                                                    let db_name_owned = db_name.to_string();
                                                    ensure_ducklake_snapshots_loaded(
                                                        &mut meta,
                                                        &db_name_owned,
                                                        conn,
                                                        is_quack,
                                                    );
                                                    if let Some(db_info) = meta
                                                        .databases
                                                        .iter()
                                                        .find(|d| d.name.eq_ignore_ascii_case(&db_name_owned))
                                                    {
                                                        if db_info.db_type.eq_ignore_ascii_case("ducklake")
                                                            || !db_info.snapshots.is_empty()
                                                        {
                                                            time_travel_modal.open_for_ducklake(
                                                                db_info,
                                                                Some((schema_name, item_name)),
                                                                None,
                                                            );
                                                        } else {
                                                            status_msg = format!(
                                                                "⚠️ Time-Travel ('t') requires a DuckLake catalog ('{}' is '{}').",
                                                                db_info.name, db_info.db_type
                                                            );
                                                        }
                                                    }
                                                }
                                            }
                                            NodeType::Snapshot {
                                                database,
                                                snapshot_id,
                                                ..
                                            } => {
                                                let db_owned = database.clone();
                                                ensure_ducklake_snapshots_loaded(
                                                    &mut meta,
                                                    &db_owned,
                                                    conn,
                                                    is_quack,
                                                );
                                                if let Some(db_info) = meta
                                                    .databases
                                                    .iter()
                                                    .find(|d| d.name.eq_ignore_ascii_case(&db_owned))
                                                {
                                                    time_travel_modal.open_for_ducklake(
                                                        db_info,
                                                        None,
                                                        Some(*snapshot_id),
                                                    );
                                                }
                                            }
                                            NodeType::Group
                                                if item_name == "Snapshots"
                                                    || item_name.ends_with(":Snapshots") =>
                                            {
                                                let db_name = item_name
                                                    .strip_suffix(":Snapshots")
                                                    .unwrap_or(&meta.active_database)
                                                    .to_string();
                                                ensure_ducklake_snapshots_loaded(
                                                    &mut meta,
                                                    &db_name,
                                                    conn,
                                                    is_quack,
                                                );
                                                if let Some(db_info) = meta
                                                    .databases
                                                    .iter()
                                                    .find(|d| d.name.eq_ignore_ascii_case(&db_name))
                                                {
                                                    time_travel_modal
                                                        .open_for_ducklake(db_info, None, None);
                                                }
                                            }
                                            _ => {
                                                status_msg = "⚠️ Select a DuckLake table or snapshot node and press 't' for Time-Travel.".to_string();
                                            }
                                        }
                                    }
                                }
                            } else if key.code == KeyCode::Char('d') || key.code == KeyCode::Delete
                            {
                                if active_bg_query.is_some() {
                                    status_msg = "Query running — press Esc to cancel before detaching or deleting items.".to_string();
                                } else if let Some(selected) = explorer_state.selected() {
                                    if selected < explorer_items.len() {
                                        match &explorer_items[selected].node_type {
                                            NodeType::Database { is_active, .. } => {
                                                if *is_active {
                                                    status_msg = "⚠️ Cannot detach the primary active database.".to_string();
                                                } else {
                                                    let db_name = explorer_items[selected]
                                                        .name
                                                        .strip_prefix("db:")
                                                        .unwrap_or(&explorer_items[selected].name);
                                                    match conn.execute(
                                                        &format!(
                                                            "DETACH {};",
                                                            crate::sql_utils::quote_ident(db_name)
                                                        ),
                                                        [],
                                                    ) {
                                                        Ok(_) => {
                                                            if let Some(ws_entry) = workspace_catalog_entries
                                                                .iter()
                                                                .find(|e| e.alias.eq_ignore_ascii_case(db_name))
                                                                .cloned()
                                                            {
                                                                pending_attachments.retain(|p| {
                                                                    !p.entry.alias.eq_ignore_ascii_case(db_name)
                                                                });
                                                                failed_attachments.retain(|f| {
                                                                    !f.alias.eq_ignore_ascii_case(db_name)
                                                                });
                                                                pending_attachments.push(PendingWorkspaceNode {
                                                                    entry: ws_entry,
                                                                    state: PendingAttachState::Lazy,
                                                                });
                                                                status_msg = format!(
                                                                    "Detached '{}' — press Enter in Explorer anytime to reconnect.",
                                                                    db_name
                                                                );
                                                            } else {
                                                                status_msg = format!(
                                                                    "Detached database '{}' successfully.",
                                                                    db_name
                                                                );
                                                            }
                                                            trigger_explorer_refresh = true;
                                                        }
                                                        Err(e) => {
                                                            status_msg = format!(
                                                                "Failed to detach '{}': {}",
                                                                db_name,
                                                                crate::sql_utils::redact_connection_credentials(&e.to_string())
                                                            );
                                                        }
                                                    }
                                                }
                                            }
                                            NodeType::CloudSecret { name, .. } => {
                                                match conn.execute(
                                                    &format!(
                                                        "DROP SECRET IF EXISTS {};",
                                                        crate::sql_utils::quote_ident(name)
                                                    ),
                                                    [],
                                                ) {
                                                    Ok(_) => {
                                                        status_msg = format!(
                                                            "Dropped secret '{}' successfully.",
                                                            name
                                                        );
                                                        trigger_explorer_refresh = true;
                                                    }
                                                    Err(e) => {
                                                        status_msg = format!(
                                                            "Failed to drop secret '{}': {}",
                                                            name,
                                                            crate::sql_utils::redact_connection_credentials(&e.to_string())
                                                        );
                                                    }
                                                }
                                            }
                                            NodeType::CloudBucket { bucket } => {
                                                crate::env_store::remove_session_cloud_bucket(
                                                    bucket,
                                                );
                                                status_msg = format!(
                                                    "Removed bucket '{}' from session view.",
                                                    bucket
                                                );
                                                trigger_explorer_refresh = true;
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            } else if key.code == KeyCode::Char('i')
                                || key.code == KeyCode::Char('I')
                            {
                                if explorer_mode != ExplorerMode::Database {
                                    status_msg = "Switch to Database Catalog (F3) to profile tables or columns.".to_string();
                                } else if active_bg_query.is_some() {
                                    status_msg = "Query already running — press Esc to cancel first.".to_string();
                                } else if let Some(selected) = explorer_state.selected() {
                                    if selected < explorer_items.len() {
                                        let build_from_expr =
                                            |db: &str, schema: &str, tbl: &str, is_temp: bool| -> String {
                                                if is_temp {
                                                    crate::sql_utils::quote_ident(tbl)
                                                } else if schema == "main" {
                                                    format!(
                                                        "{}.{}",
                                                        crate::sql_utils::quote_ident(db),
                                                        crate::sql_utils::quote_ident(tbl)
                                                    )
                                                } else {
                                                    let qsch = schema
                                                        .split('.')
                                                        .map(crate::sql_utils::quote_ident)
                                                        .collect::<Vec<_>>()
                                                        .join(".");
                                                    format!(
                                                        "{}.{}.{}",
                                                        crate::sql_utils::quote_ident(db),
                                                        qsch,
                                                        crate::sql_utils::quote_ident(tbl)
                                                    )
                                                }
                                            };

                                        match &explorer_items[selected].node_type {
                                            NodeType::Table {
                                                database,
                                                schema,
                                                is_temporary,
                                            }
                                            | NodeType::View {
                                                database,
                                                schema,
                                                is_temporary,
                                            } => {
                                                let db_name = database
                                                    .as_deref()
                                                    .unwrap_or(&meta.active_database)
                                                    .to_string();
                                                let sch_name = schema.as_deref().unwrap_or("main");
                                                let tbl_name = explorer_items[selected].name.clone();
                                                let from_expr = build_from_expr(
                                                    &db_name,
                                                    sch_name,
                                                    &tbl_name,
                                                    *is_temporary,
                                                );
                                                let label = if *is_temporary {
                                                    format!("temp.{}", tbl_name)
                                                } else if sch_name == "main" {
                                                    format!("{}.{}", db_name, tbl_name)
                                                } else {
                                                    format!("{}.{}.{}", db_name, sch_name, tbl_name)
                                                };
                                                profiler_modal.open_for_source(
                                                    ProfilerSource::Table {
                                                        label: label.clone(),
                                                        from_expr,
                                                        target_database: db_name,
                                                        is_temporary: *is_temporary,
                                                        single_column: None,
                                                    },
                                                    conn,
                                                );
                                                status_msg = format!("Profiling '{}'...", label);
                                            }
                                            NodeType::Column { .. } => {
                                                let col_name = explorer_items[selected].name.clone();
                                                let col_level = explorer_items[selected].level;
                                                let parent_tbl = explorer_items[..selected]
                                                    .iter()
                                                    .rev()
                                                    .find(|n| {
                                                        n.level < col_level
                                                            && matches!(
                                                                n.node_type,
                                                                NodeType::Table { .. }
                                                                    | NodeType::View { .. }
                                                            )
                                                    });
                                                if let Some(pt) = parent_tbl {
                                                    if let NodeType::Table {
                                                        database,
                                                        schema,
                                                        is_temporary,
                                                    }
                                                    | NodeType::View {
                                                        database,
                                                        schema,
                                                        is_temporary,
                                                    } = &pt.node_type
                                                    {
                                                        let db_name = database
                                                            .as_deref()
                                                            .unwrap_or(&meta.active_database)
                                                            .to_string();
                                                        let sch_name =
                                                            schema.as_deref().unwrap_or("main");
                                                        let from_expr = build_from_expr(
                                                            &db_name,
                                                            sch_name,
                                                            &pt.name,
                                                            *is_temporary,
                                                        );
                                                        let label =
                                                            format!("{}.{}", pt.name, col_name);
                                                        profiler_modal.open_for_source(
                                                            ProfilerSource::Table {
                                                                label: label.clone(),
                                                                from_expr,
                                                                target_database: db_name,
                                                                is_temporary: *is_temporary,
                                                                single_column: Some(col_name),
                                                            },
                                                            conn,
                                                        );
                                                        status_msg =
                                                            format!("Profiling column '{}'...", label);
                                                    }
                                                }
                                            }
                                            _ => {
                                                status_msg = "Select a table, view, or column in Explorer to profile (i).".to_string();
                                            }
                                        }
                                    }
                                }
                            } else if key.code == KeyCode::Char('E') {
                                trigger_expand_all = true;
                            } else if key.code == KeyCode::Char('c')
                                || key.code == KeyCode::Char('C')
                            {
                                trigger_collapse_all = true;
                            } else if key.code == KeyCode::Char('e') {
                                if let Some(selected) = explorer_state.selected() {
                                    if selected < explorer_items.len() {
                                        match &explorer_items[selected].node_type {
                                            NodeType::CloudSecret { name, .. } => {
                                                populate_secret_modal_for_edit(
                                                    conn,
                                                    project_dir,
                                                    name,
                                                    &mut secret_modal,
                                                );
                                                status_msg =
                                                    format!("Editing cloud secret '{}'", name);
                                            }
                                            NodeType::CloudBucket { bucket } => {
                                                add_bucket_modal.is_open = true;
                                                add_bucket_modal.initial_uri = Some(bucket.clone());
                                                add_bucket_modal.uri = bucket.clone();
                                                add_bucket_modal.active_field = 0;
                                                add_bucket_modal.error_msg = None;
                                                status_msg =
                                                    format!("Editing bucket URI '{}'", bucket);
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                        FocusPane::Editor => {
                            if key.code == KeyCode::Char(' ')
                                && key.modifiers.contains(KeyModifiers::CONTROL)
                            {
                                // If cursor sits on an active diagnostic's broken token, offer Quick-Fixes at the top!
                                let mut applied_quick_fix_cursor = None;
                                if let Some((_, diag)) = active_diagnostic
                                    .as_ref()
                                    .filter(|(ti, _)| *ti == active_tab_index)
                                {
                                    let cur_now = tabs[active_tab_index].textarea.cursor();
                                    if cur_now.0 == diag.row && !diag.fixes.is_empty() {
                                        if let Some(ref tok) = diag.bad_token {
                                            let tok_len = tok.chars().count();
                                            if cur_now.1 >= diag.col
                                                && cur_now.1 <= diag.col + tok_len
                                            {
                                                tabs[active_tab_index].textarea.move_cursor(
                                                    tui_textarea::CursorMove::Jump(
                                                        diag.row as u16,
                                                        (diag.col + tok_len) as u16,
                                                    ),
                                                );
                                                applied_quick_fix_cursor = Some(diag.clone());
                                            }
                                        }
                                    }
                                }
                                let cursor = tabs[active_tab_index].textarea.cursor();
                                let lines: Vec<String> =
                                    tabs[active_tab_index].textarea.lines().to_vec();
                                let target_db = tabs[active_tab_index].target_database.clone();
                                if let Some(req) = intellisense.update(
                                    &lines,
                                    cursor.0,
                                    cursor.1,
                                    &meta,
                                    &duckdb_functions,
                                    &target_db,
                                    &pending_attachments,
                                    &failed_attachments,
                                    &column_value_cache,
                                    true,
                                ) {
                                    let ck = (
                                        req.database.to_ascii_lowercase(),
                                        req.schema.to_ascii_lowercase(),
                                        req.table.to_ascii_lowercase(),
                                        req.column.to_ascii_lowercase(),
                                    );
                                    if sampling_value_keys.insert(ck) {
                                        if let Some(worker) = ws_attach_worker.as_ref() {
                                            let _ = worker.send(
                                                execution::WorkspaceAttachCmd::SampleColumnValues {
                                                    database: req.database,
                                                    schema: req.schema,
                                                    table: req.table,
                                                    column: req.column,
                                                },
                                            );
                                        }
                                    }
                                }
                                if let Some(diag) = applied_quick_fix_cursor {
                                    if !intellisense.is_open {
                                        intellisense.open_quick_fixes(&diag);
                                    } else {
                                        let mut qf = intellisense::IntellisenseState::new();
                                        if qf.open_quick_fixes(&diag) {
                                            let existing: Vec<_> = intellisense
                                                .items
                                                .drain(..)
                                                .filter(|it| {
                                                    !qf.items.iter().any(|q| {
                                                        q.label.eq_ignore_ascii_case(&it.label)
                                                    })
                                                })
                                                .collect();
                                            qf.items.extend(existing);
                                            intellisense.items = qf.items;
                                            intellisense.replace_len = qf.replace_len;
                                            intellisense.selected_index = 0;
                                            intellisense.scroll_offset = 0;
                                            intellisense.user_navigated = true;
                                        }
                                    }
                                }
                                if !intellisense.is_open {
                                    status_msg = "No IntelliSense suggestions at cursor.".to_string();
                                }
                            } else if intellisense.is_open && key.code == KeyCode::Down {
                                intellisense.select_next();
                            } else if intellisense.is_open && key.code == KeyCode::Up {
                                intellisense.select_prev();
                            } else if intellisense.is_open && key.code == KeyCode::PageDown {
                                intellisense.page_down(6);
                            } else if intellisense.is_open && key.code == KeyCode::PageUp {
                                intellisense.page_up(6);
                            } else if intellisense.is_open
                                && key.code == KeyCode::Enter
                                && intellisense.user_navigated
                            {
                                if let Some(msg) = accept_intellisense_selection(
                                    &mut tabs[active_tab_index],
                                    &mut intellisense,
                                ) {
                                    status_msg = msg;
                                } else {
                                    active_diagnostic = None;
                                    if live_lint_enabled {
                                        lint_dirty_since = Some(Instant::now());
                                    }
                                }
                            } else if key.code == KeyCode::Enter
                                && !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT)
                            {
                                if intellisense.is_open {
                                    intellisense.close();
                                }
                                if insert_auto_indented_newline(
                                    &mut tabs[active_tab_index].textarea,
                                ) {
                                    tabs[active_tab_index].is_dirty = true;
                                    active_diagnostic = None;
                                    if live_lint_enabled {
                                        lint_dirty_since = Some(Instant::now());
                                    }
                                }
                            } else {
                                let is_edit_trigger = matches!(
                                    key.code,
                                    KeyCode::Char(_) | KeyCode::Backspace
                                ) && !key.modifiers.contains(KeyModifiers::CONTROL)
                                    && !key.modifiers.contains(KeyModifiers::ALT);

                                if tabs[active_tab_index].textarea.input(key) {
                                    tabs[active_tab_index].is_dirty = true;
                                    active_diagnostic = None;
                                    if live_lint_enabled {
                                        lint_dirty_since = Some(Instant::now());
                                    }
                                }

                                if is_edit_trigger {
                                    let cursor = tabs[active_tab_index].textarea.cursor();
                                    let lines: Vec<String> =
                                        tabs[active_tab_index].textarea.lines().to_vec();
                                    let target_db = tabs[active_tab_index].target_database.clone();
                                    if let Some(req) = intellisense.update(
                                        &lines,
                                        cursor.0,
                                        cursor.1,
                                        &meta,
                                        &duckdb_functions,
                                        &target_db,
                                        &pending_attachments,
                                        &failed_attachments,
                                        &column_value_cache,
                                        false,
                                    ) {
                                        let ck = (
                                            req.database.to_ascii_lowercase(),
                                            req.schema.to_ascii_lowercase(),
                                            req.table.to_ascii_lowercase(),
                                            req.column.to_ascii_lowercase(),
                                        );
                                        if sampling_value_keys.insert(ck) {
                                            if let Some(worker) = ws_attach_worker.as_ref() {
                                                let _ = worker.send(
                                                    execution::WorkspaceAttachCmd::SampleColumnValues {
                                                        database: req.database,
                                                        schema: req.schema,
                                                        table: req.table,
                                                        column: req.column,
                                                    },
                                                );
                                            }
                                        }
                                    }
                                } else {
                                    intellisense.close();
                                }
                            }
                        }
                        FocusPane::Results => {
                            let active_tab = &mut tabs[active_tab_index];
                            if key.code == KeyCode::Up {
                                if let Some(selected) = active_tab.results_state.selected() {
                                    if selected > 0 {
                                        active_tab.results_state.select(Some(selected - 1));
                                    }
                                }
                            } else if key.code == KeyCode::Down {
                                let len = active_tab.query_results.len();
                                if len > 0 {
                                    let selected = active_tab.results_state.selected().unwrap_or(0);
                                    if selected < len.saturating_sub(1) {
                                        active_tab.results_state.select(Some(selected + 1));
                                    } else if active_tab.results_state.selected().is_none() {
                                        active_tab.results_state.select(Some(0));
                                    }
                                }
                            } else if key.code == KeyCode::PageDown {
                                if key.modifiers.contains(KeyModifiers::SHIFT) {
                                    if active_tab.pagination_limit > 0
                                        && active_tab.query_results.len()
                                            >= active_tab.pagination_limit
                                    {
                                        trigger_pagination = Some(1);
                                    }
                                } else {
                                    let len = active_tab.query_results.len();
                                    if len > 0 {
                                        let selected =
                                            active_tab.results_state.selected().unwrap_or(0);
                                        let new_sel = (selected + 10).min(len.saturating_sub(1));
                                        active_tab.results_state.select(Some(new_sel));
                                    }
                                }
                            } else if key.code == KeyCode::Char('y')
                                || key.code == KeyCode::Char('Y')
                                || (key.code == KeyCode::Char('c')
                                    && key.modifiers.contains(KeyModifiers::CONTROL))
                            {
                                if let Some(sel) = active_tab.results_state.selected() {
                                    if let Some(row) = active_tab.query_results.get(sel) {
                                        let tsv = format_row_as_tsv(row);
                                        if set_clipboard_text(&tsv, &mut os_clipboard) {
                                            status_msg = format!(
                                                "Copied row {} as TSV to clipboard.",
                                                sel + 1
                                            );
                                        }
                                    }
                                }
                            } else if key.code == KeyCode::Char('n')
                                || key.code == KeyCode::Char('N')
                            {
                                if active_tab.pagination_limit > 0
                                    && active_tab.query_results.len() >= active_tab.pagination_limit
                                {
                                    trigger_pagination = Some(1);
                                }
                            } else if key.code == KeyCode::Char('p')
                                || key.code == KeyCode::Char('P')
                            {
                                if active_tab.pagination_limit > 0 {
                                    trigger_pagination = Some(-1);
                                }
                            } else if key.code == KeyCode::Char('i')
                                || key.code == KeyCode::Char('I')
                            {
                                let tab_label = active_tab
                                    .active_file
                                    .as_ref()
                                    .and_then(|p| p.file_name())
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_else(|| format!("Tab {} Results", active_tab_index + 1));
                                let wrappable_sql = active_tab
                                    .base_query
                                    .as_deref()
                                    .map(|s| s.trim())
                                    .filter(|s| {
                                        if s.is_empty() || s.to_ascii_lowercase().contains("@remote") {
                                            return false;
                                        }
                                        let low = s.to_ascii_lowercase();
                                        low.starts_with("select")
                                            || low.starts_with("with")
                                            || low.starts_with("from")
                                            || low.starts_with("values")
                                    })
                                    .map(|s| s.to_string());
                                if let Some(base_sql) = wrappable_sql {
                                    if active_bg_query.is_some() {
                                        status_msg = "Query already running — press Esc to cancel first.".to_string();
                                    } else {
                                        let target_db = active_tab.target_database.clone();
                                        profiler_modal.open_for_source(
                                            ProfilerSource::Query {
                                                label: tab_label.clone(),
                                                base_sql,
                                                target_database: target_db,
                                            },
                                            conn,
                                        );
                                        status_msg = format!("Profiling '{}'...", tab_label);
                                    }
                                } else if !active_tab.column_names.is_empty() {
                                    profiler_modal.open_from_in_memory(
                                        tab_label.clone(),
                                        &active_tab.column_names,
                                        &active_tab.query_results,
                                    );
                                    status_msg = format!(
                                        "Profiled {} loaded rows in '{}'.",
                                        active_tab.query_results.len(),
                                        tab_label
                                    );
                                } else {
                                    status_msg = "No query results to profile yet — run a query first (F5).".to_string();
                                }
                            } else if key.code == KeyCode::Char('l')
                                || key.code == KeyCode::Char('L')
                            {
                                active_tab.cycle_pagination_limit();
                                status_msg = format!(
                                    "Results page limit set to {} rows",
                                    active_tab.pagination_limit_label()
                                );
                                if active_tab.base_query.is_some() {
                                    trigger_pagination = Some(0);
                                }
                            } else if key.code == KeyCode::PageUp {
                                if key.modifiers.contains(KeyModifiers::SHIFT) {
                                    if active_tab.pagination_limit > 0 {
                                        trigger_pagination = Some(-1);
                                    }
                                } else if let Some(selected) = active_tab.results_state.selected() {
                                    let new_sel = selected.saturating_sub(10);
                                    active_tab.results_state.select(Some(new_sel));
                                }
                            } else if key.code == KeyCode::Left {
                                if key.modifiers.contains(KeyModifiers::SHIFT)
                                    || key.modifiers.contains(KeyModifiers::CONTROL)
                                {
                                    active_tab.horizontal_scroll =
                                        active_tab.horizontal_scroll.saturating_sub(5);
                                } else {
                                    active_tab.horizontal_scroll =
                                        active_tab.horizontal_scroll.saturating_sub(1);
                                }
                            } else if key.code == KeyCode::Right {
                                let max_col = active_tab.column_names.len().saturating_sub(1);
                                if key.modifiers.contains(KeyModifiers::SHIFT)
                                    || key.modifiers.contains(KeyModifiers::CONTROL)
                                {
                                    active_tab.horizontal_scroll =
                                        (active_tab.horizontal_scroll + 5).min(max_col);
                                } else if active_tab.horizontal_scroll < max_col {
                                    active_tab.horizontal_scroll += 1;
                                }
                            } else if key.code == KeyCode::Home {
                                active_tab.horizontal_scroll = 0;
                            } else if key.code == KeyCode::End {
                                active_tab.horizontal_scroll =
                                    active_tab.column_names.len().saturating_sub(1);
                            }
                        }
                    }
                    }
                }
            }
            _ => {}
        }

        if new_tab {
            tabs.push(EditorTab::new(
                tabs[active_tab_index].target_database.clone(),
            ));
            active_tab_index = tabs.len() - 1;
            active_diagnostic = None;
            status_msg = "New tab opened".to_string();
        }

        if close_tab {
            tabs.remove(active_tab_index);
            if tabs.is_empty() {
                tabs.push(EditorTab::new(meta.active_database.clone()));
            }
            if active_tab_index >= tabs.len() {
                active_tab_index = tabs.len() - 1;
            }
            active_diagnostic = None;
            if live_lint_enabled {
                lint_dirty_since = Some(Instant::now());
            }
            status_msg = "Closed tab".to_string();
        }

        if format_query {
            let query = tabs[active_tab_index].textarea.lines().join("\n");
            let mut fmt_opts = sqlformat::FormatOptions::default();
            fmt_opts.indent = sqlformat::Indent::Spaces(EDITOR_INDENT_WIDTH as u8);
            let formatted = sqlformat::format(
                &query,
                &sqlformat::QueryParams::None,
                &fmt_opts,
            );
            let active_file = tabs[active_tab_index].active_file.clone();
            tabs[active_tab_index].load_content(&formatted, active_file);
            tabs[active_tab_index].is_dirty = true;
            active_diagnostic = None;
            if live_lint_enabled {
                lint_dirty_since = Some(Instant::now());
            }
            status_msg = "Formatted SQL".to_string();
        }

        if save_query {
            let content = tabs[active_tab_index].textarea.lines().join("\n");
            if let Some(path) = tabs[active_tab_index].active_file.clone() {
                if let Err(e) = std::fs::write(&path, content) {
                    status_msg = format!("Error saving file: {}", e);
                } else {
                    tabs[active_tab_index].is_dirty = false;
                    status_msg = format!("Saved {}", path.display());
                    trigger_explorer_refresh = true;
                }
            } else {
                let name = format!(
                    "query_{}.sql",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                );
                let path = queries_dir.join(&name);
                if let Err(e) = std::fs::write(&path, content) {
                    status_msg = format!("Error saving new file: {}", e);
                } else {
                    tabs[active_tab_index].active_file = Some(path.clone());
                    tabs[active_tab_index].is_dirty = false;
                    status_msg = format!("Saved as {}", name);
                    trigger_explorer_refresh = true;
                }
            }
        }

        if export_query {
            if active_bg_query.is_some() {
                status_msg = "Query already running — press Esc to cancel before exporting.".to_string();
            } else {
                let active_tab = &tabs[active_tab_index];
                let candidate_q = active_tab
                    .base_query
                    .as_deref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| active_tab.textarea.lines().join("\n"));
                let q_lower = candidate_q.trim().to_lowercase();
                let can_full = q_lower.starts_with("select")
                    || q_lower.starts_with("with")
                    || q_lower.starts_with("from")
                    || q_lower.starts_with("values")
                    || q_lower.starts_with("--")
                    || q_lower.starts_with("/*");
                if active_tab.query_results.is_empty() && !can_full {
                    status_msg = "No results or SELECT query to export!".to_string();
                } else {
                    export_modal.open(
                        &queries_dir,
                        project_dir,
                        active_tab.query_results.len(),
                        can_full,
                    );
                }
            }
        }

        if execute_query || execute_current_statement || trigger_pagination.is_some() {
            if active_bg_query.is_some() {
                status_msg = "Query already running — press Esc to cancel first.".to_string();
            } else {
                let tab_idx = active_tab_index;
                let (query_override, busy_label) = if execute_current_statement {
                    let cur = tabs[tab_idx].textarea.cursor();
                    match intellisense::statement_span_at_cursor(
                        tabs[tab_idx].textarea.lines(),
                        cur.0,
                        cur.1,
                    ) {
                        Some(sp) => {
                            let lbl = if sp.total > 1 {
                                format!("Running stmt {}/{}", sp.index, sp.total)
                            } else {
                                "Running statement".to_string()
                            };
                            (Some(sp.sql), lbl)
                        }
                        None => (None, "Running statement".to_string()),
                    }
                } else if trigger_pagination.is_some() {
                    (None, "Fetching page".to_string())
                } else {
                    (None, "Running query".to_string())
                };

                match execution::prepare_background_query_request(
                    conn,
                    tab_idx,
                    &mut tabs[tab_idx],
                    &meta,
                    &queries_dir,
                    db_path,
                    is_quack,
                    is_remote_db,
                    quack_disable_ssl,
                    trigger_pagination,
                    query_override.clone(),
                ) {
                    Err(msg) => {
                        status_msg = msg;
                    }
                    Ok(None) => {}
                    Ok(Some(req)) => {
                        let bg_conn_opt =
                            if execution::can_run_query_in_background(conn, &req.query_to_execute) {
                                conn.try_clone().ok()
                            } else {
                                None
                            };

                        if let Some(bg_conn) = bg_conn_opt {
                            let active_tab = &mut tabs[tab_idx];
                            active_tab.query_results.clear();
                            active_tab.column_names.clear();
                            active_tab.horizontal_scroll = 0;
                            active_tab
                                .textarea
                                .set_search_pattern(SQL_KEYWORD_PATTERN)
                                .unwrap_or(());
                            active_tab.textarea.set_search_style(
                                Style::default()
                                    .fg(Color::Cyan)
                                    .add_modifier(Modifier::BOLD),
                            );

                            let interrupt_handle = bg_conn.interrupt_handle();
                            let (tx, rx) = std::sync::mpsc::channel();
                            let handle = std::thread::spawn(move || {
                                let outcome = execution::execute_background_query(bg_conn, req);
                                let _ = tx.send(outcome);
                            });
                            active_bg_query = Some(ActiveBackgroundQuery {
                                tab_index: tab_idx,
                                label: busy_label,
                                started: Instant::now(),
                                confirming_cancel: false,
                                cancelling: false,
                                interrupt_handle,
                                rx,
                                handle: Some(handle),
                            });
                        } else {
                            // Session-scoped query (TEMP table/view, USE, SET, ATTACH, etc.):
                            // run on primary connection while keeping Explorer/Editor/Tabs intact.
                            let active_tab = &mut tabs[tab_idx];
                            let interrupt_handle = conn.interrupt_handle();
                            if let Some(outcome) = run_with_loading_overlay(
                                terminal,
                                last_rendered_buf.clone(),
                                current_results_rect,
                                current_status_rect,
                                &busy_label,
                                Some(interrupt_handle),
                                || {
                                    execution::execute_ide_query_with_override(
                                        conn,
                                        active_tab,
                                        &mut meta,
                                        &queries_dir,
                                        db_path,
                                        is_quack,
                                        is_remote_db,
                                        quack_disable_ssl,
                                        trigger_pagination,
                                        query_override,
                                    )
                                },
                            ) {
                                let sync_is_err = outcome.status_msg.contains("Error")
                                    || outcome.status_msg.contains("⚠️");
                                if !sync_is_err
                                    && active_diagnostic
                                        .as_ref()
                                        .map(|(ti, _)| *ti == tab_idx)
                                        .unwrap_or(false)
                                {
                                    active_diagnostic = None;
                                }
                                status_msg = outcome.status_msg;
                                if outcome.trigger_explorer_refresh {
                                    trigger_explorer_refresh = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        if trigger_explorer_refresh {
            if active_bg_query.is_some() && explorer_mode == ExplorerMode::Database {
                status_msg =
                    "Query running — press Esc to cancel before refreshing database catalog."
                        .to_string();
            } else {
                let prev_selected = explorer_state.selected();
                if explorer_mode == ExplorerMode::Project {
                    let (b, st) = get_git_branch_and_status(project_dir);
                    git_branch = b;
                    git_status = st;
                    explorer_items =
                        rebuild_project_nodes(project_dir, &expanded_project_groups, &git_status);
                } else {
                    column_cache.clear();
                    column_value_cache.clear();
                    let any_modal_open = quack_auth_modal.is_open
                        || in_ide_diff_modal.is_open
                        || attach_modal.is_open
                        || secret_modal.is_open
                        || add_bucket_modal.is_open
                        || export_modal.is_open
                        || profiler_modal.is_open
                        || time_travel_modal.is_open
                        || db_picker_modal.is_open;
                    let overlay_results_rect = if any_modal_open {
                        Rect::default()
                    } else {
                        current_results_rect
                    };
                    let (loaded_meta, built_items) = run_with_loading_overlay(
                        terminal,
                        last_rendered_buf.clone(),
                        overlay_results_rect,
                        current_status_rect,
                        "Refreshing catalog",
                        None,
                        || {
                            let m = load_explorer_metadata_with_options(
                                conn,
                                project_dir,
                                is_quack,
                                false,
                                true,
                            );
                            if !m.queries.is_empty() {
                                expanded_groups.insert("Queries".to_string());
                            }
                            if m.databases.len() > 1 {
                                for db in &m.databases {
                                    if db.is_active {
                                        expanded_groups.insert(format!("db:{}", db.name));
                                        expanded_groups.insert(format!("{}:Tables", db.name));
                                    }
                                }
                            } else {
                                expanded_groups.insert("Tables".to_string());
                            }
                            let items = build_db_explorer_items(
                                &m,
                                &expanded_groups,
                                &expanded_tables,
                                conn,
                                is_quack,
                                &pending_attachments,
                                &failed_attachments,
                                ws_spinner_frame,
                                &mut column_cache,
                                &refreshing_catalogs,
                            );
                            (m, items)
                        },
                    );
                    meta = loaded_meta;
                    explorer_items = built_items;
                }
                if let Some(sel) = prev_selected {
                    explorer_state.select(Some(sel.min(explorer_items.len().saturating_sub(1))));
                } else if !explorer_items.is_empty() {
                    explorer_state.select(Some(0));
                }
            }
        }

        if trigger_expand_all {
            let prev_key = explorer_state
                .selected()
                .and_then(|idx| explorer_items.get(idx))
                .map(|n| n.name.clone());
            if explorer_mode == ExplorerMode::Project {
                expand_all_project_groups(&mut expanded_project_groups);
                explorer_items =
                    rebuild_project_nodes(project_dir, &expanded_project_groups, &git_status);
                status_msg = "Expanded all project folders.".to_string();
            } else {
                let force_multi = !pending_attachments.is_empty() || !failed_attachments.is_empty();
                expand_all_explorer_groups(&meta, force_multi, &mut expanded_groups);
                explorer_items = build_db_explorer_items(
                    &meta,
                    &expanded_groups,
                    &expanded_tables,
                    conn,
                    is_quack,
                    &pending_attachments,
                    &failed_attachments,
                    ws_spinner_frame,
                    &mut column_cache,
                    &refreshing_catalogs,
                );
                status_msg = "Expanded all catalog groups.".to_string();
            }
            if let Some(ref key) = prev_key {
                if let Some(pos) = explorer_items.iter().position(|n| n.name == *key) {
                    explorer_state.select(Some(pos));
                } else if !explorer_items.is_empty() {
                    explorer_state.select(Some(0));
                }
            } else if !explorer_items.is_empty() {
                explorer_state.select(Some(0));
            }
        }

        if trigger_collapse_all {
            if explorer_mode == ExplorerMode::Project {
                collapse_all_project_groups(&mut expanded_project_groups);
                explorer_items =
                    rebuild_project_nodes(project_dir, &expanded_project_groups, &git_status);
                status_msg = "Collapsed all project folders.".to_string();
            } else {
                collapse_all_explorer_nodes(&mut expanded_groups, &mut expanded_tables);
                explorer_items = build_db_explorer_items(
                    &meta,
                    &expanded_groups,
                    &expanded_tables,
                    conn,
                    is_quack,
                    &pending_attachments,
                    &failed_attachments,
                    ws_spinner_frame,
                    &mut column_cache,
                    &refreshing_catalogs,
                );
                status_msg = "Collapsed all catalogs and tables.".to_string();
            }
            explorer_horizontal_scroll = 0;
            if !explorer_items.is_empty() {
                explorer_state.select(Some(0));
            } else {
                explorer_state.select(None);
            }
        }

        if trigger_explorer_action {
            if active_bg_query.is_some() && explorer_mode == ExplorerMode::Database {
                status_msg =
                    "Query running — press Esc to cancel before running catalog actions."
                        .to_string();
            } else if let Some(selected) = explorer_state.selected() {
                if selected < explorer_items.len() {
                    let item_type = explorer_items[selected].node_type.clone();
                    let item_name = explorer_items[selected].name.clone();

                    match item_type {
                        NodeType::Database { .. } => {
                            let clean_db_name =
                                if let Some(stripped) = item_name.strip_prefix("db:") {
                                    stripped.to_string()
                                } else {
                                    item_name.clone()
                                };
                            tabs[active_tab_index].target_database = clean_db_name.clone();
                            user_selected_db = true;
                            let _ = conn.execute(
                                &format!("USE \"{}\";", clean_db_name.replace('"', "\"\"")),
                                [],
                            );
                            meta.active_database = clean_db_name.clone();
                            for db in &mut meta.databases {
                                db.is_active = db.name == clean_db_name;
                            }
                            status_msg = format!(
                                "Target database switched to '{}' for active tab.",
                                clean_db_name
                            );

                            if expanded_groups.contains(&item_name) {
                                expanded_groups.remove(&item_name);
                            } else {
                                expanded_groups.insert(item_name);
                            }
                            explorer_items = build_db_explorer_items(
                                &meta,
                                &expanded_groups,
                                &expanded_tables,
                                conn,
                                is_quack,
                                &pending_attachments,
                                &failed_attachments,
                                ws_spinner_frame,
                                &mut column_cache,
                                &refreshing_catalogs,
                            );
                            explorer_state
                                .select(Some(selected.min(explorer_items.len().saturating_sub(1))));
                        }
                        NodeType::Group => {
                            if explorer_mode == ExplorerMode::Project {
                                if item_name.ends_with(":empty") {
                                    new_asset_modal.open_for_group_name(&item_name);
                                } else {
                                    if expanded_project_groups.contains(&item_name) {
                                        expanded_project_groups.remove(&item_name);
                                    } else {
                                        expanded_project_groups.insert(item_name);
                                    }
                                    explorer_items = rebuild_project_nodes(
                                        project_dir,
                                        &expanded_project_groups,
                                        &git_status,
                                    );
                                    explorer_state.select(Some(
                                        selected.min(explorer_items.len().saturating_sub(1)),
                                    ));
                                }
                            } else if item_name.contains(":error:") {
                                if let Some((_, err_text)) = item_name.split_once(":error:") {
                                    status_msg = format!("⚠️ Cloud Bucket Error: {}", err_text);
                                }
                            } else if item_name.ends_with(":empty") {
                                status_msg =
                                    "Bucket or directory is empty (0 matching objects found)."
                                        .to_string();
                            } else if item_name.ends_with(":loading") {
                                status_msg = "⏳ Loading DuckLake snapshots in background...".to_string();
                            } else {
                                let expanding = !expanded_groups.contains(&item_name);
                                if expanding {
                                    expanded_groups.insert(item_name.clone());
                                    // On-demand lazy snapshot load when expanding a DuckLake Snapshots folder
                                    if item_name == "Snapshots" || item_name.ends_with(":Snapshots") {
                                        let snap_db = item_name
                                            .strip_suffix(":Snapshots")
                                            .unwrap_or(&meta.active_database)
                                            .to_string();
                                        let needs_load = meta
                                            .databases
                                            .iter()
                                            .find(|d| d.name.eq_ignore_ascii_case(&snap_db))
                                            .map(|d| !d.snapshots_loaded)
                                            .unwrap_or(false);
                                        if needs_load {
                                            if ws_attach_worker.is_none() {
                                                if let Ok(w) = execution::WorkspaceAttachWorker::spawn(
                                                    conn,
                                                    project_dir.clone(),
                                                    env_profile.map(String::from),
                                                    is_quack,
                                                ) {
                                                    ws_attach_worker = Some(w);
                                                }
                                            }
                                            if let Some(worker) = ws_attach_worker.as_ref() {
                                                if worker.send(execution::WorkspaceAttachCmd::LoadSnapshots {
                                                    alias: snap_db.clone(),
                                                }) {
                                                    ws_snapshots_in_flight =
                                                        ws_snapshots_in_flight.saturating_add(1);
                                                    status_msg = format!(
                                                        "⏳ Loading DuckLake snapshots for '{}'...",
                                                        snap_db
                                                    );
                                                }
                                            } else {
                                                ensure_ducklake_snapshots_loaded(
                                                    &mut meta,
                                                    &snap_db,
                                                    conn,
                                                    is_quack,
                                                );
                                            }
                                        }
                                    }
                                } else {
                                    expanded_groups.remove(&item_name);
                                }
                                explorer_items = build_db_explorer_items(
                                    &meta,
                                    &expanded_groups,
                                    &expanded_tables,
                                    conn,
                                    is_quack,
                                    &pending_attachments,
                                    &failed_attachments,
                                    ws_spinner_frame,
                                    &mut column_cache,
                                    &refreshing_catalogs,
                                );
                                explorer_state.select(Some(
                                    selected.min(explorer_items.len().saturating_sub(1)),
                                ));
                            }
                        }
                        NodeType::Table {
                            database,
                            schema,
                            is_temporary: _,
                        }
                        | NodeType::View {
                            database,
                            schema,
                            is_temporary: _,
                        } => {
                            let key = match (&database, &schema) {
                                (Some(db), Some(sch)) if meta.databases.len() > 1 => {
                                    format!("{}.{}.{}", db, sch, item_name)
                                }
                                _ => item_name.clone(),
                            };
                            if expanded_tables.contains(&key)
                                || expanded_tables.contains(&item_name)
                            {
                                expanded_tables.remove(&key);
                                expanded_tables.remove(&item_name);
                            } else {
                                expanded_tables.insert(key);
                            }
                            explorer_items = build_db_explorer_items(
                                &meta,
                                &expanded_groups,
                                &expanded_tables,
                                conn,
                                is_quack,
                                &pending_attachments,
                                &failed_attachments,
                                ws_spinner_frame,
                                &mut column_cache,
                                &refreshing_catalogs,
                            );
                            explorer_state
                                .select(Some(selected.min(explorer_items.len().saturating_sub(1))));
                        }
                        NodeType::Query => {
                            let path = queries_dir.join(&item_name);
                            if open_or_focus_file_in_tabs(&mut tabs, &mut active_tab_index, path) {
                                focus = FocusPane::Editor;
                                status_msg = format!("Loaded {}", item_name);
                            }
                        }
                        NodeType::ProjectFile { path, .. } => {
                            let fname = path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string();
                            if open_or_focus_file_in_tabs(&mut tabs, &mut active_tab_index, path) {
                                focus = FocusPane::Editor;
                                status_msg = format!("Loaded {}", fname);
                            }
                        }
                        NodeType::Column { .. } => {}
                        NodeType::Macro => {}
                        NodeType::Trigger { .. } => {}
                        NodeType::Snapshot {
                            database,
                            snapshot_id,
                            ..
                        } => {
                            let safe_db = database.replace('\'', "''");
                            let query = format!(
                                "SELECT * FROM ducklake_snapshots('{}') WHERE snapshot_id = {};",
                                safe_db, snapshot_id
                            );
                            open_query_in_tabs(
                                &mut tabs,
                                &mut active_tab_index,
                                query,
                                Some(database.clone()),
                            );
                            focus = FocusPane::Editor;
                            status_msg = format!(
                                "Inspecting DuckLake '{}' snapshot v{} (press Ctrl+E/F5 to run, or 't' in Explorer for Time-Travel)",
                                database, snapshot_id
                            );
                        }
                        NodeType::AddSecretAction => {
                            secret_modal.reset();
                        }
                        NodeType::AddBucketAction => {
                            add_bucket_modal.reset();
                        }
                        NodeType::QuackRbacAction => {
                            let tab_cat = tabs
                                .get(active_tab_index)
                                .map(|t| t.target_database.as_str())
                                .filter(|c| !c.is_empty() && *c != "memory");
                            quack_auth_modal.open_with_env(conn, project_dir, tab_cat, env_profile);
                        }
                        NodeType::PendingAttachment { alias, state, .. } => match state {
                            PendingAttachState::Lazy => {
                                if let Some(entry) = pending_attachments
                                    .iter()
                                    .find(|p| p.entry.alias.eq_ignore_ascii_case(&alias))
                                    .map(|p| p.entry.clone())
                                {
                                    status_msg = enqueue_single_workspace_attach(
                                        entry,
                                        false,
                                        &mut ws_attach_worker,
                                        &mut ws_attach_in_flight,
                                        &mut pending_attachments,
                                        &mut failed_attachments,
                                        conn,
                                        project_dir,
                                        env_profile,
                                        is_quack,
                                    );
                                    explorer_items = build_db_explorer_items(
                                        &meta,
                                        &expanded_groups,
                                        &expanded_tables,
                                        conn,
                                        is_quack,
                                        &pending_attachments,
                                        &failed_attachments,
                                        ws_spinner_frame,
                                        &mut column_cache,
                                        &refreshing_catalogs,
                                    );
                                    explorer_state.select(Some(
                                        selected.min(explorer_items.len().saturating_sub(1)),
                                    ));
                                }
                            }
                            PendingAttachState::Connecting => {
                                status_msg = format!(
                                    "⏳ '{}' is currently connecting in the background...",
                                    alias
                                );
                            }
                            PendingAttachState::Waiting => {
                                status_msg = format!(
                                    "⏳ '{}' is queued and will connect shortly...",
                                    alias
                                );
                            }
                        },
                        NodeType::FailedAttachment { alias, .. } => {
                            if let Some(entry) = failed_attachments
                                .iter()
                                .find(|f| f.alias.eq_ignore_ascii_case(&alias))
                                .map(|f| f.entry.clone())
                            {
                                status_msg = enqueue_single_workspace_attach(
                                    entry,
                                    true,
                                    &mut ws_attach_worker,
                                    &mut ws_attach_in_flight,
                                    &mut pending_attachments,
                                    &mut failed_attachments,
                                    conn,
                                    project_dir,
                                    env_profile,
                                    is_quack,
                                );
                                explorer_items = build_db_explorer_items(
                                    &meta,
                                    &expanded_groups,
                                    &expanded_tables,
                                    conn,
                                    is_quack,
                                    &pending_attachments,
                                    &failed_attachments,
                                    ws_spinner_frame,
                                    &mut column_cache,
                                    &refreshing_catalogs,
                                );
                                explorer_state.select(Some(
                                    selected.min(explorer_items.len().saturating_sub(1)),
                                ));
                            }
                        }
                        NodeType::CloudSecret { name, .. } => {
                            let query = format!(
                                "SELECT * FROM duckdb_secrets() WHERE name = {};",
                                crate::sql_utils::quote_literal(&name)
                            );
                            open_query_in_tabs(&mut tabs, &mut active_tab_index, query, None);
                            focus = FocusPane::Editor;
                            status_msg = format!("Inspecting secret '{}'", name);
                        }
                        NodeType::CloudBucket { bucket } => {
                            let key = format!("bucket:{}", bucket);
                            if expanded_groups.contains(&key) {
                                expanded_groups.remove(&key);
                            } else {
                                expanded_groups.insert(key);
                            }
                            explorer_items = build_db_explorer_items(
                                &meta,
                                &expanded_groups,
                                &expanded_tables,
                                conn,
                                is_quack,
                                &pending_attachments,
                                &failed_attachments,
                                ws_spinner_frame,
                                &mut column_cache,
                                &refreshing_catalogs,
                            );
                            explorer_state
                                .select(Some(selected.min(explorer_items.len().saturating_sub(1))));
                        }
                        NodeType::CloudFile { path, is_dir } => {
                            if is_dir {
                                let key = format!("bucket_dir:{}", path);
                                if expanded_groups.contains(&key) {
                                    expanded_groups.remove(&key);
                                } else {
                                    expanded_groups.insert(key);
                                }
                                explorer_items = build_db_explorer_items(
                                    &meta,
                                    &expanded_groups,
                                    &expanded_tables,
                                    conn,
                                    is_quack,
                                    &pending_attachments,
                                    &failed_attachments,
                                    ws_spinner_frame,
                                    &mut column_cache,
                                    &refreshing_catalogs,
                                );
                                explorer_state.select(Some(
                                    selected.min(explorer_items.len().saturating_sub(1)),
                                ));
                            } else {
                                let query = execution::build_cloud_file_select_sql(&path);
                                let fname = path.split('/').last().unwrap_or(&path).to_string();
                                open_query_in_tabs(&mut tabs, &mut active_tab_index, query, None);
                                focus = FocusPane::Editor;
                                status_msg = format!("Queried cloud file '{}'", fname);
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(worker) = ws_attach_worker.take() {
        worker.shutdown();
    }

    Ok(())
}
#[cfg(test)]
mod tests;
