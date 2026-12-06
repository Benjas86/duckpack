use crate::catalog::{ColumnMeta, ExplorerMetadata, FunctionMeta};
use crate::ide::explorer::{
    PendingAttachState, PendingWorkspaceNode, column_data_type_style, db_icon,
};
use crate::workspace::FailedAttachment;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph},
};
use std::collections::{HashMap, HashSet};

/// Session cache of sampled distinct column values for `IN (...)` IntelliSense,
/// keyed by lowercase `(database, schema, table, column)`.
pub(crate) type ColumnValueCache = HashMap<(String, String, String, String), Vec<String>>;

/// Request emitted by `IntellisenseState::update` when the cursor enters an `IN (...)`
/// clause for a column whose distinct values are not cached yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValueSampleRequest {
    pub(crate) database: String,
    pub(crate) schema: String,
    pub(crate) table: String,
    pub(crate) column: String,
}

/// Semantic category for each IntelliSense suggestion row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompletionKind {
    Database,
    Schema,
    Table,
    View,
    Column,
    Cte,
    Alias,
    Macro,
    Function,
    TableFunction,
    Keyword,
    DataType,
    Snippet,
    JoinCondition,
    Value,
    QuickFix,
    Hint,
}

impl CompletionKind {
    pub(crate) fn badge(self) -> (&'static str, Color) {
        match self {
            CompletionKind::Database => ("DB", Color::Cyan),
            CompletionKind::Schema => ("SC", Color::Blue),
            CompletionKind::Table => ("TB", Color::Green),
            CompletionKind::View => ("VW", Color::LightCyan),
            CompletionKind::Column => ("CL", Color::White),
            CompletionKind::Cte => ("CT", Color::LightMagenta),
            CompletionKind::Alias => ("AL", Color::LightYellow),
            CompletionKind::Macro => ("MC", Color::Yellow),
            CompletionKind::Function => ("ƒ ", Color::Yellow),
            CompletionKind::TableFunction => ("ƒT", Color::LightBlue),
            CompletionKind::Keyword => ("KW", Color::Magenta),
            CompletionKind::DataType => ("TY", Color::LightGreen),
            CompletionKind::Snippet => ("⚡", Color::Cyan),
            CompletionKind::JoinCondition => ("🔗", Color::LightGreen),
            CompletionKind::Value => ("VL", Color::LightYellow),
            CompletionKind::QuickFix => ("🔧", Color::LightRed),
            CompletionKind::Hint => ("ℹ️", Color::DarkGray),
        }
    }
}

/// Live pre-execution syntax / binder diagnostic produced by debounced background `conn.prepare()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SqlDiagnostic {
    /// 0-based editor row where the error occurs.
    pub(crate) row: usize,
    /// 0-based character column in `row`.
    pub(crate) col: usize,
    /// Concise single-line error message for the inline diagnostics strip.
    pub(crate) message: String,
    /// Offending token in the editor (highlighted in red underline and replaced by quick-fixes).
    pub(crate) bad_token: Option<String>,
    /// Ranked quick-fix replacements (from DuckDB `Candidate bindings` / `Did you mean` + `strsim`).
    pub(crate) fixes: Vec<String>,
}

/// A single ranked IntelliSense suggestion item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompletionItem {
    pub(crate) label: String,
    pub(crate) insert_text: String,
    /// Number of characters to move cursor left after insertion (e.g. `1` for `func(|)`).
    pub(crate) cursor_back: usize,
    pub(crate) kind: CompletionKind,
    /// Compact right-hand tag in the dropdown list (e.g. `BIGINT [orders]`, `ducklake`, `-> VARCHAR`).
    pub(crate) detail: String,
    /// Full single-line documentation/signature displayed in the popup footer.
    pub(crate) footer: String,
    /// Lower score ranks higher.
    pub(crate) score: i32,
    /// Informational-only hint row (e.g. lazy/connecting catalog) that should not overwrite editor text.
    pub(crate) is_hint: bool,
}

/// Interactive state for the floating SQL IntelliSense dropdown inside the Editor pane.
#[derive(Clone, Debug)]
pub(crate) struct IntellisenseState {
    pub(crate) is_open: bool,
    pub(crate) auto_enabled: bool,
    pub(crate) items: Vec<CompletionItem>,
    pub(crate) selected_index: usize,
    pub(crate) scroll_offset: usize,
    /// Tracks whether the user explicitly moved selection via Up/Down/PgUp/PgDn.
    /// When `false`, pressing `Enter` inserts a normal newline & dismisses the popup;
    /// when `true`, pressing `Enter` accepts the selected item. (`Tab` always accepts!)
    pub(crate) user_navigated: bool,
    /// Number of characters immediately before the cursor to replace on acceptance.
    pub(crate) replace_len: usize,
    /// Last rendered screen rectangles for exact mouse click-to-accept hit-testing.
    pub(crate) popup_rect: Rect,
    pub(crate) list_rect: Rect,
}

impl IntellisenseState {
    pub(crate) fn new() -> Self {
        Self {
            is_open: false,
            auto_enabled: true,
            items: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            user_navigated: false,
            replace_len: 0,
            popup_rect: Rect::default(),
            list_rect: Rect::default(),
        }
    }

    pub(crate) fn close(&mut self) {
        self.is_open = false;
        self.items.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.user_navigated = false;
        self.replace_len = 0;
        self.popup_rect = Rect::default();
        self.list_rect = Rect::default();
    }

    pub(crate) fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected_index = (self.selected_index + 1) % self.items.len();
        self.user_navigated = true;
    }

    pub(crate) fn select_prev(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected_index = if self.selected_index == 0 {
            self.items.len() - 1
        } else {
            self.selected_index - 1
        };
        self.user_navigated = true;
    }

    pub(crate) fn page_down(&mut self, step: usize) {
        if self.items.is_empty() {
            return;
        }
        self.selected_index = (self.selected_index + step).min(self.items.len() - 1);
        self.user_navigated = true;
    }

    pub(crate) fn page_up(&mut self, step: usize) {
        if self.items.is_empty() {
            return;
        }
        self.selected_index = self.selected_index.saturating_sub(step);
        self.user_navigated = true;
    }

    pub(crate) fn selected_item(&self) -> Option<&CompletionItem> {
        self.items.get(self.selected_index)
    }

    /// Opens the IntelliSense popup pre-populated with ranked quick-fixes for `diag` (`Alt+.`).
    pub(crate) fn open_quick_fixes(&mut self, diag: &SqlDiagnostic) -> bool {
        if diag.fixes.is_empty() {
            return false;
        }
        let bad_label = diag.bad_token.as_deref().unwrap_or("typo");
        let replace_len = diag
            .bad_token
            .as_deref()
            .map(|s| s.chars().count())
            .unwrap_or(0);
        self.items = diag
            .fixes
            .iter()
            .enumerate()
            .map(|(idx, fix)| {
                let insert_text = if fix.contains('.') {
                    fix.split('.')
                        .map(quote_if_needed)
                        .collect::<Vec<_>>()
                        .join(".")
                } else {
                    quote_if_needed(fix)
                };
                CompletionItem {
                    label: fix.clone(),
                    insert_text,
                    cursor_back: 0,
                    kind: CompletionKind::QuickFix,
                    detail: format!("fix '{}'", bad_label),
                    footer: format!(
                        "Quick-fix: replace '{}' → '{}' (Enter/Tab to apply)",
                        bad_label, fix
                    ),
                    score: idx as i32,
                    is_hint: false,
                }
            })
            .collect();
        self.replace_len = replace_len;
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.user_navigated = true;
        self.is_open = true;
        true
    }

    /// Refreshes IntelliSense candidates for the current editor lines & cursor position.
    /// Returns `Some(ValueSampleRequest)` when the cursor is inside an `IN (...)` list for a column
    /// whose distinct values are not yet in `value_cache` (so the caller can sample them asynchronously).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        lines: &[String],
        cursor_row: usize,
        cursor_col: usize,
        meta: &ExplorerMetadata,
        functions: &[FunctionMeta],
        target_db: &str,
        pending_attachments: &[PendingWorkspaceNode],
        failed_attachments: &[FailedAttachment],
        value_cache: &ColumnValueCache,
        manual_trigger: bool,
    ) -> Option<ValueSampleRequest> {
        if !manual_trigger && !self.auto_enabled {
            self.close();
            return None;
        }
        if cursor_row >= lines.len() {
            self.close();
            return None;
        }

        let (statement, rel_cursor) = isolate_statement_around_cursor(lines, cursor_row, cursor_col);
        let before_cursor = &statement[..rel_cursor];

        // 1. Check `IN (...)` or `WHERE col = ` / `!= ` / `<> ` distinct-value completion BEFORE
        // string-literal suppression so typing `WHERE status = 'pe` or `IN ('pe` still suggests values!
        let val_ctx = detect_in_clause_target(before_cursor)
            .or_else(|| detect_equality_value_target(before_cursor));
        if let Some(in_ctx) = val_ctx {
            let table_refs = extract_table_refs(&statement);
            if let Some(col_meta) = resolve_in_clause_column(&in_ctx, &table_refs, meta, target_db) {
                let cache_key = (
                    col_meta.database.to_ascii_lowercase(),
                    col_meta.schema.to_ascii_lowercase(),
                    col_meta.table.to_ascii_lowercase(),
                    col_meta.name.to_ascii_lowercase(),
                );
                if let Some(cached_vals) = value_cache.get(&cache_key) {
                    let mut val_items = Vec::new();
                    for v in cached_vals {
                        if in_ctx
                            .already_used
                            .iter()
                            .any(|u| u.eq_ignore_ascii_case(v))
                        {
                            continue;
                        }
                        if let Some(ms) = fuzzy_match_score(v, &in_ctx.filter_text) {
                            let literal = format_sql_value_literal(v, &col_meta.data_type);
                            val_items.push(CompletionItem {
                                label: literal.clone(),
                                insert_text: literal.clone(),
                                cursor_back: 0,
                                kind: CompletionKind::Value,
                                detail: format!("{} [{}]", col_meta.data_type, col_meta.name),
                                footer: format!(
                                    "Sampled value from {}.{}.{} (10k-row sample)",
                                    col_meta.database, col_meta.table, col_meta.name
                                ),
                                score: ms,
                                is_hint: false,
                            });
                        }
                    }
                    val_items.sort_by(|a, b| a.score.cmp(&b.score).then_with(|| a.label.cmp(&b.label)));
                    if val_items.is_empty() {
                        self.close();
                    } else {
                        self.items = val_items;
                        self.replace_len = in_ctx.replace_len;
                        self.selected_index = 0;
                        self.scroll_offset = 0;
                        self.user_navigated = false;
                        self.is_open = true;
                    }
                    return None;
                } else {
                    // Cache miss: show immediate non-blocking hint & request background 10k sample
                    self.items = vec![CompletionItem {
                        label: format!("⏳ Sampling '{}' values...", col_meta.name),
                        insert_text: String::new(),
                        cursor_back: 0,
                        kind: CompletionKind::Hint,
                        detail: "10k sample".to_string(),
                        footer: format!(
                            "Sampling up to 25 distinct values from {}.{}.{} (LIMIT 10,000)...",
                            col_meta.database, col_meta.table, col_meta.name
                        ),
                        score: 0,
                        is_hint: true,
                    }];
                    self.replace_len = in_ctx.replace_len;
                    self.selected_index = 0;
                    self.scroll_offset = 0;
                    self.user_navigated = false;
                    self.is_open = true;
                    return Some(ValueSampleRequest {
                        database: col_meta.database.clone(),
                        schema: col_meta.schema.clone(),
                        table: col_meta.table.clone(),
                        column: col_meta.name.clone(),
                    });
                }
            }
        }

        // Suppress auto-trigger inside string literals or SQL comments
        if !manual_trigger && cursor_in_string_or_comment(lines, cursor_row, cursor_col) {
            self.close();
            return None;
        }

        // 2. Check Smart `JOIN ... ON ` condition suggestions (auto-triggers right after `ON `!)
        let join_on_ctx = detect_join_on_context(before_cursor);

        let line = &lines[cursor_row];
        let prefix: String = line.chars().take(cursor_col).collect();
        let token = extract_dot_token_at_end(&prefix);

        let has_dot = token.contains('.');
        let leaf_len = token
            .rsplit('.')
            .next()
            .map(|s| s.chars().count())
            .unwrap_or(0);

        if !manual_trigger {
            // Auto-trigger on `JOIN ... ON `, on '.' (dot), OR on 2+ identifier chars
            if join_on_ctx.is_none() && !has_dot && leaf_len < 2 {
                self.close();
                return None;
            }
        }

        let (replace_len, items) = compute_completions(
            lines,
            cursor_row,
            cursor_col,
            token,
            meta,
            functions,
            target_db,
            pending_attachments,
            failed_attachments,
        );

        if items.is_empty() {
            self.close();
            return None;
        }

        self.items = items;
        self.replace_len = replace_len;
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.user_navigated = false;
        self.is_open = true;
        None
    }
}

/// Governing SQL clause immediately preceding the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SqlClause {
    FromJoin,
    SelectExpr,
    WhereOn,
    GroupOrder,
    SetClause,
    General,
}

/// A table reference discovered in a `FROM` or `JOIN` clause of the active SQL statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TableRef {
    pub(crate) database: Option<String>,
    pub(crate) schema: Option<String>,
    pub(crate) table: String,
    pub(crate) alias: Option<String>,
}

/// A CTE discovered in a `WITH` block of the active SQL statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CteInfo {
    pub(crate) name: String,
    pub(crate) columns: Vec<String>,
}

