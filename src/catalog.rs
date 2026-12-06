use crate::diff::{quote_qualified_identifier, FULL_SCHEMAS_CTE};
use crate::sql_utils::{quote_ident, quote_literal, wrap_quack_alias_query};
use duckdb::Connection;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Represents an individual table across any attached DuckDB database/catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct TableEntry {
    pub database: String,
    pub schema: String,
    pub name: String,
    pub row_count: Option<i64>,
    pub is_temporary: bool,
}

impl TableEntry {
    pub fn display_name(&self) -> String {
        if self.schema == "main" {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }

    pub fn qualified_name(&self) -> String {
        format!("{}.{}.{}", self.database, self.schema, self.name)
    }
}

/// Represents an individual view across any attached DuckDB database/catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewEntry {
    pub database: String,
    pub schema: String,
    pub name: String,
    pub is_temporary: bool,
}

impl ViewEntry {
    pub fn display_name(&self) -> String {
        if self.schema == "main" {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }

    pub fn qualified_name(&self) -> String {
        format!("{}.{}.{}", self.database, self.schema, self.name)
    }
}

/// Represents an individual trigger across any attached DuckDB database/catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct TriggerEntry {
    pub database: String,
    pub schema: String,
    pub name: String,
    pub table_name: String,
}

impl TriggerEntry {
    pub fn display_name(&self) -> String {
        if self.schema == "main" {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }

    pub fn qualified_name(&self) -> String {
        format!("{}.{}.{}", self.database, self.schema, self.name)
    }
}

/// Represents an immutable commit snapshot in a DuckLake catalog (`ducklake_snapshots('<alias>')`).
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotEntry {
    pub database: String,
    pub snapshot_id: i64,
    pub snapshot_time: String,
    pub schema_version: Option<i64>,
    pub changes: String,
    pub commit_message: Option<String>,
}

impl SnapshotEntry {
    /// Formats a concise one-line summary for the Explorer tree and Time-Travel modal picker.
    pub fn display_summary(&self) -> String {
        let ver_tag = self
            .schema_version
            .map(|v| format!(" [schema v{}]", v))
            .unwrap_or_default();
        let mut details = String::new();
        if let Some(ref msg) = self.commit_message {
            if !msg.trim().is_empty() {
                details.push_str(&format!(" \"{}\"", msg.trim()));
            }
        }
        if !self.changes.trim().is_empty() && self.changes.trim() != "{}" {
            details.push_str(&format!(" {}", self.changes.trim()));
        }
        format!(
            "v{} — {}{}{}",
            self.snapshot_id, self.snapshot_time, ver_tag, details
        )
    }
}

/// Loads up to 50 recent snapshots from `ducklake_snapshots('<db_name>')` (ordered newest-first).
/// Supports both local DuckLake attachments and remote Quack-attached DuckLakes.
pub fn load_ducklake_snapshots(
    conn: &Connection,
    db_name: &str,
    is_quack: bool,
) -> Vec<SnapshotEntry> {
    let safe_db = db_name.replace('\'', "''");
    let mut snapshots = Vec::new();

    let parse_rows = |sql: &str, include_commit_msg: bool, out: &mut Vec<SnapshotEntry>| -> bool {
        if let Ok(mut stmt) = conn.prepare(sql) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(snap_id), Ok(snap_time)) =
                        (row.get::<_, i64>(0), row.get::<_, String>(1))
                    {
                        let schema_version: Option<i64> = row.get(2).ok();
                        let changes: String = row.get(3).unwrap_or_default();
                        let commit_message: Option<String> = if include_commit_msg {
                            row.get::<_, String>(4)
                                .ok()
                                .filter(|s| !s.trim().is_empty())
                        } else {
                            None
                        };
                        out.push(SnapshotEntry {
                            database: db_name.to_string(),
                            snapshot_id: snap_id,
                            snapshot_time: snap_time,
                            schema_version,
                            changes,
                            commit_message,
                        });
                    }
                }
                return true;
            }
        }
        false
    };

    let sql_with_msg = format!(
        "SELECT snapshot_id, CAST(snapshot_time AS VARCHAR), CAST(schema_version AS BIGINT), COALESCE(CAST(changes AS VARCHAR), ''), COALESCE(CAST(commit_message AS VARCHAR), '') FROM ducklake_snapshots('{}') ORDER BY snapshot_id DESC LIMIT 50",
        safe_db
    );
    let sql_basic = format!(
        "SELECT snapshot_id, CAST(snapshot_time AS VARCHAR), CAST(schema_version AS BIGINT), COALESCE(CAST(changes AS VARCHAR), '') FROM ducklake_snapshots('{}') ORDER BY snapshot_id DESC LIMIT 50",
        safe_db
    );

    let mut loaded = parse_rows(&sql_with_msg, true, &mut snapshots);
    if !loaded {
        loaded = parse_rows(&sql_basic, false, &mut snapshots);
    }

    if !loaded {
        let quoted_db = format!("\"{}\"", db_name.replace('"', "\"\""));
        let method_with_msg = format!(
            "SELECT snapshot_id, CAST(snapshot_time AS VARCHAR), CAST(schema_version AS BIGINT), COALESCE(CAST(changes AS VARCHAR), ''), COALESCE(CAST(commit_message AS VARCHAR), '') FROM {}.snapshots() ORDER BY snapshot_id DESC LIMIT 50",
            quoted_db
        );
        let method_basic = format!(
            "SELECT snapshot_id, CAST(snapshot_time AS VARCHAR), CAST(schema_version AS BIGINT), COALESCE(CAST(changes AS VARCHAR), '') FROM {}.snapshots() ORDER BY snapshot_id DESC LIMIT 50",
            quoted_db
        );
        loaded = parse_rows(&method_with_msg, true, &mut snapshots);
        if !loaded {
            loaded = parse_rows(&method_basic, false, &mut snapshots);
        }
    }

    if !loaded && is_quack {
        let inner_with_msg = format!(
            "SELECT snapshot_id, CAST(snapshot_time AS VARCHAR) AS snapshot_time, CAST(schema_version AS BIGINT) AS schema_version, COALESCE(CAST(changes AS VARCHAR), '') AS changes, COALESCE(CAST(commit_message AS VARCHAR), '') AS commit_message FROM ducklake_snapshots({}) ORDER BY snapshot_id DESC LIMIT 50",
            quote_literal(db_name)
        );
        let inner_basic = format!(
            "SELECT snapshot_id, CAST(snapshot_time AS VARCHAR) AS snapshot_time, CAST(schema_version AS BIGINT) AS schema_version, COALESCE(CAST(changes AS VARCHAR), '') AS changes FROM ducklake_snapshots({}) ORDER BY snapshot_id DESC LIMIT 50",
            quote_literal(db_name)
        );
        let remote_with_msg = wrap_quack_alias_query("target_db", &inner_with_msg);
        let remote_basic = wrap_quack_alias_query("target_db", &inner_basic);
        if !parse_rows(&remote_with_msg, true, &mut snapshots) {
            let _ = parse_rows(&remote_basic, false, &mut snapshots);
        }
    }

    snapshots
}

/// Metadata holding info on an attached database catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct DatabaseInfo {
    pub name: String,
    pub db_type: String,
    pub path: Option<String>,
    pub is_active: bool,
    pub readonly: bool,
    pub tables: Vec<TableEntry>,
    pub views: Vec<ViewEntry>,
    pub triggers: Vec<TriggerEntry>,
    pub snapshots: Vec<SnapshotEntry>,
    /// Tracks whether `ducklake_snapshots('<name>')` has been loaded for this catalog yet.
    /// Non-DuckLake catalogs are always `true`; DuckLake catalogs can defer snapshot queries
    /// until the user expands `Snapshots` or opens Time-Travel (`t`).
    pub snapshots_loaded: bool,
}

/// Structured column metadata for SQL IntelliSense (database, schema, table, column, and SQL data type).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnMeta {
    pub database: String,
    pub schema: String,
    pub table: String,
    pub name: String,
    pub data_type: String,
}

/// Structured live DuckDB / extension function metadata for SQL IntelliSense.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionMeta {
    pub name: String,
    /// One of `"scalar"`, `"aggregate"`, `"window"`, `"table"`, `"macro"`, `"table_macro"`.
    pub kind: String,
    /// Comma-separated parameter names/types (e.g. `"timestamp, format"`).
    pub parameters: String,
    /// Return type string (e.g. `"VARCHAR"`, `"BIGINT"`, or empty for table functions).
    pub return_type: String,
    /// Short documentation description from DuckDB's function catalog.
    pub description: String,
}

/// Structured foreign-key link for Smart `JOIN ... ON` IntelliSense.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKeyMeta {
    pub database: String,
    pub schema: String,
    pub from_table: String,
    pub from_column: String,
    pub to_table: String,
    pub to_column: String,
}

/// Metadata holding all discoverable entities in the database and project.
#[derive(Clone, Debug)]
pub struct ExplorerMetadata {
    pub databases: Vec<DatabaseInfo>,
    pub active_database: String,
    pub tables: Vec<String>,
    pub table_counts: HashMap<String, i64>,
    pub views: Vec<String>,
    pub temp_tables: HashSet<String>,
    pub temp_views: HashSet<String>,
    pub macros: Vec<String>,
    pub triggers: Vec<String>,
    pub snapshots: Vec<SnapshotEntry>,
    pub queries: Vec<String>,
    pub dictionary: Vec<String>,
    pub columns: Vec<ColumnMeta>,
    pub foreign_keys: Vec<ForeignKeyMeta>,
    pub secrets: Vec<(String, String)>,
    pub cloud_buckets: Vec<String>,
}

/// Formats an integer count with comma separators and singular/plural suffixes (e.g. "1 row", "10,000 rows").
pub fn format_row_count(count: i64) -> String {
    if count == 1 {
        "1 row".to_string()
    } else {
        let s = count.to_string();
        let mut result = String::new();
        let len = s.len();
        for (idx, ch) in s.chars().enumerate() {
            if idx > 0 && (len - idx) % 3 == 0 {
                result.push(',');
            }
            result.push(ch);
        }
        format!("{} rows", result)
    }
}

/// Represents a column in the database explorer, including its name, data type, and primary/foreign key status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableColumnInfo {
    pub name: String,
    pub data_type: String,
    pub is_pk: bool,
    pub is_fk: bool,
    pub fk_target: Option<String>,
}

