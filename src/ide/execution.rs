use duckdb::Connection;
use ratatui::style::{Color, Modifier, Style};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::catalog::{refresh_attached_catalog, ExplorerMetadata};
use crate::ide::editor::{
    build_paginated_sql, format_duckdb_value, handle_sql_error_position, EditorTab,
};
use crate::query::{
    diagnose_remote_credential_error, extract_autoload_extension_name, is_remote_directive_query,
    is_unadorned_secret_or_setting, should_auto_route_to_quack, wrap_remote_query_for_catalog,
    SQL_KEYWORD_PATTERN,
};
use crate::sql_utils::{
    quote_ident, quote_literal, redact_connection_credentials, should_redact_sql_history,
};

/// Result returned by `execute_ide_query`, decoupling headless SQL execution from the Ratatui loop.
pub(crate) struct IdeQueryOutcome {
    pub(crate) status_msg: String,
    pub(crate) trigger_explorer_refresh: bool,
}

/// Owned, `Send` snapshot of everything a background worker thread needs to execute a SQL query
/// on a cloned DuckDB connection (`conn.try_clone()`) while the TUI stays interactive.
pub(crate) struct BackgroundQueryRequest {
    pub(crate) tab_index: usize,
    pub(crate) query_to_execute: String,
    pub(crate) target_database: String,
    pub(crate) active_tab_is_quack: bool,
    pub(crate) remote_quack_alias: Option<String>,
    pub(crate) pagination_limit: usize,
    pub(crate) pagination_offset: usize,
    pub(crate) queries_dir: PathBuf,
    pub(crate) db_path: String,
    pub(crate) is_quack: bool,
    pub(crate) is_remote_db: bool,
    pub(crate) quack_disable_ssl: bool,
}

/// Result sent back from the background query thread to the main TUI event loop.
pub(crate) struct BackgroundQueryOutcome {
    pub(crate) tab_index: usize,
    pub(crate) column_names: Vec<String>,
    pub(crate) query_results: Vec<Vec<String>>,
    pub(crate) is_paginated: bool,
    pub(crate) status_msg: String,
    pub(crate) error_for_highlight: Option<String>,
    pub(crate) trigger_explorer_refresh: bool,
    pub(crate) preserve_results: bool,
}

/// Returns `true` when `query` can safely run on a cloned DuckDB connection (`conn.try_clone()`)
/// on a background thread. Session-scoped operations (TEMP tables/views, `USE`, `SET`/`RESET`,
/// `ATTACH`/`DETACH`, `INSTALL`/`LOAD`) or queries run while session TEMP objects exist stay on
/// the primary connection so session state stays 100% consistent.
pub(crate) fn can_run_query_in_background(conn: &Connection, query: &str) -> bool {
    let lower = strip_leading_sql_comments_lower(query);
    if lower.is_empty() {
        return false;
    }
    if lower.starts_with("use ")
        || lower.starts_with("set ")
        || lower.starts_with("reset ")
        || lower.starts_with("attach ")
        || lower.starts_with("detach ")
        || lower.starts_with("install ")
        || lower.starts_with("load ")
        || lower.contains("temp table")
        || lower.contains("temporary table")
        || lower.contains("temp view")
        || lower.contains("temporary view")
    {
        return false;
    }
    let has_temp_tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM duckdb_tables() WHERE temporary = true AND internal = false AND database_name = 'temp';",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_temp_tables > 0 {
        return false;
    }
    let has_temp_views: i64 = conn
        .query_row(
            "SELECT count(*) FROM duckdb_views() WHERE temporary = true AND internal = false AND database_name = 'temp';",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    has_temp_views == 0
}

/// Builds a `BackgroundQueryRequest` from the active tab (extracting selection/pagination offset
/// and routing metadata on the main thread before spawning the worker).
/// Returns `Ok(None)` when pagination was triggered with no base query, or `Err(msg)` if empty.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_background_query_request(
    conn: &Connection,
    tab_index: usize,
    active_tab: &mut EditorTab,
    meta: &ExplorerMetadata,
    queries_dir: &Path,
    db_path: &str,
    is_quack: bool,
    is_remote_db: bool,
    quack_disable_ssl: bool,
    trigger_pagination: Option<i32>,
    query_override: Option<String>,
) -> std::result::Result<Option<BackgroundQueryRequest>, String> {
    let query_to_execute = if let Some(q) = query_override {
        active_tab.pagination_offset = 0;
        active_tab.base_query = Some(q.clone());
        q
    } else {
        extract_query_for_execution(active_tab, trigger_pagination)
    };
    if query_to_execute.trim().is_empty() {
        return if trigger_pagination.is_none() {
            Err("Error: Query is empty".to_string())
        } else {
            Ok(None)
        };
    }

    let active_tab_is_quack = meta
        .databases
        .iter()
        .find(|d| d.name == active_tab.target_database)
        .map(|d| {
            d.db_type.eq_ignore_ascii_case("quack")
                || (!d.db_type.eq_ignore_ascii_case("ducklake")
                    && d.path
                        .as_deref()
                        .map(|p| p.starts_with("quack:"))
                        .unwrap_or(false))
        })
        .unwrap_or(false)
        || (is_quack && active_tab.target_database == "target_db");

    let remote_quack_alias = if active_tab_is_quack {
        Some(active_tab.target_database.clone())
    } else {
        let mut exec_ref: &Connection = conn;
        crate::diff::find_any_quack_alias(&mut exec_ref, Some(&active_tab.target_database))
    };

    Ok(Some(BackgroundQueryRequest {
        tab_index,
        query_to_execute,
        target_database: active_tab.target_database.clone(),
        active_tab_is_quack,
        remote_quack_alias,
        pagination_limit: active_tab.pagination_limit,
        pagination_offset: active_tab.pagination_offset,
        queries_dir: queries_dir.to_path_buf(),
        db_path: db_path.to_string(),
        is_quack,
        is_remote_db,
        quack_disable_ssl,
    }))
}