/// SQL keywords that must never be mistaken for a table alias after `FROM table <kw>`.
const NON_ALIAS_KEYWORDS: &[&str] = &[
    "WHERE", "ON", "USING", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "OUTER", "CROSS", "NATURAL",
    "SEMI", "ANTI", "POSITIONAL", "ASOF", "GROUP", "ORDER", "HAVING", "QUALIFY", "LIMIT", "OFFSET",
    "FETCH", "UNION", "INTERSECT", "EXCEPT", "WINDOW", "SET", "VALUES", "SELECT", "FROM", "INTO",
    "AS", "AND", "OR", "NOT", "WHEN", "THEN", "ELSE", "END", "CASE", "PIVOT", "UNPIVOT", "LATERAL",
    "FOR", "AT", "WITH", "RETURNING", "SAMPLE", "TABLESAMPLE", "USING", "BY", "ASC", "DESC",
];

const STATEMENT_KEYWORDS: &[&str] = &[
    "SELECT", "WITH", "FROM", "CREATE", "CREATE TABLE", "CREATE VIEW", "CREATE OR REPLACE",
    "CREATE TEMP TABLE", "INSERT INTO", "UPDATE", "DELETE FROM", "ALTER TABLE", "DROP TABLE",
    "DROP VIEW", "ATTACH", "DETACH", "USE", "SHOW", "SHOW TABLES", "SHOW ALL TABLES", "DESCRIBE",
    "SUMMARIZE", "EXPLAIN", "EXPLAIN ANALYZE", "PRAGMA", "CALL", "COPY", "PIVOT", "UNPIVOT",
    "EXPORT DATABASE", "IMPORT DATABASE", "CHECKPOINT", "VACUUM",
];

const CLAUSE_AND_EXPR_KEYWORDS: &[&str] = &[
    "SELECT", "DISTINCT", "ALL", "FROM", "WHERE", "JOIN", "LEFT JOIN", "RIGHT JOIN", "INNER JOIN",
    "FULL OUTER JOIN", "CROSS JOIN", "SEMI JOIN", "ANTI JOIN", "ASOF JOIN", "ON", "USING",
    "GROUP BY", "GROUP BY ALL", "ORDER BY", "ORDER BY ALL", "HAVING", "QUALIFY", "LIMIT", "OFFSET",
    "AS", "AND", "OR", "NOT", "IN", "NOT IN", "IS NULL", "IS NOT NULL", "BETWEEN", "LIKE", "ILIKE",
    "SIMILAR TO", "GLOB", "CASE", "WHEN", "THEN", "ELSE", "END", "CAST", "TRY_CAST", "COALESCE",
    "NULLIF", "OVER", "PARTITION BY", "ROWS BETWEEN", "RANGE BETWEEN", "FILTER", "EXCLUDE",
    "REPLACE", "RENAME", "COLUMNS", "UNION", "UNION ALL", "UNION BY NAME", "INTERSECT", "EXCEPT",
    "TRUE", "FALSE", "NULL", "ASC", "DESC", "NULLS FIRST", "NULLS LAST", "AT", "VERSION",
    "TIMESTAMP", "LATERAL", "UNNEST", "VALUES", "SET", "RETURNING", "WITH", "RECURSIVE",
];

const DUCKDB_DATA_TYPES: &[&str] = &[
    "INTEGER", "BIGINT", "SMALLINT", "TINYINT", "HUGEINT", "UINTEGER", "UBIGINT", "DOUBLE",
    "FLOAT", "DECIMAL", "NUMERIC", "VARCHAR", "TEXT", "BOOLEAN", "DATE", "TIME", "TIMESTAMP",
    "TIMESTAMPTZ", "INTERVAL", "UUID", "BLOB", "JSON", "VARIANT", "STRUCT", "LIST", "MAP", "UNION",
    "ENUM", "BIT",
];

/// High-value DuckDB SQL snippets: `(label, insert_text, cursor_back, detail)`.
const SQL_SNIPPETS: &[(&str, &str, usize, &str)] = &[
    ("SELECT * FROM ...", "SELECT * FROM ", 0, "snippet: basic query"),
    (
        "WITH cte AS (...)",
        "WITH cte AS (\n    SELECT \n)\nSELECT * FROM cte;",
        21,
        "snippet: CTE template",
    ),
    (
        "QUALIFY row_number()",
        "QUALIFY row_number() OVER (PARTITION BY  ORDER BY ) = 1",
        16,
        "snippet: deduplicate rows",
    ),
    (
        "COPY (...) TO '...'",
        "COPY (SELECT * FROM ) TO '' (HEADER, DELIMITER ',');",
        32,
        "snippet: export query",
    ),
    (
        "AT (VERSION => ...)",
        "AT (VERSION => )",
        1,
        "snippet: DuckLake time-travel version",
    ),
    (
        "AT (TIMESTAMP => ...)",
        "AT (TIMESTAMP => TIMESTAMPTZ '')",
        2,
        "snippet: DuckLake time-travel timestamp",
    ),
];

/// Returns `true` if the cursor at `(cursor_row, cursor_col)` sits inside a `'string literal'`,
/// `-- line comment`, or `/* block comment */`.
pub(crate) fn cursor_in_string_or_comment(
    lines: &[String],
    cursor_row: usize,
    cursor_col: usize,
) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut in_block_comment = false;

    for (r_idx, line) in lines.iter().enumerate() {
        if r_idx > cursor_row {
            break;
        }
        let chars: Vec<char> = line.chars().collect();
        let limit = if r_idx == cursor_row {
            cursor_col.min(chars.len())
        } else {
            chars.len()
        };
        let mut i = 0;
        let mut in_line_comment = false;
        while i < limit {
            let c = chars[i];
            let next = chars.get(i + 1).copied();
            if in_line_comment {
                break;
            } else if in_block_comment {
                if c == '*' && next == Some('/') {
                    in_block_comment = false;
                    i += 2;
                    continue;
                }
            } else if in_single {
                if c == '\'' {
                    if next == Some('\'') {
                        i += 2;
                        continue;
                    }
                    in_single = false;
                }
            } else if in_double {
                if c == '"' {
                    if next == Some('"') {
                        i += 2;
                        continue;
                    }
                    in_double = false;
                }
            } else if c == '-' && next == Some('-') {
                in_line_comment = true;
                break;
            } else if c == '/' && next == Some('*') {
                in_block_comment = true;
                i += 2;
                continue;
            } else if c == '\'' {
                in_single = true;
            } else if c == '"' {
                in_double = true;
            }
            i += 1;
        }
        if r_idx == cursor_row {
            return in_single || in_line_comment || in_block_comment;
        }
    }
    false
}

/// Extracts the identifier / dotted token ending at the end of `prefix` (e.g. `sales_lake.ord`).
pub(crate) fn extract_dot_token_at_end(prefix: &str) -> &str {
    let start = prefix
        .rfind(|c: char| !c.is_alphanumeric() && c != '_' && c != '.' && c != '"')
        .map(|i| i + 1)
        .unwrap_or(0);
    &prefix[start..]
}

/// Ranked prefix + word-boundary + substring + subsequence fuzzy matcher (case-insensitive).
/// Lower score means a stronger match.
pub(crate) fn fuzzy_match_score(candidate: &str, query: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand_low = candidate.to_ascii_lowercase();
    let q_low = query.to_ascii_lowercase();

    if cand_low == q_low {
        return Some(0);
    }
    if cand_low.starts_with(&q_low) {
        let len_diff = cand_low.len().saturating_sub(q_low.len()) as i32;
        return Some(10 + len_diff.min(80));
    }
    if let Some(pos) = cand_low.find(&q_low) {
        let prev_is_boundary = pos > 0
            && matches!(
                cand_low.as_bytes()[pos - 1],
                b'_' | b'.' | b' ' | b'-'
            );
        if prev_is_boundary {
            return Some(45 + (pos as i32).min(40));
        }
        return Some(85 + (pos as i32).min(40));
    }

    // Subsequence fuzzy match (e.g. `oid` -> `order_id`, `c_id` -> `customer_id`)
    let mut c_chars = cand_low.chars().enumerate();
    let mut first_pos: Option<usize> = None;
    let mut prev_pos: usize = 0;
    let mut gaps: i32 = 0;
    for qc in q_low.chars() {
        let mut found = None;
        for (idx, cc) in c_chars.by_ref() {
            if cc == qc {
                found = Some(idx);
                break;
            }
        }
        let idx = found?;
        if first_pos.is_none() {
            first_pos = Some(idx);
        } else {
            gaps += (idx.saturating_sub(prev_pos + 1)) as i32;
        }
        prev_pos = idx;
    }
    let start_penalty = first_pos.unwrap_or(0) as i32;
    Some(140 + start_penalty.min(30) + gaps.min(80))
}

/// Represents a non-empty `;`-delimited SQL statement containing the cursor (CTE-, string-, and comment-safe).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatementSpan {
    /// 1-based statement number in the editor tab.
    pub(crate) index: usize,
    /// Total number of non-empty SQL statements in the editor tab.
    pub(crate) total: usize,
    /// 0-based editor row where the trimmed statement begins.
    pub(crate) start_row: usize,
    /// Clean trimmed SQL text of the statement under the cursor.
    pub(crate) sql: String,
}

fn has_executable_sql(sql: &str) -> bool {
    !tokenize_sql_light(sql).is_empty()
}