/// Loads column names, types, and primary key status for a specific database, schema, and table/view.
pub fn load_table_columns_for(
    db: &str,
    schema: &str,
    table: &str,
    conn: &Connection,
    is_quack: bool,
) -> Vec<TableColumnInfo> {
    let mut cols = Vec::new();
    let leaf_schema = schema.rsplit('.').next().unwrap_or(schema);
    let safe_schema = schema.replace('\'', "''");
    let safe_leaf_schema = leaf_schema.replace('\'', "''");
    let safe_table = table.replace('\'', "''");
    let safe_db = db.replace('\'', "''");

    // 1. Direct query on db if it is target_db
    if is_quack && db == "target_db" {
        let inner_sql = format!(
            "SELECT column_name, data_type FROM duckdb_columns() WHERE (schema_name = {} OR schema_name = {}) AND table_name = {} ORDER BY column_index",
            quote_literal(schema),
            quote_literal(leaf_schema),
            quote_literal(table)
        );
        let col_query = format!(
            "SELECT column_name, data_type FROM {}.query({})",
            quote_ident("target_db"),
            quote_literal(&inner_sql)
        );
        if let Ok(mut stmt) = conn.prepare(&col_query) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        cols.push((name, typ));
                    }
                }
            }
        }
    }

    // 2. Check duckdb_columns() via target_db.query (for remote multi-database mode)
    if cols.is_empty() && is_quack {
        let inner_sql = format!(
            "SELECT column_name, data_type FROM duckdb_columns() WHERE (database_name = {} OR database_name = 'temp') AND (schema_name = {} OR schema_name = {}) AND table_name = {} ORDER BY column_index",
            quote_literal(db),
            quote_literal(schema),
            quote_literal(leaf_schema),
            quote_literal(table)
        );
        let col_query = format!(
            "SELECT column_name, data_type FROM {}.query({})",
            quote_ident("target_db"),
            quote_literal(&inner_sql)
        );
        if let Ok(mut stmt) = conn.prepare(&col_query) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        cols.push((name, typ));
                    }
                }
            }
        }
    }

    // 3. Nested quack query if on remote multi-db (e.g. remote_db attached inside target_db)
    if cols.is_empty() && is_quack && db != "target_db" && db != "memory" {
        let deepest_sql = format!(
            "SELECT column_name, data_type FROM duckdb_columns() WHERE table_name = {} ORDER BY column_index",
            quote_literal(table)
        );
        let mid_sql = format!(
            "SELECT column_name, data_type FROM {}.query({})",
            quote_ident(db),
            quote_literal(&deepest_sql)
        );
        let nested_col_query = wrap_quack_alias_query("target_db", &mid_sql);
        if let Ok(mut stmt) = conn.prepare(&nested_col_query) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        cols.push((name, typ));
                    }
                }
            }
        }
    }

    // 4. Query {db}.query directly if db is an attached quack DB on conn
    if cols.is_empty() {
        let inner_sql = format!(
            "SELECT column_name, data_type FROM duckdb_columns() WHERE (schema_name = {} OR schema_name = {}) AND table_name = {} ORDER BY column_index",
            quote_literal(schema),
            quote_literal(leaf_schema),
            quote_literal(table)
        );
        let direct_quack_col = format!(
            "SELECT column_name, data_type FROM {}.query({})",
            quote_ident(db),
            quote_literal(&inner_sql)
        );
        if let Ok(mut stmt) = conn.prepare(&direct_quack_col) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        cols.push((name, typ));
                    }
                }
            }
        }
    }

    // 5. Query local duckdb_columns() on conn (exact catalog & schema first, then 'temp' fallback for session temp tables)
    if cols.is_empty() {
        let col_cte_sql = format!(
            "{} SELECT c.column_name, c.data_type FROM duckdb_columns() c LEFT JOIN full_schemas fs ON c.schema_oid = fs.oid AND c.database_name = fs.database_name WHERE c.database_name = '{}' AND COALESCE(fs.full_schema_name, c.schema_name) = '{}' AND c.table_name = '{}' ORDER BY c.column_index",
            FULL_SCHEMAS_CTE, safe_db, safe_schema, safe_table
        );
        if let Ok(mut stmt) = conn.prepare(&col_cte_sql) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        cols.push((name, typ));
                    }
                }
            }
        }
        if cols.is_empty() {
            let col_query = format!(
                "SELECT column_name, data_type FROM duckdb_columns() WHERE database_name = '{}' AND schema_name = '{}' AND table_name = '{}' ORDER BY column_index",
                safe_db, safe_leaf_schema, safe_table
            );
            if let Ok(mut stmt) = conn.prepare(&col_query) {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(row)) = rows.next() {
                        if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                            cols.push((name, typ));
                        }
                    }
                }
            }
        }
        if cols.is_empty() && schema == "main" {
            // Session temp tables/views live in catalog 'temp' while rendered under the active DB
            let temp_col_query = format!(
                "SELECT column_name, data_type FROM duckdb_columns() WHERE database_name = 'temp' AND schema_name = 'main' AND table_name = '{}' ORDER BY column_index",
                safe_table
            );
            if let Ok(mut stmt) = conn.prepare(&temp_col_query) {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(row)) = rows.next() {
                        if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                            cols.push((name, typ));
                        }
                    }
                }
            }
        }
    }

    // 6. PRAGMA table_info fallback
    if cols.is_empty() {
        let quoted_db = quote_qualified_identifier(db);
        let quoted_schema = quote_qualified_identifier(schema);
        let quoted_table = format!("\"{}\"", table.replace('"', "\"\""));
        let pragma_target = if schema == "main" {
            format!("{}.{}", quoted_db, quoted_table)
        } else {
            format!("{}.{}.{}", quoted_db, quoted_schema, quoted_table)
        };
        let pragma_queries = if is_quack && db == "target_db" {
            vec![
                wrap_quack_alias_query("target_db", &format!("PRAGMA table_info({})", quote_literal(table))),
                format!("PRAGMA table_info({})", quote_literal(&pragma_target)),
            ]
        } else if is_quack {
            vec![
                wrap_quack_alias_query(
                    "target_db",
                    &format!("PRAGMA table_info({})", quote_literal(&pragma_target)),
                ),
                format!("PRAGMA table_info({})", quote_literal(&pragma_target)),
            ]
        } else {
            vec![format!("PRAGMA table_info({})", quote_literal(&pragma_target))]
        };

        for query in &pragma_queries {
            if let Ok(mut stmt) = conn.prepare(query) {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(row)) = rows.next() {
                        if let Ok(col_name) = row.get::<_, String>(1) {
                            let data_type: String = row.get(2).unwrap_or_else(|_| "UNKNOWN".to_string());
                            cols.push((col_name, data_type));
                        }
                    }
                }
            }
            if !cols.is_empty() {
                break;
            }
        }
    }

    if cols.is_empty() {
        // Fallback to simple table name
        let simple_name = table.replace('\'', "''");
        if let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info('{}')", simple_name)) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(col_name) = row.get::<_, String>(1) {
                        let data_type: String = row.get(2).unwrap_or_else(|_| "UNKNOWN".to_string());
                        cols.push((col_name, data_type));
                    }
                }
            }
        }
    }

    // Determine primary key columns for this table (exact catalog + schema to avoid cross-catalog/cross-schema leakage)
    let mut pk_set = HashSet::new();

    let pk_cte_query = format!(
        "{} SELECT unnest(c.constraint_column_names) \
         FROM duckdb_constraints() c \
         LEFT JOIN full_schemas fs ON c.schema_oid = fs.oid AND c.database_name = fs.database_name \
         WHERE c.constraint_type = 'PRIMARY KEY' \
           AND c.database_name = '{}' \
           AND COALESCE(fs.full_schema_name, c.schema_name) = '{}' \
           AND c.table_name = '{}'",
        FULL_SCHEMAS_CTE, safe_db, safe_schema, safe_table
    );
    if let Ok(mut stmt) = conn.prepare(&pk_cte_query) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let Ok(col) = row.get::<_, String>(0) {
                    pk_set.insert(col.to_lowercase());
                }
            }
        }
    }

    if pk_set.is_empty() {
        let pk_query = format!(
            "SELECT unnest(constraint_column_names) \
             FROM duckdb_constraints() \
             WHERE constraint_type = 'PRIMARY KEY' \
               AND database_name = '{}' \
               AND schema_name = '{}' \
               AND table_name = '{}'",
            safe_db, safe_leaf_schema, safe_table
        );
        if let Ok(mut stmt) = conn.prepare(&pk_query) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(col) = row.get::<_, String>(0) {
                        pk_set.insert(col.to_lowercase());
                    }
                }
            }
        }
    }

    if pk_set.is_empty() && is_quack {
        let inner_pk = format!(
            "SELECT unnest(constraint_column_names) FROM duckdb_constraints() WHERE constraint_type = 'PRIMARY KEY' AND (schema_name = {} OR schema_name = {}) AND table_name = {}",
            quote_literal(schema),
            quote_literal(leaf_schema),
            quote_literal(table)
        );
        let q_pk_query = wrap_quack_alias_query("target_db", &inner_pk);
        if let Ok(mut stmt) = conn.prepare(&q_pk_query) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(col) = row.get::<_, String>(0) {
                        pk_set.insert(col.to_lowercase());
                    }
                }
            }
        }
    }

    // Determine foreign key columns for this table: col_name -> "target_table.target_col"
    let mut fk_map: HashMap<String, String> = HashMap::new();
    let fk_cte_query = format!(
        "{} SELECT \
            COALESCE(array_to_string(c.constraint_column_names, ','), ''), \
            COALESCE(c.referenced_table, ''), \
            COALESCE(array_to_string(c.referenced_column_names, ','), '') \
         FROM duckdb_constraints() c \
         LEFT JOIN full_schemas fs ON c.schema_oid = fs.oid AND c.database_name = fs.database_name \
         WHERE c.constraint_type = 'FOREIGN KEY' \
           AND c.database_name = '{}' \
           AND COALESCE(fs.full_schema_name, c.schema_name) = '{}' \
           AND c.table_name = '{}'",
        FULL_SCHEMAS_CTE, safe_db, safe_schema, safe_table
    );
    let fk_fallback_query = format!(
        "SELECT \
            COALESCE(array_to_string(constraint_column_names, ','), ''), \
            COALESCE(referenced_table, ''), \
            COALESCE(array_to_string(referenced_column_names, ','), '') \
         FROM duckdb_constraints() \
         WHERE constraint_type = 'FOREIGN KEY' \
           AND database_name = '{}' \
           AND schema_name = '{}' \
           AND table_name = '{}'",
        safe_db, safe_leaf_schema, safe_table
    );
    for fk_query in [&fk_cte_query, &fk_fallback_query] {
        if !fk_map.is_empty() {
            break;
        }
        if let Ok(mut stmt) = conn.prepare(fk_query) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(cols_str), Ok(ref_tbl), Ok(ref_cols_str)) = (
                        row.get::<_, String>(0),
                        row.get::<_, String>(1),
                        row.get::<_, String>(2),
                    ) {
                        let cols: Vec<&str> = cols_str.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                        let ref_cols: Vec<&str> = ref_cols_str.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                        for (i, c) in cols.iter().enumerate() {
                            let target = if let Some(rc) = ref_cols.get(i) {
                                if ref_tbl.is_empty() {
                                    rc.to_string()
                                } else {
                                    format!("{}.{}", ref_tbl, rc)
                                }
                            } else if !ref_tbl.is_empty() {
                                ref_tbl.clone()
                            } else {
                                "unknown".to_string()
                            };
                            fk_map.insert(c.to_lowercase(), target);
                        }
                    }
                }
            }
        }
    }

    if fk_map.is_empty() && is_quack {
        let inner_fk = format!(
            "SELECT array_to_string(constraint_column_names, ',') as constraint_column_names, referenced_table, array_to_string(referenced_column_names, ',') as referenced_column_names FROM duckdb_constraints() WHERE constraint_type = 'FOREIGN KEY' AND (schema_name = {} OR schema_name = {}) AND table_name = {}",
            quote_literal(schema),
            quote_literal(leaf_schema),
            quote_literal(table)
        );
        let q_fk_query = format!(
            "SELECT COALESCE(constraint_column_names, ''), COALESCE(referenced_table, ''), COALESCE(referenced_column_names, '') FROM {}.query({})",
            quote_ident("target_db"),
            quote_literal(&inner_fk)
        );
        if let Ok(mut stmt) = conn.prepare(&q_fk_query) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(cols_str), Ok(ref_tbl), Ok(ref_cols_str)) = (
                        row.get::<_, String>(0),
                        row.get::<_, String>(1),
                        row.get::<_, String>(2),
                    ) {
                        let cols: Vec<&str> = cols_str.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                        let ref_cols: Vec<&str> = ref_cols_str.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
                        for (i, c) in cols.iter().enumerate() {
                            let target = if let Some(rc) = ref_cols.get(i) {
                                if ref_tbl.is_empty() {
                                    rc.to_string()
                                } else {
                                    format!("{}.{}", ref_tbl, rc)
                                }
                            } else if !ref_tbl.is_empty() {
                                ref_tbl.clone()
                            } else {
                                "unknown".to_string()
                            };
                            fk_map.insert(c.to_lowercase(), target);
                        }
                    }
                }
            }
        }
    }

    cols.into_iter().map(|(name, typ)| {
        let lower = name.to_lowercase();
        let is_pk = pk_set.contains(&lower);
        let fk_target = fk_map.get(&lower).cloned();
        let is_fk = fk_target.is_some();
        TableColumnInfo {
            name,
            data_type: typ,
            is_pk,
            is_fk,
            fk_target,
        }
    }).collect()
}