/// Runs a `BackgroundQueryRequest` on an owned cloned `Connection` (intended for a worker thread).
pub(crate) fn execute_background_query(
    bg_conn: Connection,
    req: BackgroundQueryRequest,
) -> BackgroundQueryOutcome {
    if !req.target_database.is_empty() && !(req.is_quack && req.target_database == "target_db") {
        let _ = bg_conn.execute(&format!("USE {};", quote_ident(&req.target_database)), []);
    }
    if req.is_quack {
        let _ = bg_conn.execute("SET search_path = 'target_db.main,main';", []);
    }

    let is_explicit_remote = is_remote_directive_query(&req.query_to_execute);
    let should_route_via_quack = is_explicit_remote
        || (req.active_tab_is_quack && should_auto_route_to_quack(&req.query_to_execute));

    let (exec_query, is_paginatable, is_mutation) = if should_route_via_quack {
        let alias = req.remote_quack_alias.as_deref().unwrap_or("target_db");
        let (eq, is_pag) = wrap_remote_query_for_catalog(&req.query_to_execute, alias);
        (eq, is_pag, false)
    } else {
        let clean_lower = strip_leading_sql_comments_lower(&req.query_to_execute);
        let is_pag = clean_lower.starts_with("select")
            || clean_lower.starts_with("with")
            || clean_lower.starts_with("values")
            || clean_lower.starts_with("from");
        let is_mut = clean_lower.starts_with("insert")
            || clean_lower.starts_with("update")
            || clean_lower.starts_with("delete")
            || clean_lower.starts_with("create")
            || clean_lower.starts_with("drop")
            || clean_lower.starts_with("alter")
            || clean_lower.starts_with("truncate")
            || clean_lower.starts_with("attach")
            || clean_lower.starts_with("detach")
            || clean_lower.starts_with("use")
            || clean_lower.starts_with("set")
            || clean_lower.starts_with("reset")
            || clean_lower.starts_with("copy")
            || clean_lower.starts_with("checkpoint")
            || clean_lower.starts_with("vacuum")
            || clean_lower.starts_with("install")
            || clean_lower.starts_with("load");
        (req.query_to_execute.clone(), is_pag, is_mut)
    };

    let mut column_names = Vec::new();
    let mut query_results = Vec::new();
    let is_paginated;
    let mut trigger_explorer_refresh = false;
    let mut error_for_highlight = None;
    let status_msg: String;

    if is_mutation {
        is_paginated = false;
        let start_time = Instant::now();
        let mut exec_batch_res = bg_conn.execute_batch(&exec_query);
        if let Err(ref e) = exec_batch_res {
            let err_str = e.to_string();
            if let Some(ext) = extract_autoload_extension_name(&err_str) {
                if crate::engine::ensure_extension_loaded(&bg_conn, &ext).is_ok() {
                    exec_batch_res = bg_conn.execute_batch(&exec_query);
                }
            }
        }
        match exec_batch_res {
            Ok(()) => {
                let elapsed = start_time.elapsed();
                trigger_explorer_refresh = true;
                status_msg = format!("Statement executed successfully in {:.2?}.", elapsed);
                append_redacted_sql_history(&req.queries_dir, &req.query_to_execute, elapsed);
            }
            Err(e) => {
                let err_str = redact_connection_credentials(&e.to_string());
                if err_str.contains("INTERRUPT Error") || err_str.contains("Interrupted!") {
                    status_msg = "Query cancelled by user.".to_string();
                } else {
                    error_for_highlight = Some(err_str.clone());
                    let diag = diagnose_remote_credential_error(&err_str, req.is_remote_db);
                    status_msg = format!("Execution Error: {}{}", err_str, diag);
                }
            }
        }
    } else {
        let final_query = if is_paginatable {
            let (q, paginated) =
                build_paginated_sql(&exec_query, req.pagination_limit, req.pagination_offset);
            is_paginated = paginated;
            q
        } else {
            is_paginated = false;
            exec_query.clone()
        };

        let mut prep_res = bg_conn.prepare(&final_query);
        if let Err(ref e) = prep_res {
            let err_str = e.to_string();
            if let Some(ext) = extract_autoload_extension_name(&err_str) {
                if crate::engine::ensure_extension_loaded(&bg_conn, &ext).is_ok() {
                    prep_res = bg_conn.prepare(&final_query);
                }
            }
        }

        match prep_res {
            Ok(mut stmt) => {
                let start_time = Instant::now();
                match stmt.query([]) {
                    Ok(mut rows) => match collect_rows_vec(&mut rows) {
                        Ok((cols, vals)) => {
                            let count = vals.len();
                            column_names = cols;
                            query_results = vals;
                            let elapsed = start_time.elapsed();
                            if is_explicit_remote {
                                if is_catalog_mutation_query(&req.query_to_execute)
                                    || is_unadorned_secret_or_setting(&req.query_to_execute)
                                {
                                    refresh_attached_catalog(
                                        &bg_conn,
                                        &req.db_path,
                                        req.quack_disable_ssl,
                                    );
                                    trigger_explorer_refresh = true;
                                }
                                status_msg = if count > 0 {
                                    format!(
                                        "Remote statement executed successfully. Returned {} rows in {:.2?}.",
                                        count, elapsed
                                    )
                                } else {
                                    format!(
                                        "Remote statement executed successfully in {:.2?}.",
                                        elapsed
                                    )
                                };
                            } else {
                                if is_catalog_mutation_query(&req.query_to_execute) {
                                    trigger_explorer_refresh = true;
                                }
                                status_msg = format!(
                                    "Query executed successfully. Returned {} rows in {:.2?}.",
                                    count, elapsed
                                );
                            }
                            append_redacted_sql_history(
                                &req.queries_dir,
                                &req.query_to_execute,
                                elapsed,
                            );
                        }
                        Err(e) => {
                            let err_str = redact_connection_credentials(&e.to_string());
                            if err_str.contains("INTERRUPT Error")
                                || err_str.contains("Interrupted!")
                            {
                                status_msg = "Query cancelled by user.".to_string();
                            } else {
                                error_for_highlight = Some(err_str.clone());
                                let diag =
                                    diagnose_remote_credential_error(&err_str, req.is_remote_db);
                                status_msg = format!("Execution Error: {}{}", err_str, diag);
                            }
                        }
                    },
                    Err(e) => {
                        let err_str = redact_connection_credentials(&e.to_string());
                        if err_str.contains("INTERRUPT Error") || err_str.contains("Interrupted!") {
                            status_msg = "Query cancelled by user.".to_string();
                        } else {
                            error_for_highlight = Some(err_str.clone());
                            let diag = diagnose_remote_credential_error(&err_str, req.is_remote_db);
                            status_msg = format!("Execution Error: {}{}", err_str, diag);
                        }
                    }
                }
            }
            Err(e) => {
                let mut executed_remote_fallback = false;
                let mut fallback_status = String::new();
                let local_err_str = e.to_string();
                let is_interrupted = local_err_str.contains("INTERRUPT Error")
                    || local_err_str.contains("Interrupted!");
                let is_syntax_error = local_err_str.contains("syntax error at or near");

                if req.is_quack && !is_explicit_remote && !is_interrupted && !is_syntax_error {
                    let clean_query = req
                        .query_to_execute
                        .trim()
                        .strip_suffix(';')
                        .unwrap_or(req.query_to_execute.trim());
                    let remote_sql = if is_paginatable {
                        let inner = format!(
                            "SELECT * FROM target_db.query({})",
                            quote_literal(clean_query)
                        );
                        if is_paginated && req.pagination_limit > 0 {
                            format!(
                                "{} LIMIT {} OFFSET {}",
                                inner, req.pagination_limit, req.pagination_offset
                            )
                        } else {
                            format!("{};", inner)
                        }
                    } else {
                        format!("FROM target_db.query({});", quote_literal(clean_query))
                    };

                    match bg_conn.prepare(&remote_sql) {
                        Ok(mut remote_stmt) => {
                            let start_time = Instant::now();
                            match remote_stmt.query([]) {
                                Ok(mut rows) => match collect_rows_vec(&mut rows) {
                                    Ok((cols, vals)) => {
                                        let count = vals.len();
                                        column_names = cols;
                                        query_results = vals;
                                        let elapsed = start_time.elapsed();
                                        if is_catalog_mutation_query(&req.query_to_execute) {
                                            refresh_attached_catalog(
                                                &bg_conn,
                                                &req.db_path,
                                                req.quack_disable_ssl,
                                            );
                                            trigger_explorer_refresh = true;
                                        }
                                        fallback_status = if count > 0 {
                                            format!(
                                                "Remote statement executed successfully. Returned {} rows in {:.2?}.",
                                                count, elapsed
                                            )
                                        } else {
                                            format!(
                                                "Remote statement executed successfully in {:.2?}.",
                                                elapsed
                                            )
                                        };
                                        append_redacted_sql_history(
                                            &req.queries_dir,
                                            &req.query_to_execute,
                                            elapsed,
                                        );
                                        executed_remote_fallback = true;
                                    }
                                    Err(re) => {
                                        let err_str =
                                            redact_connection_credentials(&re.to_string());
                                        if err_str.contains("INTERRUPT Error")
                                            || err_str.contains("Interrupted!")
                                        {
                                            fallback_status =
                                                "Query cancelled by user.".to_string();
                                        } else {
                                            let diag = diagnose_remote_credential_error(
                                                &err_str,
                                                req.is_remote_db,
                                            );
                                            fallback_status =
                                                format!("Execution Error: {}{}", err_str, diag);
                                        }
                                        executed_remote_fallback = true;
                                    }
                                },
                                Err(re) => {
                                    let err_str = redact_connection_credentials(&re.to_string());
                                    if err_str.contains("INTERRUPT Error")
                                        || err_str.contains("Interrupted!")
                                    {
                                        fallback_status = "Query cancelled by user.".to_string();
                                    } else {
                                        let diag = diagnose_remote_credential_error(
                                            &err_str,
                                            req.is_remote_db,
                                        );
                                        fallback_status =
                                            format!("Execution Error: {}{}", err_str, diag);
                                    }
                                    executed_remote_fallback = true;
                                }
                            }
                        }
                        Err(prep_err) => {
                            let err_str = redact_connection_credentials(&prep_err.to_string());
                            let diag = diagnose_remote_credential_error(&err_str, req.is_remote_db);
                            fallback_status = format!("Prepare Error: {}{}", err_str, diag);
                            executed_remote_fallback = true;
                        }
                    }
                }

                status_msg = if executed_remote_fallback {
                    fallback_status
                } else if is_interrupted {
                    "Query cancelled by user.".to_string()
                } else {
                    let err_str = redact_connection_credentials(&local_err_str);
                    error_for_highlight = Some(err_str.clone());
                    let diag = diagnose_remote_credential_error(&err_str, req.is_remote_db);
                    format!("Prepare Error: {}{}", err_str, diag)
                };
            }
        }
    }

    BackgroundQueryOutcome {
        tab_index: req.tab_index,
        column_names,
        query_results,
        is_paginated,
        status_msg,
        error_for_highlight,
        trigger_explorer_refresh,
        preserve_results: false,
    }
}