/// Splits a multi-statement SQL buffer on top-level `;` (respecting `'strings'`, `"idents"`,
/// `-- line comments`, and `/* block comments */`, and keeping `WITH ... SELECT ...` CTEs intact)
/// and returns the statement span containing `(cursor_row, cursor_col)`.
pub(crate) fn statement_span_at_cursor(
    lines: &[String],
    cursor_row: usize,
    cursor_col: usize,
) -> Option<StatementSpan> {
    let mut full = String::new();
    let mut cursor_byte = 0usize;

    for (r_idx, line) in lines.iter().enumerate() {
        if r_idx > 0 {
            full.push('\n');
        }
        if r_idx == cursor_row {
            let byte_in_line = line
                .char_indices()
                .nth(cursor_col)
                .map(|(b, _)| b)
                .unwrap_or(line.len());
            cursor_byte = full.len() + byte_in_line;
        }
        full.push_str(line);
    }

    let bytes = full.as_bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
        } else if in_block_comment {
            if b == b'*' && next == Some(b'/') {
                in_block_comment = false;
                i += 2;
                continue;
            }
        } else if in_single {
            if b == b'\'' {
                if next == Some(b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if in_double {
            if b == b'"' {
                if next == Some(b'"') {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
        } else if b == b'-' && next == Some(b'-') {
            in_line_comment = true;
            i += 2;
            continue;
        } else if b == b'/' && next == Some(b'*') {
            in_block_comment = true;
            i += 2;
            continue;
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b';' {
            let slice = &full[seg_start..i];
            if has_executable_sql(slice) {
                spans.push((seg_start, i + 1));
            }
            // Advance past any trailing same-line whitespace / `-- comment` belonging to the statement just ended
            let mut next_start = i + 1;
            while next_start < bytes.len()
                && (bytes[next_start] == b' ' || bytes[next_start] == b'\t')
            {
                next_start += 1;
            }
            if next_start + 1 < bytes.len()
                && bytes[next_start] == b'-'
                && bytes[next_start + 1] == b'-'
            {
                while next_start < bytes.len() && bytes[next_start] != b'\n' {
                    next_start += 1;
                }
                if next_start < bytes.len() && bytes[next_start] == b'\n' {
                    next_start += 1;
                }
            }
            seg_start = next_start;
            i = next_start;
            continue;
        }
        i += 1;
    }

    if seg_start < full.len() {
        let slice = &full[seg_start..];
        if has_executable_sql(slice) {
            spans.push((seg_start, full.len()));
        }
    }

    if spans.is_empty() {
        return None;
    }

    let total = spans.len();
    // Pick the statement containing `cursor_byte` (or the nearest preceding statement if cursor sits in trailing whitespace)
    let mut chosen_idx = 0usize;
    for (idx, &(start, end)) in spans.iter().enumerate() {
        if cursor_byte >= start && cursor_byte <= end {
            chosen_idx = idx;
            break;
        }
        if cursor_byte > end {
            chosen_idx = idx;
        }
    }

    let (s, e) = spans[chosen_idx];
    let raw_slice = &full[s..e];
    let leading_ws = raw_slice.len().saturating_sub(raw_slice.trim_start().len());
    let start_row = full[..s + leading_ws].bytes().filter(|&b| b == b'\n').count();
    let sql = raw_slice.trim().to_string();
    Some(StatementSpan {
        index: chosen_idx + 1,
        total,
        start_row,
        sql,
    })
}

/// Strict safety & performance guardrail for debounced background `conn.prepare()` live linting.
/// Allows ONLY read-only query statements and rejects anything touching S3/HTTP/remote passthroughs
/// or unattached lazy/failed workspace catalogs.
pub(crate) fn is_safe_for_live_prepare(
    sql: &str,
    pending_attachments: &[PendingWorkspaceNode],
    failed_attachments: &[FailedAttachment],
) -> bool {
    let tokens = tokenize_sql_light(sql);
    let Some(first) = tokens.first() else {
        return false;
    };
    let first_up = first.to_ascii_uppercase();
    let is_read_only_start = matches!(
        first_up.as_str(),
        "SELECT" | "WITH" | "FROM" | "VALUES" | "PIVOT" | "UNPIVOT"
    );
    let is_known_mutating = matches!(
        first_up.as_str(),
        "INSERT"
            | "UPDATE"
            | "DELETE"
            | "MERGE"
            | "CREATE"
            | "DROP"
            | "ALTER"
            | "TRUNCATE"
            | "COPY"
            | "ATTACH"
            | "DETACH"
            | "USE"
            | "SET"
            | "RESET"
            | "LOAD"
            | "INSTALL"
            | "EXPORT"
            | "IMPORT"
            | "CALL"
            | "PRAGMA"
            | "CHECKPOINT"
            | "VACUUM"
            | "BEGIN"
            | "COMMIT"
            | "ROLLBACK"
            | "GRANT"
            | "REVOKE"
            | "COMMENT"
            | "FORCE"
            | "EXPLAIN"
            | "DESCRIBE"
            | "SUMMARIZE"
            | "SHOW"
    );
    let is_typo_of_read_only = !is_known_mutating
        && tokens.len() >= 2
        && ["SELECT", "WITH", "FROM", "VALUES", "PIVOT", "UNPIVOT"]
            .iter()
            .any(|kw| strsim::jaro_winkler(&first_up, kw) >= 0.80);
    if !is_read_only_start && !is_typo_of_read_only {
        return false;
    }

    let low = sql.to_ascii_lowercase();
    for forbidden in [
        "s3://",
        "r2://",
        "gcs://",
        "gs://",
        "az://",
        "abfss://",
        "http://",
        "https://",
        "read_parquet",
        "read_csv",
        "read_json",
        "read_ndjson",
        "parquet_scan",
        "glob(",
        "mssql_scan",
        "mssql_exec",
        "postgres_query",
        "mysql_query",
        "sqlite_query",
        ".query(",
        "@remote",
    ] {
        if low.contains(forbidden) {
            return false;
        }
    }

    // Avoid false "Catalog does not exist" errors when statement references a lazy/connecting/offline catalog
    for p in pending_attachments {
        let al = p.entry.alias.to_ascii_lowercase();
        if tokens.iter().any(|t| unquote_ident(t).eq_ignore_ascii_case(&al)) {
            return false;
        }
    }
    for f in failed_attachments {
        let al = f.alias.to_ascii_lowercase();
        if tokens.iter().any(|t| unquote_ident(t).eq_ignore_ascii_case(&al)) {
            return false;
        }
    }

    true
}

fn extract_quoted_after(haystack: &str, marker: &str) -> Option<String> {
    let idx = haystack.find(marker)?;
    let rest = &haystack[idx + marker.len()..];
    let open = rest.find('"')?;
    let after = &rest[open + 1..];
    let close = after.find('"')?;
    let tok = after[..close].trim();
    if tok.is_empty() {
        None
    } else {
        Some(tok.to_string())
    }
}

fn extract_word_at(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = col.min(chars.len().saturating_sub(1));
    let mut start = idx;
    while start > 0 && (chars[start - 1].is_alphanumeric() || chars[start - 1] == '_') {
        start -= 1;
    }
    let mut end = idx;
    while end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
        end += 1;
    }
    if end > start {
        let w: String = chars[start..end].iter().collect();
        if !w.is_empty() {
            return Some(w);
        }
    }
    None
}

/// Parses a DuckDB `prepare()` error string into a structured `SqlDiagnostic` with exact editor
/// `(row, col)`, concise headline, offending token, and ranked quick-fix candidates combining
/// DuckDB's `Candidate bindings` / `Did you mean` with `strsim::jaro_winkler` typo matching.
pub(crate) fn parse_duckdb_diagnostic(
    err_str: &str,
    stmt_start_row: usize,
    editor_lines: &[String],
    meta: &ExplorerMetadata,
    functions: &[FunctionMeta],
    target_db: &str,
) -> SqlDiagnostic {
    let mut rel_line: usize = 1;
    let mut col: usize = 0;

    // 1. Parse DuckDB `LINE N:\n<sql>\n   ^` caret position (most accurate for Binder/Parser errors)
    let err_lines: Vec<&str> = err_str.lines().collect();
    for (idx, l) in err_lines.iter().enumerate() {
        let trimmed = l.trim();
        if let Some(rest) = trimmed.strip_prefix("LINE ") {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<usize>() {
                rel_line = n.max(1);
                if let Some(caret_line) = err_lines.get(idx + 2) {
                    if let Some(caret_col) = caret_line.find('^') {
                        col = caret_col;
                    }
                }
                break;
            }
        }
    }

    // Fallback: PEG parser `line N, column M`
    if col == 0 {
        let low = err_str.to_ascii_lowercase();
        if let Some(li) = low.find("line ") {
            let rest = &low[li + 5..];
            let ldigits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = ldigits.parse::<usize>() {
                rel_line = n.max(1);
                let after = &rest[ldigits.len()..];
                if let Some(ci) = after.find("col") {
                    let cstr = after[ci + 3..]
                        .trim_start_matches("umn")
                        .trim_start_matches(|c: char| c.is_whitespace() || c == ':');
                    let cdigits: String = cstr.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(c) = cdigits.parse::<usize>() {
                        col = c.saturating_sub(1);
                    }
                }
            }
        }
    }

    let row = (stmt_start_row + rel_line.saturating_sub(1))
        .min(editor_lines.len().saturating_sub(1));

    // 2. Extract offending token
    let mut bad_token = extract_quoted_after(err_str, "Referenced column ")
        .or_else(|| extract_quoted_after(err_str, "syntax error at or near "))
        .or_else(|| extract_quoted_after(err_str, "Ambiguous reference to column name "));

    if bad_token.is_none() {
        for marker in [
            "Table with name ",
            "Scalar Function with name ",
            "Table Function with name ",
            "Catalog with name ",
            "Schema with name ",
        ] {
            if let Some(idx) = err_str.find(marker) {
                let rest = &err_str[idx + marker.len()..];
                let tok: String = rest
                    .trim_start_matches('"')
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
                    .collect();
                if !tok.is_empty() {
                    bad_token = Some(tok);
                    break;
                }
            }
        }
    }

    if bad_token.is_none() {
        if let Some(line_str) = editor_lines.get(row) {
            bad_token = extract_word_at(line_str, col);
        }
    }

    // Refine exact token column on `row` so Jump (F8) and Quick-fix (Alt+.) land cleanly on `bad_token`
    if let (Some(tok), Some(line_str)) = (&bad_token, editor_lines.get(row)) {
        if !line_str
            .chars()
            .skip(col)
            .take(tok.chars().count())
            .collect::<String>()
            .eq_ignore_ascii_case(tok)
        {
            if let Some(byte_pos) = line_str
                .to_ascii_lowercase()
                .find(&tok.to_ascii_lowercase())
            {
                col = line_str[..byte_pos].chars().count();
            }
        }
    }

    // 3. Collect ranked quick-fix suggestions
    let mut fixes: Vec<String> = Vec::new();
    let mut push_fix = |cand: &str| {
        let clean = cand.trim().trim_matches('"').trim_matches('\'');
        if clean.is_empty() {
            return;
        }
        // If DuckDB returns `orders.ClientID` for an unqualified bad token `client_id`, suggest `ClientID`
        let effective = if bad_token
            .as_deref()
            .map(|b| !b.contains('.'))
            .unwrap_or(true)
            && clean.contains('.')
        {
            clean.rsplit('.').next().unwrap_or(clean)
        } else {
            clean
        };
        if !fixes.iter().any(|f| f.eq_ignore_ascii_case(effective)) {
            fixes.push(effective.to_string());
        }
    };

    // Source A: DuckDB `Candidate bindings: "ClientID", "order_id"`
    if let Some(ci) = err_str.find("Candidate bindings:") {
        let rest = &err_str[ci + "Candidate bindings:".len()..];
        let line_only = rest.lines().next().unwrap_or(rest);
        for part in line_only.split(',') {
            push_fix(part);
        }
    }

    // Source B: DuckDB `Did you mean "orders"?` / `Candidate functions: ...`
    if let Some(di) = err_str.find("Did you mean ") {
        let rest = &err_str[di + "Did you mean ".len()..];
        let line_only = rest.lines().next().unwrap_or(rest).trim_end_matches('?');
        for part in line_only.split(',') {
            push_fix(part.trim_end_matches('?'));
        }
    }

    // Source C: Local `strsim::jaro_winkler` fuzzy typo matcher against catalog / functions / keywords
    if let Some(ref bad) = bad_token {
        let bad_low = bad.to_ascii_lowercase();
        let err_low = err_str.to_ascii_lowercase();
        let mut scored: Vec<(f64, String)> = Vec::new();

        if err_low.contains("column") {
            for c in &meta.columns {
                let sim = strsim::jaro_winkler(&bad_low, &c.name.to_ascii_lowercase());
                let bonus = if c.database.eq_ignore_ascii_case(target_db) {
                    0.03
                } else {
                    0.0
                };
                if sim >= 0.72 {
                    scored.push((sim + bonus, c.name.clone()));
                }
            }
        } else if err_low.contains("table") || err_low.contains("catalog") {
            for db in &meta.databases {
                let db_bonus = if db.name.eq_ignore_ascii_case(target_db) {
                    0.03
                } else {
                    0.0
                };
                for t in &db.tables {
                    let sim = strsim::jaro_winkler(&bad_low, &t.name.to_ascii_lowercase());
                    if sim >= 0.72 {
                        scored.push((sim + db_bonus, t.display_name()));
                    }
                }
                for v in &db.views {
                    let sim = strsim::jaro_winkler(&bad_low, &v.name.to_ascii_lowercase());
                    if sim >= 0.72 {
                        scored.push((sim + db_bonus, v.display_name()));
                    }
                }
            }
        } else if err_low.contains("function") {
            for f in functions {
                let sim = strsim::jaro_winkler(&bad_low, &f.name.to_ascii_lowercase());
                if sim >= 0.75 {
                    scored.push((sim, f.name.clone()));
                }
            }
        } else if err_low.contains("syntax error") {
            for &kw in CLAUSE_AND_EXPR_KEYWORDS.iter().chain(STATEMENT_KEYWORDS.iter()) {
                if !kw.contains(' ') {
                    let sim = strsim::jaro_winkler(&bad_low, &kw.to_ascii_lowercase());
                    if sim >= 0.78 {
                        scored.push((sim, kw.to_string()));
                    }
                }
            }
        }

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, cand) in scored.into_iter().take(6) {
            push_fix(&cand);
        }
    }
    fixes.truncate(5);

    // 4. Concise single-line error headline (strip verbose `LINE N:` / `Candidate bindings:` boilerplate)
    let first_line = err_str
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("SQL syntax or binding error");
    let clean_msg = first_line
        .strip_prefix("Binder Error: ")
        .or_else(|| first_line.strip_prefix("Parser Error: "))
        .or_else(|| first_line.strip_prefix("Catalog Error: "))
        .or_else(|| first_line.strip_prefix("Conversion Error: "))
        .unwrap_or(first_line)
        .to_string();

    SqlDiagnostic {
        row,
        col,
        message: clean_msg,
        bad_token,
        fixes,
    }
}

/// Isolates the `;`-delimited SQL statement containing `(cursor_row, cursor_col)` and returns
/// `(full_statement_text, cursor_byte_offset_within_statement)`.
pub(crate) fn isolate_statement_around_cursor(
    lines: &[String],
    cursor_row: usize,
    cursor_col: usize,
) -> (String, usize) {
    let mut full = String::new();
    let mut cursor_byte = 0usize;

    for (r_idx, line) in lines.iter().enumerate() {
        if r_idx > 0 {
            full.push('\n');
        }
        if r_idx == cursor_row {
            let byte_in_line = line
                .char_indices()
                .nth(cursor_col)
                .map(|(b, _)| b)
                .unwrap_or(line.len());
            cursor_byte = full.len() + byte_in_line;
        }
        full.push_str(line);
    }

    // Find statement boundaries using `;` outside strings and comments
    let bytes = full.as_bytes();
    let mut stmt_start = 0usize;
    let mut stmt_end = full.len();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
        } else if in_block_comment {
            if b == b'*' && next == Some(b'/') {
                in_block_comment = false;
                i += 2;
                continue;
            }
        } else if in_single {
            if b == b'\'' {
                if next == Some(b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if in_double {
            if b == b'"' {
                if next == Some(b'"') {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
        } else if b == b'-' && next == Some(b'-') {
            in_line_comment = true;
            i += 2;
            continue;
        } else if b == b'/' && next == Some(b'*') {
            in_block_comment = true;
            i += 2;
            continue;
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b';' {
            if i < cursor_byte {
                stmt_start = i + 1;
            } else {
                stmt_end = i;
                break;
            }
        }
        i += 1;
    }

    let slice = full[stmt_start..stmt_end].to_string();
    let rel_cursor = cursor_byte.saturating_sub(stmt_start).min(slice.len());
    (slice, rel_cursor)
}

/// Simple SQL tokenizer that strips comments/string contents and keeps words, punctuation, and dotted names.
fn tokenize_sql_light(sql: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();

        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '-' && next == Some('-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if c == '\'' {
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            tokens.push("''".to_string());
            continue;
        }
        if c == '"' {
            let mut ident = String::new();
            i += 1;
            while i < chars.len() {
                if chars[i] == '"' {
                    if chars.get(i + 1) == Some(&'"') {
                        ident.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                ident.push(chars[i]);
                i += 1;
            }
            tokens.push(format!("\"{}\"", ident));
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
            continue;
        }
        tokens.push(c.to_string());
        i += 1;
    }
    tokens
}

fn unquote_ident(tok: &str) -> String {
    if tok.starts_with('"') && tok.ends_with('"') && tok.len() >= 2 {
        tok[1..tok.len() - 1].replace("\"\"", "\"")
    } else {
        tok.to_string()
    }
}

fn is_ident_token(tok: &str) -> bool {
    if tok.starts_with('"') && tok.ends_with('"') && tok.len() >= 2 {
        return true;
    }
    tok.chars()
        .next()
        .map(|c| c.is_alphabetic() || c == '_')
        .unwrap_or(false)
}

fn is_non_alias_keyword(tok: &str) -> bool {
    let up = tok.to_ascii_uppercase();
    NON_ALIAS_KEYWORDS.contains(&up.as_str())
}

/// Extracts CTE names and simple top-level projected column names from `WITH ... AS (...)`.
pub(crate) fn extract_ctes(statement: &str) -> Vec<CteInfo> {
    let tokens = tokenize_sql_light(statement);
    let mut ctes = Vec::new();
    let mut i = 0usize;

    while i < tokens.len() {
        if tokens[i].eq_ignore_ascii_case("WITH") {
            i += 1;
            if i < tokens.len() && tokens[i].eq_ignore_ascii_case("RECURSIVE") {
                i += 1;
            }
            loop {
                if i >= tokens.len() || !is_ident_token(&tokens[i]) {
                    break;
                }
                let cte_name = unquote_ident(&tokens[i]);
                i += 1;

                // Optional explicit column list: WITH cte (col1, col2) AS (...)
                let mut explicit_cols = Vec::new();
                if i < tokens.len() && tokens[i] == "(" {
                    i += 1;
                    while i < tokens.len() && tokens[i] != ")" {
                        if tokens[i] != "," && is_ident_token(&tokens[i]) {
                            explicit_cols.push(unquote_ident(&tokens[i]));
                        }
                        i += 1;
                    }
                    if i < tokens.len() && tokens[i] == ")" {
                        i += 1;
                    }
                }

                if i < tokens.len() && tokens[i].eq_ignore_ascii_case("AS") {
                    i += 1;
                } else {
                    break;
                }

                // Skip optional MATERIALIZED / NOT MATERIALIZED
                if i < tokens.len() && tokens[i].eq_ignore_ascii_case("NOT") {
                    i += 1;
                }
                if i < tokens.len() && tokens[i].eq_ignore_ascii_case("MATERIALIZED") {
                    i += 1;
                }

                if i >= tokens.len() || tokens[i] != "(" {
                    break;
                }
                let body_start = i + 1;
                let mut depth = 0usize;
                while i < tokens.len() {
                    if tokens[i] == "(" {
                        depth += 1;
                    } else if tokens[i] == ")" {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    i += 1;
                }
                let body_end = i.min(tokens.len());
                if i < tokens.len() && tokens[i] == ")" {
                    i += 1;
                }

                let cols = if !explicit_cols.is_empty() {
                    explicit_cols
                } else {
                    extract_select_projection_columns(&tokens[body_start..body_end])
                };
                ctes.push(CteInfo {
                    name: cte_name,
                    columns: cols,
                });

                if i < tokens.len() && tokens[i] == "," {
                    i += 1;
                    continue;
                }
                break;
            }
        } else {
            i += 1;
        }
    }
    ctes
}

/// Extracts simple projected column names / `AS alias` from a CTE's top-level `SELECT ... FROM`.
fn extract_select_projection_columns(tokens: &[String]) -> Vec<String> {
    let Some(sel_pos) = tokens.iter().position(|t| t.eq_ignore_ascii_case("SELECT")) else {
        return Vec::new();
    };
    let mut i = sel_pos + 1;
    if i < tokens.len() && tokens[i].eq_ignore_ascii_case("DISTINCT") {
        i += 1;
    }
    let mut cols = Vec::new();
    let mut expr_tokens: Vec<&str> = Vec::new();
    let mut depth = 0usize;

    let flush_expr = |expr: &mut Vec<&str>, out: &mut Vec<String>| {
        if expr.is_empty() {
            return;
        }
        // Look for explicit top-level `AS <alias>`
        if let Some(as_idx) = expr.iter().rposition(|t| t.eq_ignore_ascii_case("AS")) {
            if let Some(alias) = expr.get(as_idx + 1) {
                if is_ident_token(alias) {
                    let clean = unquote_ident(alias);
                    if !out.iter().any(|c| c.eq_ignore_ascii_case(&clean)) {
                        out.push(clean);
                    }
                    expr.clear();
                    return;
                }
            }
        }
        // Otherwise take trailing identifier (e.g. `o.total_amount` -> `total_amount`, `col` -> `col`)
        if let Some(last) = expr.last() {
            if *last != "*" && is_ident_token(last) && !is_non_alias_keyword(last) {
                let clean = unquote_ident(last);
                if !out.iter().any(|c| c.eq_ignore_ascii_case(&clean)) {
                    out.push(clean);
                }
            }
        }
        expr.clear();
    };

    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "(" {
            depth += 1;
        } else if tok == ")" {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            if tok.eq_ignore_ascii_case("FROM")
                || tok.eq_ignore_ascii_case("WHERE")
                || tok.eq_ignore_ascii_case("UNION")
            {
                break;
            }
            if tok == "," {
                flush_expr(&mut expr_tokens, &mut cols);
                i += 1;
                continue;
            }
        }
        if depth == 0 {
            expr_tokens.push(tok);
        }
        i += 1;
    }
    flush_expr(&mut expr_tokens, &mut cols);
    cols
}

/// Extracts all table references and aliases from `FROM` and `JOIN` clauses across `statement`.
pub(crate) fn extract_table_refs(statement: &str) -> Vec<TableRef> {
    let tokens = tokenize_sql_light(statement);
    let mut refs = Vec::new();
    let mut i = 0usize;

    while i < tokens.len() {
        let up = tokens[i].to_ascii_uppercase();
        if up == "FROM" || up == "JOIN" || up == "UPDATE" || up == "INTO" {
            i += 1;
            loop {
                if i >= tokens.len() {
                    break;
                }
                // Skip subquery `(SELECT ...)` in FROM/JOIN
                if tokens[i] == "(" {
                    let mut depth = 0usize;
                    while i < tokens.len() {
                        if tokens[i] == "(" {
                            depth += 1;
                        } else if tokens[i] == ")" {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        i += 1;
                    }
                    // Skip optional alias after subquery
                    if i < tokens.len() && tokens[i].eq_ignore_ascii_case("AS") {
                        i += 1;
                    }
                    if i < tokens.len() && is_ident_token(&tokens[i]) && !is_non_alias_keyword(&tokens[i]) {
                        i += 1;
                    }
                    break;
                }

                if !is_ident_token(&tokens[i]) || is_non_alias_keyword(&tokens[i]) {
                    break;
                }

                // Read 1..=3 dot-separated identifier parts (db.schema.table)
                let mut parts = vec![unquote_ident(&tokens[i])];
                i += 1;
                while i + 1 < tokens.len() && tokens[i] == "." && is_ident_token(&tokens[i + 1]) {
                    parts.push(unquote_ident(&tokens[i + 1]));
                    i += 2;
                }

                // Skip table-valued function call `read_parquet(...)`
                if i < tokens.len() && tokens[i] == "(" {
                    let mut depth = 0usize;
                    while i < tokens.len() {
                        if tokens[i] == "(" {
                            depth += 1;
                        } else if tokens[i] == ")" {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        i += 1;
                    }
                    break;
                }

                // Optional DuckLake time-travel `AT (VERSION => ...)` before alias
                if i + 1 < tokens.len()
                    && tokens[i].eq_ignore_ascii_case("AT")
                    && tokens[i + 1] == "("
                {
                    i += 1;
                    let mut depth = 0usize;
                    while i < tokens.len() {
                        if tokens[i] == "(" {
                            depth += 1;
                        } else if tokens[i] == ")" {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        i += 1;
                    }
                }

                // Optional `AS alias` or bare `alias`
                let mut alias = None;
                if i < tokens.len() && tokens[i].eq_ignore_ascii_case("AS") {
                    i += 1;
                    if i < tokens.len() && is_ident_token(&tokens[i]) {
                        alias = Some(unquote_ident(&tokens[i]));
                        i += 1;
                    }
                } else if i < tokens.len()
                    && is_ident_token(&tokens[i])
                    && !is_non_alias_keyword(&tokens[i])
                {
                    alias = Some(unquote_ident(&tokens[i]));
                    i += 1;
                }

                let (database, schema, table) = match parts.len() {
                    1 => (None, None, parts.remove(0)),
                    2 => {
                        let p0 = parts.remove(0);
                        let p1 = parts.remove(0);
                        // Ambiguous `a.b`: resolved dynamically against catalogs/schemas during lookup
                        (Some(p0), None, p1)
                    }
                    _ => {
                        let p0 = parts.remove(0);
                        let p1 = parts.remove(0);
                        let p2 = parts.remove(0);
                        (Some(p0), Some(p1), p2)
                    }
                };
                refs.push(TableRef {
                    database,
                    schema,
                    table,
                    alias,
                });

                // Support comma joins (`FROM a, b`)
                if up == "FROM" && i < tokens.len() && tokens[i] == "," {
                    i += 1;
                    continue;
                }
                break;
            }
        } else {
            i += 1;
        }
    }

    refs
}

/// Detects the SQL clause governing the cursor position based on tokens before the cursor.
pub(crate) fn detect_sql_clause(statement_before_cursor: &str) -> SqlClause {
    let tokens = tokenize_sql_light(statement_before_cursor);
    if tokens.is_empty() {
        return SqlClause::General;
    }

    // Walk backwards to the nearest clause keyword at the current paren nesting level
    let mut paren_depth: i32 = 0;
    let mut i = tokens.len();
    while i > 0 {
        i -= 1;
        let tok = tokens[i].as_str();
        if tok == ")" {
            paren_depth += 1;
            continue;
        }
        if tok == "(" {
            if paren_depth > 0 {
                paren_depth -= 1;
                continue;
            }
            // Cursor is inside this open paren — check if it's a subquery SELECT/FROM
            return SqlClause::SelectExpr;
        }
        if paren_depth > 0 {
            continue;
        }

        let up = tok.to_ascii_uppercase();
        match up.as_str() {
            "FROM" | "JOIN" | "INTO" | "UPDATE" | "TABLE" | "DESCRIBE" | "SUMMARIZE" => {
                return SqlClause::FromJoin;
            }
            "SELECT" | "RETURNING" => return SqlClause::SelectExpr,
            "WHERE" | "ON" | "HAVING" | "QUALIFY" | "WHEN" | "THEN" | "ELSE" => {
                return SqlClause::WhereOn;
            }
            "SET" => return SqlClause::SetClause,
            "BY" => {
                if i > 0 {
                    let prev = tokens[i - 1].to_ascii_uppercase();
                    if matches!(prev.as_str(), "GROUP" | "ORDER" | "PARTITION") {
                        return SqlClause::GroupOrder;
                    }
                }
            }
            "GROUP" | "ORDER" => return SqlClause::GroupOrder,
            _ => {}
        }
    }
    SqlClause::General
}

/// Resolves columns from `meta.columns` matching a `TableRef` (handling 1-, 2-, and 3-part names).
fn columns_for_table_ref<'a>(
    tref: &TableRef,
    meta: &'a ExplorerMetadata,
    target_db: &str,
) -> Vec<&'a ColumnMeta> {
    let exact: Vec<&ColumnMeta> = meta
        .columns
        .iter()
        .filter(|c| {
            if !c.table.eq_ignore_ascii_case(&tref.table) {
                return false;
            }
            match (&tref.database, &tref.schema) {
                (Some(db), Some(sch)) => {
                    c.database.eq_ignore_ascii_case(db) && c.schema.eq_ignore_ascii_case(sch)
                }
                (Some(db_or_sch), None) => {
                    c.database.eq_ignore_ascii_case(db_or_sch)
                        || c.schema.eq_ignore_ascii_case(db_or_sch)
                }
                (None, Some(sch)) => c.schema.eq_ignore_ascii_case(sch),
                (None, None) => true,
            }
        })
        .collect();

    if exact.is_empty() || tref.database.is_some() || target_db.is_empty() {
        return exact;
    }

    // Prefer columns from the active tab database if multiple catalogs share the table name
    let active_only: Vec<&ColumnMeta> = exact
        .iter()
        .copied()
        .filter(|c| c.database.eq_ignore_ascii_case(target_db))
        .collect();
    if !active_only.is_empty() {
        active_only
    } else {
        exact
    }
}

fn quote_if_needed(ident: &str) -> String {
    let simple = !ident.is_empty()
        && ident
            .chars()
            .next()
            .map(|c| c.is_ascii_alphabetic() || c == '_')
            .unwrap_or(false)
        && ident
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    if simple {
        ident.to_string()
    } else {
        format!("\"{}\"", ident.replace('"', "\"\""))
    }
}

/// Parsed context when the cursor is inside `[col] [NOT] IN (...)`.
#[derive(Clone, Debug)]
struct InClauseContext {
    qualifier: Option<String>,
    column: String,
    filter_text: String,
    replace_len: usize,
    already_used: Vec<String>,
}

/// Detects whether `before_cursor` ends inside an unclosed `[col] [NOT] IN (...)` list.
fn detect_in_clause_target(before_cursor: &str) -> Option<InClauseContext> {
    let bytes = before_cursor.as_bytes();
    let mut in_single = false;

    // Forward scan to accurately track quotes & stack of unclosed '(' positions
    let mut paren_stack: Vec<usize> = Vec::new();
    let mut i = 0usize;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
        } else if in_block_comment {
            if b == b'*' && next == Some(b'/') {
                in_block_comment = false;
                i += 2;
                continue;
            }
        } else if in_single {
            if b == b'\'' {
                if next == Some(b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if b == b'-' && next == Some(b'-') {
            in_line_comment = true;
            i += 2;
            continue;
        } else if b == b'/' && next == Some(b'*') {
            in_block_comment = true;
            i += 2;
            continue;
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'(' {
            paren_stack.push(i);
        } else if b == b')' {
            paren_stack.pop();
        }
        i += 1;
    }
    if in_line_comment || in_block_comment {
        return None;
    }
    let open_pos = paren_stack.last().copied()?;

    // Check that tokens immediately before `(` end with `<col> [NOT] IN`
    let before_paren = &before_cursor[..open_pos];
    let tokens = tokenize_sql_light(before_paren);
    if tokens.len() < 2 {
        return None;
    }
    let mut idx = tokens.len() - 1;
    if !tokens[idx].eq_ignore_ascii_case("IN") {
        return None;
    }
    if idx == 0 {
        return None;
    }
    idx -= 1;
    if tokens[idx].eq_ignore_ascii_case("NOT") {
        if idx == 0 {
            return None;
        }
        idx -= 1;
    }
    if !is_ident_token(&tokens[idx]) || is_non_alias_keyword(&tokens[idx]) {
        return None;
    }
    let column = unquote_ident(&tokens[idx]);
    let qualifier = if idx >= 2 && tokens[idx - 1] == "." && is_ident_token(&tokens[idx - 2]) {
        Some(unquote_ident(&tokens[idx - 2]))
    } else {
        None
    };

    // Parse items already typed inside `IN (...` up to cursor
    let inside = &before_cursor[open_pos + 1..];
    // Don't mistake a subquery `IN (SELECT ...)` for a value list
    if inside.trim_start().to_ascii_uppercase().starts_with("SELECT") {
        return None;
    }

    let mut segments: Vec<&str> = Vec::new();
    let mut seg_start = 0usize;
    let mut q_single = false;
    let ib = inside.as_bytes();
    let mut j = 0usize;
    while j < ib.len() {
        if q_single {
            if ib[j] == b'\'' {
                if ib.get(j + 1) == Some(&b'\'') {
                    j += 2;
                    continue;
                }
                q_single = false;
            }
        } else if ib[j] == b'\'' {
            q_single = true;
        } else if ib[j] == b',' {
            segments.push(&inside[seg_start..j]);
            seg_start = j + 1;
        }
        j += 1;
    }
    let trailing_raw = &inside[seg_start..];
    let already_used: Vec<String> = segments
        .into_iter()
        .map(|s| s.trim().trim_matches('\'').replace("''", "'"))
        .filter(|s| !s.is_empty())
        .collect();

    let trimmed_trailing = trailing_raw.trim_start();
    let replace_len = trimmed_trailing.chars().count();
    let filter_text = trimmed_trailing.trim_matches('\'').replace("''", "'");

    Some(InClauseContext {
        qualifier,
        column,
        filter_text,
        replace_len,
        already_used,
    })
}

/// Detects whether `before_cursor` ends right after `WHERE/HAVING/QUALIFY/AND/OR <col> = `
/// (or `!= ` / `<> `), excluding `JOIN ... ON` comparisons and dotted column prefixes (`b.`).
fn detect_equality_value_target(before_cursor: &str) -> Option<InClauseContext> {
    // Forward scan to find the last top-level `=`, `!=`, or `<>` outside comments and completed strings
    let bytes = before_cursor.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut paren_depth: i32 = 0;
    let mut last_op: Option<(usize, usize)> = None; // (op_start, op_end)

    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
        } else if in_block_comment {
            if b == b'*' && next == Some(b'/') {
                in_block_comment = false;
                i += 2;
                continue;
            }
        } else if in_single {
            if b == b'\'' {
                if next == Some(b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if in_double {
            if b == b'"' {
                if next == Some(b'"') {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
        } else if b == b'-' && next == Some(b'-') {
            in_line_comment = true;
            i += 2;
            continue;
        } else if b == b'/' && next == Some(b'*') {
            in_block_comment = true;
            i += 2;
            continue;
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
        } else if paren_depth == 0 {
            if b == b'!' && next == Some(b'=') {
                last_op = Some((i, i + 2));
                i += 2;
                continue;
            } else if b == b'<' && next == Some(b'>') {
                last_op = Some((i, i + 2));
                i += 2;
                continue;
            } else if b == b'=' {
                let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
                let is_compound = matches!(prev, Some(b'<') | Some(b'>') | Some(b'!') | Some(b'='))
                    || matches!(next, Some(b'>') | Some(b'='));
                if !is_compound {
                    last_op = Some((i, i + 1));
                }
            }
        }
        i += 1;
    }

    if in_line_comment || in_block_comment {
        return None;
    }
    let (op_start, op_end) = last_op?;
    let after_op = &before_cursor[op_end..];

    // Require at least one space after `=` / `!=` / `<>` (activates cleanly after `= `)
    if !after_op.starts_with(char::is_whitespace) {
        return None;
    }

    let trimmed = after_op.trim_start();
    if trimmed.is_empty() {
        // Cursor is right after `= ` -> ready to suggest values!
    } else if trimmed.starts_with('\'') {
        // Inside an open single-quoted value like `= 'pe` (once closed with trailing `'`, stop)
        if !in_single {
            return None;
        }
    } else {
        // Unquoted partial value: disallow whitespace (already moved past value) and dots (let `alias.` work!)
        if trimmed.contains(char::is_whitespace) || trimmed.contains('.') || trimmed.contains('(') {
            return None;
        }
    }

    // Do NOT hijack `JOIN ... ON a.id = ` (keep join column completion there!)
    let before_op = &before_cursor[..op_start];
    let before_tokens = tokenize_sql_light(before_op);
    if before_tokens.is_empty() {
        return None;
    }
    // Walk backwards from before_op to verify the governing clause is WHERE/HAVING/QUALIFY (not ON!)
    let mut governing_is_filter = false;
    let mut d = 0i32;
    for tok in before_tokens.iter().rev() {
        if tok == ")" {
            d += 1;
            continue;
        }
        if tok == "(" {
            if d > 0 {
                d -= 1;
                continue;
            }
            break;
        }
        if d > 0 {
            continue;
        }
        let u = tok.to_ascii_uppercase();
        if matches!(u.as_str(), "WHERE" | "HAVING" | "QUALIFY") {
            governing_is_filter = true;
            break;
        }
        if matches!(u.as_str(), "ON" | "SELECT" | "FROM" | "JOIN" | "SET") {
            return None;
        }
    }
    if !governing_is_filter {
        return None;
    }

    // Extract `[qualifier.]column` immediately before the operator
    let idx = before_tokens.len() - 1;
    if !is_ident_token(&before_tokens[idx]) || is_non_alias_keyword(&before_tokens[idx]) {
        return None;
    }
    let column = unquote_ident(&before_tokens[idx]);
    let qualifier = if idx >= 2
        && before_tokens[idx - 1] == "."
        && is_ident_token(&before_tokens[idx - 2])
    {
        Some(unquote_ident(&before_tokens[idx - 2]))
    } else {
        None
    };

    let replace_len = trimmed.chars().count();
    let filter_text = trimmed.trim_matches('\'').replace("''", "'");

    Some(InClauseContext {
        qualifier,
        column,
        filter_text,
        replace_len,
        already_used: Vec::new(),
    })
}

fn resolve_in_clause_column<'a>(
    ctx: &InClauseContext,
    table_refs: &[TableRef],
    meta: &'a ExplorerMetadata,
    target_db: &str,
) -> Option<&'a ColumnMeta> {
    if let Some(ref qual) = ctx.qualifier {
        if let Some(tref) = table_refs.iter().find(|r| {
            r.alias
                .as_deref()
                .map(|a| a.eq_ignore_ascii_case(qual))
                .unwrap_or(false)
                || r.table.eq_ignore_ascii_case(qual)
        }) {
            if let Some(col) = columns_for_table_ref(tref, meta, target_db)
                .into_iter()
                .find(|c| c.name.eq_ignore_ascii_case(&ctx.column))
            {
                return Some(col);
            }
        }
        return meta
            .columns
            .iter()
            .find(|c| c.table.eq_ignore_ascii_case(qual) && c.name.eq_ignore_ascii_case(&ctx.column));
    }

    // Unqualified column: search tables referenced in the active statement first
    for tref in table_refs {
        if let Some(col) = columns_for_table_ref(tref, meta, target_db)
            .into_iter()
            .find(|c| c.name.eq_ignore_ascii_case(&ctx.column))
        {
            return Some(col);
        }
    }
    None
}

/// Formats a sampled string value as a SQL literal based on column data type (quoting strings/dates/UUIDs,
/// leaving numeric and boolean values unquoted).
pub(crate) fn format_sql_value_literal(value: &str, data_type: &str) -> String {
    let up = data_type.trim().to_ascii_uppercase();
    let base = up
        .split(|c: char| c == '(' || c == '[' || c.is_whitespace())
        .next()
        .unwrap_or(&up);
    let is_unquoted = matches!(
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
            | "BOOLEAN"
            | "BOOL"
    );
    if is_unquoted {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "''"))
    }
}

/// Context when the cursor sits inside a `JOIN ... ON <partial>` condition.
#[derive(Clone, Debug)]
struct JoinOnContext {
    typed_after_on: String,
    replace_len: usize,
}

/// Detects whether `before_cursor` is actively writing a `JOIN ... ON <expr>` condition
/// (returning `Some` right after `ON ` or while typing the first comparison inside `ON`).
fn detect_join_on_context(before_cursor: &str) -> Option<JoinOnContext> {
    // Only consider the segment after the last top-level ON keyword if preceded by a JOIN
    let up = before_cursor.to_ascii_uppercase();
    if !up.contains("JOIN") {
        return None;
    }

    // Find last word-boundary `ON` followed by whitespace (not inside a word like `ACTION` or `JSON`)
    let bytes = up.as_bytes();
    let mut last_on_end: Option<usize> = None;
    let mut i = 0usize;
    while i + 2 <= bytes.len() {
        if &bytes[i..i + 2] == b"ON" {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
            let next_ok = i + 2 < bytes.len() && bytes[i + 2].is_ascii_whitespace();
            if prev_ok && next_ok {
                last_on_end = Some(i + 2);
            }
        }
        i += 1;
    }
    let on_end = last_on_end?;
    let after_on = &before_cursor[on_end..];

    // If a subsequent clause keyword or `=` already appeared, we're past the initial ON suggestion
    let after_tokens = tokenize_sql_light(after_on);
    if after_tokens.iter().any(|t| {
        let u = t.to_ascii_uppercase();
        matches!(
            u.as_str(),
            "WHERE" | "GROUP" | "ORDER" | "HAVING" | "QUALIFY" | "LIMIT" | "JOIN" | "UNION" | "="
        )
    }) {
        return None;
    }

    // Make sure a `JOIN` actually preceded this `ON`
    let before_on_tokens = tokenize_sql_light(&before_cursor[..on_end.saturating_sub(2)]);
    if !before_on_tokens
        .iter()
        .any(|t| t.eq_ignore_ascii_case("JOIN"))
    {
        return None;
    }

    let trimmed = after_on.trim_start();
    Some(JoinOnContext {
        typed_after_on: trimmed.to_string(),
        replace_len: trimmed.chars().count(),
    })
}

fn type_family(data_type: &str) -> &'static str {
    let up = data_type.trim().to_ascii_uppercase();
    let base = up
        .split(|c: char| c == '(' || c == '[' || c.is_whitespace())
        .next()
        .unwrap_or(&up);
    if matches!(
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
    ) {
        "int"
    } else if matches!(base, "VARCHAR" | "TEXT" | "CHAR" | "STRING") {
        "str"
    } else if base == "UUID" {
        "uuid"
    } else if matches!(base, "DATE" | "TIMESTAMP" | "TIMESTAMPTZ") {
        "date"
    } else {
        "other"
    }
}

fn singularize_table_name(name: &str) -> String {
    let mut s = name.to_ascii_lowercase();
    for prefix in ["dim_", "fact_", "stg_", "raw_", "mart_", "tbl_"] {
        if let Some(stripped) = s.strip_prefix(prefix) {
            if !stripped.is_empty() {
                s = stripped.to_string();
                break;
            }
        }
    }
    if s.len() > 3 && s.ends_with("ies") {
        format!("{}y", &s[..s.len() - 3])
    } else if s.len() > 2 && s.ends_with('s') && !s.ends_with("ss") {
        s[..s.len() - 1].to_string()
    } else {
        s
    }
}

fn is_generic_non_join_column(col: &str) -> bool {
    matches!(
        col.to_ascii_lowercase().as_str(),
        "created_at"
            | "updated_at"
            | "deleted_at"
            | "inserted_at"
            | "modified_at"
            | "created_by"
            | "updated_by"
            | "notes"
            | "description"
            | "comment"
            | "comments"
            | "status"
            | "active"
            | "is_active"
            | "name"
    )
}

fn table_ref_qualifier(tref: &TableRef) -> String {
    if let Some(ref alias) = tref.alias {
        quote_if_needed(alias)
    } else {
        quote_if_needed(&tref.table)
    }
}

/// Generates smart `JOIN ... ON` condition suggestions comparing all preceding left tables against
/// the newly joined right table using:
/// 1) Declared FOREIGN KEY constraints (`🔗 FK join`)
/// 2) Exact shared column names with compatible types (`⚡ matching key` / `matching col`)
/// 3) Singularized table-name `_id` heuristics (`orders.customer_id = customers.id`)
fn generate_join_on_suggestions(
    table_refs: &[TableRef],
    ctes: &[CteInfo],
    meta: &ExplorerMetadata,
    target_db: &str,
    typed_after_on: &str,
) -> Vec<CompletionItem> {
    if table_refs.len() < 2 {
        return Vec::new();
    }
    let right_ref = &table_refs[table_refs.len() - 1];
    let left_refs = &table_refs[..table_refs.len() - 1];
    let right_qual = table_ref_qualifier(right_ref);

    let cols_for_ref = |tref: &TableRef| -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = columns_for_table_ref(tref, meta, target_db)
            .into_iter()
            .map(|c| (c.name.clone(), c.data_type.clone()))
            .collect();
        if out.is_empty() {
            if let Some(cte) = ctes.iter().find(|c| c.name.eq_ignore_ascii_case(&tref.table)) {
                out = cte
                    .columns
                    .iter()
                    .map(|col| (col.clone(), String::new()))
                    .collect();
            }
        }
        out
    };

    let right_cols = cols_for_ref(right_ref);
    let right_sing = singularize_table_name(&right_ref.table);
    let mut results = Vec::new();
    let mut seen = HashSet::new();

    for left_ref in left_refs.iter().rev() {
        let left_qual = table_ref_qualifier(left_ref);
        let left_cols = cols_for_ref(left_ref);
        let left_sing = singularize_table_name(&left_ref.table);

        // Tier 1: Declared FOREIGN KEY constraints in either direction
        for fk in &meta.foreign_keys {
            let (l_col, r_col) = if fk.from_table.eq_ignore_ascii_case(&left_ref.table)
                && fk.to_table.eq_ignore_ascii_case(&right_ref.table)
            {
                (&fk.from_column, &fk.to_column)
            } else if fk.from_table.eq_ignore_ascii_case(&right_ref.table)
                && fk.to_table.eq_ignore_ascii_case(&left_ref.table)
            {
                (&fk.to_column, &fk.from_column)
            } else {
                continue;
            };
            let expr = format!(
                "{}.{} = {}.{}",
                left_qual,
                quote_if_needed(l_col),
                right_qual,
                quote_if_needed(r_col)
            );
            if let Some(ms) = fuzzy_match_score(&expr, typed_after_on) {
                if seen.insert(expr.to_ascii_lowercase()) {
                    results.push(CompletionItem {
                        label: expr.clone(),
                        insert_text: expr.clone(),
                        cursor_back: 0,
                        kind: CompletionKind::JoinCondition,
                        detail: "FK join".to_string(),
                        footer: format!(
                            "Foreign key join: {}.{} -> {}.{}",
                            fk.from_table, fk.from_column, fk.to_table, fk.to_column
                        ),
                        score: ms - 30,
                        is_hint: false,
                    });
                }
            }
        }

        // Tier 2: Shared column names between left & right table
        for (l_name, l_type) in &left_cols {
            for (r_name, r_type) in &right_cols {
                if !l_name.eq_ignore_ascii_case(r_name) {
                    continue;
                }
                if !l_type.is_empty()
                    && !r_type.is_empty()
                    && type_family(l_type) != type_family(r_type)
                {
                    continue;
                }
                let low = l_name.to_ascii_lowercase();
                let is_key_like = low == "id"
                    || low.ends_with("_id")
                    || low.ends_with("_key")
                    || low.ends_with("_code")
                    || low.ends_with("_num");
                let base_score = if is_key_like {
                    -20
                } else if is_generic_non_join_column(&low) {
                    15
                } else {
                    -8
                };
                let expr = format!(
                    "{}.{} = {}.{}",
                    left_qual,
                    quote_if_needed(l_name),
                    right_qual,
                    quote_if_needed(r_name)
                );
                if let Some(ms) = fuzzy_match_score(&expr, typed_after_on) {
                    if seen.insert(expr.to_ascii_lowercase()) {
                        results.push(CompletionItem {
                            label: expr.clone(),
                            insert_text: expr.clone(),
                            cursor_back: 0,
                            kind: CompletionKind::JoinCondition,
                            detail: if is_key_like {
                                "matching key".to_string()
                            } else {
                                "shared col".to_string()
                            },
                            footer: format!(
                                "Join on shared column '{}' ({} = {})",
                                l_name, left_ref.table, right_ref.table
                            ),
                            score: ms + base_score,
                            is_hint: false,
                        });
                    }
                }
            }
        }

        // Tier 3: Singularized table-name + `_id` heuristic (`o.customer_id = c.id` or `c.id = o.customer_id`)
        let right_has_id = right_cols.iter().find(|(n, _)| n.eq_ignore_ascii_case("id"));
        if let Some((r_id_name, r_id_type)) = right_has_id {
            let target_fk_a = format!("{}_id", right_sing);
            let target_fk_b = format!("{}_id", right_ref.table.to_ascii_lowercase());
            for (l_name, l_type) in &left_cols {
                let l_low = l_name.to_ascii_lowercase();
                if (l_low == target_fk_a || l_low == target_fk_b)
                    && (l_type.is_empty()
                        || r_id_type.is_empty()
                        || type_family(l_type) == type_family(r_id_type))
                {
                    let expr = format!(
                        "{}.{} = {}.{}",
                        left_qual,
                        quote_if_needed(l_name),
                        right_qual,
                        quote_if_needed(r_id_name)
                    );
                    if let Some(ms) = fuzzy_match_score(&expr, typed_after_on) {
                        if seen.insert(expr.to_ascii_lowercase()) {
                            results.push(CompletionItem {
                                label: expr.clone(),
                                insert_text: expr.clone(),
                                cursor_back: 0,
                                kind: CompletionKind::JoinCondition,
                                detail: "key match".to_string(),
                                footer: format!(
                                    "Key heuristic: {}.{} -> {}.{}",
                                    left_ref.table, l_name, right_ref.table, r_id_name
                                ),
                                score: ms - 16,
                                is_hint: false,
                            });
                        }
                    }
                }
            }
        }

        let left_has_id = left_cols.iter().find(|(n, _)| n.eq_ignore_ascii_case("id"));
        if let Some((l_id_name, l_id_type)) = left_has_id {
            let target_fk_a = format!("{}_id", left_sing);
            let target_fk_b = format!("{}_id", left_ref.table.to_ascii_lowercase());
            for (r_name, r_type) in &right_cols {
                let r_low = r_name.to_ascii_lowercase();
                if (r_low == target_fk_a || r_low == target_fk_b)
                    && (r_type.is_empty()
                        || l_id_type.is_empty()
                        || type_family(r_type) == type_family(l_id_type))
                {
                    let expr = format!(
                        "{}.{} = {}.{}",
                        left_qual,
                        quote_if_needed(l_id_name),
                        right_qual,
                        quote_if_needed(r_name)
                    );
                    if let Some(ms) = fuzzy_match_score(&expr, typed_after_on) {
                        if seen.insert(expr.to_ascii_lowercase()) {
                            results.push(CompletionItem {
                                label: expr.clone(),
                                insert_text: expr.clone(),
                                cursor_back: 0,
                                kind: CompletionKind::JoinCondition,
                                detail: "key match".to_string(),
                                footer: format!(
                                    "Key heuristic: {}.{} -> {}.{}",
                                    left_ref.table, l_id_name, right_ref.table, r_name
                                ),
                                score: ms - 16,
                                is_hint: false,
                            });
                        }
                    }
                }
            }
        }
    }

    results.sort_by(|a, b| a.score.cmp(&b.score).then_with(|| a.label.cmp(&b.label)));
    results
}

/// Core completion generator: returns `(replace_len_in_chars, ranked_items)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_completions(
    lines: &[String],
    cursor_row: usize,
    cursor_col: usize,
    token: &str,
    meta: &ExplorerMetadata,
    functions: &[FunctionMeta],
    target_db: &str,
    pending_attachments: &[PendingWorkspaceNode],
    failed_attachments: &[FailedAttachment],
) -> (usize, Vec<CompletionItem>) {
    let (statement, rel_cursor) = isolate_statement_around_cursor(lines, cursor_row, cursor_col);
    let before_cursor = &statement[..rel_cursor];
    let clause = detect_sql_clause(before_cursor);
    let ctes = extract_ctes(&statement);
    let table_refs = extract_table_refs(&statement);

    // Smart `JOIN ... ON ` condition suggestions (Tier 1 FK + Tier 2 shared col + Tier 3 key heuristic)
    if let Some(join_ctx) = detect_join_on_context(before_cursor) {
        let before_refs = extract_table_refs(before_cursor);
        let refs_for_join = if before_refs.len() >= 2 {
            &before_refs
        } else {
            &table_refs
        };
        let mut join_items = generate_join_on_suggestions(
            refs_for_join,
            &ctes,
            meta,
            target_db,
            &join_ctx.typed_after_on,
        );
        if !join_items.is_empty() {
            // If user hasn't typed a dotted prefix yet (e.g. `ON ` or `ON o`), return join suggestions
            // directly at the top so pressing Tab immediately inserts the full `o.customer_id = c.id`!
            if !token.contains('.') {
                join_items.truncate(15);
                return (join_ctx.replace_len, join_items);
            }
        }
    }

    let mut items: Vec<CompletionItem> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    // Split dotted token: `a.b.c` -> parent = ["a", "b"], leaf = "c"
    let parts: Vec<&str> = token.split('.').collect();
    let (parent_raw, leaf) = if parts.len() > 1 {
        (&parts[..parts.len() - 1], parts[parts.len() - 1])
    } else {
        (&[][..], token)
    };
    let clean_leaf = leaf.trim_start_matches('"');
    let replace_len = leaf.chars().count();

    if !parent_raw.is_empty() {
        let parent: Vec<String> = parent_raw.iter().map(|s| unquote_ident(s)).collect();

        // 1. Single-segment prefix: check lazy/connecting/offline workspace catalogs first
        if parent.len() == 1 {
            let p0 = &parent[0];
            if let Some(pending) = pending_attachments
                .iter()
                .find(|p| p.entry.alias.eq_ignore_ascii_case(p0))
            {
                let (label, detail, footer) = match pending.state {
                    PendingAttachState::Lazy => (
                        format!("💤 {} (lazy catalog)", pending.entry.alias),
                        "not connected".to_string(),
                        format!(
                            "Catalog '{}' is lazy — focus Explorer (Tab) and press Enter or Shift+A to connect.",
                            pending.entry.alias
                        ),
                    ),
                    PendingAttachState::Connecting => (
                        format!("⏳ {} (connecting...)", pending.entry.alias),
                        "connecting".to_string(),
                        format!(
                            "Catalog '{}' is connecting in the background — columns will appear once mounted.",
                            pending.entry.alias
                        ),
                    ),
                    PendingAttachState::Waiting => (
                        format!("○ {} (waiting...)", pending.entry.alias),
                        "queued".to_string(),
                        format!(
                            "Catalog '{}' is queued to connect in the background.",
                            pending.entry.alias
                        ),
                    ),
                };
                return (
                    replace_len,
                    vec![CompletionItem {
                        label,
                        insert_text: String::new(),
                        cursor_back: 0,
                        kind: CompletionKind::Hint,
                        detail,
                        footer,
                        score: 0,
                        is_hint: true,
                    }],
                );
            }
            if let Some(failed) = failed_attachments
                .iter()
                .find(|f| f.alias.eq_ignore_ascii_case(p0))
            {
                return (
                    replace_len,
                    vec![CompletionItem {
                        label: format!("⚠️ {} (unavailable)", failed.alias),
                        insert_text: String::new(),
                        cursor_back: 0,
                        kind: CompletionKind::Hint,
                        detail: "offline/env".to_string(),
                        footer: failed.detail_message(),
                        score: 0,
                        is_hint: true,
                    }],
                );
            }

            // 2. Check table alias in current statement (`o.` -> columns of `orders`)
            if let Some(tref) = table_refs.iter().find(|r| {
                r.alias
                    .as_deref()
                    .map(|a| a.eq_ignore_ascii_case(p0))
                    .unwrap_or(false)
            }) {
                // Could alias point to a CTE?
                if let Some(cte) = ctes
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(&tref.table))
                {
                    for col in &cte.columns {
                        if let Some(ms) = fuzzy_match_score(col, clean_leaf) {
                            let key = format!("col:{}", col.to_ascii_lowercase());
                            if seen_keys.insert(key) {
                                items.push(CompletionItem {
                                    label: col.clone(),
                                    insert_text: quote_if_needed(col),
                                    cursor_back: 0,
                                    kind: CompletionKind::Column,
                                    detail: format!("CTE [{}]", cte.name),
                                    footer: format!("{}.{} (CTE column)", p0, col),
                                    score: ms,
                                    is_hint: false,
                                });
                            }
                        }
                    }
                }
                for c in columns_for_table_ref(tref, meta, target_db) {
                    if let Some(ms) = fuzzy_match_score(&c.name, clean_leaf) {
                        let key = format!("col:{}", c.name.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            items.push(CompletionItem {
                                label: c.name.clone(),
                                insert_text: quote_if_needed(&c.name),
                                cursor_back: 0,
                                kind: CompletionKind::Column,
                                detail: format!("{} [{}]", c.data_type, c.table),
                                footer: format!(
                                    "{}.{}.{}.{} ({})",
                                    c.database, c.schema, c.table, c.name, c.data_type
                                ),
                                score: ms,
                                is_hint: false,
                            });
                        }
                    }
                }
            }

            // 3. Check CTE name directly (`recent_orders.`)
            if let Some(cte) = ctes.iter().find(|c| c.name.eq_ignore_ascii_case(p0)) {
                for col in &cte.columns {
                    if let Some(ms) = fuzzy_match_score(col, clean_leaf) {
                        let key = format!("col:{}", col.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            items.push(CompletionItem {
                                label: col.clone(),
                                insert_text: quote_if_needed(col),
                                cursor_back: 0,
                                kind: CompletionKind::Column,
                                detail: format!("CTE [{}]", cte.name),
                                footer: format!("{}.{} (CTE column)", cte.name, col),
                                score: ms + 2,
                                is_hint: false,
                            });
                        }
                    }
                }
            }

            // 4. Check database/catalog name (`sales_lake.` -> schemas + tables + views)
            if let Some(db) = meta
                .databases
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(p0))
            {
                let mut schemas: HashSet<String> = HashSet::new();
                for t in &db.tables {
                    if t.schema != "main" {
                        schemas.insert(t.schema.clone());
                    }
                    let cand = t.display_name();
                    if let Some(ms) = fuzzy_match_score(&cand, clean_leaf) {
                        let key = format!("tbl:{}", cand.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            let insert_text = if t.schema == "main" {
                                quote_if_needed(&t.name)
                            } else {
                                format!("{}.{}", quote_if_needed(&t.schema), quote_if_needed(&t.name))
                            };
                            items.push(CompletionItem {
                                label: cand.clone(),
                                insert_text,
                                cursor_back: 0,
                                kind: CompletionKind::Table,
                                detail: format!("table [{}]", db.name),
                                footer: format!("{}.{}.{} (table)", db.name, t.schema, t.name),
                                score: ms + 5,
                                is_hint: false,
                            });
                        }
                    }
                }
                for v in &db.views {
                    if v.schema != "main" {
                        schemas.insert(v.schema.clone());
                    }
                    let cand = v.display_name();
                    if let Some(ms) = fuzzy_match_score(&cand, clean_leaf) {
                        let key = format!("vw:{}", cand.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            let insert_text = if v.schema == "main" {
                                quote_if_needed(&v.name)
                            } else {
                                format!("{}.{}", quote_if_needed(&v.schema), quote_if_needed(&v.name))
                            };
                            items.push(CompletionItem {
                                label: cand.clone(),
                                insert_text,
                                cursor_back: 0,
                                kind: CompletionKind::View,
                                detail: format!("view [{}]", db.name),
                                footer: format!("{}.{}.{} (view)", db.name, v.schema, v.name),
                                score: ms + 8,
                                is_hint: false,
                            });
                        }
                    }
                }
                for sch in schemas {
                    if let Some(ms) = fuzzy_match_score(&sch, clean_leaf) {
                        let key = format!("sch:{}", sch.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            items.push(CompletionItem {
                                label: sch.clone(),
                                insert_text: quote_if_needed(&sch),
                                cursor_back: 0,
                                kind: CompletionKind::Schema,
                                detail: format!("schema [{}]", db.name),
                                footer: format!("{}.{} (schema)", db.name, sch),
                                score: ms + 12,
                                is_hint: false,
                            });
                        }
                    }
                }
            }

            // 5. Check schema name in active/any catalog (`mart.` -> tables/views in `mart`)
            for db in &meta.databases {
                let db_bonus = if db.name.eq_ignore_ascii_case(target_db) { 0 } else { 15 };
                for t in &db.tables {
                    if t.schema.eq_ignore_ascii_case(p0) {
                        if let Some(ms) = fuzzy_match_score(&t.name, clean_leaf) {
                            let key = format!("tbl:{}:{}", db.name.to_ascii_lowercase(), t.name.to_ascii_lowercase());
                            if seen_keys.insert(key) {
                                items.push(CompletionItem {
                                    label: t.name.clone(),
                                    insert_text: quote_if_needed(&t.name),
                                    cursor_back: 0,
                                    kind: CompletionKind::Table,
                                    detail: format!("table [{}.{}]", db.name, t.schema),
                                    footer: format!("{}.{}.{} (table)", db.name, t.schema, t.name),
                                    score: ms + 6 + db_bonus,
                                    is_hint: false,
                                });
                            }
                        }
                    }
                }
                for v in &db.views {
                    if v.schema.eq_ignore_ascii_case(p0) {
                        if let Some(ms) = fuzzy_match_score(&v.name, clean_leaf) {
                            let key = format!("vw:{}:{}", db.name.to_ascii_lowercase(), v.name.to_ascii_lowercase());
                            if seen_keys.insert(key) {
                                items.push(CompletionItem {
                                    label: v.name.clone(),
                                    insert_text: quote_if_needed(&v.name),
                                    cursor_back: 0,
                                    kind: CompletionKind::View,
                                    detail: format!("view [{}.{}]", db.name, v.schema),
                                    footer: format!("{}.{}.{} (view)", db.name, v.schema, v.name),
                                    score: ms + 9 + db_bonus,
                                    is_hint: false,
                                });
                            }
                        }
                    }
                }
            }

            // 6. Check bare table/view name (`orders.` -> columns of `orders`)
            for c in &meta.columns {
                if c.table.eq_ignore_ascii_case(p0) {
                    if let Some(ms) = fuzzy_match_score(&c.name, clean_leaf) {
                        let db_bonus = if c.database.eq_ignore_ascii_case(target_db) { 0 } else { 12 };
                        let key = format!("col:{}", c.name.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            items.push(CompletionItem {
                                label: c.name.clone(),
                                insert_text: quote_if_needed(&c.name),
                                cursor_back: 0,
                                kind: CompletionKind::Column,
                                detail: format!("{} [{}]", c.data_type, c.table),
                                footer: format!(
                                    "{}.{}.{}.{} ({})",
                                    c.database, c.schema, c.table, c.name, c.data_type
                                ),
                                score: ms + 4 + db_bonus,
                                is_hint: false,
                            });
                        }
                    }
                }
            }
        } else if parent.len() == 2 {
            // `db.schema.` -> tables/views, OR `db.table.` / `schema.table.` -> columns
            let p0 = &parent[0];
            let p1 = &parent[1];

            if let Some(db) = meta
                .databases
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(p0))
            {
                for t in &db.tables {
                    if t.schema.eq_ignore_ascii_case(p1) {
                        if let Some(ms) = fuzzy_match_score(&t.name, clean_leaf) {
                            let key = format!("tbl:{}", t.name.to_ascii_lowercase());
                            if seen_keys.insert(key) {
                                items.push(CompletionItem {
                                    label: t.name.clone(),
                                    insert_text: quote_if_needed(&t.name),
                                    cursor_back: 0,
                                    kind: CompletionKind::Table,
                                    detail: format!("table [{}.{}]", db.name, t.schema),
                                    footer: format!("{}.{}.{} (table)", db.name, t.schema, t.name),
                                    score: ms,
                                    is_hint: false,
                                });
                            }
                        }
                    }
                }
                for v in &db.views {
                    if v.schema.eq_ignore_ascii_case(p1) {
                        if let Some(ms) = fuzzy_match_score(&v.name, clean_leaf) {
                            let key = format!("vw:{}", v.name.to_ascii_lowercase());
                            if seen_keys.insert(key) {
                                items.push(CompletionItem {
                                    label: v.name.clone(),
                                    insert_text: quote_if_needed(&v.name),
                                    cursor_back: 0,
                                    kind: CompletionKind::View,
                                    detail: format!("view [{}.{}]", db.name, v.schema),
                                    footer: format!("{}.{}.{} (view)", db.name, v.schema, v.name),
                                    score: ms + 2,
                                    is_hint: false,
                                });
                            }
                        }
                    }
                }
            }

            // Columns of `db.table.` or `schema.table.`
            for c in &meta.columns {
                if c.table.eq_ignore_ascii_case(p1)
                    && (c.database.eq_ignore_ascii_case(p0) || c.schema.eq_ignore_ascii_case(p0))
                {
                    if let Some(ms) = fuzzy_match_score(&c.name, clean_leaf) {
                        let key = format!("col:{}", c.name.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            items.push(CompletionItem {
                                label: c.name.clone(),
                                insert_text: quote_if_needed(&c.name),
                                cursor_back: 0,
                                kind: CompletionKind::Column,
                                detail: format!("{} [{}]", c.data_type, c.table),
                                footer: format!(
                                    "{}.{}.{}.{} ({})",
                                    c.database, c.schema, c.table, c.name, c.data_type
                                ),
                                score: ms + 1,
                                is_hint: false,
                            });
                        }
                    }
                }
            }
        } else if parent.len() == 3 {
            // `db.schema.table.` -> columns
            let p0 = &parent[0];
            let p1 = &parent[1];
            let p2 = &parent[2];
            for c in &meta.columns {
                if c.database.eq_ignore_ascii_case(p0)
                    && c.schema.eq_ignore_ascii_case(p1)
                    && c.table.eq_ignore_ascii_case(p2)
                {
                    if let Some(ms) = fuzzy_match_score(&c.name, clean_leaf) {
                        let key = format!("col:{}", c.name.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            items.push(CompletionItem {
                                label: c.name.clone(),
                                insert_text: quote_if_needed(&c.name),
                                cursor_back: 0,
                                kind: CompletionKind::Column,
                                detail: format!("{} [{}]", c.data_type, c.table),
                                footer: format!(
                                    "{}.{}.{}.{} ({})",
                                    c.database, c.schema, c.table, c.name, c.data_type
                                ),
                                score: ms,
                                is_hint: false,
                            });
                        }
                    }
                }
            }
        }

        items.sort_by(|a, b| {
            a.score
                .cmp(&b.score)
                .then_with(|| a.label.len().cmp(&b.label.len()))
                .then_with(|| a.label.cmp(&b.label))
        });
        items.truncate(40);
        return (replace_len, items);
    }

    // === Non-dotted completion (clause-aware!) ===
    let is_from_join = clause == SqlClause::FromJoin;
    let is_expr = matches!(
        clause,
        SqlClause::SelectExpr | SqlClause::WhereOn | SqlClause::GroupOrder | SqlClause::SetClause
    );

    // 1. Referenced statement columns & aliases (top priority in SELECT/WHERE/ON/GROUP/ORDER/SET!)
    if is_expr {
        // Table aliases in current statement
        for tref in &table_refs {
            if let Some(ref alias) = tref.alias {
                if let Some(ms) = fuzzy_match_score(alias, clean_leaf) {
                    let key = format!("alias:{}", alias.to_ascii_lowercase());
                    if seen_keys.insert(key) {
                        items.push(CompletionItem {
                            label: alias.clone(),
                            insert_text: alias.clone(),
                            cursor_back: 0,
                            kind: CompletionKind::Alias,
                            detail: format!("-> {}", tref.table),
                            footer: format!("Table alias '{}' -> {}", alias, tref.table),
                            score: ms + 6,
                            is_hint: false,
                        });
                    }
                }
            }
            // Columns of referenced tables
            for c in columns_for_table_ref(tref, meta, target_db) {
                if let Some(ms) = fuzzy_match_score(&c.name, clean_leaf) {
                    let key = format!(
                        "refcol:{}:{}",
                        c.table.to_ascii_lowercase(),
                        c.name.to_ascii_lowercase()
                    );
                    if seen_keys.insert(key) {
                        items.push(CompletionItem {
                            label: c.name.clone(),
                            insert_text: quote_if_needed(&c.name),
                            cursor_back: 0,
                            kind: CompletionKind::Column,
                            detail: format!("{} [{}]", c.data_type, c.table),
                            footer: format!(
                                "{}.{}.{}.{} ({})",
                                c.database, c.schema, c.table, c.name, c.data_type
                            ),
                            score: ms,
                            is_hint: false,
                        });
                    }
                }
            }
            // Columns of referenced CTEs
            if let Some(cte) = ctes
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(&tref.table))
            {
                for col in &cte.columns {
                    if let Some(ms) = fuzzy_match_score(col, clean_leaf) {
                        let key = format!("refcol:cte:{}", col.to_ascii_lowercase());
                        if seen_keys.insert(key) {
                            items.push(CompletionItem {
                                label: col.clone(),
                                insert_text: quote_if_needed(col),
                                cursor_back: 0,
                                kind: CompletionKind::Column,
                                detail: format!("CTE [{}]", cte.name),
                                footer: format!("{}.{} (CTE column)", cte.name, col),
                                score: ms + 1,
                                is_hint: false,
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. CTEs (top priority in FROM/JOIN!)
    let cte_base = if is_from_join { 0 } else { 35 };
    for cte in &ctes {
        if let Some(ms) = fuzzy_match_score(&cte.name, clean_leaf) {
            let key = format!("cte:{}", cte.name.to_ascii_lowercase());
            if seen_keys.insert(key) {
                let col_hint = if cte.columns.is_empty() {
                    "CTE".to_string()
                } else {
                    format!("CTE ({})", cte.columns.join(", "))
                };
                items.push(CompletionItem {
                    label: cte.name.clone(),
                    insert_text: quote_if_needed(&cte.name),
                    cursor_back: 0,
                    kind: CompletionKind::Cte,
                    detail: "CTE".to_string(),
                    footer: format!("{} — {}", cte.name, col_hint),
                    score: ms + cte_base,
                    is_hint: false,
                });
            }
        }
    }

    // 3. Databases / catalogs
    let db_base = if is_from_join { 10 } else { 38 };
    for db in &meta.databases {
        if let Some(ms) = fuzzy_match_score(&db.name, clean_leaf) {
            let key = format!("db:{}", db.name.to_ascii_lowercase());
            if seen_keys.insert(key) {
                let active_boost = if db.name.eq_ignore_ascii_case(target_db) {
                    -3
                } else {
                    0
                };
                items.push(CompletionItem {
                    label: db.name.clone(),
                    insert_text: quote_if_needed(&db.name),
                    cursor_back: 0,
                    kind: CompletionKind::Database,
                    detail: format!("{} {}", db_icon(&db.db_type), db.db_type),
                    footer: format!("Catalog '{}' ({}) — type '.' to browse tables", db.name, db.db_type),
                    score: ms + db_base + active_boost,
                    is_hint: false,
                });
            }
        }
    }

    // 4. Tables & Views across attached databases
    let tbl_base = if is_from_join { 5 } else { 42 };
    for db in &meta.databases {
        let is_active = db.name.eq_ignore_ascii_case(target_db);
        let db_penalty = if is_active { 0 } else { 18 };
        for t in &db.tables {
            let disp = t.display_name();
            let qual = if t.schema == "main" {
                format!("{}.{}", db.name, t.name)
            } else {
                t.qualified_name()
            };
            let cand_label = if is_active { disp.clone() } else { qual.clone() };
            if let Some(ms) = fuzzy_match_score(&cand_label, clean_leaf)
                .or_else(|| fuzzy_match_score(&t.name, clean_leaf).map(|s| s + 5))
            {
                let key = format!("tbl:{}:{}", db.name.to_ascii_lowercase(), disp.to_ascii_lowercase());
                if seen_keys.insert(key) {
                    let insert_text = if is_active {
                        if t.schema == "main" {
                            quote_if_needed(&t.name)
                        } else {
                            format!("{}.{}", quote_if_needed(&t.schema), quote_if_needed(&t.name))
                        }
                    } else if t.schema == "main" {
                        format!("{}.{}", quote_if_needed(&db.name), quote_if_needed(&t.name))
                    } else {
                        format!(
                            "{}.{}.{}",
                            quote_if_needed(&db.name),
                            quote_if_needed(&t.schema),
                            quote_if_needed(&t.name)
                        )
                    };
                    items.push(CompletionItem {
                        label: cand_label,
                        insert_text,
                        cursor_back: 0,
                        kind: CompletionKind::Table,
                        detail: format!("table [{}]", db.name),
                        footer: format!("{}.{}.{} (table)", db.name, t.schema, t.name),
                        score: ms + tbl_base + db_penalty,
                        is_hint: false,
                    });
                }
            }
        }
        for v in &db.views {
            let disp = v.display_name();
            let qual = if v.schema == "main" {
                format!("{}.{}", db.name, v.name)
            } else {
                v.qualified_name()
            };
            let cand_label = if is_active { disp.clone() } else { qual.clone() };
            if let Some(ms) = fuzzy_match_score(&cand_label, clean_leaf)
                .or_else(|| fuzzy_match_score(&v.name, clean_leaf).map(|s| s + 5))
            {
                let key = format!("vw:{}:{}", db.name.to_ascii_lowercase(), disp.to_ascii_lowercase());
                if seen_keys.insert(key) {
                    let insert_text = if is_active {
                        if v.schema == "main" {
                            quote_if_needed(&v.name)
                        } else {
                            format!("{}.{}", quote_if_needed(&v.schema), quote_if_needed(&v.name))
                        }
                    } else if v.schema == "main" {
                        format!("{}.{}", quote_if_needed(&db.name), quote_if_needed(&v.name))
                    } else {
                        format!(
                            "{}.{}.{}",
                            quote_if_needed(&db.name),
                            quote_if_needed(&v.schema),
                            quote_if_needed(&v.name)
                        )
                    };
                    items.push(CompletionItem {
                        label: cand_label,
                        insert_text,
                        cursor_back: 0,
                        kind: CompletionKind::View,
                        detail: format!("view [{}]", db.name),
                        footer: format!("{}.{}.{} (view)", db.name, v.schema, v.name),
                        score: ms + tbl_base + 3 + db_penalty,
                        is_hint: false,
                    });
                }
            }
        }
    }

    // 5. Fallback general columns from active DB when statement has no FROM yet (e.g. writing SELECT first)
    if is_expr && table_refs.is_empty() {
        for c in &meta.columns {
            if !target_db.is_empty() && !c.database.eq_ignore_ascii_case(target_db) {
                continue;
            }
            if let Some(ms) = fuzzy_match_score(&c.name, clean_leaf) {
                let key = format!("col:{}:{}", c.table.to_ascii_lowercase(), c.name.to_ascii_lowercase());
                if seen_keys.insert(key) {
                    items.push(CompletionItem {
                        label: c.name.clone(),
                        insert_text: quote_if_needed(&c.name),
                        cursor_back: 0,
                        kind: CompletionKind::Column,
                        detail: format!("{} [{}]", c.data_type, c.table),
                        footer: format!(
                            "{}.{}.{}.{} ({})",
                            c.database, c.schema, c.table, c.name, c.data_type
                        ),
                        score: ms + 28,
                        is_hint: false,
                    });
                }
            }
        }
    }

    // 6. User macros
    for m in &meta.macros {
        if let Some(ms) = fuzzy_match_score(m, clean_leaf) {
            let key = format!("fn:{}", m.to_ascii_lowercase());
            if seen_keys.insert(key) {
                items.push(CompletionItem {
                    label: m.clone(),
                    insert_text: format!("{}()", m),
                    cursor_back: 1,
                    kind: CompletionKind::Macro,
                    detail: "macro".to_string(),
                    footer: format!("{}() — user-defined DuckDB macro", m),
                    score: ms + 16,
                    is_hint: false,
                });
            }
        }
    }

    // 7. Live DuckDB + extension functions (weighted by table vs scalar/agg/window!)
    for f in functions {
        let is_table_fn = f.kind == "table" || f.kind == "table_macro";
        let fn_base = if is_from_join {
            if is_table_fn { 20 } else { 75 }
        } else if is_expr {
            if is_table_fn { 65 } else { 20 }
        } else {
            35
        };
        if let Some(ms) = fuzzy_match_score(&f.name, clean_leaf) {
            let key = format!("fn:{}", f.name.to_ascii_lowercase());
            if seen_keys.insert(key) {
                let sig = if f.return_type.is_empty() {
                    format!("{}({})", f.name, f.parameters)
                } else {
                    format!("{}({}) -> {}", f.name, f.parameters, f.return_type)
                };
                let detail = if is_table_fn {
                    "table fn".to_string()
                } else if !f.return_type.is_empty() {
                    format!("-> {}", f.return_type)
                } else {
                    f.kind.clone()
                };
                let footer = if f.description.is_empty() {
                    sig
                } else {
                    format!("{} — {}", sig, f.description)
                };
                items.push(CompletionItem {
                    label: f.name.clone(),
                    insert_text: format!("{}()", f.name),
                    cursor_back: 1,
                    kind: if is_table_fn {
                        CompletionKind::TableFunction
                    } else {
                        CompletionKind::Function
                    },
                    detail,
                    footer,
                    score: ms + fn_base,
                    is_hint: false,
                });
            }
        }
    }

    // 8. Lazy / connecting workspace catalog hints in FROM/JOIN
    if is_from_join {
        for p in pending_attachments {
            if let Some(ms) = fuzzy_match_score(&p.entry.alias, clean_leaf) {
                let key = format!("hint:{}", p.entry.alias.to_ascii_lowercase());
                if seen_keys.insert(key) {
                    let tag = match p.state {
                        PendingAttachState::Lazy => "lazy (Explorer Enter)",
                        PendingAttachState::Connecting => "connecting...",
                        PendingAttachState::Waiting => "queued...",
                    };
                    items.push(CompletionItem {
                        label: p.entry.alias.clone(),
                        insert_text: quote_if_needed(&p.entry.alias),
                        cursor_back: 0,
                        kind: CompletionKind::Hint,
                        detail: tag.to_string(),
                        footer: format!(
                            "Catalog '{}' is {} — connect it in Explorer to query.",
                            p.entry.alias, tag
                        ),
                        score: ms + 32,
                        is_hint: false,
                    });
                }
            }
        }
    }

    // 9. Snippets (top priority in General clause, available everywhere on match)
    let snip_base = if clause == SqlClause::General { 8 } else { 48 };
    for &(label, insert_text, cursor_back, detail) in SQL_SNIPPETS {
        if let Some(ms) = fuzzy_match_score(label, clean_leaf) {
            let key = format!("snip:{}", label);
            if seen_keys.insert(key) {
                items.push(CompletionItem {
                    label: label.to_string(),
                    insert_text: insert_text.to_string(),
                    cursor_back,
                    kind: CompletionKind::Snippet,
                    detail: detail.to_string(),
                    footer: format!("Snippet: {}", insert_text.replace('\n', " ")),
                    score: ms + snip_base,
                    is_hint: false,
                });
            }
        }
    }

    // 10. SQL Keywords (UPPERCASE, matching Ctrl+F formatter)
    let kw_list = if clause == SqlClause::General {
        STATEMENT_KEYWORDS
    } else {
        CLAUSE_AND_EXPR_KEYWORDS
    };
    let kw_base = match clause {
        SqlClause::General => 12,
        SqlClause::FromJoin => 45,
        _ => 26,
    };
    for &kw in kw_list {
        if let Some(ms) = fuzzy_match_score(kw, clean_leaf) {
            let key = format!("kw:{}", kw);
            if seen_keys.insert(key) {
                items.push(CompletionItem {
                    label: kw.to_string(),
                    insert_text: kw.to_string(),
                    cursor_back: 0,
                    kind: CompletionKind::Keyword,
                    detail: "keyword".to_string(),
                    footer: format!("SQL keyword: {}", kw),
                    score: ms + kw_base,
                    is_hint: false,
                });
            }
        }
    }

    // 11. DuckDB Data Types
    if !is_from_join {
        for &ty in DUCKDB_DATA_TYPES {
            if let Some(ms) = fuzzy_match_score(ty, clean_leaf) {
                let key = format!("ty:{}", ty);
                if seen_keys.insert(key) {
                    items.push(CompletionItem {
                        label: ty.to_string(),
                        insert_text: ty.to_string(),
                        cursor_back: 0,
                        kind: CompletionKind::DataType,
                        detail: "type".to_string(),
                        footer: format!("DuckDB data type: {}", ty),
                        score: ms + 44,
                        is_hint: false,
                    });
                }
            }
        }
    }

    items.sort_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then_with(|| a.label.len().cmp(&b.label.len()))
            .then_with(|| a.label.cmp(&b.label))
    });
    items.truncate(40);
    (replace_len, items)
}

/// Renders the floating SQL IntelliSense dropdown anchored cleanly near `(cursor_row, cursor_col)`
/// inside `editor_rect`, flipping above the cursor when near the bottom and clamping inside bounds.
pub(crate) fn render_intellisense_popup(
    f: &mut Frame,
    state: &mut IntellisenseState,
    editor_rect: Rect,
    cursor_row: usize,
    cursor_col: usize,
) {
    if !state.is_open || state.items.is_empty() || editor_rect.width < 20 || editor_rect.height < 5
    {
        return;
    }

    let inner_x = editor_rect.x + 1;
    let inner_y = editor_rect.y + 1;
    let inner_w = editor_rect.width.saturating_sub(2);
    let inner_h = editor_rect.height.saturating_sub(2);

    let max_visible_rows: u16 = 8.min(state.items.len() as u16);
    // Border (2) + list rows + 1-line detail footer
    let popup_h = (max_visible_rows + 3).min(inner_h.max(4));
    let popup_w = 56u16.min(inner_w).max(24.min(inner_w));

    // Anchor horizontally at cursor col (clamped inside editor_rect)
    let clamped_col = (cursor_col as u16).min(inner_w.saturating_sub(1));
    let mut popup_x = inner_x + clamped_col;
    let max_x = inner_x + inner_w.saturating_sub(popup_w);
    if popup_x > max_x {
        popup_x = max_x;
    }

    // Anchor vertically just below the cursor row (or flip above if not enough space below)
    let visible_cursor_row = (cursor_row as u16).min(inner_h.saturating_sub(1));
    let cursor_screen_y = inner_y + visible_cursor_row;
    let space_below = (inner_y + inner_h).saturating_sub(cursor_screen_y + 1);
    let popup_y = if space_below >= popup_h {
        cursor_screen_y + 1
    } else if visible_cursor_row >= popup_h {
        cursor_screen_y.saturating_sub(popup_h)
    } else {
        (inner_y + inner_h).saturating_sub(popup_h)
    };

    let popup_rect = Rect::new(popup_x, popup_y, popup_w, popup_h);
    state.popup_rect = popup_rect;

    f.render_widget(Clear, popup_rect);

    let auto_tag = if state.auto_enabled { "Auto" } else { "Manual" };
    let title = format!(
        " IntelliSense [{}/{}] ({}) ",
        state.selected_index + 1,
        state.items.len(),
        auto_tag
    );
    let bottom_hint = if state.user_navigated {
        " Tab/Enter: Accept | Esc: Close "
    } else {
        " Tab: Accept | ↑↓: Pick | Esc: Close "
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Line::from(Span::styled(
            title,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )))
        .title_bottom(
            Line::from(Span::styled(
                bottom_hint,
                Style::default().fg(Color::DarkGray),
            ))
            .right_aligned(),
        );
    let inner = block.inner(popup_rect);
    f.render_widget(block, popup_rect);

    if inner.height < 2 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let list_area = chunks[0];
    let footer_area = chunks[1];
    state.list_rect = list_area;

    let visible_h = list_area.height as usize;
    if state.selected_index < state.scroll_offset {
        state.scroll_offset = state.selected_index;
    } else if state.selected_index >= state.scroll_offset + visible_h {
        state.scroll_offset = state.selected_index + 1 - visible_h;
    }

    let row_width = list_area.width as usize;
    let list_items: Vec<ListItem> = state
        .items
        .iter()
        .map(|item| {
            let (badge, badge_color) = item.kind.badge();
            let detail_style = if item.kind == CompletionKind::Column {
                let base_type = item.detail.split_whitespace().next().unwrap_or("");
                column_data_type_style(base_type)
            } else {
                Style::default().fg(Color::DarkGray)
            };

            let prefix_len = 4; // "[XX] " -> compact "XX "
            let max_detail_len = (row_width / 2).min(24);
            let detail_trunc: String = if item.detail.chars().count() > max_detail_len {
                format!(
                    "{}…",
                    item.detail
                        .chars()
                        .take(max_detail_len.saturating_sub(1))
                        .collect::<String>()
                )
            } else {
                item.detail.clone()
            };
            let max_label_len = row_width
                .saturating_sub(prefix_len + detail_trunc.chars().count() + 2)
                .max(6);
            let label_trunc: String = if item.label.chars().count() > max_label_len {
                format!(
                    "{}…",
                    item.label
                        .chars()
                        .take(max_label_len.saturating_sub(1))
                        .collect::<String>()
                )
            } else {
                item.label.clone()
            };

            let pad = row_width
                .saturating_sub(prefix_len + label_trunc.chars().count() + detail_trunc.chars().count() + 1)
                .max(1);

            ListItem::new(Line::from(vec![
                Span::styled(
                    format!(" {} ", badge),
                    Style::default()
                        .fg(badge_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    label_trunc,
                    if item.is_hint {
                        Style::default().fg(Color::DarkGray)
                    } else {
                        Style::default().fg(Color::White)
                    },
                ),
                Span::raw(" ".repeat(pad)),
                Span::styled(detail_trunc, detail_style),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    list_state.select(Some(state.selected_index));
    *list_state.offset_mut() = state.scroll_offset;

    let list = List::new(list_items).highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    );
    f.render_stateful_widget(list, list_area, &mut list_state);
    state.scroll_offset = list_state.offset();

    // 1-line detail / signature footer for the selected item
    let footer_text = state
        .selected_item()
        .map(|it| it.footer.as_str())
        .unwrap_or("");
    let footer_trunc: String = if footer_text.chars().count() > footer_area.width as usize {
        format!(
            "{}…",
            footer_text
                .chars()
                .take((footer_area.width as usize).saturating_sub(1))
                .collect::<String>()
        )
    } else {
        footer_text.to_string()
    };
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            footer_trunc,
            Style::default().fg(Color::LightCyan),
        ))),
        footer_area,
    );
}