/// Discovers all databases, tables, views, macros, and queries in the DuckDB environment.
pub fn load_explorer_metadata(
    conn: &Connection,
    project_dir: &Path,
    is_quack: bool,
) -> ExplorerMetadata {
    load_explorer_metadata_with_options(conn, project_dir, is_quack, true, true)
}

/// Discovers catalog metadata with fine-grained control over expensive remote passes:
/// - `include_snapshots`: whether to eagerly call `ducklake_snapshots()` on every DuckLake catalog
/// - `include_columns`: whether to eagerly scan `duckdb_columns()` across all catalogs for autocomplete
pub fn load_explorer_metadata_with_options(
    conn: &Connection,
    project_dir: &Path,
    is_quack: bool,
    include_snapshots: bool,
    include_columns: bool,
) -> ExplorerMetadata {
    let mut remote_dbs: Vec<(String, String, Option<String>, bool)> = Vec::new();
    if is_quack {
        let quack_db_sql = "SELECT database_name, type, path, readonly FROM target_db.query('SELECT database_name, type, path, readonly FROM duckdb_databases() WHERE internal = false')";
        if let Ok(mut stmt) = conn.prepare(quack_db_sql) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        let path: Option<String> = row.get(2).ok();
                        let readonly: bool = row.get(3).unwrap_or(false);
                        remote_dbs.push((name, typ, path, readonly));
                    }
                }
            }
        }
    }

    let is_remote_multi_db = remote_dbs.len() > 1;

    let active_database: String = if is_remote_multi_db {
        conn.query_row(
            "SELECT * FROM target_db.query('SELECT current_database()')",
            [],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| "memory".to_string())
    } else if is_quack {
        "target_db".to_string()
    } else {
        conn.query_row("SELECT current_database();", [], |r| r.get(0))
            .unwrap_or_else(|_| "memory".to_string())
    };

    let mut raw_dbs: Vec<(String, String, Option<String>, bool)> = Vec::new();
    if is_remote_multi_db {
        raw_dbs = remote_dbs.clone();
    }
    if let Ok(mut stmt) = conn.prepare("SELECT database_name, type, path, readonly FROM duckdb_databases() WHERE internal = false") {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    if is_remote_multi_db && (name == "target_db" || name == "memory") {
                        continue;
                    }
                    if !raw_dbs.iter().any(|d| d.0.eq_ignore_ascii_case(&name)) {
                        let path: Option<String> = row.get(2).ok();
                        let readonly: bool = row.get(3).unwrap_or(false);
                        raw_dbs.push((name, typ, path, readonly));
                    }
                }
            }
        }
    }
    if raw_dbs.is_empty() {
        raw_dbs.push((active_database.clone(), "duckdb".to_string(), None, false));
    }

    let db_types: HashMap<String, String> = raw_dbs
        .iter()
        .map(|(n, t, _, _)| (n.to_ascii_lowercase(), t.to_ascii_lowercase()))
        .collect();

    let mut all_tables: Vec<TableEntry> = Vec::new();
    let mut tables_query_ok = false;
    if is_quack {
        let quack_tbl_sql = format!(
            "SELECT * FROM target_db.query('{} SELECT t.database_name, COALESCE(fs.full_schema_name, t.schema_name) AS schema_name, t.table_name, t.estimated_size, t.temporary FROM duckdb_tables() t LEFT JOIN full_schemas fs ON t.schema_oid = fs.oid AND t.database_name = fs.database_name WHERE t.internal = false')",
            FULL_SCHEMAS_CTE.replace('\'', "''")
        );
        let prep = conn.prepare(&quack_tbl_sql).or_else(|_| {
            let fallback = "SELECT database_name, schema_name, table_name, estimated_size, temporary FROM target_db.query('SELECT database_name, schema_name, table_name, estimated_size, temporary FROM duckdb_tables() WHERE internal = false')";
            conn.prepare(fallback)
        });
        if let Ok(mut stmt) = prep {
            if let Ok(mut rows) = stmt.query([]) {
                tables_query_ok = true;
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(db), Ok(schema), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2)) {
                        if table.starts_with("__duckpack_") {
                            continue;
                        }
                        let est: Option<i64> = row.get(3).ok();
                        let is_temp: bool = row.get(4).unwrap_or(false) || db == "temp";
                        all_tables.push(TableEntry {
                            database: if is_temp { active_database.clone() } else if !is_remote_multi_db { "target_db".to_string() } else { db },
                            schema,
                            name: table,
                            row_count: est,
                            is_temporary: is_temp,
                        });
                    }
                }
            }
        }
    }

    // Query tables on conn (local and non-quack attached databases, e.g. mssql, ducklake, postgres)
    let tbl_sql = format!(
        "{} SELECT t.database_name, COALESCE(fs.full_schema_name, t.schema_name) AS schema_name, t.table_name, t.estimated_size, t.temporary FROM duckdb_tables() t LEFT JOIN full_schemas fs ON t.schema_oid = fs.oid AND t.database_name = fs.database_name WHERE t.internal = false",
        FULL_SCHEMAS_CTE
    );
    let prep = conn.prepare(&tbl_sql).or_else(|_| {
        conn.prepare("SELECT database_name, schema_name, table_name, estimated_size, temporary FROM duckdb_tables() WHERE internal = false")
    });
    if let Ok(mut stmt) = prep {
        if let Ok(mut rows) = stmt.query([]) {
            tables_query_ok = true;
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(db), Ok(schema), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2)) {
                    if table.starts_with("__duckpack_") {
                        continue;
                    }
                    if is_quack && (db == "target_db" || db == "memory") {
                        continue;
                    }
                    let est: Option<i64> = row.get(3).ok();
                    let is_temp: bool = row.get(4).unwrap_or(false) || db == "temp";
                    let target_database = if is_temp { active_database.clone() } else { db };
                    if !all_tables.iter().any(|t| t.database.eq_ignore_ascii_case(&target_database) && t.schema.eq_ignore_ascii_case(&schema) && t.name.eq_ignore_ascii_case(&table)) {
                        all_tables.push(TableEntry {
                            database: target_database,
                            schema,
                            name: table,
                            row_count: est,
                            is_temporary: is_temp,
                        });
                    }
                }
            }
        }
    }

    // Query tables from attached quack databases
    for (name, typ, _, _) in &raw_dbs {
        if typ.eq_ignore_ascii_case("quack") {
            if is_quack && name == "target_db" {
                continue;
            }
            let inner_tbl = "SELECT schema_name, table_name, estimated_size, temporary FROM duckdb_tables() WHERE internal = false";
            let sql = if is_remote_multi_db {
                let mid_sql = format!(
                    "SELECT {} AS database_name, schema_name, table_name, estimated_size, temporary FROM {}.query({})",
                    quote_literal(name),
                    quote_ident(name),
                    quote_literal(inner_tbl)
                );
                wrap_quack_alias_query("target_db", &mid_sql)
            } else {
                format!(
                    "SELECT {} AS database_name, schema_name, table_name, estimated_size, temporary FROM {}.query({})",
                    quote_literal(name),
                    quote_ident(name),
                    quote_literal(inner_tbl)
                )
            };
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(row)) = rows.next() {
                        if let (Ok(db), Ok(schema), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2)) {
                            if table.starts_with("__duckpack_") {
                                continue;
                            }
                            let est: Option<i64> = row.get(3).ok();
                            let is_temp: bool = row.get(4).unwrap_or(false) || db == "temp";
                            let target_database = if is_temp { active_database.clone() } else { db };
                            if !all_tables.iter().any(|t| t.database.eq_ignore_ascii_case(&target_database) && t.schema.eq_ignore_ascii_case(&schema) && t.name.eq_ignore_ascii_case(&table)) {
                                all_tables.push(TableEntry {
                                    database: target_database,
                                    schema,
                                    name: table,
                                    row_count: est,
                                    is_temporary: is_temp,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // When `is_quack` is true, the local `duckdb_tables()` query above skipped `memory`;
    // merge local session temporary tables directly on `conn`. (Non-quack sessions already fetched them above.)
    if is_quack {
        let temp_tbl_sql = format!(
            "{} SELECT COALESCE(fs.full_schema_name, t.schema_name) AS schema_name, t.table_name, t.estimated_size FROM duckdb_tables() t LEFT JOIN full_schemas fs ON t.schema_oid = fs.oid AND t.database_name = fs.database_name WHERE (t.temporary = true OR t.database_name = 'temp') AND t.internal = false",
            FULL_SCHEMAS_CTE
        );
        let prep_temp = conn.prepare(&temp_tbl_sql).or_else(|_| {
            conn.prepare("SELECT schema_name, table_name, estimated_size FROM duckdb_tables() WHERE (temporary = true OR database_name = 'temp') AND internal = false")
        });
        if let Ok(mut stmt) = prep_temp {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        if table.starts_with("__duckpack_") {
                            continue;
                        }
                        let est: Option<i64> = row.get(2).ok();
                        if !all_tables.iter().any(|t| t.is_temporary && t.name.eq_ignore_ascii_case(&table) && t.schema.eq_ignore_ascii_case(&schema)) {
                            all_tables.push(TableEntry {
                                database: active_database.clone(),
                                schema,
                                name: table,
                                row_count: est,
                                is_temporary: true,
                            });
                        }
                    }
                }
            }
        }
    }

    // Information schema fallback ONLY if duckdb_tables() failed (avoid full cross-catalog scans on empty DBs)
    if !tables_query_ok && all_tables.is_empty() {
        if let Ok(mut stmt) = conn.prepare("SELECT table_schema, table_name FROM information_schema.tables WHERE table_type = 'BASE TABLE' AND table_schema NOT IN ('information_schema', 'pg_catalog')") {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        all_tables.push(TableEntry {
                            database: active_database.clone(),
                            schema,
                            name,
                            row_count: None,
                            is_temporary: false,
                        });
                    }
                }
            }
        }
    }

    // Query exact live row count for local DuckDB / temp tables (O(1) in-process) and `_duckpack_auth`
    // visibility checks. Remote / lake / external catalogs (`ducklake`, `quack`, `mssql`, `postgres`,
    // `mysql`, `sqlite`) keep `duckdb_tables().estimated_size` to avoid N serial network/S3 scans at startup.
    for t in &mut all_tables {
        let is_auth_schema = t.schema.eq_ignore_ascii_case("_duckpack_auth");
        let db_type = db_types
            .get(&t.database.to_ascii_lowercase())
            .map(|s| s.as_str())
            .unwrap_or("duckdb");
        let is_local_duckdb = t.is_temporary || db_type == "duckdb";
        if !is_local_duckdb && !is_auth_schema {
            continue;
        }
        let quoted_db = quote_qualified_identifier(&t.database);
        let quoted_schema = quote_qualified_identifier(&t.schema);
        let quoted_table = format!("\"{}\"", t.name.replace('"', "\"\""));
        let count_sql = if t.is_temporary {
            format!("SELECT count(*) FROM {}", quoted_table)
        } else if is_quack && !is_remote_multi_db && t.database == "target_db" {
            format!("SELECT count(*) FROM target_db.{}.{}", quoted_schema, quoted_table)
        } else if is_quack
            && remote_dbs.iter().any(|d| d.0.eq_ignore_ascii_case(&t.database))
            && t.database != "memory"
        {
            wrap_quack_alias_query(
                "target_db",
                &format!("SELECT count(*) FROM {}.{}.{}", quoted_db, quoted_schema, quoted_table),
            )
        } else {
            format!("SELECT count(*) FROM {}.{}.{}", quoted_db, quoted_schema, quoted_table)
        };
        match conn.query_row(&count_sql, [], |r| r.get::<_, i64>(0)) {
            Ok(count) => {
                t.row_count = Some(count);
            }
            Err(_) if is_auth_schema => {
                t.row_count = None;
            }
            Err(_) => {}
        }
    }
    // Hide internal _duckpack_auth tables from the Explorer when the connected user lacks access (non-admin)
    all_tables.retain(|t| !(t.schema.eq_ignore_ascii_case("_duckpack_auth") && t.row_count.is_none()));

    let mut all_views: Vec<ViewEntry> = Vec::new();
    let mut views_query_ok = false;
    if is_quack {
        let quack_view_sql = format!(
            "SELECT * FROM target_db.query('{} SELECT v.database_name, COALESCE(fs.full_schema_name, v.schema_name) AS schema_name, v.view_name, v.temporary FROM duckdb_views() v LEFT JOIN full_schemas fs ON v.schema_oid = fs.oid AND v.database_name = fs.database_name WHERE v.internal = false')",
            FULL_SCHEMAS_CTE.replace('\'', "''")
        );
        let prep = conn.prepare(&quack_view_sql).or_else(|_| {
            let fallback = "SELECT database_name, schema_name, view_name, temporary FROM target_db.query('SELECT database_name, schema_name, view_name, temporary FROM duckdb_views() WHERE internal = false')";
            conn.prepare(fallback)
        });
        if let Ok(mut stmt) = prep {
            if let Ok(mut rows) = stmt.query([]) {
                views_query_ok = true;
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(db), Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2)) {
                        if name.starts_with("__duckpack_") {
                            continue;
                        }
                        let is_temp: bool = row.get(3).unwrap_or(false) || db == "temp";
                        all_views.push(ViewEntry {
                            database: if is_temp { active_database.clone() } else if !is_remote_multi_db { "target_db".to_string() } else { db },
                            schema,
                            name,
                            is_temporary: is_temp,
                        });
                    }
                }
            }
        }
    }

    let view_sql = format!(
        "{} SELECT v.database_name, COALESCE(fs.full_schema_name, v.schema_name) AS schema_name, v.view_name, v.temporary FROM duckdb_views() v LEFT JOIN full_schemas fs ON v.schema_oid = fs.oid AND v.database_name = fs.database_name WHERE v.internal = false",
        FULL_SCHEMAS_CTE
    );
    let prep = conn.prepare(&view_sql).or_else(|_| {
        conn.prepare("SELECT database_name, schema_name, view_name, temporary FROM duckdb_views() WHERE internal = false")
    });
    if let Ok(mut stmt) = prep {
        if let Ok(mut rows) = stmt.query([]) {
            views_query_ok = true;
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(db), Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2)) {
                    if name.starts_with("__duckpack_") {
                        continue;
                    }
                    if is_quack && (db == "target_db" || db == "memory") {
                        continue;
                    }
                    let is_temp: bool = row.get(3).unwrap_or(false) || db == "temp";
                    let target_database = if is_temp { active_database.clone() } else { db };
                    if !all_views.iter().any(|v| v.database.eq_ignore_ascii_case(&target_database) && v.schema.eq_ignore_ascii_case(&schema) && v.name.eq_ignore_ascii_case(&name)) {
                        all_views.push(ViewEntry {
                            database: target_database,
                            schema,
                            name,
                            is_temporary: is_temp,
                        });
                    }
                }
            }
        }
    }

    // Query views from attached quack databases
    for (name, typ, _, _) in &raw_dbs {
        if typ.eq_ignore_ascii_case("quack") {
            if is_quack && name == "target_db" {
                continue;
            }
            let safe_name = name.replace('\'', "''");
            let sql = if is_remote_multi_db {
                format!(
                    "SELECT * FROM target_db.query('SELECT ''{}'' AS database_name, schema_name, view_name, temporary FROM {}.query(''SELECT schema_name, view_name, temporary FROM duckdb_views() WHERE internal = false'')')",
                    safe_name, safe_name
                )
            } else {
                format!(
                    "SELECT '{}' AS database_name, schema_name, view_name, temporary FROM {}.query('SELECT schema_name, view_name, temporary FROM duckdb_views() WHERE internal = false')",
                    safe_name, safe_name
                )
            };
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(row)) = rows.next() {
                        if let (Ok(db), Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2)) {
                            if name.starts_with("__duckpack_") {
                                continue;
                            }
                            let is_temp: bool = row.get(3).unwrap_or(false) || db == "temp";
                            let target_database = if is_temp { active_database.clone() } else { db };
                            if !all_views.iter().any(|v| v.database.eq_ignore_ascii_case(&target_database) && v.schema.eq_ignore_ascii_case(&schema) && v.name.eq_ignore_ascii_case(&name)) {
                                all_views.push(ViewEntry {
                                    database: target_database,
                                    schema,
                                    name,
                                    is_temporary: is_temp,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // When `is_quack` is true, merge local temporary views directly on `conn`.
    if is_quack {
        let temp_view_sql = format!(
            "{} SELECT COALESCE(fs.full_schema_name, v.schema_name) AS schema_name, v.view_name FROM duckdb_views() v LEFT JOIN full_schemas fs ON v.schema_oid = fs.oid AND v.database_name = fs.database_name WHERE (v.temporary = true OR v.database_name = 'temp') AND v.internal = false",
            FULL_SCHEMAS_CTE
        );
        let prep_temp_view = conn.prepare(&temp_view_sql).or_else(|_| {
            conn.prepare("SELECT schema_name, view_name FROM duckdb_views() WHERE (temporary = true OR database_name = 'temp') AND internal = false")
        });
        if let Ok(mut stmt) = prep_temp_view {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        if name.starts_with("__duckpack_") {
                            continue;
                        }
                        if !all_views.iter().any(|v| v.is_temporary && v.name.eq_ignore_ascii_case(&name) && v.schema.eq_ignore_ascii_case(&schema)) {
                            all_views.push(ViewEntry {
                                database: active_database.clone(),
                                schema,
                                name,
                                is_temporary: true,
                            });
                        }
                    }
                }
            }
        }
    }

    // Information schema fallback ONLY if duckdb_views() failed (avoid full cross-catalog scans when DB has 0 views)
    if !views_query_ok && all_views.is_empty() {
        if let Ok(mut stmt) = conn.prepare("SELECT table_schema, table_name FROM information_schema.tables WHERE table_type = 'VIEW' AND table_schema NOT IN ('information_schema', 'pg_catalog')") {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        if name.starts_with("__duckpack_") {
                            continue;
                        }
                        all_views.push(ViewEntry {
                            database: active_database.clone(),
                            schema,
                            name,
                            is_temporary: false,
                        });
                    }
                }
            }
        }
    }

    let mut all_triggers: Vec<TriggerEntry> = Vec::new();
    if is_quack {
        let quack_trg_sql = format!(
            "SELECT * FROM target_db.query('{} SELECT trg.database_name, COALESCE(fs.full_schema_name, trg.schema_name) AS schema_name, trg.trigger_name, trg.table_name FROM duckdb_triggers() trg LEFT JOIN full_schemas fs ON trg.schema_oid = fs.oid AND trg.database_name = fs.database_name')",
            FULL_SCHEMAS_CTE.replace('\'', "''")
        );
        let prep = conn.prepare(&quack_trg_sql).or_else(|_| {
            let fallback = "SELECT database_name, schema_name, trigger_name, table_name FROM target_db.query('SELECT database_name, schema_name, trigger_name, table_name FROM duckdb_triggers()')";
            conn.prepare(fallback)
        });
        if let Ok(mut stmt) = prep {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(db), Ok(schema), Ok(trg), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2), row.get::<_, String>(3)) {
                        all_triggers.push(TriggerEntry {
                            database: if !is_remote_multi_db { "target_db".to_string() } else { db },
                            schema,
                            name: trg,
                            table_name: table,
                        });
                    }
                }
            }
        }
    }

    let trg_sql = format!(
        "{} SELECT trg.database_name, COALESCE(fs.full_schema_name, trg.schema_name) AS schema_name, trg.trigger_name, trg.table_name FROM duckdb_triggers() trg LEFT JOIN full_schemas fs ON trg.schema_oid = fs.oid AND trg.database_name = fs.database_name",
        FULL_SCHEMAS_CTE
    );
    let prep = conn.prepare(&trg_sql).or_else(|_| {
        conn.prepare("SELECT database_name, schema_name, trigger_name, table_name FROM duckdb_triggers()")
    });
    if let Ok(mut stmt) = prep {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(db), Ok(schema), Ok(trg), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2), row.get::<_, String>(3)) {
                    if is_quack && (db == "target_db" || db == "memory") {
                        continue;
                    }
                    if !all_triggers.iter().any(|t| t.database.eq_ignore_ascii_case(&db) && t.schema.eq_ignore_ascii_case(&schema) && t.name.eq_ignore_ascii_case(&trg)) {
                        all_triggers.push(TriggerEntry {
                            database: db,
                            schema,
                            name: trg,
                            table_name: table,
                        });
                    }
                }
            }
        }
    }

    let mut databases: Vec<DatabaseInfo> = Vec::new();
    let is_remote_quack = is_quack || raw_dbs.iter().any(|d| d.0 == "target_db" || d.1.eq_ignore_ascii_case("quack"));
    for (name, db_type, path, readonly) in &raw_dbs {
        let mut db_tables: Vec<TableEntry> = all_tables.iter().filter(|t| &t.database == name).cloned().collect();
        let mut db_views: Vec<ViewEntry> = all_views.iter().filter(|v| &v.database == name).cloned().collect();
        let mut db_triggers: Vec<TriggerEntry> = all_triggers.iter().filter(|t| &t.database == name).cloned().collect();
        db_tables.sort_by(|a, b| a.display_name().to_lowercase().cmp(&b.display_name().to_lowercase()));
        db_views.sort_by(|a, b| a.display_name().to_lowercase().cmp(&b.display_name().to_lowercase()));
        db_triggers.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

        // If 'memory' is empty and not the active database, skip it only in classic single local DB mode
        if !is_remote_quack && raw_dbs.len() <= 1 && name == "memory" && active_database != "memory" && db_tables.is_empty() && db_views.is_empty() && db_triggers.is_empty() {
            continue;
        }

        let is_active = name == &active_database;
        let is_ducklake = db_type.eq_ignore_ascii_case("ducklake");
        let (db_snapshots, snapshots_loaded) = if is_ducklake {
            if include_snapshots {
                (load_ducklake_snapshots(conn, name, is_quack), true)
            } else {
                (Vec::new(), false)
            }
        } else {
            (Vec::new(), true)
        };
        databases.push(DatabaseInfo {
            name: name.clone(),
            db_type: db_type.clone(),
            path: path.clone(),
            is_active,
            readonly: *readonly,
            tables: db_tables,
            views: db_views,
            triggers: db_triggers,
            snapshots: db_snapshots,
            snapshots_loaded,
        });
    }

    // Sort: active database first, then alphabetical
    databases.sort_by(|a, b| {
        if a.is_active && !b.is_active {
            std::cmp::Ordering::Less
        } else if !a.is_active && b.is_active {
            std::cmp::Ordering::Greater
        } else {
            a.name.cmp(&b.name)
        }
    });

    // Populate flat lists for single-db mode (or active db)
    let mut tables: Vec<String> = Vec::new();
    let mut table_counts: HashMap<String, i64> = HashMap::new();
    let mut views: Vec<String> = Vec::new();
    let mut triggers: Vec<String> = Vec::new();
    let mut snapshots: Vec<SnapshotEntry> = Vec::new();
    let mut temp_tables: HashSet<String> = HashSet::new();
    let mut temp_views: HashSet<String> = HashSet::new();

    for t in &all_tables {
        if t.is_temporary {
            temp_tables.insert(t.name.clone());
            temp_tables.insert(t.display_name());
        }
    }
    for v in &all_views {
        if v.is_temporary {
            temp_views.insert(v.name.clone());
            temp_views.insert(v.display_name());
        }
    }

    if let Some(active_info) = databases.iter().find(|d| d.is_active).or_else(|| databases.first()) {
        for t in &active_info.tables {
            let disp = t.display_name();
            tables.push(disp.clone());
            if let Some(c) = t.row_count {
                table_counts.insert(disp, c);
            }
        }
        for v in &active_info.views {
            views.push(v.display_name());
        }
        for trg in &active_info.triggers {
            triggers.push(format!("{} (on {})", trg.display_name(), trg.table_name));
        }
        snapshots = active_info.snapshots.clone();
    }

    let mut macros: Vec<String> = Vec::new();
    if is_remote_multi_db || is_quack {
        let quack_macro_sql = "SELECT function_name FROM target_db.query('SELECT DISTINCT CASE WHEN schema_name = ''main'' THEN function_name ELSE schema_name || ''.'' || function_name END AS function_name FROM duckdb_functions() WHERE function_type IN (''macro'', ''table_macro'') AND internal = false ORDER BY 1')";
        if let Ok(mut stmt) = conn.prepare(quack_macro_sql) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(name) = row.get::<_, String>(0) {
                        if name.starts_with("__duckpack_") {
                            continue;
                        }
                        if !macros.contains(&name) { macros.push(name); }
                    }
                }
            }
        }
    }
    if macros.is_empty() {
        if let Ok(mut stmt) = conn.prepare("SELECT DISTINCT CASE WHEN schema_name = 'main' THEN function_name ELSE schema_name || '.' || function_name END FROM duckdb_functions() WHERE function_type IN ('macro', 'table_macro') AND internal = false ORDER BY 1") {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(name) = row.get::<_, String>(0) {
                        if name.starts_with("__duckpack_") {
                            continue;
                        }
                        if !macros.contains(&name) { macros.push(name); }
                    }
                }
            }
        }
    }

    let mut dictionary: Vec<String> = Vec::new();
    for db in &databases {
        dictionary.push(db.name.clone());
        for t in &db.tables {
            dictionary.push(t.name.clone());
            dictionary.push(t.display_name());
            dictionary.push(format!("{}.{}", db.name, t.name));
            dictionary.push(t.qualified_name());
        }
        for v in &db.views {
            dictionary.push(v.name.clone());
            dictionary.push(v.display_name());
            dictionary.push(format!("{}.{}", db.name, v.name));
            dictionary.push(v.qualified_name());
        }
        for trg in &db.triggers {
            dictionary.push(trg.name.clone());
            dictionary.push(trg.display_name());
            dictionary.push(format!("{}.{}", db.name, trg.name));
            dictionary.push(trg.qualified_name());
        }
    }

    // Column names & types for autocomplete / IntelliSense (optional so startup/refresh can warm columns asynchronously)
    let mut columns: Vec<ColumnMeta> = Vec::new();
    if include_columns {
        if let Ok(mut stmt) = conn.prepare("SELECT database_name, schema_name, table_name, column_name, data_type FROM duckdb_columns() WHERE internal = false") {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(db), Ok(schema), Ok(table), Ok(col)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2), row.get::<_, String>(3)) {
                        let data_type: String = row.get(4).unwrap_or_default();
                        dictionary.push(col.clone());
                        dictionary.push(format!("{}.{}", table, col));
                        dictionary.push(format!("{}.{}.{}", db, table, col));
                        dictionary.push(format!("{}.{}.{}.{}", db, schema, table, col));
                        columns.push(ColumnMeta {
                            database: db,
                            schema,
                            table,
                            name: col,
                            data_type,
                        });
                    }
                }
            }
        }

        if is_remote_multi_db {
            let quack_col_sql = "SELECT database_name, schema_name, table_name, column_name, data_type FROM target_db.query('SELECT database_name, schema_name, table_name, column_name, data_type FROM duckdb_columns() WHERE internal = false')";
            if let Ok(mut stmt) = conn.prepare(quack_col_sql) {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(row)) = rows.next() {
                        if let (Ok(db), Ok(schema), Ok(table), Ok(col)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2), row.get::<_, String>(3)) {
                            let data_type: String = row.get(4).unwrap_or_default();
                            dictionary.push(col.clone());
                            dictionary.push(format!("{}.{}", table, col));
                            dictionary.push(format!("{}.{}.{}", db, table, col));
                            dictionary.push(format!("{}.{}.{}.{}", db, schema, table, col));
                            columns.push(ColumnMeta {
                                database: db,
                                schema,
                                table,
                                name: col,
                                data_type,
                            });
                        }
                    }
                }
            }
        }

        for (name, typ, _, _) in &raw_dbs {
            if typ.eq_ignore_ascii_case("quack") {
                let inner_cols = "SELECT schema_name, table_name, column_name, data_type FROM duckdb_columns() WHERE internal = false";
                let sql = if is_remote_multi_db {
                    let mid_sql = format!(
                        "SELECT {} AS database_name, schema_name, table_name, column_name, data_type FROM {}.query({})",
                        quote_literal(name),
                        quote_ident(name),
                        quote_literal(inner_cols)
                    );
                    wrap_quack_alias_query("target_db", &mid_sql)
                } else {
                    format!(
                        "SELECT {} AS database_name, schema_name, table_name, column_name, data_type FROM {}.query({})",
                        quote_literal(name),
                        quote_ident(name),
                        quote_literal(inner_cols)
                    )
                };
                if let Ok(mut stmt) = conn.prepare(&sql) {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(row)) = rows.next() {
                            if let (Ok(db), Ok(schema), Ok(table), Ok(col)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2), row.get::<_, String>(3)) {
                                let data_type: String = row.get(4).unwrap_or_default();
                                dictionary.push(col.clone());
                                dictionary.push(format!("{}.{}", table, col));
                                dictionary.push(format!("{}.{}.{}", db, table, col));
                                dictionary.push(format!("{}.{}.{}.{}", db, schema, table, col));
                                columns.push(ColumnMeta {
                                    database: db,
                                    schema,
                                    table,
                                    name: col,
                                    data_type,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    dictionary.extend(macros.clone());
    dictionary.sort();
    dictionary.dedup();

    let mut queries: Vec<String> = Vec::new();
    let queries_dir = project_dir.join("queries");
    if queries_dir.exists() {
        crate::query::collect_queries_recursive(&queries_dir, &queries_dir, &mut queries);
    }
    queries.sort();

    let foreign_keys = if include_columns {
        load_all_foreign_keys(conn)
    } else {
        Vec::new()
    };

    let (secrets, cloud_buckets) = load_secrets_and_buckets(conn);

    ExplorerMetadata {
        databases,
        active_database,
        tables,
        table_counts,
        views,
        temp_tables,
        temp_views,
        macros,
        triggers,
        snapshots,
        queries,
        dictionary,
        columns,
        foreign_keys,
        secrets,
        cloud_buckets,
    }
}

/// Lightweight loader for active DuckDB secrets and registered session cloud buckets (zero table scans).
pub fn load_secrets_and_buckets(conn: &Connection) -> (Vec<(String, String)>, Vec<String>) {
    let mut secrets: Vec<(String, String)> = Vec::new();
    if let Ok(mut stmt) = conn.prepare("SELECT name, type FROM duckdb_secrets() WHERE lower(type) IN ('s3', 'r2', 'gcs', 'azure', 'quack', 'motherduck', 'http', 'ducklake', 'postgres', 'mysql', 'mssql')") {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    secrets.push((name, typ));
                }
            }
        }
    }
    let cloud_buckets = crate::env_store::list_active_cloud_buckets();
    (secrets, cloud_buckets)
}

/// Incremental per-catalog metadata loader (O(1) catalog scope instead of O(N^2) workspace re-scans).
/// Introspects ONLY `db_name` (tables, views, triggers, and optional DuckLake snapshots) without
/// scanning any sibling attached databases or running global `duckdb_columns()`.
pub fn load_single_database_metadata(
    conn: &Connection,
    db_name: &str,
    is_quack: bool,
    include_snapshots: bool,
) -> Option<DatabaseInfo> {
    let safe_db = db_name.replace('\'', "''");
    let db_row = conn
        .query_row(
            &format!(
                "SELECT database_name, type, path, readonly FROM duckdb_databases() WHERE internal = false AND lower(database_name) = lower('{}') LIMIT 1",
                safe_db
            ),
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2).ok().flatten(),
                    r.get::<_, bool>(3).unwrap_or(false),
                ))
            },
        )
        .ok()?;
    let (actual_name, db_type, path, readonly) = db_row;
    let safe_actual = actual_name.replace('\'', "''");
    let is_quack_catalog = db_type.eq_ignore_ascii_case("quack");

    let mut tables: Vec<TableEntry> = Vec::new();
    if is_quack_catalog {
        let inner_tbl = "SELECT schema_name, table_name, estimated_size, temporary FROM duckdb_tables() WHERE internal = false";
        let sql = format!(
            "SELECT schema_name, table_name, estimated_size, temporary FROM {}.query({})",
            quote_ident(&actual_name),
            quote_literal(inner_tbl)
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        if table.starts_with("__duckpack_") {
                            continue;
                        }
                        let est: Option<i64> = row.get(2).ok();
                        let is_temp: bool = row.get(3).unwrap_or(false);
                        if !tables.iter().any(|t| t.schema.eq_ignore_ascii_case(&schema) && t.name.eq_ignore_ascii_case(&table)) {
                            tables.push(TableEntry {
                                database: actual_name.clone(),
                                schema,
                                name: table,
                                row_count: est,
                                is_temporary: is_temp,
                            });
                        }
                    }
                }
            }
        }
    } else {
        let tbl_sql = format!(
            "{} SELECT COALESCE(fs.full_schema_name, t.schema_name) AS schema_name, t.table_name, t.estimated_size, t.temporary FROM duckdb_tables() t LEFT JOIN full_schemas fs ON t.schema_oid = fs.oid AND t.database_name = fs.database_name WHERE t.internal = false AND t.database_name = '{}'",
            FULL_SCHEMAS_CTE, safe_actual
        );
        let prep = conn.prepare(&tbl_sql).or_else(|_| {
            conn.prepare(&format!(
                "SELECT schema_name, table_name, estimated_size, temporary FROM duckdb_tables() WHERE internal = false AND database_name = '{}'",
                safe_actual
            ))
        });
        if let Ok(mut stmt) = prep {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        if table.starts_with("__duckpack_") {
                            continue;
                        }
                        let est: Option<i64> = row.get(2).ok();
                        let is_temp: bool = row.get(3).unwrap_or(false);
                        if !tables.iter().any(|t| t.schema.eq_ignore_ascii_case(&schema) && t.name.eq_ignore_ascii_case(&table)) {
                            tables.push(TableEntry {
                                database: actual_name.clone(),
                                schema,
                                name: table,
                                row_count: est,
                                is_temporary: is_temp,
                            });
                        }
                    }
                }
            }
        }
    }

    // Exact row count ONLY for local DuckDB files (O(1) in-process) and `_duckpack_auth` visibility
    let is_local_duckdb = db_type.eq_ignore_ascii_case("duckdb");
    for t in &mut tables {
        let is_auth_schema = t.schema.eq_ignore_ascii_case("_duckpack_auth");
        if !is_local_duckdb && !is_auth_schema {
            continue;
        }
        let quoted_db = quote_qualified_identifier(&t.database);
        let quoted_schema = quote_qualified_identifier(&t.schema);
        let quoted_table = format!("\"{}\"", t.name.replace('"', "\"\""));
        let count_sql = format!(
            "SELECT count(*) FROM {}.{}.{}",
            quoted_db, quoted_schema, quoted_table
        );
        match conn.query_row(&count_sql, [], |r| r.get::<_, i64>(0)) {
            Ok(count) => t.row_count = Some(count),
            Err(_) if is_auth_schema => t.row_count = None,
            Err(_) => {}
        }
    }
    tables.retain(|t| !(t.schema.eq_ignore_ascii_case("_duckpack_auth") && t.row_count.is_none()));
    tables.sort_by(|a, b| a.display_name().to_lowercase().cmp(&b.display_name().to_lowercase()));

    let mut views: Vec<ViewEntry> = Vec::new();
    if is_quack_catalog {
        let inner_v = "SELECT schema_name, view_name, temporary FROM duckdb_views() WHERE internal = false";
        let sql = format!(
            "SELECT schema_name, view_name, temporary FROM {}.query({})",
            quote_ident(&actual_name),
            quote_literal(inner_v)
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        if name.starts_with("__duckpack_") {
                            continue;
                        }
                        let is_temp: bool = row.get(2).unwrap_or(false);
                        views.push(ViewEntry {
                            database: actual_name.clone(),
                            schema,
                            name,
                            is_temporary: is_temp,
                        });
                    }
                }
            }
        }
    } else {
        let view_sql = format!(
            "{} SELECT COALESCE(fs.full_schema_name, v.schema_name) AS schema_name, v.view_name, v.temporary FROM duckdb_views() v LEFT JOIN full_schemas fs ON v.schema_oid = fs.oid AND v.database_name = fs.database_name WHERE v.internal = false AND v.database_name = '{}'",
            FULL_SCHEMAS_CTE, safe_actual
        );
        let prep = conn.prepare(&view_sql).or_else(|_| {
            conn.prepare(&format!(
                "SELECT schema_name, view_name, temporary FROM duckdb_views() WHERE internal = false AND database_name = '{}'",
                safe_actual
            ))
        });
        if let Ok(mut stmt) = prep {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    if let (Ok(schema), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                        if name.starts_with("__duckpack_") {
                            continue;
                        }
                        let is_temp: bool = row.get(2).unwrap_or(false);
                        views.push(ViewEntry {
                            database: actual_name.clone(),
                            schema,
                            name,
                            is_temporary: is_temp,
                        });
                    }
                }
            }
        }
    }
    views.sort_by(|a, b| a.display_name().to_lowercase().cmp(&b.display_name().to_lowercase()));

    let mut triggers: Vec<TriggerEntry> = Vec::new();
    let trg_sql = format!(
        "{} SELECT COALESCE(fs.full_schema_name, trg.schema_name) AS schema_name, trg.trigger_name, trg.table_name FROM duckdb_triggers() trg LEFT JOIN full_schemas fs ON trg.schema_oid = fs.oid AND trg.database_name = fs.database_name WHERE trg.database_name = '{}'",
        FULL_SCHEMAS_CTE, safe_actual
    );
    let prep = conn.prepare(&trg_sql).or_else(|_| {
        conn.prepare(&format!(
            "SELECT schema_name, trigger_name, table_name FROM duckdb_triggers() WHERE database_name = '{}'",
            safe_actual
        ))
    });
    if let Ok(mut stmt) = prep {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(schema), Ok(trg), Ok(table)) = (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2)) {
                    triggers.push(TriggerEntry {
                        database: actual_name.clone(),
                        schema,
                        name: trg,
                        table_name: table,
                    });
                }
            }
        }
    }
    triggers.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let is_ducklake = db_type.eq_ignore_ascii_case("ducklake");
    let (snapshots, snapshots_loaded) = if is_ducklake {
        if include_snapshots {
            (load_ducklake_snapshots(conn, &actual_name, is_quack), true)
        } else {
            (Vec::new(), false)
        }
    } else {
        (Vec::new(), true)
    };

    Some(DatabaseInfo {
        name: actual_name,
        db_type,
        path,
        is_active: false,
        readonly,
        tables,
        views,
        triggers,
        snapshots,
        snapshots_loaded,
    })
}