/// Runs a full-dataset client-side `COPY (<query>) TO '<path>' (...)` export on an owned cloned
/// `Connection` (background worker thread) without touching the tab's displayed Results grid.
pub(crate) fn execute_background_copy_export(
    bg_conn: Connection,
    tab_index: usize,
    target_database: String,
    is_quack: bool,
    copy_sql: String,
    out_path: PathBuf,
    format_label: &'static str,
    should_refresh_explorer: bool,
) -> BackgroundQueryOutcome {
    if !target_database.is_empty() && !(is_quack && target_database == "target_db") {
        let _ = bg_conn.execute(&format!("USE {};", quote_ident(&target_database)), []);
    }
    if is_quack {
        let _ = bg_conn.execute("SET search_path = 'target_db.main,main';", []);
    }
    if format_label.eq_ignore_ascii_case("Parquet") {
        let _ = crate::engine::ensure_extension_loaded(&bg_conn, "parquet");
    } else if format_label.eq_ignore_ascii_case("JSON")
        || format_label.eq_ignore_ascii_case("NDJSON")
    {
        let _ = crate::engine::ensure_extension_loaded(&bg_conn, "json");
    }

    let start_time = Instant::now();
    let res = bg_conn.execute_batch(&copy_sql);
    let (status_msg, trigger_explorer_refresh) = match res {
        Ok(()) => {
            let elapsed = start_time.elapsed();
            let size_note = std::fs::metadata(&out_path)
                .map(|m| {
                    let b = m.len();
                    if b >= 1_048_576 {
                        format!(" ({:.1} MiB)", b as f64 / 1_048_576.0)
                    } else if b >= 1024 {
                        format!(" ({:.1} KiB)", b as f64 / 1024.0)
                    } else {
                        format!(" ({} B)", b)
                    }
                })
                .unwrap_or_default();
            (
                format!(
                    "Exported full query ({}) to {}{} in {:.2?}.",
                    format_label,
                    out_path.display(),
                    size_note,
                    elapsed
                ),
                should_refresh_explorer,
            )
        }
        Err(e) => {
            let err_str = redact_connection_credentials(&e.to_string());
            if err_str.contains("INTERRUPT Error") || err_str.contains("Interrupted!") {
                let _ = std::fs::remove_file(&out_path);
                ("Export cancelled by user.".to_string(), false)
            } else {
                (format!("Export Error: {}", err_str), false)
            }
        }
    };

    BackgroundQueryOutcome {
        tab_index,
        column_names: Vec::new(),
        query_results: Vec::new(),
        is_paginated: false,
        status_msg,
        error_for_highlight: None,
        trigger_explorer_refresh,
        preserve_results: true,
    }
}

/// Builds a safely-escaped `SELECT * FROM read_<fmt>('...');` query for a cloud object path (H1).
pub fn build_cloud_file_select_sql(path: &str) -> String {
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    let read_fn = match ext.as_str() {
        "parquet" => "read_parquet",
        "csv" => "read_csv",
        "json" | "jsonl" | "ndjson" => "read_json",
        _ => "read_parquet",
    };
    format!("SELECT * FROM {}({});", read_fn, quote_literal(path))
}

/// Single, unified `.history.sql` writer for ALL IDE query execution paths (DDL, SELECT, remote fallback).
/// Always redacts inline secrets/credentials and enforces `0600` file permissions on Unix (H3).
pub fn append_redacted_sql_history(queries_dir: &Path, query: &str, elapsed: Duration) {
    let history_path = queries_dir.join(".history.sql");
    let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let sanitized_query = if should_redact_sql_history(query) {
        redact_connection_credentials(query.trim())
    } else {
        query.trim().to_string()
    };
    let history_entry = format!(
        "-- Executed at {} (Took {:.2?})\n{};\n\n",
        timestamp, elapsed, sanitized_query
    );

    use std::io::Write;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&history_path)
        {
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            let _ = f.write_all(history_entry.as_bytes());
        }
    }
    #[cfg(not(unix))]
    {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&history_path)
        {
            let _ = f.write_all(history_entry.as_bytes());
        }
    }
}

/// Extracts the active query string from `active_tab` (handling pagination offsets and text selections).
fn extract_query_for_execution(
    active_tab: &mut EditorTab,
    trigger_pagination: Option<i32>,
) -> String {
    if let Some(dir) = trigger_pagination {
        if let Some(bq) = &active_tab.base_query {
            if dir == 0 {
                active_tab.pagination_offset = 0;
            } else {
                let new_offset = (active_tab.pagination_offset as i64
                    + (dir as i64 * active_tab.pagination_limit as i64))
                    .max(0) as usize;
                active_tab.pagination_offset = new_offset;
            }
            bq.clone()
        } else {
            String::new()
        }
    } else {
        let mut query = if let Some(((start_row, start_col), (end_row, end_col))) =
            active_tab.textarea.selection_range()
        {
            let lines = active_tab.textarea.lines();
            let mut selected_text = Vec::new();
            for row in start_row..=end_row {
                if row >= lines.len() {
                    continue;
                }
                let chars: Vec<char> = lines[row].chars().collect();
                let s = if row == start_row { start_col } else { 0 };
                let e = if row == end_row { end_col } else { chars.len() };
                let s = s.min(chars.len());
                let e = e.min(chars.len());
                if s <= e {
                    selected_text.push(chars[s..e].iter().collect::<String>());
                }
            }
            selected_text.join("\n")
        } else {
            active_tab.textarea.lines().join("\n")
        };
        if query.is_empty() {
            query = active_tab.textarea.lines().join("\n");
        }
        active_tab.pagination_offset = 0;
        active_tab.base_query = Some(query.clone());
        query
    }
}

fn strip_leading_sql_comments_lower(query: &str) -> String {
    let mut clean_lower = query.trim().to_lowercase();
    loop {
        if clean_lower.starts_with("--") {
            if let Some(idx) = clean_lower.find('\n') {
                clean_lower = clean_lower[idx..].trim_start().to_string();
            } else {
                clean_lower = String::new();
            }
        } else if clean_lower.starts_with("/*") {
            if let Some(idx) = clean_lower.find("*/") {
                clean_lower = clean_lower[idx + 2..].trim_start().to_string();
            } else {
                clean_lower = String::new();
            }
        } else {
            break;
        }
    }
    clean_lower
}

fn is_catalog_mutation_query(query: &str) -> bool {
    let lower = query.to_lowercase();
    lower.contains("attach ")
        || lower.contains("detach ")
        || lower.contains("create ")
        || lower.contains("drop ")
        || lower.contains("alter ")
        || lower.contains("use ")
}