/// Scoped per-database column metadata loader (`WHERE database_name = '<db_name>'`).
/// Returns both flat autocomplete terms and typed `ColumnMeta` entries in a single pass.
pub fn load_database_column_metadata(
    conn: &Connection,
    db_name: &str,
    db_type: &str,
) -> (Vec<String>, Vec<ColumnMeta>) {
    let mut terms = Vec::new();
    let mut columns = Vec::new();
    let sql = if db_type.eq_ignore_ascii_case("quack") {
        let inner = "SELECT schema_name, table_name, column_name, data_type FROM duckdb_columns() WHERE internal = false";
        format!(
            "SELECT {} AS database_name, schema_name, table_name, column_name, data_type FROM {}.query({})",
            quote_literal(db_name),
            quote_ident(db_name),
            quote_literal(inner)
        )
    } else {
        format!(
            "SELECT database_name, schema_name, table_name, column_name, data_type FROM duckdb_columns() WHERE internal = false AND database_name = '{}'",
            db_name.replace('\'', "''")
        )
    };

    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(db), Ok(schema), Ok(table), Ok(col)) = (
                    row.get::<_, String>(0),
                    row.get::<_, String>(1),
                    row.get::<_, String>(2),
                    row.get::<_, String>(3),
                ) {
                    let data_type: String = row.get(4).unwrap_or_default();
                    terms.push(col.clone());
                    terms.push(format!("{}.{}", table, col));
                    terms.push(format!("{}.{}.{}", db, table, col));
                    terms.push(format!("{}.{}.{}.{}", db, schema, table, col));
                    columns.push(ColumnMeta {
                        database: db,
                        schema,
                        table,
                        name: col,
                        data_type,
                    });
                }
            }
        }
    }
    terms.sort();
    terms.dedup();
    (terms, columns)
}

/// Scoped per-database autocomplete column dictionary loader (`WHERE database_name = '<db_name>'`).
/// Runs in a low-priority background pass after tables/views are already visible in Explorer.
pub fn load_database_column_dictionary(
    conn: &Connection,
    db_name: &str,
    db_type: &str,
) -> Vec<String> {
    load_database_column_metadata(conn, db_name, db_type).0
}

/// Loads live DuckDB & loaded-extension functions from `duckdb_functions()` for SQL IntelliSense.
pub fn load_duckdb_functions(conn: &Connection) -> Vec<FunctionMeta> {
    let sql = "SELECT \
        function_name, \
        any_value(function_type) AS function_type, \
        COALESCE(any_value(array_to_string(parameters, ', ')) FILTER (WHERE parameters IS NOT NULL AND len(parameters) > 0), '') AS params, \
        COALESCE(any_value(return_type) FILTER (WHERE return_type IS NOT NULL), '') AS return_type, \
        COALESCE(any_value(description) FILTER (WHERE description IS NOT NULL AND description <> ''), '') AS description \
        FROM duckdb_functions() \
        WHERE function_type IN ('scalar', 'aggregate', 'window', 'table', 'macro', 'table_macro') \
          AND regexp_matches(function_name, '^[a-zA-Z_][a-zA-Z0-9_]*$') \
          AND NOT starts_with(function_name, '__') \
        GROUP BY function_name \
        ORDER BY function_name";

    let mut funcs = Vec::new();
    if let Ok(mut stmt) = conn.prepare(sql) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(name), Ok(kind)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    let parameters: String = row.get(2).unwrap_or_default();
                    let return_type: String = row.get(3).unwrap_or_default();
                    let description: String = row.get(4).unwrap_or_default();
                    funcs.push(FunctionMeta {
                        name,
                        kind,
                        parameters,
                        return_type,
                        description,
                    });
                }
            }
        }
    }
    funcs
}