/// Headless SQL query runner for the Terminal IDE (`IdeQueryRunner` seam).
/// Handles per-tab database switching, pagination, Quack remote routing & fallback,
/// extension autoload retries, redacted error diagnostics, and `0600` redacted `.history.sql`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_ide_query(
    conn: &Connection,
    active_tab: &mut EditorTab,
    meta: &mut ExplorerMetadata,
    queries_dir: &Path,
    db_path: &str,
    is_quack: bool,
    is_remote_db: bool,
    quack_disable_ssl: bool,
    trigger_pagination: Option<i32>,
) -> Option<IdeQueryOutcome> {
    execute_ide_query_with_override(
        conn,
        active_tab,
        meta,
        queries_dir,
        db_path,
        is_quack,
        is_remote_db,
        quack_disable_ssl,
        trigger_pagination,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_ide_query_with_override(
    conn: &Connection,
    active_tab: &mut EditorTab,
    meta: &mut ExplorerMetadata,
    queries_dir: &Path,
    db_path: &str,
    is_quack: bool,
    is_remote_db: bool,
    quack_disable_ssl: bool,
    trigger_pagination: Option<i32>,
    query_override: Option<String>,
) -> Option<IdeQueryOutcome> {
    if !active_tab.target_database.is_empty() {
        let _ = conn.execute(
            &format!("USE {};", quote_ident(&active_tab.target_database)),
            [],
        );
        meta.active_database = active_tab.target_database.clone();
        for db in &mut meta.databases {
            db.is_active = db.name == active_tab.target_database;
        }
    }

    let query_to_execute = if let Some(q) = query_override {
        active_tab.pagination_offset = 0;
        active_tab.base_query = Some(q.clone());
        q
    } else {
        extract_query_for_execution(active_tab, trigger_pagination)
    };
    if query_to_execute.trim().is_empty() {
        return if trigger_pagination.is_none() {
            Some(IdeQueryOutcome {
                status_msg: "Error: Query is empty".to_string(),
                trigger_explorer_refresh: false,
            })
        } else {
            None
        };
    }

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

    let is_explicit_remote = is_remote_directive_query(&query_to_execute);
    let active_tab_is_quack = meta
        .databases
        .iter()
        .find(|d| d.name == active_tab.target_database)
        .map(|d| {
            d.db_type.eq_ignore_ascii_case("quack")
                || (!d.db_type.eq_ignore_ascii_case("ducklake")
                    && d.path
                        .as_deref()
                        .map(|p| p.starts_with("quack:"))
                        .unwrap_or(false))
        })
        .unwrap_or(false)
        || (is_quack && active_tab.target_database == "target_db");

    let remote_quack_alias = if active_tab_is_quack {
        Some(active_tab.target_database.clone())
    } else {
        let mut exec_ref: &Connection = conn;
        crate::diff::find_any_quack_alias(&mut exec_ref, Some(&active_tab.target_database))
    };

    let should_route_via_quack = is_explicit_remote
        || (active_tab_is_quack && should_auto_route_to_quack(&query_to_execute));

    let (exec_query, is_paginatable, is_mutation) = if should_route_via_quack {
        let alias = remote_quack_alias.as_deref().unwrap_or("target_db");
        let (eq, is_pag) = wrap_remote_query_for_catalog(&query_to_execute, alias);
        (eq, is_pag, false)
    } else {
        let clean_lower = strip_leading_sql_comments_lower(&query_to_execute);
        let is_pag = clean_lower.starts_with("select")
            || clean_lower.starts_with("with")
            || clean_lower.starts_with("values")
            || clean_lower.starts_with("from");
        let is_mut = clean_lower.starts_with("insert")
            || clean_lower.starts_with("update")
            || clean_lower.starts_with("delete")
            || clean_lower.starts_with("create")
            || clean_lower.starts_with("drop")
            || clean_lower.starts_with("alter")
            || clean_lower.starts_with("truncate")
            || clean_lower.starts_with("attach")
            || clean_lower.starts_with("detach")
            || clean_lower.starts_with("use")
            || clean_lower.starts_with("set")
            || clean_lower.starts_with("reset")
            || clean_lower.starts_with("copy")
            || clean_lower.starts_with("checkpoint")
            || clean_lower.starts_with("vacuum")
            || clean_lower.starts_with("install")
            || clean_lower.starts_with("load");
        (query_to_execute.clone(), is_pag, is_mut)
    };

    let mut trigger_explorer_refresh = false;
    let status_msg: String;

    if is_mutation {
        active_tab.is_paginated = false;
        let start_time = Instant::now();
        let mut exec_batch_res = conn.execute_batch(&exec_query);
        if let Err(ref e) = exec_batch_res {
            let err_str = e.to_string();
            let lower_exec = exec_query.trim().to_lowercase();
            if let Some(ext) = extract_autoload_extension_name(&err_str) {
                if crate::engine::ensure_extension_loaded(conn, &ext).is_ok() {
                    exec_batch_res = Ok(());
                }
            } else if lower_exec.starts_with("install ") {
                let after = lower_exec["install ".len()..].trim();
                let ext = after
                    .trim_matches(|c| c == '\'' || c == '"' || c == ';')
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                if !ext.is_empty()
                    && !ext.starts_with("http")
                    && crate::engine::ensure_extension_loaded(conn, ext).is_ok()
                {
                    exec_batch_res = Ok(());
                }
            }
        }
        match exec_batch_res {
            Ok(()) => {
                active_tab.query_results.clear();
                active_tab.column_names.clear();
                let elapsed = start_time.elapsed();
                trigger_explorer_refresh = true;
                status_msg = format!("Statement executed successfully in {:.2?}.", elapsed);
                append_redacted_sql_history(queries_dir, &query_to_execute, elapsed);
            }
            Err(e) => {
                let err_str = redact_connection_credentials(&e.to_string());
                if err_str.contains("INTERRUPT Error") || err_str.contains("Interrupted!") {
                    status_msg = "Query cancelled by user.".to_string();
                } else {
                    handle_sql_error_position(&mut active_tab.textarea, &err_str);
                    let diag = diagnose_remote_credential_error(&err_str, is_remote_db);
                    status_msg = format!("Execution Error: {}{}", err_str, diag);
                }
            }
        }
    } else {
        let final_query = if is_paginatable {
            let (pag_sql, is_paginated) = build_paginated_sql(
                &exec_query,
                active_tab.pagination_limit,
                active_tab.pagination_offset,
            );
            active_tab.is_paginated = is_paginated;
            pag_sql
        } else {
            active_tab.is_paginated = false;
            exec_query.clone()
        };

        let mut prepare_res = conn.prepare(&final_query);
        if let Err(ref e) = prepare_res {
            let err_str = e.to_string();
            if let Some(ext) = extract_autoload_extension_name(&err_str) {
                if crate::engine::ensure_extension_loaded(conn, &ext).is_ok() {
                    prepare_res = conn.prepare(&final_query);
                }
            }
        }

        match prepare_res {
            Ok(mut stmt) => {
                let start_time = Instant::now();
                match stmt.query([]) {
                    Ok(mut rows) => {
                        let count = collect_rows_into_tab(&mut rows, active_tab);
                        let elapsed = start_time.elapsed();
                        let is_cat_mut = is_catalog_mutation_query(&query_to_execute);

                        if is_explicit_remote {
                            if is_cat_mut {
                                refresh_attached_catalog(conn, db_path, quack_disable_ssl);
                                trigger_explorer_refresh = true;
                            }
                            status_msg = if count > 0 {
                                format!(
                                    "Remote statement executed on server. Returned {} rows in {:.2?}.",
                                    count, elapsed
                                )
                            } else {
                                format!("Remote statement executed on server in {:.2?}.", elapsed)
                            };
                        } else if is_remote_db && is_unadorned_secret_or_setting(&query_to_execute) {
                            status_msg = "⚠️ Applied LOCALLY on DuckPack! Prefix with '-- @remote' to run session secrets/settings on the remote Quack server.".to_string();
                        } else {
                            if is_cat_mut {
                                refresh_attached_catalog(conn, db_path, quack_disable_ssl);
                                trigger_explorer_refresh = true;
                            }
                            status_msg = format!(
                                "Query executed successfully. Returned {} rows in {:.2?}.",
                                count, elapsed
                            );
                        }
                        append_redacted_sql_history(queries_dir, &query_to_execute, elapsed);
                    }
                    Err(e) => {
                        let err_str = redact_connection_credentials(&e.to_string());
                        if err_str.contains("INTERRUPT Error") || err_str.contains("Interrupted!") {
                            status_msg = "Query cancelled by user.".to_string();
                        } else {
                            handle_sql_error_position(&mut active_tab.textarea, &err_str);
                            let diag = diagnose_remote_credential_error(&err_str, is_remote_db);
                            status_msg = format!("Execution Error: {}{}", err_str, diag);
                        }
                    }
                }
            }
            Err(e) => {
                let mut executed_remote_fallback = false;
                let mut fallback_status = String::new();
                let local_err_str = e.to_string();
                let is_interrupted = local_err_str.contains("INTERRUPT Error")
                    || local_err_str.contains("Interrupted!");
                let is_syntax_error = local_err_str.contains("syntax error at or near");
                let lower_q = query_to_execute.to_lowercase();
                let is_temp_mutation = lower_q.contains("temp table")
                    || lower_q.contains("temporary table")
                    || lower_q.contains("temp view")
                    || lower_q.contains("temporary view");

                if is_quack
                    && !is_explicit_remote
                    && !is_interrupted
                    && !is_syntax_error
                    && !is_temp_mutation
                {
                    let clean_query = query_to_execute
                        .trim()
                        .strip_suffix(';')
                        .unwrap_or(query_to_execute.trim());
                    let remote_sql = if is_paginatable {
                        let inner = format!(
                            "SELECT * FROM target_db.query({})",
                            quote_literal(clean_query)
                        );
                        if active_tab.is_paginated && active_tab.pagination_limit > 0 {
                            format!(
                                "{} LIMIT {} OFFSET {}",
                                inner, active_tab.pagination_limit, active_tab.pagination_offset
                            )
                        } else {
                            format!("{};", inner)
                        }
                    } else {
                        format!("FROM target_db.query({});", quote_literal(clean_query))
                    };

                    match conn.prepare(&remote_sql) {
                        Ok(mut remote_stmt) => {
                            let start_time = Instant::now();
                            match remote_stmt.query([]) {
                                Ok(mut rows) => {
                                    let count = collect_rows_into_tab(&mut rows, active_tab);
                                    let elapsed = start_time.elapsed();
                                    if is_catalog_mutation_query(&query_to_execute) {
                                        refresh_attached_catalog(conn, db_path, quack_disable_ssl);
                                        trigger_explorer_refresh = true;
                                    }
                                    fallback_status = if count > 0 {
                                        format!(
                                            "Remote statement executed successfully. Returned {} rows in {:.2?}.",
                                            count, elapsed
                                        )
                                    } else {
                                        format!(
                                            "Remote statement executed successfully in {:.2?}.",
                                            elapsed
                                        )
                                    };
                                    executed_remote_fallback = true;
                                    append_redacted_sql_history(
                                        queries_dir,
                                        &query_to_execute,
                                        elapsed,
                                    );
                                }
                                Err(query_err) => {
                                    let err_str =
                                        redact_connection_credentials(&query_err.to_string());
                                    let diag =
                                        diagnose_remote_credential_error(&err_str, is_remote_db);
                                    fallback_status = format!("Execution Error: {}{}", err_str, diag);
                                    executed_remote_fallback = true;
                                }
                            }
                        }
                        Err(prep_err) => {
                            let err_str = redact_connection_credentials(&prep_err.to_string());
                            let diag = diagnose_remote_credential_error(&err_str, is_remote_db);
                            fallback_status = format!("Prepare Error: {}{}", err_str, diag);
                            executed_remote_fallback = true;
                        }
                    }
                }

                status_msg = if executed_remote_fallback {
                    fallback_status
                } else if is_interrupted {
                    "Query cancelled by user.".to_string()
                } else {
                    let err_str = redact_connection_credentials(&local_err_str);
                    handle_sql_error_position(&mut active_tab.textarea, &err_str);
                    let diag = diagnose_remote_credential_error(&err_str, is_remote_db);
                    format!("Prepare Error: {}{}", err_str, diag)
                };
            }
        }
    }

    Some(IdeQueryOutcome {
        status_msg,
        trigger_explorer_refresh,
    })
}

fn collect_rows_vec(
    rows: &mut duckdb::Rows<'_>,
) -> std::result::Result<(Vec<String>, Vec<Vec<String>>), duckdb::Error> {
    let mut cols = Vec::new();
    if let Some(stmt_ref) = rows.as_ref() {
        for col in stmt_ref.column_names() {
            cols.push(col.to_string());
        }
    }
    let mut exec_rows = Vec::new();
    while let Some(row) = rows.next()? {
        let mut str_row = Vec::with_capacity(cols.len());
        for i in 0..cols.len() {
            let val: String = match row.get(i) {
                Ok(v) => format_duckdb_value(v),
                Err(_) => "NULL".to_string(),
            };
            str_row.push(val);
        }
        exec_rows.push(str_row);
    }
    Ok((cols, exec_rows))
}

fn collect_rows_into_tab(rows: &mut duckdb::Rows<'_>, active_tab: &mut EditorTab) -> usize {
    match collect_rows_vec(rows) {
        Ok((cols, vals)) => {
            let count = vals.len();
            active_tab.column_names = cols;
            active_tab.query_results = vals;
            active_tab.results_state.select(Some(0));
            active_tab.horizontal_scroll = 0;
            count
        }
        Err(_) => {
            active_tab.column_names.clear();
            active_tab.query_results.clear();
            0
        }
    }
}

/// Maximum number of workspace catalogs attached concurrently during startup fan-out.
const MAX_PARALLEL_WORKSPACE_ATTACHES: usize = 6;

/// Command sent from the IDE event loop to the background workspace attach worker thread.
pub(crate) enum WorkspaceAttachCmd {
    /// Initial workspace startup: registers `[[secrets]]` once, pre-loads unique extensions once,
    /// and fans out parallel `ATTACH` + incremental per-catalog metadata discovery.
    AttachStartup {
        secrets_config: crate::workspace::WorkspaceConfig,
        entries: Vec<crate::workspace::WorkspaceAttachment>,
    },
    /// Batch-connect multiple lazy/offline catalogs in parallel (e.g. `Shift+A` Connect All Lazy).
    AttachBatch {
        entries: Vec<crate::workspace::WorkspaceAttachment>,
    },
    /// On-demand connect (for a `lazy = true` catalog) or retry (for an offline/missing-env catalog).
    AttachSingle {
        entry: crate::workspace::WorkspaceAttachment,
        reload_env_and_secrets: bool,
        select_as_active: bool,
    },
    /// Scoped asynchronous refresh for a single already-attached catalog (`r` in Explorer).
    RefreshCatalog {
        alias: String,
        db_type: String,
        include_snapshots: bool,
    },
    /// On-demand background loader for a DuckLake catalog's `📸 Snapshots` folder.
    LoadSnapshots {
        alias: String,
    },
    /// Background loader for live DuckDB & loaded-extension functions (`duckdb_functions()`).
    LoadFunctions,
    /// Safe bounded 1-column distinct value sampler for `IN (...)` IntelliSense.
    SampleColumnValues {
        database: String,
        schema: String,
        table: String,
        column: String,
    },
    /// Debounced background `conn.prepare()` syntax/binder validator (zero data execution).
    ValidateSql {
        generation: u64,
        tab_index: usize,
        target_database: String,
        stmt_start_row: usize,
        sql: String,
    },
}

/// Live progress event streamed back to the IDE event loop from the workspace attach worker.
pub(crate) enum WorkspaceAttachEvent {
    SecretsApplied {
        loaded_count: usize,
        warnings: Vec<String>,
        secrets: Vec<(String, String)>,
        cloud_buckets: Vec<String>,
    },
    Connecting {
        alias: String,
    },
    Connected {
        alias: String,
        is_default: bool,
        select_as_active: bool,
        db_info: Box<crate::catalog::DatabaseInfo>,
    },
    CatalogRefreshed {
        alias: String,
        db_info: Option<Box<crate::catalog::DatabaseInfo>>,
    },
    ColumnsWarmed {
        db_name: String,
        terms: Vec<String>,
        columns: Vec<crate::catalog::ColumnMeta>,
        foreign_keys: Vec<crate::catalog::ForeignKeyMeta>,
    },
    FunctionsLoaded {
        functions: Vec<crate::catalog::FunctionMeta>,
    },
    ColumnValuesSampled {
        cache_key: (String, String, String, String),
        values: Vec<String>,
    },
    SqlValidated {
        generation: u64,
        tab_index: usize,
        stmt_start_row: usize,
        error: Option<String>,
    },
    SnapshotsLoaded {
        alias: String,
        snapshots: Vec<crate::catalog::SnapshotEntry>,
    },
    Failed {
        failed: crate::workspace::FailedAttachment,
    },
    BatchIdle,
}

/// Dedicated background worker running on cloned DuckDB connections so `duckpack explore`
/// renders its first frame immediately, pre-loads extensions/secrets once, and fans out
/// parallel per-catalog `ATTACH` + incremental O(1) metadata discovery + deferred column
/// warming without blocking the UI.
pub(crate) struct WorkspaceAttachWorker {
    cmd_tx: Option<std::sync::mpsc::Sender<WorkspaceAttachCmd>>,
    pub(crate) ev_rx: std::sync::mpsc::Receiver<WorkspaceAttachEvent>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
    interrupt_handles: std::sync::Arc<std::sync::Mutex<Vec<std::sync::Arc<duckdb::InterruptHandle>>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl WorkspaceAttachWorker {
    pub(crate) fn spawn(
        conn: &Connection,
        project_dir: std::path::PathBuf,
        env_profile: Option<String>,
        is_quack: bool,
    ) -> anyhow::Result<Self> {
        let bg_conn = conn
            .try_clone()
            .map_err(|e| anyhow::anyhow!("Failed to clone DuckDB connection for workspace worker: {}", e))?;
        let base_interrupt = bg_conn.interrupt_handle();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<WorkspaceAttachCmd>();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel::<WorkspaceAttachEvent>();
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let interrupt_handles = std::sync::Arc::new(std::sync::Mutex::new(vec![base_interrupt]));

        let cancelled_bg = std::sync::Arc::clone(&cancelled);
        let finished_bg = std::sync::Arc::clone(&finished);
        let interrupts_bg = std::sync::Arc::clone(&interrupt_handles);

        let handle = std::thread::Builder::new()
            .name("duckpack-ws-attach".to_string())
            .spawn(move || {
                while let Ok(cmd) = cmd_rx.recv() {
                    if cancelled_bg.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    match cmd {
                        WorkspaceAttachCmd::AttachStartup {
                            secrets_config,
                            entries,
                        } => {
                            if !secrets_config.secrets.is_empty() {
                                let (loaded, warnings) =
                                    crate::workspace::apply_workspace_secrets_from_config(
                                        &bg_conn,
                                        &secrets_config,
                                        &project_dir,
                                        env_profile.as_deref(),
                                    );
                                let (secrets, cloud_buckets) =
                                    crate::catalog::load_secrets_and_buckets(&bg_conn);
                                if ev_tx
                                    .send(WorkspaceAttachEvent::SecretsApplied {
                                        loaded_count: loaded.len(),
                                        warnings,
                                        secrets,
                                        cloud_buckets,
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }

                            // 1. Pre-compile attach plans upfront (0ms) so missing-env or invalid entries fail immediately
                            let mut compiled: Vec<(
                                crate::workspace::WorkspaceAttachment,
                                crate::connectors::AttachPlan,
                            )> = Vec::new();
                            for entry in entries {
                                match crate::workspace::build_workspace_attach_plan(
                                    &entry,
                                    &project_dir,
                                    env_profile.as_deref(),
                                ) {
                                    Ok(plan) => compiled.push((entry, plan)),
                                    Err(kind) => {
                                        let failed = crate::workspace::FailedAttachment {
                                            alias: entry.alias.clone(),
                                            attach_type: entry.attach_type.clone(),
                                            kind,
                                            entry,
                                        };
                                        if ev_tx.send(WorkspaceAttachEvent::Failed { failed }).is_err() {
                                            break;
                                        }
                                    }
                                }
                            }

                            // 2. Pre-load deduplicated extensions & optional env S3 secret ONCE sequentially
                            if !compiled.is_empty() && !cancelled_bg.load(std::sync::atomic::Ordering::Acquire) {
                                let plan_refs: Vec<&crate::connectors::AttachPlan> =
                                    compiled.iter().map(|(_, p)| p).collect();
                                crate::connectors::preload_attach_extensions_and_secrets(
                                    &bg_conn,
                                    &plan_refs,
                                    Some(&project_dir),
                                );

                                // 3. Fan out parallel ATTACHes (bounded) using cloned connections
                                let slot_count = compiled.len().min(MAX_PARALLEL_WORKSPACE_ATTACHES);
                                let queue = std::sync::Mutex::new(std::collections::VecDeque::from(compiled));
                                let mut slot_conns: Vec<Connection> = Vec::with_capacity(slot_count);
                                for _ in 0..slot_count {
                                    if let Ok(c) = bg_conn.try_clone() {
                                        if let Ok(mut guard) = interrupts_bg.lock() {
                                            guard.push(c.interrupt_handle());
                                        }
                                        slot_conns.push(c);
                                    }
                                }

                                if slot_conns.len() > 1 {
                                    std::thread::scope(|s| {
                                        for slot_conn in slot_conns {
                                            let queue_ref = &queue;
                                            let ev_tx_slot = ev_tx.clone();
                                            let cancelled_slot = std::sync::Arc::clone(&cancelled_bg);
                                            s.spawn(move || {
                                                loop {
                                                    if cancelled_slot.load(std::sync::atomic::Ordering::Acquire) {
                                                        break;
                                                    }
                                                    let next_item = queue_ref
                                                        .lock()
                                                        .ok()
                                                        .and_then(|mut q| q.pop_front());
                                                    let Some((entry, plan)) = next_item else {
                                                        break;
                                                    };
                                                    let alias = entry.alias.clone();
                                                    if ev_tx_slot
                                                        .send(WorkspaceAttachEvent::Connecting {
                                                            alias: alias.clone(),
                                                        })
                                                        .is_err()
                                                    {
                                                        break;
                                                    }
                                                    match crate::connectors::execute_attach_plan_preloaded(
                                                        &slot_conn,
                                                        &plan,
                                                    ) {
                                                        Ok(()) => {
                                                            if cancelled_slot.load(std::sync::atomic::Ordering::Acquire) {
                                                                break;
                                                            }
                                                            let db_info = crate::catalog::load_single_database_metadata(
                                                                &slot_conn,
                                                                &alias,
                                                                is_quack,
                                                                false,
                                                            )
                                                            .unwrap_or_else(|| crate::catalog::DatabaseInfo {
                                                                name: alias.clone(),
                                                                db_type: entry.attach_type.clone(),
                                                                path: None,
                                                                is_active: false,
                                                                readonly: entry.read_only,
                                                                tables: Vec::new(),
                                                                views: Vec::new(),
                                                                triggers: Vec::new(),
                                                                snapshots: Vec::new(),
                                                                snapshots_loaded: !entry.attach_type.eq_ignore_ascii_case("ducklake"),
                                                            });
                                                            let db_type_for_cols = db_info.db_type.clone();
                                                            let db_name_for_cols = db_info.name.clone();
                                                            if ev_tx_slot
                                                                .send(WorkspaceAttachEvent::Connected {
                                                                    alias,
                                                                    is_default: entry.default,
                                                                    select_as_active: false,
                                                                    db_info: Box::new(db_info),
                                                                })
                                                                .is_err()
                                                            {
                                                                break;
                                                            }
                                                            if !cancelled_slot.load(std::sync::atomic::Ordering::Acquire) {
                                                                let (terms, columns) = crate::catalog::load_database_column_metadata(
                                                                    &slot_conn,
                                                                    &db_name_for_cols,
                                                                    &db_type_for_cols,
                                                                );
                                                                let foreign_keys = crate::catalog::load_database_foreign_keys(
                                                                    &slot_conn,
                                                                    &db_name_for_cols,
                                                                );
                                                                if !terms.is_empty() || !columns.is_empty() || !foreign_keys.is_empty() {
                                                                    let _ = ev_tx_slot.send(WorkspaceAttachEvent::ColumnsWarmed {
                                                                        db_name: db_name_for_cols,
                                                                        terms,
                                                                        columns,
                                                                        foreign_keys,
                                                                    });
                                                                }
                                                            }
                                                        }
                                                        Err(e) => {
                                                            let failed = crate::workspace::FailedAttachment {
                                                                alias,
                                                                attach_type: entry.attach_type.clone(),
                                                                kind: crate::workspace::AttachmentIssueKind::ConnectionFailed(
                                                                    e.to_string(),
                                                                ),
                                                                entry,
                                                            };
                                                            if ev_tx_slot
                                                                .send(WorkspaceAttachEvent::Failed { failed })
                                                                .is_err()
                                                            {
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }
                                            });
                                        }
                                    });
                                } else {
                                    // Single-entry or fallback sequential execution on bg_conn
                                    let remaining: Vec<_> = queue
                                        .into_inner()
                                        .map(|q| q.into_iter().collect())
                                        .unwrap_or_default();
                                    for (entry, plan) in remaining {
                                        if cancelled_bg.load(std::sync::atomic::Ordering::Acquire) {
                                            break;
                                        }
                                        let alias = entry.alias.clone();
                                        if ev_tx
                                            .send(WorkspaceAttachEvent::Connecting {
                                                alias: alias.clone(),
                                            })
                                            .is_err()
                                        {
                                            break;
                                        }
                                        match crate::connectors::execute_attach_plan_preloaded(&bg_conn, &plan) {
                                            Ok(()) => {
                                                let db_info = crate::catalog::load_single_database_metadata(
                                                    &bg_conn,
                                                    &alias,
                                                    is_quack,
                                                    false,
                                                )
                                                .unwrap_or_else(|| crate::catalog::DatabaseInfo {
                                                    name: alias.clone(),
                                                    db_type: entry.attach_type.clone(),
                                                    path: None,
                                                    is_active: false,
                                                    readonly: entry.read_only,
                                                    tables: Vec::new(),
                                                    views: Vec::new(),
                                                    triggers: Vec::new(),
                                                    snapshots: Vec::new(),
                                                    snapshots_loaded: !entry.attach_type.eq_ignore_ascii_case("ducklake"),
                                                });
                                                let db_type_for_cols = db_info.db_type.clone();
                                                let db_name_for_cols = db_info.name.clone();
                                                if ev_tx
                                                    .send(WorkspaceAttachEvent::Connected {
                                                        alias,
                                                        is_default: entry.default,
                                                        select_as_active: false,
                                                        db_info: Box::new(db_info),
                                                    })
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                                if !cancelled_bg.load(std::sync::atomic::Ordering::Acquire) {
                                                    let (terms, columns) = crate::catalog::load_database_column_metadata(
                                                        &bg_conn,
                                                        &db_name_for_cols,
                                                        &db_type_for_cols,
                                                    );
                                                    let foreign_keys = crate::catalog::load_database_foreign_keys(
                                                        &bg_conn,
                                                        &db_name_for_cols,
                                                    );
                                                    if !terms.is_empty() || !columns.is_empty() || !foreign_keys.is_empty() {
                                                        let _ = ev_tx.send(WorkspaceAttachEvent::ColumnsWarmed {
                                                            db_name: db_name_for_cols,
                                                            terms,
                                                            columns,
                                                            foreign_keys,
                                                        });
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                let failed = crate::workspace::FailedAttachment {
                                                    alias,
                                                    attach_type: entry.attach_type.clone(),
                                                    kind: crate::workspace::AttachmentIssueKind::ConnectionFailed(
                                                        e.to_string(),
                                                    ),
                                                    entry,
                                                };
                                                if ev_tx.send(WorkspaceAttachEvent::Failed { failed }).is_err() {
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }

                                // Prune finished slot interrupt handles (keep base_interrupt at index 0)
                                if let Ok(mut guard) = interrupts_bg.lock() {
                                    guard.truncate(1);
                                }
                            }
                            let _ = ev_tx.send(WorkspaceAttachEvent::BatchIdle);
                        }
                        WorkspaceAttachCmd::AttachSingle {
                            entry,
                            reload_env_and_secrets,
                            select_as_active,
                        } => {
                            let alias = entry.alias.clone();
                            if ev_tx
                                .send(WorkspaceAttachEvent::Connecting {
                                    alias: alias.clone(),
                                })
                                .is_err()
                            {
                                break;
                            }
                            if reload_env_and_secrets {
                                crate::engine::load_env_files(&project_dir, env_profile.as_deref());
                                let _ = crate::workspace::apply_workspace_secrets(
                                    &bg_conn,
                                    &project_dir,
                                    env_profile.as_deref(),
                                );
                            }
                            match crate::workspace::attach_single_workspace_entry(
                                &bg_conn,
                                &entry,
                                &project_dir,
                                env_profile.as_deref(),
                            ) {
                                Ok(()) => {
                                    let db_info = crate::catalog::load_single_database_metadata(
                                        &bg_conn,
                                        &alias,
                                        is_quack,
                                        false,
                                    )
                                    .unwrap_or_else(|| crate::catalog::DatabaseInfo {
                                        name: alias.clone(),
                                        db_type: entry.attach_type.clone(),
                                        path: None,
                                        is_active: false,
                                        readonly: entry.read_only,
                                        tables: Vec::new(),
                                        views: Vec::new(),
                                        triggers: Vec::new(),
                                        snapshots: Vec::new(),
                                        snapshots_loaded: !entry.attach_type.eq_ignore_ascii_case("ducklake"),
                                    });
                                    let db_type_for_cols = db_info.db_type.clone();
                                    let db_name_for_cols = db_info.name.clone();
                                    if ev_tx
                                        .send(WorkspaceAttachEvent::Connected {
                                            alias,
                                            is_default: entry.default,
                                            select_as_active,
                                            db_info: Box::new(db_info),
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                    if !cancelled_bg.load(std::sync::atomic::Ordering::Acquire) {
                                        let (terms, columns) = crate::catalog::load_database_column_metadata(
                                            &bg_conn,
                                            &db_name_for_cols,
                                            &db_type_for_cols,
                                        );
                                        let foreign_keys = crate::catalog::load_database_foreign_keys(
                                            &bg_conn,
                                            &db_name_for_cols,
                                        );
                                        if !terms.is_empty() || !columns.is_empty() || !foreign_keys.is_empty() {
                                            let _ = ev_tx.send(WorkspaceAttachEvent::ColumnsWarmed {
                                                db_name: db_name_for_cols,
                                                terms,
                                                columns,
                                                foreign_keys,
                                            });
                                        }
                                    }
                                }
                                Err(kind) => {
                                    let failed = crate::workspace::FailedAttachment {
                                        alias,
                                        attach_type: entry.attach_type.clone(),
                                        kind,
                                        entry,
                                    };
                                    if ev_tx
                                        .send(WorkspaceAttachEvent::Failed { failed })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                            let _ = ev_tx.send(WorkspaceAttachEvent::BatchIdle);
                        }
                        WorkspaceAttachCmd::AttachBatch { entries } => {
                            let mut compiled: Vec<(
                                crate::workspace::WorkspaceAttachment,
                                crate::connectors::AttachPlan,
                            )> = Vec::new();
                            for entry in entries {
                                match crate::workspace::build_workspace_attach_plan(
                                    &entry,
                                    &project_dir,
                                    env_profile.as_deref(),
                                ) {
                                    Ok(plan) => compiled.push((entry, plan)),
                                    Err(kind) => {
                                        let failed = crate::workspace::FailedAttachment {
                                            alias: entry.alias.clone(),
                                            attach_type: entry.attach_type.clone(),
                                            kind,
                                            entry,
                                        };
                                        if ev_tx.send(WorkspaceAttachEvent::Failed { failed }).is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            if !compiled.is_empty() && !cancelled_bg.load(std::sync::atomic::Ordering::Acquire) {
                                let plan_refs: Vec<&crate::connectors::AttachPlan> =
                                    compiled.iter().map(|(_, p)| p).collect();
                                crate::connectors::preload_attach_extensions_and_secrets(
                                    &bg_conn,
                                    &plan_refs,
                                    Some(&project_dir),
                                );
                                let slot_count = compiled.len().min(MAX_PARALLEL_WORKSPACE_ATTACHES);
                                let queue = std::sync::Mutex::new(std::collections::VecDeque::from(compiled));
                                let mut slot_conns: Vec<Connection> = Vec::with_capacity(slot_count);
                                for _ in 0..slot_count {
                                    if let Ok(c) = bg_conn.try_clone() {
                                        if let Ok(mut guard) = interrupts_bg.lock() {
                                            guard.push(c.interrupt_handle());
                                        }
                                        slot_conns.push(c);
                                    }
                                }
                                std::thread::scope(|s| {
                                    for slot_conn in slot_conns {
                                        let queue_ref = &queue;
                                        let ev_tx_slot = ev_tx.clone();
                                        let cancelled_slot = std::sync::Arc::clone(&cancelled_bg);
                                        s.spawn(move || {
                                            loop {
                                                if cancelled_slot.load(std::sync::atomic::Ordering::Acquire) {
                                                    break;
                                                }
                                                let next_item = queue_ref
                                                    .lock()
                                                    .ok()
                                                    .and_then(|mut q| q.pop_front());
                                                let Some((entry, plan)) = next_item else {
                                                    break;
                                                };
                                                let alias = entry.alias.clone();
                                                if ev_tx_slot
                                                    .send(WorkspaceAttachEvent::Connecting {
                                                        alias: alias.clone(),
                                                    })
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                                match crate::connectors::execute_attach_plan_preloaded(
                                                    &slot_conn,
                                                    &plan,
                                                ) {
                                                    Ok(()) => {
                                                        if cancelled_slot.load(std::sync::atomic::Ordering::Acquire) {
                                                            break;
                                                        }
                                                        let db_info = crate::catalog::load_single_database_metadata(
                                                            &slot_conn,
                                                            &alias,
                                                            is_quack,
                                                            false,
                                                        )
                                                        .unwrap_or_else(|| crate::catalog::DatabaseInfo {
                                                            name: alias.clone(),
                                                            db_type: entry.attach_type.clone(),
                                                            path: None,
                                                            is_active: false,
                                                            readonly: entry.read_only,
                                                            tables: Vec::new(),
                                                            views: Vec::new(),
                                                            triggers: Vec::new(),
                                                            snapshots: Vec::new(),
                                                            snapshots_loaded: !entry.attach_type.eq_ignore_ascii_case("ducklake"),
                                                        });
                                                        let db_type_for_cols = db_info.db_type.clone();
                                                        let db_name_for_cols = db_info.name.clone();
                                                        if ev_tx_slot
                                                            .send(WorkspaceAttachEvent::Connected {
                                                                alias,
                                                                is_default: entry.default,
                                                                select_as_active: false,
                                                                db_info: Box::new(db_info),
                                                            })
                                                            .is_err()
                                                        {
                                                            break;
                                                        }
                                                        if !cancelled_slot.load(std::sync::atomic::Ordering::Acquire) {
                                                            let (terms, columns) = crate::catalog::load_database_column_metadata(
                                                                &slot_conn,
                                                                &db_name_for_cols,
                                                                &db_type_for_cols,
                                                            );
                                                            let foreign_keys = crate::catalog::load_database_foreign_keys(
                                                                &slot_conn,
                                                                &db_name_for_cols,
                                                            );
                                                            if !terms.is_empty() || !columns.is_empty() || !foreign_keys.is_empty() {
                                                                let _ = ev_tx_slot.send(WorkspaceAttachEvent::ColumnsWarmed {
                                                                    db_name: db_name_for_cols,
                                                                    terms,
                                                                    columns,
                                                                    foreign_keys,
                                                                });
                                                            }
                                                        }
                                                    }
                                                    Err(e) => {
                                                        let failed = crate::workspace::FailedAttachment {
                                                            alias,
                                                            attach_type: entry.attach_type.clone(),
                                                            kind: crate::workspace::AttachmentIssueKind::ConnectionFailed(
                                                                e.to_string(),
                                                            ),
                                                            entry,
                                                        };
                                                        if ev_tx_slot
                                                            .send(WorkspaceAttachEvent::Failed { failed })
                                                            .is_err()
                                                        {
                                                            break;
                                                        }
                                                    }
                                                }
                                            }
                                        });
                                    }
                                });
                                if let Ok(mut guard) = interrupts_bg.lock() {
                                    guard.truncate(1);
                                }
                            }
                            let _ = ev_tx.send(WorkspaceAttachEvent::BatchIdle);
                        }
                        WorkspaceAttachCmd::RefreshCatalog {
                            alias,
                            db_type,
                            include_snapshots,
                        } => {
                            crate::catalog::refresh_single_database_cache(&bg_conn, &alias, &db_type);
                            let db_info = crate::catalog::load_single_database_metadata(
                                &bg_conn,
                                &alias,
                                is_quack,
                                include_snapshots,
                            );
                            let cols_info = db_info
                                .as_ref()
                                .map(|d| (d.name.clone(), d.db_type.clone()));
                            if ev_tx
                                .send(WorkspaceAttachEvent::CatalogRefreshed {
                                    alias,
                                    db_info: db_info.map(Box::new),
                                })
                                .is_err()
                            {
                                break;
                            }
                            if let Some((db_name_for_cols, db_type_for_cols)) = cols_info {
                                if !cancelled_bg.load(std::sync::atomic::Ordering::Acquire) {
                                    let (terms, columns) = crate::catalog::load_database_column_metadata(
                                        &bg_conn,
                                        &db_name_for_cols,
                                        &db_type_for_cols,
                                    );
                                    let foreign_keys = crate::catalog::load_database_foreign_keys(
                                        &bg_conn,
                                        &db_name_for_cols,
                                    );
                                    if !terms.is_empty() || !columns.is_empty() || !foreign_keys.is_empty() {
                                        let _ = ev_tx.send(WorkspaceAttachEvent::ColumnsWarmed {
                                            db_name: db_name_for_cols,
                                            terms,
                                            columns,
                                            foreign_keys,
                                        });
                                    }
                                }
                            }
                        }
                        WorkspaceAttachCmd::LoadSnapshots { alias } => {
                            let snaps = crate::catalog::load_ducklake_snapshots(
                                &bg_conn,
                                &alias,
                                is_quack,
                            );
                            if ev_tx
                                .send(WorkspaceAttachEvent::SnapshotsLoaded {
                                    alias,
                                    snapshots: snaps,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        WorkspaceAttachCmd::LoadFunctions => {
                            let functions = crate::catalog::load_duckdb_functions(&bg_conn);
                            if ev_tx
                                .send(WorkspaceAttachEvent::FunctionsLoaded { functions })
                                .is_err()
                            {
                                break;
                            }
                        }
                        WorkspaceAttachCmd::SampleColumnValues {
                            database,
                            schema,
                            table,
                            column,
                        } => {
                            let values = crate::catalog::sample_distinct_column_values(
                                &bg_conn,
                                &database,
                                &schema,
                                &table,
                                &column,
                                is_quack,
                            );
                            let cache_key = (
                                database.to_ascii_lowercase(),
                                schema.to_ascii_lowercase(),
                                table.to_ascii_lowercase(),
                                column.to_ascii_lowercase(),
                            );
                            if ev_tx
                                .send(WorkspaceAttachEvent::ColumnValuesSampled { cache_key, values })
                                .is_err()
                            {
                                break;
                            }
                        }
                        WorkspaceAttachCmd::ValidateSql {
                            generation,
                            tab_index,
                            target_database,
                            stmt_start_row,
                            sql,
                        } => {
                            if !target_database.is_empty() {
                                let _ = bg_conn.execute_batch(&format!(
                                    "USE {};",
                                    crate::sql_utils::quote_ident(&target_database)
                                ));
                            }
                            let error = match bg_conn.prepare(&sql) {
                                Ok(_stmt) => None,
                                Err(e) => Some(crate::sql_utils::redact_connection_credentials(
                                    &e.to_string(),
                                )),
                            };
                            if ev_tx
                                .send(WorkspaceAttachEvent::SqlValidated {
                                    generation,
                                    tab_index,
                                    stmt_start_row,
                                    error,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                finished_bg.store(true, std::sync::atomic::Ordering::Release);
            })?;

        Ok(Self {
            cmd_tx: Some(cmd_tx),
            ev_rx,
            cancelled,
            finished,
            interrupt_handles,
            handle: Some(handle),
        })
    }

    pub(crate) fn send(&self, cmd: WorkspaceAttachCmd) -> bool {
        self.cmd_tx
            .as_ref()
            .map(|tx| tx.send(cmd).is_ok())
            .unwrap_or(false)
    }

    /// Gracefully shuts down the background worker on IDE exit, interrupting all active parallel
    /// attach slots without hanging if a remote socket handshake ignores DuckDB's interrupt signal.
    pub(crate) fn shutdown(mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        self.cmd_tx = None;
        if let Ok(guard) = self.interrupt_handles.lock() {
            for h in guard.iter() {
                h.interrupt();
            }
        }
        let deadline = Instant::now() + Duration::from_millis(150);
        while !self.finished.load(std::sync::atomic::Ordering::Acquire)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.finished.load(std::sync::atomic::Ordering::Acquire) {
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::load_explorer_metadata;
    use tui_textarea::TextArea;

    #[test]
    fn test_ide_query_runner_redacts_ddl_secret_history_and_enforces_0600() {
        let dir = std::env::temp_dir().join(format!(
            "dp_ide_exec_sec_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let queries_dir = dir.join("queries");
        std::fs::create_dir_all(&queries_dir).unwrap();

        let conn = Connection::open_in_memory().unwrap();
        let mut meta = load_explorer_metadata(&conn, &dir, false);
        let mut tab = EditorTab {
            active_file: None,
            textarea: TextArea::from([
                "CREATE OR REPLACE TEMP SECRET my_http (TYPE HTTP, BEARER_TOKEN 'super_secret_xyz');",
            ]),
            is_dirty: false,
            query_results: Vec::new(),
            column_names: Vec::new(),
            results_state: ratatui::widgets::TableState::default(),
            horizontal_scroll: 0,
            pagination_limit: 50,
            pagination_offset: 0,
            is_paginated: false,
            base_query: None,
            target_database: "memory".to_string(),
        };

        let outcome = execute_ide_query(
            &conn,
            &mut tab,
            &mut meta,
            &queries_dir,
            ":memory:",
            false,
            false,
            false,
            None,
        )
        .unwrap();
        assert!(
            outcome.status_msg.contains("executed successfully"),
            "Unexpected status: {}",
            outcome.status_msg
        );

        let hist_path = queries_dir.join(".history.sql");
        let hist = std::fs::read_to_string(&hist_path).unwrap();
        assert!(!hist.contains("super_secret_xyz"), "DDL secret leaked to .history.sql: {hist}");
        assert!(hist.contains("'***'"), "Expected redacted marker in history: {hist}");

        // Also verify S3 KEY_ID/SECRET redaction directly through append_redacted_sql_history
        append_redacted_sql_history(
            &queries_dir,
            "CREATE SECRET my_s3 (TYPE S3, KEY_ID 'AKIA_TEST_1', SECRET 's3_secret_999');",
            Duration::from_millis(5),
        );
        let hist2 = std::fs::read_to_string(&hist_path).unwrap();
        assert!(!hist2.contains("AKIA_TEST_1"), "KEY_ID leaked to .history.sql: {hist2}");
        assert!(!hist2.contains("s3_secret_999"), "SECRET leaked to .history.sql: {hist2}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&hist_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, ".history.sql must be 0600 on Unix");
        }

        // H1: Cloud path quoting escapes embedded single quotes
        let cloud_sql = build_cloud_file_select_sql("s3://bucket/o'hara.parquet");
        assert_eq!(
            cloud_sql,
            "SELECT * FROM read_parquet('s3://bucket/o''hara.parquet');"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