/// Replaces cached `ColumnMeta` entries for `db_name` with freshly loaded columns (O(1) catalog scope).
pub fn merge_column_metadata(meta: &mut ExplorerMetadata, db_name: &str, columns: Vec<ColumnMeta>) {
    meta.columns
        .retain(|c| !c.database.eq_ignore_ascii_case(db_name));
    meta.columns.extend(columns);
}

fn parse_fk_constraint_text(
    database: &str,
    schema: &str,
    from_table: &str,
    constraint_text: &str,
) -> Vec<ForeignKeyMeta> {
    let mut out = Vec::new();
    let up = constraint_text.to_ascii_uppercase();
    let Some(fk_idx) = up.find("FOREIGN KEY") else {
        return out;
    };
    let rest = &constraint_text[fk_idx + "FOREIGN KEY".len()..];
    let Some(open1) = rest.find('(') else {
        return out;
    };
    let Some(close1) = rest[open1 + 1..].find(')') else {
        return out;
    };
    let from_cols: Vec<String> = rest[open1 + 1..open1 + 1 + close1]
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let after_cols = &rest[open1 + 1 + close1 + 1..];
    let after_up = after_cols.to_ascii_uppercase();
    let Some(ref_idx) = after_up.find("REFERENCES") else {
        return out;
    };
    let ref_rest = after_cols[ref_idx + "REFERENCES".len()..].trim();
    let Some(open2) = ref_rest.find('(') else {
        return out;
    };
    let Some(close2) = ref_rest[open2 + 1..].find(')') else {
        return out;
    };
    let raw_target = ref_rest[..open2].trim();
    let to_table = raw_target
        .rsplit('.')
        .next()
        .unwrap_or(raw_target)
        .trim()
        .trim_matches('"')
        .to_string();
    let to_cols: Vec<String> = ref_rest[open2 + 1..open2 + 1 + close2]
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect();

    for (fc, tc) in from_cols.into_iter().zip(to_cols.into_iter()) {
        out.push(ForeignKeyMeta {
            database: database.to_string(),
            schema: schema.to_string(),
            from_table: from_table.to_string(),
            from_column: fc,
            to_table: to_table.clone(),
            to_column: tc,
        });
    }
    out
}

/// Loads declared FOREIGN KEY constraints across all currently attached catalogs.
pub fn load_all_foreign_keys(conn: &Connection) -> Vec<ForeignKeyMeta> {
    let mut fks = Vec::new();
    let sql = "SELECT database_name, schema_name, table_name, constraint_text \
               FROM duckdb_constraints() WHERE constraint_type = 'FOREIGN KEY'";
    if let Ok(mut stmt) = conn.prepare(sql) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(db), Ok(sch), Ok(tbl), Ok(txt)) = (
                    row.get::<_, String>(0),
                    row.get::<_, String>(1),
                    row.get::<_, String>(2),
                    row.get::<_, String>(3),
                ) {
                    fks.extend(parse_fk_constraint_text(&db, &sch, &tbl, &txt));
                }
            }
        }
    }
    fks
}

/// Scoped per-database FOREIGN KEY loader (`WHERE database_name = '<db_name>'`).
pub fn load_database_foreign_keys(conn: &Connection, db_name: &str) -> Vec<ForeignKeyMeta> {
    let mut fks = Vec::new();
    let sql = format!(
        "SELECT database_name, schema_name, table_name, constraint_text \
         FROM duckdb_constraints() WHERE constraint_type = 'FOREIGN KEY' AND database_name = '{}'",
        db_name.replace('\'', "''")
    );
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(db), Ok(sch), Ok(tbl), Ok(txt)) = (
                    row.get::<_, String>(0),
                    row.get::<_, String>(1),
                    row.get::<_, String>(2),
                    row.get::<_, String>(3),
                ) {
                    fks.extend(parse_fk_constraint_text(&db, &sch, &tbl, &txt));
                }
            }
        }
    }
    fks
}

/// Replaces cached `ForeignKeyMeta` entries for `db_name` (O(1) catalog scope).
pub fn merge_foreign_keys(meta: &mut ExplorerMetadata, db_name: &str, fks: Vec<ForeignKeyMeta>) {
    meta.foreign_keys
        .retain(|fk| !fk.database.eq_ignore_ascii_case(db_name));
    meta.foreign_keys.extend(fks);
}

/// Safe bounded 1-column distinct value sampler for `IN (...)` IntelliSense.
/// Reads at most 10,000 rows of a single column (enabling Parquet column pruning & row-group
/// short-circuiting on huge S3/DuckLake tables) and returns up to 25 distinct non-NULL values.
pub fn sample_distinct_column_values(
    conn: &Connection,
    db: &str,
    schema: &str,
    table: &str,
    column: &str,
    is_quack: bool,
) -> Vec<String> {
    let q_db = quote_qualified_identifier(db);
    let q_schema = quote_qualified_identifier(schema);
    let q_table = format!("\"{}\"", table.replace('"', "\"\""));
    let q_col = format!("\"{}\"", column.replace('"', "\"\""));

    let target_ref = if db.eq_ignore_ascii_case("temp") {
        q_table.clone()
    } else if schema == "main" {
        format!("{}.{}", q_db, q_table)
    } else {
        format!("{}.{}.{}", q_db, q_schema, q_table)
    };

    let inner_sql = format!(
        "SELECT DISTINCT CAST({c} AS VARCHAR) AS val \
         FROM (SELECT {c} FROM {t} LIMIT 10000) _dp_val_sample \
         WHERE {c} IS NOT NULL \
         ORDER BY 1 \
         LIMIT 25",
        c = q_col,
        t = target_ref,
    );

    let final_sql = if is_quack && db.eq_ignore_ascii_case("target_db") {
        let remote_tbl = if schema == "main" {
            q_table
        } else {
            format!("{}.{}", q_schema, q_table)
        };
        let remote_inner = format!(
            "SELECT DISTINCT CAST({c} AS VARCHAR) AS val \
             FROM (SELECT {c} FROM {t} LIMIT 10000) _dp_val_sample \
             WHERE {c} IS NOT NULL \
             ORDER BY 1 \
             LIMIT 25",
            c = q_col,
            t = remote_tbl,
        );
        wrap_quack_alias_query("target_db", &remote_inner)
    } else {
        inner_sql
    };

    let mut vals = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&final_sql) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let Ok(v) = row.get::<_, String>(0) {
                    vals.push(v);
                }
            }
        }
    }
    vals
}

/// Merges an incrementally loaded `DatabaseInfo` into an existing `ExplorerMetadata` in O(N) memory,
/// keeping active-first alphabetical ordering and updating autocomplete terms without re-scanning siblings.
pub fn merge_database_into_metadata(meta: &mut ExplorerMetadata, mut db_info: DatabaseInfo) {
    let mut new_terms = Vec::new();
    new_terms.push(db_info.name.clone());
    for t in &db_info.tables {
        new_terms.push(t.name.clone());
        new_terms.push(t.display_name());
        new_terms.push(format!("{}.{}", db_info.name, t.name));
        new_terms.push(t.qualified_name());
    }
    for v in &db_info.views {
        new_terms.push(v.name.clone());
        new_terms.push(v.display_name());
        new_terms.push(format!("{}.{}", db_info.name, v.name));
        new_terms.push(v.qualified_name());
    }
    for trg in &db_info.triggers {
        new_terms.push(trg.name.clone());
        new_terms.push(trg.display_name());
        new_terms.push(format!("{}.{}", db_info.name, trg.name));
        new_terms.push(trg.qualified_name());
    }

    db_info.is_active = db_info.name.eq_ignore_ascii_case(&meta.active_database);
    if let Some(pos) = meta
        .databases
        .iter()
        .position(|d| d.name.eq_ignore_ascii_case(&db_info.name))
    {
        meta.databases[pos] = db_info;
    } else {
        meta.databases.push(db_info);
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

    merge_dictionary_terms(meta, new_terms);
    refresh_active_flat_lists(meta);
}

/// Rebuilds the flat single-DB convenience slices (`tables`, `views`, `triggers`, `snapshots`)
/// from the currently active `DatabaseInfo`.
pub fn refresh_active_flat_lists(meta: &mut ExplorerMetadata) {
    meta.tables.clear();
    meta.table_counts.clear();
    meta.views.clear();
    meta.triggers.clear();
    meta.snapshots.clear();

    if let Some(active_info) = meta
        .databases
        .iter()
        .find(|d| d.is_active)
        .or_else(|| meta.databases.first())
    {
        for t in &active_info.tables {
            let disp = t.display_name();
            meta.tables.push(disp.clone());
            if let Some(c) = t.row_count {
                meta.table_counts.insert(disp, c);
            }
        }
        for v in &active_info.views {
            meta.views.push(v.display_name());
        }
        for trg in &active_info.triggers {
            meta.triggers
                .push(format!("{} (on {})", trg.display_name(), trg.table_name));
        }
        meta.snapshots = active_info.snapshots.clone();
    }
}

/// Merges deferred column/object autocomplete terms into `meta.dictionary` cleanly (sorted + deduped).
pub fn merge_dictionary_terms(meta: &mut ExplorerMetadata, terms: Vec<String>) {
    if terms.is_empty() {
        return;
    }
    meta.dictionary.extend(terms);
    meta.dictionary.sort();
    meta.dictionary.dedup();
}

fn is_cloud_path_dir(file_path: &str) -> bool {
    if file_path.ends_with('/') {
        return true;
    }
    let leaf = file_path.rsplit('/').next().unwrap_or(file_path);
    !leaf.contains('.')
}

/// Lists files and subdirectories within a cloud bucket URI using DuckDB glob, returning descriptive errors if unreachable.
pub fn list_s3_bucket_objects(conn: &Connection, bucket_uri: &str) -> Result<Vec<(String, bool)>, String> {
    let clean_bucket = bucket_uri.trim_end_matches('/');
    let safe_bucket = clean_bucket.replace('\'', "''");
    let glob_sql = format!("SELECT file FROM glob('{safe_bucket}/*') LIMIT 100;");
    let mut results = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    let mut stmt = conn.prepare(&glob_sql).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        if let Ok(file_path) = row.get::<_, String>(0) {
            let is_dir = is_cloud_path_dir(&file_path);
            let normalized = file_path.trim_end_matches('/').to_string();
            if seen_paths.insert(normalized) {
                results.push((file_path, is_dir));
            }
        }
    }

    // Also probe recursive glob so nested virtual subdirectories (S3/R2/GCS prefixes) are
    // discovered even when top-level files exist alongside nested folders.
    let rec_sql = format!("SELECT file FROM glob('{safe_bucket}/**') LIMIT 150;");
    if let Ok(mut rec_stmt) = conn.prepare(&rec_sql) {
        if let Ok(mut rec_rows) = rec_stmt.query([]) {
            let prefix_with_slash = format!("{}/", clean_bucket);

            while let Ok(Some(row)) = rec_rows.next() {
                if let Ok(file_path) = row.get::<_, String>(0) {
                    if let Some(rel) = file_path.strip_prefix(&prefix_with_slash) {
                        if let Some(slash_idx) = rel.find('/') {
                            let dir_name = &rel[..slash_idx];
                            let dir_path = format!("{}{}", prefix_with_slash, dir_name);
                            if seen_paths.insert(dir_path.clone()) {
                                results.push((dir_path, true));
                            }
                        } else if seen_paths.insert(file_path.trim_end_matches('/').to_string()) {
                            let is_dir = is_cloud_path_dir(&file_path);
                            results.push((file_path, is_dir));
                        }
                    } else if seen_paths.insert(file_path.trim_end_matches('/').to_string()) {
                        let is_dir = is_cloud_path_dir(&file_path);
                        results.push((file_path, is_dir));
                    }
                }
            }
        }
    }

    Ok(results)
}

/// Builds the SQL statements used to invalidate/refresh cached catalog metadata
/// for an attached external database of the given `db_type` (`quack`, `mssql`, `postgres`, `mysql`, `motherduck`).
pub fn refresh_database_catalog_cache_sql(db_name: &str, db_type: &str) -> Vec<String> {
    let safe_name = db_name.replace('\'', "''");
    if db_type.eq_ignore_ascii_case("quack") {
        vec!["CALL quack_clear_cache();".to_string()]
    } else if db_type.eq_ignore_ascii_case("mssql") {
        vec![
            format!("SELECT mssql_invalidate_cache('{safe_name}');"),
            format!("SELECT mssql_refresh_cache('{safe_name}');"),
        ]
    } else if db_type.eq_ignore_ascii_case("postgres")
        || db_type.eq_ignore_ascii_case("postgresql")
    {
        vec!["CALL postgres_clear_cache();".to_string()]
    } else if db_type.eq_ignore_ascii_case("mysql") {
        vec!["CALL mysql_clear_cache();".to_string()]
    } else if db_type.eq_ignore_ascii_case("motherduck") {
        vec!["REFRESH DATABASES;".to_string()]
    } else {
        Vec::new()
    }
}

/// Invalidates/refreshes cached external metadata for a SINGLE attached catalog (`db_name`)
/// without touching sibling attached catalogs (used by scoped `r` refresh in Explorer).
pub fn refresh_single_database_cache(conn: &Connection, db_name: &str, db_type: &str) {
    for sql in refresh_database_catalog_cache_sql(db_name, db_type) {
        let _ = conn
            .query_row(&sql, [], |_| Ok(()))
            .or_else(|_| conn.execute_batch(&sql));
    }
}

/// Refreshes the attached remote database catalog so that the client's internal planner and
/// explorer immediately see any new tables, views, or schema changes created on the server.
pub fn refresh_attached_catalog(conn: &Connection, db_path: &str, quack_disable_ssl: bool) {
    if db_path.starts_with("quack:") {
        // Prefer DuckDB v2.0 native `CALL quack_clear_cache();` so we refresh the remote
        // catalog cache in-place without detaching `target_db` or dropping per-alias TOKEN/CLIENT_ID.
        if conn.execute_batch("CALL quack_clear_cache();").is_err() {
            let disable_ssl = crate::engine::should_disable_quack_ssl(db_path, quack_disable_ssl);
            // Safety probe fallback: Before detaching target_db, test ATTACH under a temporary probe alias.
            // If probing fails (e.g. network timeout, TLS mismatch, server busy), we NEVER detach or drop target_db!
            let probe_sql = format!(
                "ATTACH '{}' AS __duckpack_quack_probe{};",
                db_path.replace('\'', "''"),
                if disable_ssl { " (DISABLE_SSL true)" } else { "" }
            );
            if conn.execute(&probe_sql, []).is_ok() {
                let _ = conn.execute("DETACH __duckpack_quack_probe;", []);
                let attach_sql = crate::engine::build_quack_attach_sql(db_path, disable_ssl);
                let _ = conn.execute("USE memory;", []);
                let _ = conn.execute("DETACH target_db;", []);
                let _ = conn.execute(&attach_sql, []);
                // In DuckDB v2, keep 'memory' as the default session catalog so that
                // local prepared statements register correctly, while target_db is attached
                // and accessible via 'target_db' qualifier or target_db.query().
                let _ = conn.execute("SET search_path = 'target_db.main,main';", []);
            }
        }
    } else if db_path.starts_with("md:") || db_path.starts_with("motherduck:") {
        let _ = conn.execute("REFRESH DATABASES;", []);
    }

    // Refresh metadata caches for all attached external databases on conn (e.g. MSSQL, Postgres, MySQL, MotherDuck)
    let mut attached_dbs: Vec<(String, String)> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT database_name, type FROM duckdb_databases() WHERE internal = false",
    ) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(row)) = rows.next() {
                if let (Ok(name), Ok(typ)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    attached_dbs.push((name, typ));
                }
            }
        }
    }

    for (name, typ) in &attached_dbs {
        for sql in refresh_database_catalog_cache_sql(name, typ) {
            let _ = conn
                .query_row(&sql, [], |_| Ok(()))
                .or_else(|_| conn.execute_batch(&sql));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_row_count() {
        assert_eq!(format_row_count(0), "0 rows");
        assert_eq!(format_row_count(1), "1 row");
        assert_eq!(format_row_count(42), "42 rows");
        assert_eq!(format_row_count(1000), "1,000 rows");
        assert_eq!(format_row_count(10000), "10,000 rows");
        assert_eq!(format_row_count(1234567), "1,234,567 rows");
    }

    #[test]
    fn test_duckdb_detach() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute("ATTACH ':memory:' AS target_db;", []).unwrap();
        conn.execute("USE target_db;", []).unwrap();
        // Switch to memory first, then detach
        conn.execute("USE memory;", []).unwrap();
        conn.execute("DETACH target_db;", []).unwrap();
        conn.execute("ATTACH ':memory:' AS target_db;", []).unwrap();
        conn.execute("USE target_db;", []).unwrap();
    }

    #[test]
    fn test_load_explorer_metadata_single_and_attached() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE users (id INTEGER, name VARCHAR);", []).unwrap();
        conn.execute("CREATE VIEW active_users AS SELECT * FROM users;", []).unwrap();

        let temp_dir = std::env::temp_dir().join(format!("dp_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        // 1. Single DB mode
        let meta_single = load_explorer_metadata(&conn, &temp_dir, false);
        assert_eq!(meta_single.databases.len(), 1);
        assert_eq!(meta_single.tables, vec!["users".to_string()]);
        assert_eq!(meta_single.views, vec!["active_users".to_string()]);

        // 2. Attach a second database
        let attached_db_path = temp_dir.join("analytics.duckdb");
        conn.execute(&format!("ATTACH '{}' AS analytics;", attached_db_path.display()), []).unwrap();
        conn.execute("CREATE TABLE analytics.events (event_id BIGINT, event_name VARCHAR);", []).unwrap();

        let meta_multi = load_explorer_metadata(&conn, &temp_dir, false);
        assert_eq!(meta_multi.databases.len(), 2);
        assert!(meta_multi.databases.iter().any(|d| d.name == "memory" && d.is_active));
        assert!(meta_multi.databases.iter().any(|d| d.name == "analytics" && !d.is_active));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_quack_attach_preserves_target_db_and_memory() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute("ATTACH ':memory:' AS target_db;", []).unwrap();
        conn.execute("CREATE TABLE target_db.remote_tbl (col1 INTEGER, col2 VARCHAR);", []).unwrap();
        conn.execute("USE target_db;", []).unwrap();

        let temp_dir = std::env::temp_dir().join(format!("dp_test_quack_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        // When target_db is attached (e.g. Quack attach), both target_db and empty memory are preserved
        let meta = load_explorer_metadata(&conn, &temp_dir, false);
        assert_eq!(meta.databases.len(), 2);
        assert!(meta.databases.iter().any(|d| d.name == "target_db" && d.is_active));
        assert!(meta.databases.iter().any(|d| d.name == "memory" && !d.is_active));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_temporary_tables_and_views_in_explorer() {
        let temp_dir = std::env::temp_dir().join(format!("dp_temp_tbl_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TEMP TABLE staging_tbl (id INT, label VARCHAR);", []).unwrap();
        conn.execute("INSERT INTO staging_tbl VALUES (1, 'alpha'), (2, 'beta');", []).unwrap();
        conn.execute("CREATE TEMP VIEW staging_view AS SELECT id, label FROM staging_tbl;", []).unwrap();

        let meta = load_explorer_metadata(&conn, &temp_dir, false);
        assert!(meta.temp_tables.contains("staging_tbl"));
        assert!(meta.temp_views.contains("staging_view"));
        assert!(meta.tables.contains(&"staging_tbl".to_string()));
        assert!(meta.views.contains(&"staging_view".to_string()));

        let cols = load_table_columns_for(&meta.active_database, "main", "staging_tbl", &conn, false);
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].name, "id");
        assert_eq!(cols[1].name, "label");

        let view_cols = load_table_columns_for(&meta.active_database, "main", "staging_view", &conn, false);
        assert_eq!(view_cols.len(), 2);
        assert_eq!(view_cols[0].name, "id");
        assert_eq!(view_cols[1].name, "label");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_load_table_columns_pk_detection() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE roles (role_id INT PRIMARY KEY, title VARCHAR);", []).unwrap();
        conn.execute("CREATE TABLE users (user_id INT PRIMARY KEY, role_id INT REFERENCES roles(role_id), email VARCHAR, active BOOLEAN);", []).unwrap();
        let cols = load_table_columns_for("memory", "main", "users", &conn, false);
        assert_eq!(cols.len(), 4);
        assert_eq!(cols[0].name, "user_id");
        assert!(cols[0].is_pk, "user_id should be identified as primary key");
        assert!(!cols[0].is_fk, "user_id should not be foreign key");

        assert_eq!(cols[1].name, "role_id");
        assert!(!cols[1].is_pk, "role_id should not be primary key");
        assert!(cols[1].is_fk, "role_id should be identified as foreign key");
        assert_eq!(cols[1].fk_target.as_deref(), Some("roles.role_id"));

        assert_eq!(cols[2].name, "email");
        assert!(!cols[2].is_pk, "email should not be identified as primary key");
        assert!(!cols[2].is_fk, "email should not be foreign key");

        assert_eq!(cols[3].name, "active");
        assert!(!cols[3].is_pk, "active should not be identified as primary key");
        assert!(!cols[3].is_fk, "active should not be foreign key");
    }

    #[test]
    fn test_temp_table_creation_on_attached_target_db_preserves_target_db() {
        let temp_dir = std::env::temp_dir().join(format!("dp_temp_target_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let conn = Connection::open_in_memory().unwrap();
        conn.execute("ATTACH ':memory:' AS target_db;", []).unwrap();
        conn.execute("USE target_db;", []).unwrap();
        conn.execute("CREATE TABLE target_db.permanent_tbl (id INT, val VARCHAR);", []).unwrap();
        conn.execute("INSERT INTO target_db.permanent_tbl VALUES (1, 'val1'), (2, 'val2');", []).unwrap();

        // Simulate user running: CREATE TEMP TABLE t_tbl AS FROM permanent_tbl LIMIT 10;
        conn.execute("CREATE TEMP TABLE t_tbl AS FROM target_db.permanent_tbl LIMIT 10;", []).unwrap();

        let meta = load_explorer_metadata(&conn, &temp_dir, false);

        // target_db must remain the active database!
        assert_eq!(meta.active_database, "target_db");
        assert!(meta.databases.iter().any(|d| d.name == "target_db" && d.is_active));
        assert!(meta.temp_tables.contains("t_tbl"));

        // Both permanent_tbl and t_tbl should be listed
        let target_info = meta.databases.iter().find(|d| d.name == "target_db").unwrap();
        assert!(target_info.tables.iter().any(|t| t.name == "permanent_tbl" && !t.is_temporary));
        assert!(target_info.tables.iter().any(|t| t.name == "t_tbl" && t.is_temporary));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_refresh_attached_catalog_probing_safety_never_drops_target_db() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("ATTACH ':memory:' AS target_db;", []).unwrap();
        conn.execute("USE target_db;", []).unwrap();
        conn.execute("CREATE TABLE target_db.orders (order_id INT);", []).unwrap();

        // Call refresh_attached_catalog with an unreachable Quack server address.
        // Probing should fail and target_db must NOT be detached or dropped!
        refresh_attached_catalog(&conn, "quack:nonexistent.internal.host.xyz:9494", false);

        // Verify target_db is still attached and usable
        let res: i64 = conn.query_row("SELECT count(*) FROM target_db.orders;", [], |r| r.get(0)).unwrap();
        assert_eq!(res, 0);

        let current_db: String = conn.query_row("SELECT current_database();", [], |r| r.get(0)).unwrap();
        assert_eq!(current_db, "target_db");
    }

    #[test]
    fn test_live_refresh_attached_catalog() {
        let db_uri = "quack:0.0.0.0:9494";
        let token_var = std::env::var("QUACK_TOKEN").unwrap_or_default();
        if token_var.is_empty() {
            return;
        }
        if let Ok(conn) = crate::engine::connect_target_db(db_uri, Some(&token_var), true) {
            let temp_dir = std::env::temp_dir().join("dp_test_refresh_live");
            let _ = std::fs::create_dir_all(&temp_dir);

            println!("Calling refresh_attached_catalog...");
            refresh_attached_catalog(&conn, db_uri, true);

            let meta = load_explorer_metadata(&conn, &temp_dir, true);
            println!("After refresh, databases found: {:?}", meta.databases.iter().map(|d| (&d.name, d.tables.len())).collect::<Vec<_>>());
            assert_eq!(meta.databases.len(), 2);

            // Test temp table creation after refresh
            conn.execute("CREATE TEMP TABLE t_temp_live AS SELECT 1;", []).unwrap();
            let meta2 = load_explorer_metadata(&conn, &temp_dir, true);
            assert_eq!(meta2.databases.len(), 2);
            assert!(meta2.temp_tables.contains("t_temp_live"));
            let target_db = meta2.databases.iter().find(|d| d.name == "target_db").unwrap();
            assert!(target_db.tables.iter().any(|t| t.name == "t_temp_live" && t.is_temporary));

            let _ = std::fs::remove_dir_all(&temp_dir);
        }
    }

    #[test]
    fn test_internal_duckpack_bridge_tables_are_excluded_from_catalog() {
        let temp_dir = std::env::temp_dir().join(format!("dp_internal_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE users (id INT);", []).unwrap();
        conn.execute("CREATE TABLE __duckpack_temp_bridge_foo (id INT);", []).unwrap();
        conn.execute("CREATE VIEW __duckpack_temp_views_registry AS SELECT 1;", []).unwrap();

        let meta = load_explorer_metadata(&conn, &temp_dir, false);
        assert!(meta.tables.contains(&"users".to_string()));
        assert!(!meta.tables.iter().any(|t| t.starts_with("__duckpack_")));
        assert!(!meta.views.iter().any(|v| v.starts_with("__duckpack_")));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_nested_schemas_in_explorer() {
        let temp_dir = std::env::temp_dir().join(format!("dp_nested_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE SCHEMA region;", []).unwrap();
        conn.execute("CREATE SCHEMA region.sales;", []).unwrap();
        conn.execute("CREATE TABLE region.products (product_id INT PRIMARY KEY, name VARCHAR);", []).unwrap();
        conn.execute("CREATE TABLE region.sales.orders (order_id INT PRIMARY KEY, qty INT);", []).unwrap();
        conn.execute("INSERT INTO region.sales.orders VALUES (1, 5), (2, 10);", []).unwrap();

        let meta = load_explorer_metadata(&conn, &temp_dir, false);
        let mem_db = meta.databases.iter().find(|d| d.name == "memory").expect("memory db");

        // Verify full schema names in TableEntry
        let products = mem_db.tables.iter().find(|t| t.name == "products").expect("products table");
        assert_eq!(products.schema, "region");
        assert_eq!(products.display_name(), "region.products");

        let orders = mem_db.tables.iter().find(|t| t.name == "orders").expect("orders table");
        assert_eq!(orders.schema, "region.sales");
        assert_eq!(orders.display_name(), "region.sales.orders");
        assert_eq!(orders.row_count, Some(2));

        // Verify columns for nested table
        let cols = load_table_columns_for("memory", "region.sales", "orders", &conn, false);
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].name, "order_id");
        assert!(cols[0].is_pk);
        assert_eq!(cols[1].name, "qty");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_refresh_database_catalog_cache_sql_for_external_catalogs() {
        assert_eq!(
            refresh_database_catalog_cache_sql("mssql_db", "mssql"),
            vec![
                "SELECT mssql_invalidate_cache('mssql_db');".to_string(),
                "SELECT mssql_refresh_cache('mssql_db');".to_string(),
            ]
        );
        assert_eq!(
            refresh_database_catalog_cache_sql("pg_db", "postgres"),
            vec!["CALL postgres_clear_cache();".to_string()]
        );
        assert_eq!(
            refresh_database_catalog_cache_sql("remote_q", "quack"),
            vec!["CALL quack_clear_cache();".to_string()]
        );
        assert_eq!(
            refresh_database_catalog_cache_sql("mysql_db", "mysql"),
            vec!["CALL mysql_clear_cache();".to_string()]
        );
        assert_eq!(
            refresh_database_catalog_cache_sql("md_db", "motherduck"),
            vec!["REFRESH DATABASES;".to_string()]
        );
        assert!(refresh_database_catalog_cache_sql("lake", "ducklake").is_empty());
    }
}

