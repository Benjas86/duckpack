use super::*;
use duckdb::types::Value;
use std::collections::HashMap;

#[test]
fn test_format_duckdb_value() {
    assert_eq!(format_duckdb_value(Value::Null), "NULL");
    assert_eq!(format_duckdb_value(Value::Boolean(true)), "true");
    assert_eq!(format_duckdb_value(Value::Int(42)), "42");
    assert_eq!(
        format_duckdb_value(Value::Text("hello".to_string())),
        "hello"
    );
}

#[test]
fn test_wide_table_column_windowing() {
    let cols: Vec<String> = (0..217).map(|i| format!("col_{}", i)).collect();
    let rows: Vec<Vec<String>> = vec![(0..217).map(|i| format!("val_{}", i)).collect()];

    let avail_width: usize = 80;
    let mut visible = Vec::new();
    let mut used = 0;
    for i in 0..cols.len() {
        let col_w = (cols[i].len().max(rows[0][i].len()) + 2).clamp(6, 30);
        if visible.is_empty() || used + col_w <= avail_width {
            used += col_w;
            visible.push(i);
        } else {
            break;
        }
    }
    assert!(!visible.is_empty());
    assert!(visible.len() < cols.len());
    assert_eq!(visible[0], 0);
    assert!(used <= avail_width);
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
fn test_calculate_status_height() {
    // Single line short status
    assert_eq!(calculate_status_height("Ready.", 80, 30), 3);

    // Long status that wraps to 2 lines
    let long_msg = "A".repeat(100);
    assert_eq!(calculate_status_height(&long_msg, 80, 30), 4);

    // Multi-line status with newlines
    let multi_line = "Error: Line 1\nLine 2\nLine 3";
    assert_eq!(calculate_status_height(multi_line, 80, 30), 5);

    // Respects maximum limit clamped to total_height / 3 or 8
    let huge_msg = "Error:\n".repeat(20);
    assert_eq!(calculate_status_height(&huge_msg, 80, 30), 8);
}

#[test]
fn test_clipboard_roundtrip() {
    let mut cb: Option<arboard::Clipboard> = None;
    let test_str = "duckpack_test_clipboard_12345";
    assert!(set_clipboard_text(test_str, &mut cb));
    let retrieved = get_clipboard_text(&mut cb);
    if let Some(ref text) = retrieved {
        assert_eq!(text, test_str);
    }
}

#[test]
fn test_load_explorer_metadata_single_and_attached() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE users (id INTEGER, name VARCHAR);", [])
        .unwrap();
    conn.execute("CREATE VIEW active_users AS SELECT * FROM users;", [])
        .unwrap();

    let temp_dir = std::env::temp_dir().join(format!(
        "dp_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    // 1. Single DB mode
    let meta_single = load_explorer_metadata(&conn, &temp_dir, false);
    assert_eq!(meta_single.databases.len(), 1);
    assert_eq!(meta_single.tables, vec!["users".to_string()]);
    assert_eq!(meta_single.views, vec!["active_users".to_string()]);

    // Rebuild single DB nodes: flat layout
    let mut expanded_groups = std::collections::HashSet::new();
    let mut expanded_tables = std::collections::HashSet::new();
    expanded_groups.insert("Tables".to_string());
    let nodes_single = rebuild_explorer_nodes(
        &meta_single,
        &expanded_groups,
        &expanded_tables,
        &conn,
        false,
    );
    assert!(
        nodes_single
            .iter()
            .any(|n| n.display.contains("Tables (1)"))
    );
    assert!(nodes_single.iter().any(|n| n.name == "users"));

    // 2. Attach a second database
    let attached_db_path = temp_dir.join("analytics.duckdb");
    conn.execute(
        &format!("ATTACH '{}' AS analytics;", attached_db_path.display()),
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE analytics.events (event_id BIGINT, event_name VARCHAR);",
        [],
    )
    .unwrap();

    let meta_multi = load_explorer_metadata(&conn, &temp_dir, false);
    assert_eq!(meta_multi.databases.len(), 2);
    assert!(
        meta_multi
            .databases
            .iter()
            .any(|d| d.name == "memory" && d.is_active)
    );
    assert!(
        meta_multi
            .databases
            .iter()
            .any(|d| d.name == "analytics" && !d.is_active)
    );

    // Rebuild multi-DB nodes: catalog-aware hierarchy
    expanded_groups.clear();
    expanded_tables.clear();
    expanded_groups.insert("db:analytics".to_string());
    expanded_groups.insert("analytics:Tables".to_string());
    expanded_tables.insert("analytics.main.events".to_string());

    let nodes_multi = rebuild_explorer_nodes(
        &meta_multi,
        &expanded_groups,
        &expanded_tables,
        &conn,
        false,
    );
    assert!(
        nodes_multi
            .iter()
            .any(|n| n.name == "db:analytics" && n.display.contains("analytics"))
    );
    assert!(nodes_multi.iter().any(|n| n.name == "analytics:Tables"));
    assert!(nodes_multi.iter().any(|n| n.name == "events"));
    assert!(nodes_multi.iter().any(|n| n.name == "event_id"));

    // 3. Schema visualizer with attached database
    let mut cb = None;
    let visualizer_result = generate_schema_visualizer(&conn, &mut cb, false);
    assert!(visualizer_result.is_ok());
    let tree_text = visualizer_result.unwrap();
    assert!(tree_text.contains("📁 memory"));
    assert!(tree_text.contains("📁 analytics"));
    assert!(tree_text.contains("events"));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_quack_attach_preserves_target_db_and_memory() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    conn.execute("ATTACH ':memory:' AS target_db;", []).unwrap();
    conn.execute(
        "CREATE TABLE target_db.remote_tbl (col1 INTEGER, col2 VARCHAR);",
        [],
    )
    .unwrap();
    conn.execute("USE target_db;", []).unwrap();

    let temp_dir = std::env::temp_dir().join(format!(
        "dp_test_quack_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    // When target_db is attached (e.g. Quack attach), both target_db and empty memory are preserved
    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    assert_eq!(meta.databases.len(), 2);
    assert!(
        meta.databases
            .iter()
            .any(|d| d.name == "target_db" && d.is_active)
    );
    assert!(
        meta.databases
            .iter()
            .any(|d| d.name == "memory" && !d.is_active)
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_dot_autocomplete_word_extraction() {
    // Multi-part dot-qualified identifiers extraction
    let line = "SELECT analytics.main.events.event_id FROM t";
    let cursor_char_idx = 37; // right at the end of "event_id" (len of "SELECT analytics.main.events.event_id")
    let prefix: String = line.chars().take(cursor_char_idx).collect();
    let word_start = prefix
        .rfind(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
        .map(|i| i + 1)
        .unwrap_or(0);
    let current_word = &prefix[word_start..];
    assert_eq!(current_word, "analytics.main.events.event_id");

    let line2 = "SELECT db.";
    let prefix2: String = line2.chars().collect();
    let word_start2 = prefix2
        .rfind(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
        .map(|i| i + 1)
        .unwrap_or(0);
    let current_word2 = &prefix2[word_start2..];
    assert_eq!(current_word2, "db.");
}

#[test]
fn test_live_quack_metadata_loading() {
    let db_uri = "quack:0.0.0.0:9494";
    let token_var = std::env::var("QUACK_TOKEN").unwrap_or_default();
    if token_var.is_empty() {
        return;
    }
    // Connect to live quack container if running
    let conn_res = crate::engine::connect_target_db(db_uri, Some(&token_var), true);
    if let Ok(conn) = conn_res {
        let temp_dir = std::env::temp_dir().join(format!(
            "dp_live_quack_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&temp_dir);

        conn.execute("CREATE TEMP TABLE t_test AS SELECT 1;", [])
            .unwrap();
        let meta = load_explorer_metadata(&conn, &temp_dir, true);
        println!(
            "Databases found: {:?}",
            meta.databases
                .iter()
                .map(|d| (&d.name, &d.db_type, d.is_active, d.tables.len()))
                .collect::<Vec<_>>()
        );
        assert_eq!(meta.databases.len(), 2, "Expected target_db and memory");
        assert!(
            meta.databases
                .iter()
                .any(|d| d.name == "target_db" && d.is_active)
        );
        assert!(
            meta.databases
                .iter()
                .any(|d| d.name == "memory" && !d.is_active)
        );

        let target_db = meta
            .databases
            .iter()
            .find(|d| d.name == "target_db")
            .unwrap();
        assert!(
            target_db.tables.iter().any(|t| t.name == "test_tbl"),
            "Expected test_tbl in target_db"
        );

        let mut expanded_groups = std::collections::HashSet::new();
        let expanded_tables = std::collections::HashSet::new();
        expanded_groups.insert("db:target_db".to_string());
        expanded_groups.insert("target_db:Tables".to_string());
        expanded_groups.insert("db:memory".to_string());

        let nodes =
            rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, true);
        let node_displays: Vec<String> = nodes.iter().map(|n| n.display.clone()).collect();
        println!("Nodes rendered:\n{}", node_displays.join("\n"));

        assert!(
            nodes
                .iter()
                .any(|n| n.name == "db:target_db" && n.display.contains("target_db"))
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.name == "db:memory" && n.display.contains("memory"))
        );
        assert!(nodes.iter().any(|n| n.name == "test_tbl"));

        let cols = load_table_columns_for("target_db", "main", "test_tbl", &conn, true);
        println!("Columns for test_tbl: {:?}", cols);
        assert!(cols.iter().any(|c| c.name == "column_a"));

        // Verify PK detection on live Quack for products table
        let prod_cols = load_table_columns_for("target_db", "main", "products", &conn, true);
        let pk_col = prod_cols
            .iter()
            .find(|c| c.name == "product_id")
            .expect("product_id not found in products");
        assert!(
            pk_col.is_pk,
            "product_id should be identified as primary key"
        );

        let mut expanded_tables = std::collections::HashSet::new();
        expanded_tables.insert("products".to_string());
        let nodes_with_cols =
            rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, true);
        let pk_node = nodes_with_cols
            .iter()
            .find(|n| n.name == "product_id")
            .expect("product_id node not found");
        assert!(
            pk_node.display.contains("🔑 product_id") && pk_node.display.contains("[PK]"),
            "Expected key icon and [PK] tag, got: {}",
            pk_node.display
        );
        println!(
            "Verified live Quack Explorer PK rendering: {}",
            pk_node.display
        );

        // Verify FK detection and rendering on live Quack for orders table
        let order_cols = load_table_columns_for("target_db", "main", "orders", &conn, true);
        let user_id_col = order_cols
            .iter()
            .find(|c| c.name == "user_id")
            .expect("user_id not found in orders");
        assert!(
            user_id_col.is_fk,
            "user_id should be identified as foreign key"
        );
        assert_eq!(user_id_col.fk_target.as_deref(), Some("users.user_id"));

        expanded_tables.insert("orders".to_string());
        let nodes_with_orders =
            rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, true);
        let fk_node = nodes_with_orders
            .iter()
            .find(|n| n.name == "user_id" && n.display.contains("[FK"))
            .expect("user_id FK node not found");
        assert!(
            fk_node.display.contains("🔗 user_id")
                && fk_node.display.contains("[FK -> users.user_id]"),
            "Expected FK icon and target, got: {}",
            fk_node.display
        );
        println!(
            "Verified live Quack Explorer FK rendering: {}",
            fk_node.display
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

#[test]
fn test_live_insert_users() {
    let db_uri = "quack:0.0.0.0:9494";
    let token_var = std::env::var("QUACK_TOKEN").unwrap_or_default();
    if token_var.is_empty() {
        return;
    }
    if let Ok(conn) = crate::engine::connect_target_db(db_uri, Some(&token_var), true) {
        let temp_dir = std::env::temp_dir().join(format!(
            "dp_live_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&temp_dir);

        let _ = conn.execute_batch("DELETE FROM target_db.users WHERE user_id = 9999;");
        let q = "insert into users values (9999, 'Test', 'User', '1900-01-01', 'test_user@example.com', now(), now(), True);";

        // Execute mutation via execute_batch
        let res = conn.execute_batch(q);
        assert!(res.is_ok(), "execute_batch failed: {:?}", res);

        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM target_db.users WHERE user_id = 9999;",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "Expected exactly 1 row inserted, got {}", count);
        println!("Verified: Exactly 1 row inserted via execute_batch for users!");

        // Verify load_explorer_metadata returns the EXACT live count for users
        let meta = load_explorer_metadata(&conn, &temp_dir, true);
        let target_db = meta
            .databases
            .iter()
            .find(|d| d.name == "target_db")
            .unwrap();
        let users_table = target_db.tables.iter().find(|t| t.name == "users").unwrap();
        let actual_db_count: i64 = conn
            .query_row("SELECT count(*) FROM target_db.users;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            users_table.row_count,
            Some(actual_db_count),
            "Explorer metadata row_count must match actual count(*)"
        );
        println!(
            "Verified: Explorer metadata row count {} matches actual DB count {}",
            users_table.row_count.unwrap(),
            actual_db_count
        );

        let _ = conn.execute_batch("DELETE FROM target_db.users WHERE user_id = 9999;");
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

#[test]
fn test_temporary_tables_and_views_in_explorer() {
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_temp_tbl_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let conn = Connection::open_in_memory().unwrap();
    conn.execute("CREATE TEMP TABLE staging_tbl (id INT, label VARCHAR);", [])
        .unwrap();
    conn.execute(
        "INSERT INTO staging_tbl VALUES (1, 'alpha'), (2, 'beta');",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TEMP VIEW staging_view AS SELECT id, label FROM staging_tbl;",
        [],
    )
    .unwrap();

    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    assert!(meta.temp_tables.contains("staging_tbl"));
    assert!(meta.temp_views.contains("staging_view"));
    assert!(meta.tables.contains(&"staging_tbl".to_string()));
    assert!(meta.views.contains(&"staging_view".to_string()));

    let mut expanded_groups = HashSet::new();
    expanded_groups.insert("Tables".to_string());
    expanded_groups.insert("Views".to_string());
    let expanded_tables = HashSet::new();

    let nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);
    let tbl_node = nodes
        .iter()
        .find(|n| n.name == "staging_tbl")
        .expect("staging_tbl node not found");
    assert!(
        tbl_node.display.contains("[temp]"),
        "Expected [temp] in display: {}",
        tbl_node.display
    );
    match &tbl_node.node_type {
        NodeType::Table { is_temporary, .. } => assert!(*is_temporary),
        _ => panic!("Expected NodeType::Table"),
    }

    let view_node = nodes
        .iter()
        .find(|n| n.name == "staging_view")
        .expect("staging_view node not found");
    assert!(
        view_node.display.contains("[temp]"),
        "Expected [temp] in display: {}",
        view_node.display
    );
    match &view_node.node_type {
        NodeType::View { is_temporary, .. } => assert!(*is_temporary),
        _ => panic!("Expected NodeType::View"),
    }

    let cols =
        load_table_columns_for(&meta.active_database, "main", "staging_tbl", &conn, false);
    assert_eq!(cols.len(), 2);
    assert_eq!(cols[0].name, "id");
    assert_eq!(cols[1].name, "label");

    let view_cols =
        load_table_columns_for(&meta.active_database, "main", "staging_view", &conn, false);
    assert_eq!(view_cols.len(), 2);
    assert_eq!(view_cols[0].name, "id");
    assert_eq!(view_cols[1].name, "label");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_handle_sql_error_position_peg() {
    let mut textarea = TextArea::from(vec![
        "SELECT *".to_string(),
        "FROM non_existent".to_string(),
        "WHEREE x = 1".to_string(),
    ]);
    let err = "Parser Error: syntax error at line 3, column 1";
    handle_sql_error_position(&mut textarea, err);
    let (row, col) = textarea.cursor();
    assert_eq!(row, 2);
    assert_eq!(col, 0);
}

#[test]
fn test_handle_sql_error_position_legacy() {
    let mut textarea = TextArea::from(vec!["SELCT 1;".to_string()]);
    let err = "Parser Error: syntax error at or near \"SELCT\"";
    handle_sql_error_position(&mut textarea, err);
}

#[test]
fn test_triggers_in_explorer() {
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_trg_exp_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let conn = Connection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE orders (id INT, total DOUBLE);", [])
        .unwrap();
    conn.execute("CREATE TABLE order_audit (id INT);", [])
        .unwrap();
    conn.execute("CREATE TRIGGER trg_audit AFTER INSERT ON orders FOR EACH ROW INSERT INTO order_audit VALUES (NEW.id);", []).unwrap();

    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    assert_eq!(meta.triggers.len(), 1);
    assert!(meta.triggers[0].contains("trg_audit"));

    let mut expanded_groups = HashSet::new();
    expanded_groups.insert("Triggers".to_string());
    let expanded_tables = HashSet::new();

    let nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);
    let trg_node = nodes
        .iter()
        .find(|n| n.name.contains("trg_audit"))
        .expect("trg_audit node not found");
    assert!(trg_node.display.contains("trg_audit"));
    match &trg_node.node_type {
        NodeType::Trigger { .. } => {}
        _ => panic!("Expected NodeType::Trigger"),
    }

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_explorer_fk_and_pk_column_rendering() {
    // Direct test of format_column_display helper
    assert_eq!(
        format_column_display("  ", "id", "INTEGER", true, false, None),
        "  └─ 🔑 id (INTEGER) [PK]"
    );
    assert_eq!(
        format_column_display("  ", "parent_id", "INTEGER", false, true, Some("parent.id")),
        "  └─ 🔗 parent_id (INTEGER) [FK -> parent.id]"
    );
    assert_eq!(
        format_column_display("  ", "parent_id", "INTEGER", true, true, Some("parent.id")),
        "  └─ 🔑🔗 parent_id (INTEGER) [PK, FK -> parent.id]"
    );
    assert_eq!(
        format_column_display("  ", "name", "VARCHAR", false, false, None),
        "  └─ name (VARCHAR)"
    );

    // Integration test with database catalog and rebuild_explorer_nodes
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_fk_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE parent (id INT PRIMARY KEY, name VARCHAR);",
        [],
    )
    .unwrap();
    conn.execute("CREATE TABLE child (child_id INT PRIMARY KEY, parent_id INT REFERENCES parent(id), data VARCHAR);", []).unwrap();
    conn.execute("CREATE TABLE composite_child (parent_id INT REFERENCES parent(id), sub_id INT, PRIMARY KEY (parent_id, sub_id));", []).unwrap();

    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    let mut expanded_groups = HashSet::new();
    expanded_groups.insert("Tables".to_string());
    let mut expanded_tables = HashSet::new();
    expanded_tables.insert("child".to_string());
    expanded_tables.insert("composite_child".to_string());

    let nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);

    // Check child table columns
    let child_pk = nodes
        .iter()
        .find(|n| n.name == "child_id")
        .expect("child_id not found");
    assert!(
        child_pk.display.contains("🔑 child_id"),
        "Expected 🔑 for child_id: {}",
        child_pk.display
    );
    assert!(
        child_pk.display.contains("[PK]"),
        "Expected [PK] for child_id: {}",
        child_pk.display
    );
    assert!(
        !child_pk.display.contains("🔗"),
        "child_id should not have FK icon"
    );

    let parent_id_nodes: Vec<_> = nodes.iter().filter(|n| n.name == "parent_id").collect();
    assert_eq!(
        parent_id_nodes.len(),
        2,
        "Expected 2 parent_id columns (child and composite_child)"
    );

    let child_fk = parent_id_nodes[0];
    assert!(
        child_fk.display.contains("🔗 parent_id"),
        "Expected 🔗 for parent_id in child: {}",
        child_fk.display
    );
    assert!(
        child_fk.display.contains("[FK -> parent.id]"),
        "Expected [FK -> parent.id]: {}",
        child_fk.display
    );
    assert!(
        !child_fk.display.contains("🔑"),
        "parent_id in child should not have PK icon"
    );

    // Check composite PK+FK table
    let composite_fk = parent_id_nodes[1];
    assert!(
        composite_fk.display.contains("🔑🔗 parent_id"),
        "Expected 🔑🔗 for composite parent_id: {}",
        composite_fk.display
    );
    assert!(
        composite_fk.display.contains("[PK, FK -> parent.id]"),
        "Expected [PK, FK -> parent.id]: {}",
        composite_fk.display
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_new_asset_modal_state() {
    let mut modal = NewAssetModalState::new();
    assert!(!modal.is_open);
    assert_eq!(modal.category_index, 0);
    assert_eq!(modal.current_category(), ProjectCategory::Table);
    assert_eq!(modal.category_label(), "Table");

    modal.reset();
    assert!(modal.is_open);
    assert_eq!(modal.active_field, 1);
    assert_eq!(modal.name, "");

    modal.category_index = 1;
    assert_eq!(modal.current_category(), ProjectCategory::View);
    assert_eq!(modal.category_label(), "View");

    modal.category_index = 2;
    assert_eq!(modal.current_category(), ProjectCategory::Macro);
    assert_eq!(modal.category_label(), "Macro");

    modal.category_index = 3;
    assert_eq!(modal.current_category(), ProjectCategory::Trigger);
    assert_eq!(modal.category_label(), "Trigger");

    modal.category_index = 4;
    assert_eq!(modal.current_category(), ProjectCategory::Sequence);
    assert_eq!(modal.category_label(), "Sequence");

    modal.category_index = 5;
    assert_eq!(modal.current_category(), ProjectCategory::Schema);
    assert_eq!(modal.category_label(), "Schema");

    modal.category_index = 6;
    assert_eq!(modal.current_category(), ProjectCategory::Query);
    assert_eq!(modal.category_label(), "Query");

    modal.category_index = 7;
    assert_eq!(modal.current_category(), ProjectCategory::Seed);
    assert_eq!(modal.category_label(), "Seed");
}

#[test]
fn test_generate_asset_boilerplate() {
    let table_sql = generate_asset_boilerplate(ProjectCategory::Table, "customers");
    assert!(table_sql.contains("CREATE TABLE customers"));
    assert!(table_sql.contains("id INTEGER PRIMARY KEY"));

    let view_sql = generate_asset_boilerplate(ProjectCategory::View, "active_users.sql");
    assert!(view_sql.contains("CREATE VIEW active_users AS"));

    let macro_sql = generate_asset_boilerplate(ProjectCategory::Macro, "to_cents");
    assert!(macro_sql.contains("CREATE MACRO to_cents(val)"));

    let trigger_sql = generate_asset_boilerplate(ProjectCategory::Trigger, "trg_audit");
    assert!(trigger_sql.contains("CREATE OR REPLACE TRIGGER trg_audit"));
    assert!(trigger_sql.contains("FOR EACH ROW"));

    let seq_sql = generate_asset_boilerplate(ProjectCategory::Sequence, "order_seq");
    assert!(seq_sql.contains("CREATE SEQUENCE IF NOT EXISTS order_seq"));

    let schema_sql = generate_asset_boilerplate(ProjectCategory::Schema, "analytics");
    assert!(schema_sql.contains("CREATE SCHEMA IF NOT EXISTS analytics"));

    let query_sql = generate_asset_boilerplate(ProjectCategory::Query, "adhoc_report");
    assert!(query_sql.contains("SELECT 1;"));

    let seed_data = generate_asset_boilerplate(ProjectCategory::Seed, "sample_data");
    assert!(seed_data.contains("id,name,value"));
}

#[test]
fn test_get_asset_file_path() {
    let root = PathBuf::from("/test/project");
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::Schema, "staging"),
        root.join("schemas").join("staging.sql")
    );
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::Table, "orders.sql"),
        root.join("tables").join("orders.sql")
    );
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::View, "v_orders"),
        root.join("views").join("v_orders.sql")
    );
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::Macro, "my_macro"),
        root.join("macros").join("my_macro.sql")
    );
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::Trigger, "orders_audit"),
        root.join("triggers").join("orders_audit.sql")
    );
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::Sequence, "orders_seq"),
        root.join("sequences").join("orders_seq.sql")
    );
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::Query, "analysis"),
        root.join("queries").join("analysis.sql")
    );
    assert_eq!(
        get_asset_file_path(&root, ProjectCategory::Seed, "countries"),
        root.join("seeds").join("countries.csv")
    );
}

#[test]
fn test_rebuild_project_nodes_and_git_badges() {
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_proj_nodes_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(temp_dir.join("tables")).unwrap();
    std::fs::create_dir_all(temp_dir.join("views")).unwrap();
    std::fs::create_dir_all(temp_dir.join("macros")).unwrap();

    let table_file = temp_dir.join("tables").join("users.sql");
    std::fs::write(&table_file, "CREATE TABLE users (id INT PRIMARY KEY);").unwrap();

    let view_file = temp_dir.join("views").join("v_users.sql");
    std::fs::write(&view_file, "CREATE VIEW v_users AS SELECT * FROM users;").unwrap();

    std::fs::write(
        temp_dir.join("duckpack.toml"),
        "[project]\nname = \"test\"\n",
    )
    .unwrap();

    let mut git_status = HashMap::new();
    git_status.insert(table_file.clone(), "[M]".to_string());
    git_status.insert(view_file.clone(), "[+]".to_string());

    let mut expanded = HashSet::new();
    expanded.insert("proj:tables".to_string());
    expanded.insert("proj:views".to_string());
    expanded.insert("proj:triggers".to_string()); // triggers directory doesn't exist on disk

    let nodes = rebuild_project_nodes(&temp_dir, &expanded, &git_status);

    // Verify tables group
    let table_group = nodes
        .iter()
        .find(|n| n.name == "proj:tables")
        .expect("proj:tables group not found");
    assert!(table_group.display.contains("Tables (1)"));

    // Verify users.sql with [M] badge
    let user_node = nodes
        .iter()
        .find(|n| n.name == "users.sql")
        .expect("users.sql node not found");
    assert!(user_node.display.contains("[M]"));

    // Verify views group
    let view_group = nodes
        .iter()
        .find(|n| n.name == "proj:views")
        .expect("proj:views group not found");
    assert!(view_group.display.contains("Views (1)"));

    // Verify v_users.sql with [+] badge
    let view_node = nodes
        .iter()
        .find(|n| n.name == "v_users.sql")
        .expect("v_users.sql node not found");
    assert!(view_node.display.contains("[+]"));

    // Verify triggers group is present even though triggers/ dir did not exist
    let trigger_group = nodes
        .iter()
        .find(|n| n.name == "proj:triggers")
        .expect("proj:triggers group not found");
    assert!(trigger_group.display.contains("Triggers (0)"));

    // Verify triggers empty placeholder node is present
    let empty_trigger_node = nodes
        .iter()
        .find(|n| n.name == "proj:triggers:empty")
        .expect("proj:triggers:empty placeholder not found");
    assert!(
        empty_trigger_node
            .display
            .contains("empty - press 'a' to add")
    );

    // Verify duckpack.toml config node
    let config_node = nodes
        .iter()
        .find(|n| n.name == "duckpack.toml")
        .expect("duckpack.toml node not found");
    assert!(config_node.display.contains("duckpack.toml"));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_compute_and_apply_ide_diff() {
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_ide_diff_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(temp_dir.join("tables")).unwrap();

    let table_file = temp_dir.join("tables").join("items.sql");
    std::fs::write(
        &table_file,
        "CREATE TABLE items (id INTEGER PRIMARY KEY, title VARCHAR);",
    )
    .unwrap();

    let target_conn = Connection::open_in_memory().unwrap();

    // 1. Compute diff (should detect items table needs to be created)
    let diff_result =
        compute_ide_diff(&temp_dir, &target_conn).expect("compute_ide_diff failed");
    assert_eq!(diff_result.items.len(), 1);
    assert_eq!(diff_result.items[0].obj_name, "items");
    assert_eq!(
        diff_result.items[0].item_type,
        crate::diff::DiffItemType::CreateTable
    );

    // 2. Apply diff in target_conn
    apply_ide_diff(&temp_dir, &target_conn, &diff_result).expect("apply_ide_diff failed");

    // 3. Recompute diff (should be 0 changes now)
    let diff_after = compute_ide_diff(&temp_dir, &target_conn).expect("recompute failed");
    assert_eq!(diff_after.items.len(), 0);

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_live_quack_compute_and_apply_ide_diff() {
    let db_uri = "quack:0.0.0.0:9494";
    let token_var = std::env::var("QUACK_TOKEN").unwrap_or_default();
    if token_var.is_empty() {
        return;
    }
    if let Ok(conn) = crate::engine::connect_target_db(db_uri, Some(&token_var), true) {
        let temp_dir = std::env::temp_dir().join(format!(
            "dp_quack_diff_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(temp_dir.join("tables"));

        // Ensure test table is dropped on remote
        let _ = conn.execute_batch(
            "CALL target_db.query('DROP TABLE IF EXISTS __duckpack_ide_quack_test_tbl;');",
        );

        let table_file = temp_dir
            .join("tables")
            .join("__duckpack_ide_quack_test_tbl.sql");
        std::fs::write(&table_file, "CREATE TABLE __duckpack_ide_quack_test_tbl (id INTEGER PRIMARY KEY, note VARCHAR);").unwrap();

        // 1. Compute diff against live Quack connection
        let diff_result =
            compute_ide_diff(&temp_dir, &conn).expect("compute_ide_diff failed on Quack");
        let pending_item = diff_result
            .items
            .iter()
            .find(|i| i.obj_name == "__duckpack_ide_quack_test_tbl");
        assert!(
            pending_item.is_some(),
            "Expected pending create table for __duckpack_ide_quack_test_tbl"
        );

        // 2. Filter diff result to only apply our test table
        let mut test_diff = diff_result.clone();
        for item in &mut test_diff.items {
            if item.obj_name != "__duckpack_ide_quack_test_tbl" {
                item.selected = false;
            }
        }

        // 3. Apply diff via apply_ide_diff - this tests catalog resolution, transactions, and Quack DDL execution
        let apply_res = apply_ide_diff(&temp_dir, &conn, &test_diff);
        assert!(
            apply_res.is_ok(),
            "apply_ide_diff on Quack failed: {:?}",
            apply_res.err()
        );

        // 4. Verify table exists on remote Quack database
        let count: i64 = conn.query_row(
            "SELECT * FROM target_db.query('SELECT count(*) FROM __duckpack_ide_quack_test_tbl')",
            [],
            |r| r.get(0),
        ).expect("Failed to query created test table on remote Quack");
        assert_eq!(count, 0);

        // Cleanup remote table
        let _ = conn.execute_batch(
            "CALL target_db.query('DROP TABLE IF EXISTS __duckpack_ide_quack_test_tbl;');",
        );
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

#[test]
fn test_diff_space_toggle_and_lock_recomputation() {
    let mut diff = crate::diff::DiffResult {
        items: vec![
            crate::diff::DiffItem {
                item_type: crate::diff::DiffItemType::CreateTable,
                obj_name: "customers".to_string(),
                sql: "CREATE TABLE customers (id INT PRIMARY KEY);".to_string(),
                old_def: None,
                new_def: None,
                selected: true,
                locked: false,
                ignored: false,
            },
            crate::diff::DiffItem {
                item_type: crate::diff::DiffItemType::CreateView,
                obj_name: "v_customers".to_string(),
                sql: "CREATE VIEW v_customers AS SELECT * FROM customers;".to_string(),
                old_def: None,
                new_def: None,
                selected: true,
                locked: false,
                ignored: false,
            },
        ],
    };

    // Initially both are selected and unlocked
    assert!(diff.items[0].selected);
    assert!(!diff.items[0].locked);
    assert!(diff.items[1].selected);
    assert!(!diff.items[1].locked);

    // Toggle customers off with Space
    diff.items[0].selected = false;
    crate::tui::recompute_locks(&mut diff.items);

    // customers is unselected
    assert!(!diff.items[0].selected);
    assert!(!diff.items[0].locked);

    // Dependent view v_customers is automatically locked and deselected
    assert!(!diff.items[1].selected);
    assert!(diff.items[1].locked);

    // Re-selecting customers unlocks the view
    diff.items[0].selected = true;
    crate::tui::recompute_locks(&mut diff.items);
    assert!(diff.items[0].selected);
    assert!(!diff.items[1].locked);
}

#[test]
fn test_nested_schemas_in_ide_explorer() {
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_ide_nested_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let conn = Connection::open_in_memory().unwrap();
    conn.execute("ATTACH ':memory:' AS target_db;", []).unwrap();
    conn.execute("USE target_db;", []).unwrap();
    conn.execute("CREATE SCHEMA target_db.region;", []).unwrap();
    conn.execute("CREATE SCHEMA target_db.region.sales;", [])
        .unwrap();
    conn.execute(
        "CREATE TABLE target_db.region.products (id INT PRIMARY KEY);",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE target_db.region.sales.orders (order_id INT PRIMARY KEY, qty INT);",
        [],
    )
    .unwrap();

    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    let mut expanded_groups = HashSet::new();
    expanded_groups.insert("db:target_db".to_string());
    expanded_groups.insert("target_db:Tables".to_string());
    let expanded_tables = HashSet::new();

    let nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);

    // Verify products node display
    let prod_node = nodes
        .iter()
        .find(|n| n.name == "products")
        .expect("products node");
    assert!(prod_node.display.contains("region.products"));

    // Verify orders node display with nested schema
    let orders_node = nodes
        .iter()
        .find(|n| n.name == "orders")
        .expect("orders node");
    assert!(orders_node.display.contains("region.sales.orders"));

    match &orders_node.node_type {
        NodeType::Table {
            database, schema, ..
        } => {
            assert_eq!(database.as_deref(), Some("target_db"));
            assert_eq!(schema.as_deref(), Some("region.sales"));
        }
        _ => panic!("Expected NodeType::Table"),
    }

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_attach_modal_state_providers() {
    let mut modal = AttachModalState::new();
    assert_eq!(modal.provider(), AttachProvider::DuckDB);
    assert!(!modal.is_open);

    modal.reset();
    assert!(modal.is_open);
    assert_eq!(modal.active_field, 1);

    modal.set_provider(1);
    assert_eq!(modal.provider(), AttachProvider::Quack);
    assert_eq!(modal.host, "localhost");
    assert_eq!(modal.port, "9494");
    assert_eq!(modal.alias, "quack_remote");

    modal.set_provider(2);
    assert_eq!(modal.provider(), AttachProvider::MotherDuck);

    modal.set_provider(3);
    assert_eq!(modal.provider(), AttachProvider::SQLite);

    modal.set_provider(4);
    assert_eq!(modal.provider(), AttachProvider::PostgreSQL);
    assert_eq!(modal.host, "localhost");
    assert_eq!(modal.port, "5432");
    assert_eq!(modal.username, "postgres");

    modal.set_provider(5);
    assert_eq!(modal.provider(), AttachProvider::MySQL);
    assert_eq!(modal.host, "localhost");
    assert_eq!(modal.port, "3306");
    assert_eq!(modal.username, "root");

    modal.set_provider(6);
    assert_eq!(modal.provider(), AttachProvider::MSSQL);
    assert_eq!(modal.host, "localhost");
    assert_eq!(modal.port, "1433");
    assert_eq!(modal.username, "sa");

    modal.set_provider(7);
    assert_eq!(modal.provider(), AttachProvider::DuckLake);
    assert_eq!(modal.ducklake_backend, DuckLakeBackend::Quack);
    assert_eq!(modal.host, "localhost");
    assert_eq!(modal.port, "9494");
    assert_eq!(modal.data_path, "s3://ducklake/data/");
    assert_eq!(modal.alias, "my_lakehouse");
    assert!(modal.disable_ssl);
    assert_eq!(modal.field_count(), 11);

    // Test DuckLake with Quack metadata catalog (default)
    let (quack_dl_target, quack_alias) = modal.build_connection_target().unwrap();
    assert_eq!(quack_alias, "my_lakehouse");
    assert_eq!(quack_dl_target, "ducklake:quack:localhost:9494");

    // Switch to PostgreSQL metadata catalog
    modal.set_ducklake_backend(DuckLakeBackend::PostgreSQL);
    assert_eq!(modal.port, "5432");
    assert_eq!(modal.username, "lakehouse");
    assert_eq!(modal.database, "ducklake");
    assert_eq!(modal.field_count(), 12);

    modal.password = "lakepass".to_string();
    let (dl_target, dl_alias) = modal.build_connection_target().unwrap();
    assert_eq!(dl_alias, "my_lakehouse");
    assert_eq!(
        dl_target,
        "ducklake:postgres:host=localhost port=5432 dbname=ducklake user=lakehouse password=lakepass"
    );

    // Switch to LocalFile backend
    modal.set_ducklake_backend(DuckLakeBackend::LocalFile);
    assert_eq!(modal.path, "metadata.ducklake");
    assert_eq!(modal.field_count(), 8);
    let (file_dl_target, _) = modal.build_connection_target().unwrap();
    assert_eq!(file_dl_target, "ducklake:metadata.ducklake");

    // Switch to SQLite backend
    modal.set_ducklake_backend(DuckLakeBackend::SQLite);
    assert_eq!(modal.path, "metadata.db");
    assert_eq!(modal.field_count(), 8);
    let (sqlite_dl_target, _) = modal.build_connection_target().unwrap();
    assert_eq!(sqlite_dl_target, "ducklake:sqlite:metadata.db");

    // Test cycling via toggle_active on field 1
    modal.active_field = 1;
    modal.toggle_active();
    assert_eq!(modal.ducklake_backend, DuckLakeBackend::Quack);
    assert_eq!(modal.field_count(), 11);

    modal.reset();
    modal.set_provider(6);

    // Test MSSQL Connection String building
    modal.database = "mydb".to_string();
    modal.alias = "mssql_db".to_string();
    modal.password = "secretpass".to_string();
    let (conn_str, alias) = modal.build_connection_target().unwrap();
    assert_eq!(alias, "mssql_db");
    assert!(conn_str.contains("Server=localhost,1433"));
    assert!(conn_str.contains("Database=mydb"));
    assert!(conn_str.contains("User Id=sa"));
    assert!(conn_str.contains("Password=secretpass"));
    assert!(conn_str.contains("TrustServerCertificate=yes"));

    modal.disable_ssl = true;
    let (conn_str_no_ssl, _) = modal.build_connection_target().unwrap();
    assert!(conn_str_no_ssl.contains("Encrypt=no"));

    // Test MSSQL with Windows Authentication / Trusted Connection
    modal.trusted_connection = true;
    let (trusted_conn, _) = modal.build_connection_target().unwrap();
    assert!(trusted_conn.contains("Trusted_Connection=yes"));
    assert!(!trusted_conn.contains("User Id="));
    assert!(!trusted_conn.contains("Password="));

    // Test toggling Windows Auth via Space
    modal.active_field = 8;
    modal.toggle_active(); // toggles off
    assert!(!modal.trusted_connection);
    assert_eq!(modal.username, "sa");

    modal.toggle_active(); // toggles back on
    assert!(modal.trusted_connection);
    assert_eq!(modal.username, "");

    // Test Postgres escaped libpq connection string building (L1: safe for special-char passwords)
    modal.reset();
    modal.set_provider(4);
    modal.database = "analytics".to_string();
    modal.alias = "analytics".to_string();
    modal.password = "pgpass".to_string();
    modal.disable_ssl = true;
    let (pg_uri, pg_alias) = modal.build_connection_target().unwrap();
    assert_eq!(pg_alias, "analytics");
    assert_eq!(
        pg_uri,
        "host=localhost port=5432 dbname=analytics user=postgres password=pgpass sslmode=disable"
    );

    // Test MySQL key=value connection string building (DuckDB mysql extension syntax)
    modal.reset();
    modal.set_provider(5);
    modal.database = "store".to_string();
    modal.alias = "store".to_string();
    modal.password = "mysqlpass".to_string();
    modal.disable_ssl = true;
    let (mysql_uri, mysql_alias) = modal.build_connection_target().unwrap();
    assert_eq!(mysql_alias, "store");
    assert_eq!(
        mysql_uri,
        "host=localhost port=3306 database=store user=root password=mysqlpass ssl_mode=disabled"
    );

    // Test Quack Target building
    modal.reset();
    modal.set_provider(1);
    let (quack_target, quack_alias) = modal.build_connection_target().unwrap();
    assert_eq!(quack_alias, "quack_remote");
    assert_eq!(quack_target, "quack:localhost:9494");

    // Test Typing and Backspace with auto-sync alias
    modal.reset();
    modal.set_provider(6);
    modal.active_field = 3; // Database Name field
    modal.handle_char('p');
    modal.handle_char('r');
    modal.handle_char('o');
    modal.handle_char('d');
    assert_eq!(modal.database, "prod");
    assert_eq!(modal.alias, "prod"); // Alias auto-populated
    modal.handle_backspace();
    assert_eq!(modal.database, "pro");
    assert_eq!(modal.alias, "pro");

    modal.active_field = 1; // Host field
    modal.host.clear();
    modal.handle_char('1');
    modal.handle_char('0');
    modal.handle_char('.');
    modal.handle_char('0');
    assert_eq!(modal.host, "10.0");
    modal.handle_backspace();
    assert_eq!(modal.host, "10.");

    // Test Navigation & Text Cursor Editing
    modal.active_field = 1; // Host field ("10.")
    assert_eq!(modal.cursor_pos, 3);
    let conn = Connection::open_in_memory().unwrap();
    // Left arrow moves cursor left
    modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Left, crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    assert_eq!(modal.cursor_pos, 2);
    // Insert character '9' at cursor (between '0' and '.') -> "109."
    modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('9'), crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    assert_eq!(modal.host, "109.");
    assert_eq!(modal.cursor_pos, 3);

    // Tab and BackTab field navigation
    modal.next_field();
    assert_eq!(modal.active_field, 2); // To Port
    modal.prev_field();
    assert_eq!(modal.active_field, 1); // Back to Host
    modal.nav_down();
    assert_eq!(modal.active_field, 3); // Down to Database Name

    modal.reset();
    assert!(!modal.disable_ssl);
    assert!(!modal.insecure);
    assert!(!modal.read_only);
}

#[test]
fn test_secret_modal_state_and_providers() {
    let mut modal = SecretModalState::new();
    assert_eq!(modal.provider(), CloudProvider::S3);
    assert_eq!(modal.region, "us-east-1");
    assert!(modal.use_ssl);
    assert!(modal.save_to_env);

    modal.set_provider(1); // Cloudflare R2
    assert_eq!(modal.provider(), CloudProvider::CloudflareR2);
    assert_eq!(modal.region, "auto");
    assert!(modal.endpoint.contains("r2.cloudflarestorage.com"));

    modal.set_provider(2); // MinIO
    assert_eq!(modal.provider(), CloudProvider::MinIO);
    assert_eq!(modal.endpoint, "localhost:9000");
    assert!(!modal.use_ssl);

    modal.reset();
    assert_eq!(modal.provider(), CloudProvider::S3);
    assert!(modal.is_open);
}

#[test]
fn test_explorer_nodes_secrets_and_cloud_buckets() {
    let conn = Connection::open_in_memory().unwrap();
    let meta = ExplorerMetadata {
        databases: vec![],
        active_database: "memory".to_string(),
        tables: vec![],
        table_counts: HashMap::new(),
        views: vec![],
        temp_tables: HashSet::new(),
        temp_views: HashSet::new(),
        macros: vec![],
        triggers: vec![],
        snapshots: vec![],
        queries: vec![],
        dictionary: vec![],
        columns: vec![],
        foreign_keys: vec![],
        secrets: vec![("my_s3_secret".to_string(), "s3".to_string())],
        cloud_buckets: vec!["s3://analytics-lake".to_string()],
    };

    let mut expanded_groups = HashSet::new();
    let expanded_tables = HashSet::new();

    // Not expanded
    let nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);
    let sec_group = nodes
        .iter()
        .find(|n| n.name == "Secrets & Cloud Buckets")
        .expect("Secrets & Cloud Buckets group");
    assert!(sec_group.display.contains("Secrets & Cloud (2)"));
    assert!(!nodes.iter().any(|n| n.name == "my_s3_secret"));

    // Expanded
    expanded_groups.insert("Secrets & Cloud Buckets".to_string());
    let nodes_expanded =
        rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);
    assert!(nodes_expanded.iter().any(|n| n.name == "add_cloud_secret"));
    assert!(nodes_expanded.iter().any(|n| n.name == "add_cloud_bucket"));
    assert!(nodes_expanded.iter().any(|n| n.name == "my_s3_secret"));
    assert!(
        nodes_expanded
            .iter()
            .any(|n| n.name == "bucket:s3://analytics-lake")
    );
}

#[test]
fn test_populate_secret_modal_for_edit() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TEMPORARY TABLE duckdb_secrets (name VARCHAR, secret_string VARCHAR);",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO duckdb_secrets VALUES ('test_edit', 'name=test_edit;endpoint=localhost:9000;key_id=my_key;use_ssl=false');", []).unwrap();

    let temp_dir = std::env::temp_dir().join(format!(
        "dp_ide_edit_sec_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&temp_dir);
    let _ = std::fs::write(
        temp_dir.join(".env"),
        "AWS_SECRET_ACCESS_KEY=my_secret_val\nDUCKPACK_S3_BUCKET=s3://test-bucket\n",
    );

    let mut modal = SecretModalState::new();
    populate_secret_modal_for_edit(&conn, &temp_dir, "test_edit", &mut modal);

    assert!(modal.is_open);
    assert_eq!(modal.name, "test_edit");
    assert_eq!(modal.key_id, "my_key");
    assert_eq!(modal.secret_key, "my_secret_val");
    assert_eq!(modal.endpoint, "localhost:9000");
    assert_eq!(modal.bucket, "s3://test-bucket");
    assert_eq!(modal.provider(), CloudProvider::MinIO);
    assert!(!modal.use_ssl);

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_database_picker_modal_state() {
    let mut modal = DatabasePickerModalState::new();
    assert!(!modal.is_open);
    assert_eq!(modal.selected_index, 0);

    let dbs = vec![
        crate::catalog::DatabaseInfo {
            name: "memory".to_string(),
            db_type: "duckdb".to_string(),
            path: None,
            is_active: true,
            readonly: false,
            tables: vec![],
            views: vec![],
            triggers: vec![],
            snapshots: vec![],
            snapshots_loaded: true,
        },
        crate::catalog::DatabaseInfo {
            name: "analytics_db".to_string(),
            db_type: "postgres".to_string(),
            path: Some("postgres://...".to_string()),
            is_active: false,
            readonly: false,
            tables: vec![],
            views: vec![],
            triggers: vec![],
            snapshots: vec![],
            snapshots_loaded: true,
        },
        crate::catalog::DatabaseInfo {
            name: "mssql_db".to_string(),
            db_type: "mssql".to_string(),
            path: None,
            is_active: false,
            readonly: false,
            tables: vec![],
            views: vec![],
            triggers: vec![],
            snapshots: vec![],
            snapshots_loaded: true,
        },
    ];

    modal.open_for_current("analytics_db", &dbs);
    assert!(modal.is_open);
    assert_eq!(modal.selected_index, 1);

    modal.next(dbs.len());
    assert_eq!(modal.selected_index, 2);

    // Next at end should clamp to last element
    modal.next(dbs.len());
    assert_eq!(modal.selected_index, 2);

    modal.prev();
    assert_eq!(modal.selected_index, 1);

    modal.prev();
    assert_eq!(modal.selected_index, 0);

    // Prev at beginning should clamp to 0
    modal.prev();
    assert_eq!(modal.selected_index, 0);

    // Opening for unknown db falls back to index 0
    modal.open_for_current("unknown_catalog", &dbs);
    assert_eq!(modal.selected_index, 0);
}

#[test]
fn test_editor_tab_target_database_and_db_icon() {
    let tab = EditorTab::new("mssql_db".to_string());
    assert_eq!(tab.target_database, "mssql_db");
    assert!(!tab.is_dirty);
    assert!(tab.active_file.is_none());

    assert_eq!(db_icon("ducklake"), "🌊");
    assert_eq!(db_icon("sqlite"), "🗃️");
    assert_eq!(db_icon("postgres"), "🔌");
    assert_eq!(db_icon("postgresql"), "🔌");
    assert_eq!(db_icon("mysql"), "🔌");
    assert_eq!(db_icon("mssql"), "🔌");
    assert_eq!(db_icon("duckdb"), "📁");
    assert_eq!(db_icon("unknown"), "📁");
}

#[test]
fn test_exit_confirmation_modal_state() {
    let mut modal = ExitConfirmationModalState::new();
    assert!(!modal.is_open);
    assert!(!modal.confirm_exit);

    modal.open();
    assert!(modal.is_open);
    assert!(!modal.confirm_exit); // Safe default: Cancel

    modal.toggle();
    assert!(modal.confirm_exit); // Toggled to Exit

    modal.toggle();
    assert!(!modal.confirm_exit); // Toggled back to Cancel

    modal.close();
    assert!(!modal.is_open);
    assert!(!modal.confirm_exit);

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    modal.open();
    assert_eq!(
        modal.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        None
    );
    assert!(modal.confirm_exit);
    assert_eq!(
        modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(true)
    );

    modal.open();
    assert_eq!(
        modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Some(false)
    );
    assert!(!modal.is_open);
}

#[test]
fn test_new_asset_modal_handle_key_and_editor_tab_load_content() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let temp_dir = std::env::temp_dir().join(format!(
        "duckpack_test_ide_modal_key_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let mut modal = NewAssetModalState::new();
    modal.reset();
    for ch in "orders".chars() {
        assert_eq!(
            modal.handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &temp_dir
            ),
            None
        );
    }
    let created = modal
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &temp_dir)
        .expect("Expected Enter to create orders.sql");
    assert!(created.exists());
    assert!(!modal.is_open);

    let mut tabs = vec![EditorTab::new("memory".to_string())];
    let mut active_idx = 0;
    assert!(tabs[0].is_untitled_empty());
    assert!(open_or_focus_file_in_tabs(
        &mut tabs,
        &mut active_idx,
        created.clone()
    ));
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].active_file.as_ref(), Some(&created));
    assert!(!tabs[0].is_untitled_empty());

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_pagination_page_sizes_and_explicit_sql_limit() {
    let mut tab = EditorTab::new("memory".to_string());
    assert_eq!(tab.pagination_limit, 2_000);
    assert_eq!(tab.pagination_limit_label(), "2000");

    tab.pagination_offset = 4_000;
    assert_eq!(tab.cycle_pagination_limit(), 10_000);
    assert_eq!(tab.pagination_offset, 0);
    assert_eq!(tab.pagination_limit_label(), "10000");

    assert_eq!(tab.cycle_pagination_limit(), 50_000);
    assert_eq!(tab.pagination_limit_label(), "50000");

    assert_eq!(tab.cycle_pagination_limit(), 0);
    assert_eq!(tab.pagination_limit_label(), "All");

    assert_eq!(tab.cycle_pagination_limit(), 500);
    assert_eq!(tab.pagination_limit_label(), "500");

    assert_eq!(tab.cycle_pagination_limit(), 2_000);

    // Explicit SQL LIMIT detection
    assert_eq!(
        extract_explicit_sql_limit("SELECT * FROM range(5000) LIMIT 1500;"),
        Some(1500)
    );
    assert_eq!(
        extract_explicit_sql_limit("SELECT * FROM range(5000) limit 1200 offset 10"),
        Some(1200)
    );
    assert_eq!(extract_explicit_sql_limit("SELECT * FROM users;"), None);

    // build_paginated_sql honours explicit LIMIT > pagination_limit without truncating to 500
    let (sql_explicit, is_pag_explicit) =
        build_paginated_sql("SELECT * FROM range(5000) LIMIT 1500;", 500, 0);
    assert_eq!(sql_explicit, "SELECT * FROM range(5000) LIMIT 1500");
    assert!(!is_pag_explicit);

    // Standard query wraps with pagination_limit and pagination_offset
    let (sql_wrapped, is_pag_wrapped) = build_paginated_sql("SELECT * FROM users;", 2_000, 0);
    assert_eq!(
        sql_wrapped,
        "SELECT * FROM (SELECT * FROM users) LIMIT 2000 OFFSET 0"
    );
    assert!(is_pag_wrapped);

    // Unlimited page size (0) executes directly without LIMIT wrapper
    let (sql_all, is_pag_all) = build_paginated_sql("SELECT * FROM users;", 0, 0);
    assert_eq!(sql_all, "SELECT * FROM users");
    assert!(!is_pag_all);
}

#[test]
fn test_explorer_column_data_type_colour_coding_and_scrolling() {
    assert_eq!(
        column_data_type_style("INTEGER").fg,
        Some(Color::LightGreen)
    );
    assert_eq!(
        column_data_type_style("DECIMAL(18, 2)").fg,
        Some(Color::LightGreen)
    );
    assert_eq!(column_data_type_style("VARCHAR").fg, Some(Color::Yellow));
    assert_eq!(column_data_type_style("UUID").fg, Some(Color::Yellow));
    assert_eq!(
        column_data_type_style("TIMESTAMP WITH TIME ZONE").fg,
        Some(Color::LightMagenta)
    );
    assert_eq!(column_data_type_style("BOOLEAN").fg, Some(Color::Magenta));
    let complex_style = column_data_type_style("STRUCT(a INT, b VARCHAR)");
    assert_eq!(complex_style.fg, Some(Color::LightBlue));
    assert!(complex_style.add_modifier.contains(Modifier::BOLD));

    let col_node = ExplorerNode {
        display: format_column_display(
            "  ",
            "user_id",
            "INTEGER",
            true,
            true,
            Some("users.id"),
        ),
        name: "user_id".to_string(),
        node_type: NodeType::Column {
            data_type: "INTEGER".to_string(),
            is_pk: true,
            is_fk: true,
            fk_target: Some("users.id".to_string()),
        },
        level: 2,
        is_expandable: false,
        is_expanded: false,
    };

    let line = render_explorer_node_line(&col_node, 0);
    let full_text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(
        full_text,
        "      └─ 🔑🔗 user_id (INTEGER) [PK, FK -> users.id]"
    );

    let dt_span = line
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "INTEGER")
        .expect("Expected styled INTEGER span");
    assert_eq!(dt_span.style.fg, Some(Color::LightGreen));

    let pk_span = line
        .spans
        .iter()
        .find(|s| s.content.starts_with("[PK"))
        .expect("Expected styled [PK span");
    assert_eq!(pk_span.style.fg, Some(Color::Yellow));
    assert!(pk_span.style.add_modifier.contains(Modifier::BOLD));

    let fk_span = line
        .spans
        .iter()
        .find(|s| s.content.contains("FK -> users.id]"))
        .expect("Expected styled FK span");
    assert_eq!(fk_span.style.fg, Some(Color::Cyan));

    // Verify horizontal scroll preserves characters and span styles after skipping 6 leading spaces
    let scrolled_line = render_explorer_node_line(&col_node, 6);
    let scrolled_text: String = scrolled_line
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(
        scrolled_text,
        "└─ 🔑🔗 user_id (INTEGER) [PK, FK -> users.id]"
    );
}

#[test]
fn test_exit_confirmation_modal_render_with_warning() {
    let backend = ratatui::backend::TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut modal = ExitConfirmationModalState::new();
    modal.open();

    terminal
        .draw(|f| {
            let rect = modal.render_with_warning(
                f,
                " ⚠️ Exit DuckPack Diff Review ",
                "Are you sure you want to exit Diff Review?",
                Some("⚠️ 3 pending change(s) have not been applied!"),
            );
            assert_eq!(rect.height, 9);
        })
        .unwrap();
}

#[test]
fn test_render_text_with_cursor_and_helpers() {
    use crate::ide::modals::{
        delete_char_at_cursor, delete_char_before_cursor, insert_char_at_cursor,
        render_text_with_cursor,
    };

    let mut s = "hello".to_string();
    let mut cur = 2; // between 'e' and 'l'
    insert_char_at_cursor(&mut s, &mut cur, 'X');
    assert_eq!(s, "heXllo");
    assert_eq!(cur, 3);

    delete_char_before_cursor(&mut s, &mut cur);
    assert_eq!(s, "hello");
    assert_eq!(cur, 2);

    delete_char_at_cursor(&mut s, cur);
    assert_eq!(s, "helo"); // deleted first 'l'
    assert_eq!(cur, 2);

    // Rendering tests
    let line_end = render_text_with_cursor("abc", 3, true, false);
    assert_eq!(line_end.spans.len(), 2);
    assert_eq!(line_end.spans[0].content, "abc");
    assert_eq!(line_end.spans[1].content, "█");

    let line_mid = render_text_with_cursor("abc", 1, true, false);
    assert_eq!(line_mid.spans.len(), 3);
    assert_eq!(line_mid.spans[0].content, "a");
    assert_eq!(line_mid.spans[1].content, "b"); // cursor under 'b'
    assert_eq!(line_mid.spans[2].content, "c");

    let line_masked = render_text_with_cursor("secret", 6, true, true);
    assert_eq!(line_masked.spans[0].content, "******");
    assert_eq!(line_masked.spans[1].content, "█");

    let line_inactive = render_text_with_cursor("text", 2, false, false);
    assert_eq!(line_inactive.spans.len(), 1);
    assert_eq!(line_inactive.spans[0].content, "text");
}

#[test]
fn test_all_modals_cursor_navigation_and_editing() {
    let conn = Connection::open_in_memory().unwrap();
    let pdir = std::path::Path::new(".");

    // 1. NewAssetModalState
    let mut asset_modal = NewAssetModalState::new();
    asset_modal.category_index = 0; // SQL Table
    asset_modal.active_field = 1; // Name field
    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('u'), crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('s'), crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('r'), crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    assert_eq!(asset_modal.name, "usr");
    assert_eq!(asset_modal.cursor_pos, 3);

    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Left, crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    assert_eq!(asset_modal.cursor_pos, 2);
    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('e'), crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    assert_eq!(asset_modal.name, "user");
    assert_eq!(asset_modal.cursor_pos, 3);

    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Home, crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    assert_eq!(asset_modal.cursor_pos, 0);
    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Delete, crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    assert_eq!(asset_modal.name, "ser");
    assert_eq!(asset_modal.cursor_pos, 0);

    asset_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::End, crossterm::event::KeyModifiers::NONE),
        pdir,
    );
    assert_eq!(asset_modal.cursor_pos, 3);

    // 2. AddBucketModalState
    let mut bucket_modal = AddBucketModalState::new();
    let mut exp_groups = HashSet::new();
    bucket_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('a'), crossterm::event::KeyModifiers::NONE),
        pdir,
        &mut exp_groups,
    );
    bucket_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('c'), crossterm::event::KeyModifiers::NONE),
        pdir,
        &mut exp_groups,
    );
    bucket_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Left, crossterm::event::KeyModifiers::NONE),
        pdir,
        &mut exp_groups,
    );
    bucket_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('b'), crossterm::event::KeyModifiers::NONE),
        pdir,
        &mut exp_groups,
    );
    assert_eq!(bucket_modal.uri, "abc");

    // 3. SecretModalState
    let mut sec_modal = SecretModalState::new();
    sec_modal.name.clear();
    sec_modal.sync_cursor_to_end();
    sec_modal.active_field = 1; // Secret Name
    sec_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('m'), crossterm::event::KeyModifiers::NONE),
        &conn,
        pdir,
    );
    sec_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('y'), crossterm::event::KeyModifiers::NONE),
        &conn,
        pdir,
    );
    assert_eq!(sec_modal.name, "my");
    sec_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Left, crossterm::event::KeyModifiers::NONE),
        &conn,
        pdir,
    );
    assert_eq!(sec_modal.cursor_pos, 1);
    sec_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('_'), crossterm::event::KeyModifiers::NONE),
        &conn,
        pdir,
    );
    assert_eq!(sec_modal.name, "m_y");

    // 4. AttachModalState
    let mut attach_modal = AttachModalState::new();
    attach_modal.set_provider(7); // DuckLake
    assert_eq!(attach_modal.provider(), AttachProvider::DuckLake);
    assert_eq!(attach_modal.ducklake_backend, DuckLakeBackend::Quack);

    // Backend switching on field 1
    attach_modal.active_field = 1;
    attach_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Right, crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    assert_eq!(attach_modal.ducklake_backend, DuckLakeBackend::PostgreSQL);
    attach_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Left, crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    assert_eq!(attach_modal.ducklake_backend, DuckLakeBackend::Quack);

    // DATA_PATH text editing on Quack DuckLake (field 6)
    attach_modal.active_field = 6;
    attach_modal.data_path.clear();
    attach_modal.sync_cursor_to_end();
    attach_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('s'), crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    attach_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('3'), crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    assert_eq!(attach_modal.data_path, "s3");
    attach_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Home, crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    assert_eq!(attach_modal.cursor_pos, 0);
    attach_modal.handle_key(
        crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char('/'), crossterm::event::KeyModifiers::NONE),
        &conn,
    );
    assert_eq!(attach_modal.data_path, "/s3");
}

#[test]
fn test_ducklake_modal_render_height_and_2d_nav() {
    let backend = ratatui::backend::TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut modal = AttachModalState::new();
    modal.is_open = true;
    modal.set_provider(7); // DuckLake Quack

    terminal
        .draw(|f| {
            modal.render(f);
        })
        .unwrap();

    // 2D navigation Quack:
    // 0 (Provider) down -> 2 (Host)
    modal.active_field = 0;
    modal.nav_down();
    assert_eq!(modal.active_field, 2);

    // 1 (Backend) down -> 3 (Port)
    modal.active_field = 1;
    modal.nav_down();
    assert_eq!(modal.active_field, 3);

    // 2 (Host) down -> 4 (Password)
    modal.active_field = 2;
    modal.nav_down();
    assert_eq!(modal.active_field, 4);

    // 3 (Port) down -> 5 (Alias)
    modal.active_field = 3;
    modal.nav_down();
    assert_eq!(modal.active_field, 5);

    // 4 or 5 down -> 6 (DATA_PATH)
    modal.active_field = 4;
    modal.nav_down();
    assert_eq!(modal.active_field, 6);

    // 6 down -> 7 (Read-Only)
    modal.active_field = 6;
    modal.nav_down();
    assert_eq!(modal.active_field, 7);

    // 7 right -> 8 (Disable SSL)
    modal.nav_right();
    assert_eq!(modal.active_field, 8);
    assert!(modal.disable_ssl);
    modal.toggle_active();
    assert!(!modal.disable_ssl);
    modal.toggle_active();
    assert!(modal.disable_ssl);

    // 7 down -> 9 (Submit)
    modal.active_field = 7;
    modal.nav_down();
    assert_eq!(modal.active_field, 9);
}

#[test]
fn test_new_asset_modal_open_for_group_and_node_categories() {
    let mut modal = NewAssetModalState::new();
    let cases = [
        ("group:tables", 0, ProjectCategory::Table, "Table"),
        ("group:views", 1, ProjectCategory::View, "View"),
        ("group:macros", 2, ProjectCategory::Macro, "Macro"),
        ("group:triggers", 3, ProjectCategory::Trigger, "Trigger"),
        ("group:sequences", 4, ProjectCategory::Sequence, "Sequence"),
        ("group:schemas:empty", 5, ProjectCategory::Schema, "Schema"),
        ("group:queries:empty", 6, ProjectCategory::Query, "Query"),
        ("group:seeds:empty", 7, ProjectCategory::Seed, "Seed"),
    ];

    for (group_name, expected_idx, expected_cat, expected_label) in cases {
        modal.open_for_group_name(group_name);
        assert!(modal.is_open);
        assert_eq!(modal.category_index, expected_idx, "Failed for group {}", group_name);
        assert_eq!(modal.current_category(), expected_cat);
        assert_eq!(modal.category_label(), expected_label);

        let file_node = ExplorerNode {
            name: "test.sql".to_string(),
            display: "test.sql".to_string(),
            level: 1,
            is_expandable: false,
            is_expanded: false,
            node_type: NodeType::ProjectFile {
                path: PathBuf::from("test.sql"),
                category: expected_cat,
            },
        };
        modal.open_for_node(Some(&file_node));
        assert_eq!(modal.category_index, expected_idx);
        assert_eq!(modal.current_category(), expected_cat);
    }
}

#[test]
fn test_ducklake_snapshots_explorer_and_time_travel_modal() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let conn = Connection::open_in_memory().unwrap();
    // Mock ducklake_snapshots(db) as a table macro so we can test load_ducklake_snapshots offline
    conn.execute_batch(
        "CREATE TABLE __mock_snaps (
            db VARCHAR,
            snapshot_id BIGINT,
            snapshot_time VARCHAR,
            schema_version BIGINT,
            changes VARCHAR,
            commit_message VARCHAR
        );
        INSERT INTO __mock_snaps VALUES
            ('lake_db', 15, '2026-11-12 18:30:00', 3, '{tables_inserted=[gold_orders]}', 'dbt run gold'),
            ('lake_db', 14, '2026-11-12 18:00:00', 2, '{tables_created=[gold_orders]}', 'duckpack apply v0.3.0');
        CREATE MACRO ducklake_snapshots(cat) AS TABLE
            SELECT snapshot_id, snapshot_time, schema_version, changes, commit_message
            FROM __mock_snaps WHERE db = cat;",
    )
    .unwrap();

    let snaps = crate::catalog::load_ducklake_snapshots(&conn, "lake_db", false);
    assert_eq!(snaps.len(), 2);
    assert_eq!(snaps[0].snapshot_id, 15);
    assert_eq!(snaps[0].schema_version, Some(3));
    assert!(snaps[0].display_summary().contains("v15 — 2026-11-12 18:30:00 [schema v3] \"dbt run gold\" {tables_inserted=[gold_orders]}"));

    let lake_info = crate::catalog::DatabaseInfo {
        name: "lake_db".to_string(),
        db_type: "ducklake".to_string(),
        path: Some("ducklake:metadata.ducklake".to_string()),
        is_active: false,
        readonly: false,
        tables: vec![
            crate::catalog::TableEntry {
                database: "lake_db".to_string(),
                schema: "main".to_string(),
                name: "gold_orders".to_string(),
                row_count: Some(250),
                is_temporary: false,
            },
            crate::catalog::TableEntry {
                database: "lake_db".to_string(),
                schema: "mart.finance".to_string(),
                name: "revenue-daily".to_string(),
                row_count: Some(10),
                is_temporary: false,
            },
        ],
        views: vec![],
        triggers: vec![],
        snapshots: snaps.clone(),
        snapshots_loaded: true,
    };

    let mem_info = crate::catalog::DatabaseInfo {
        name: "memory".to_string(),
        db_type: "duckdb".to_string(),
        path: None,
        is_active: true,
        readonly: false,
        tables: vec![],
        views: vec![],
        triggers: vec![],
        snapshots: vec![],
        snapshots_loaded: true,
    };

    let meta = ExplorerMetadata {
        databases: vec![mem_info, lake_info.clone()],
        active_database: "memory".to_string(),
        tables: vec![],
        table_counts: HashMap::new(),
        views: vec![],
        temp_tables: HashSet::new(),
        temp_views: HashSet::new(),
        macros: vec![],
        triggers: vec![],
        snapshots: vec![],
        queries: vec![],
        dictionary: vec![],
        columns: vec![],
        foreign_keys: vec![],
        secrets: vec![],
        cloud_buckets: vec![],
    };

    let mut expanded_groups = HashSet::new();
    expanded_groups.insert("db:lake_db".to_string());
    expanded_groups.insert("lake_db:Snapshots".to_string());
    let expanded_tables = HashSet::new();

    let nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);
    assert!(nodes.iter().any(|n| n.name == "db:lake_db" && n.display.contains("🌊 lake_db [ducklake -> ducklake:metadata.ducklake]")));
    assert!(nodes.iter().any(|n| n.name == "lake_db:Snapshots" && n.display.contains("📸 Snapshots (2)")));
    assert!(nodes.iter().any(|n| matches!(
        &n.node_type,
        NodeType::Snapshot { database, snapshot_id: 15, .. } if database == "lake_db"
    )));

    // Test TimeTravelModalState across all 3 modes + cursor editing + identifier/literal escaping
    let mut modal = TimeTravelModalState::new();
    modal.open_for_ducklake(&lake_info, Some(("main", "gold_orders")), None);
    assert!(modal.is_open);
    assert_eq!(modal.mode, TimeTravelMode::Version);
    assert_eq!(modal.version_input, "15");
    assert_eq!(modal.start_version_input, "14");
    assert_eq!(modal.end_version_input, "15");
    assert_eq!(
        modal.build_sql().unwrap(),
        "SELECT * FROM lake_db.gold_orders AT (VERSION => 15) LIMIT 100;"
    );

    // Navigate down in snapshot list (active_field == 2) -> selects snapshot 14
    modal.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(modal.selected_snapshot_idx, 1);
    assert_eq!(modal.version_input, "14");
    assert_eq!(
        modal.build_sql().unwrap(),
        "SELECT * FROM lake_db.gold_orders AT (VERSION => 14) LIMIT 100;"
    );

    // Switch mode to Timestamp
    modal.active_field = 1;
    modal.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(modal.mode, TimeTravelMode::Timestamp);
    assert_eq!(
        modal.build_sql().unwrap(),
        "SELECT * FROM lake_db.gold_orders AT (TIMESTAMP => TIMESTAMPTZ '2026-11-12 18:00:00') LIMIT 100;"
    );

    // Switch mode to TableChanges and switch table to mart.finance."revenue-daily"
    modal.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(modal.mode, TimeTravelMode::TableChanges);
    modal.active_field = 0;
    modal.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(
        modal.build_sql().unwrap(),
        "SELECT * FROM ducklake_table_changes('lake_db', 'mart.finance', 'revenue-daily', 13, 14) LIMIT 100;"
    );

    // Switch back to Version on mart.finance."revenue-daily" to verify qualified identifier quoting
    modal.active_field = 1;
    modal.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(modal.mode, TimeTravelMode::Version);
    assert_eq!(
        modal.build_sql().unwrap(),
        "SELECT * FROM lake_db.mart.finance.\"revenue-daily\" AT (VERSION => 14) LIMIT 100;"
    );

    // Pressing Enter executes and returns (database, sql)
    let res = modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        res,
        Some((
            "lake_db".to_string(),
            "SELECT * FROM lake_db.mart.finance.\"revenue-daily\" AT (VERSION => 14) LIMIT 100;".to_string()
        ))
    );
    assert!(!modal.is_open);
}

#[test]
fn test_quack_auth_modal_user_lifecycle_lockout_guard_and_export() {
    use ratatui::crossterm::event::KeyEvent;
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_ide_quack_auth_modal_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let conn = Connection::open_in_memory().unwrap();

    let mut modal = QuackAuthModalState::new();
    modal.open(&conn, &temp_dir, None);
    assert!(modal.is_open);
    assert_eq!(modal.active_tab, QuackAuthTab::Users);
    assert!(modal.config.users.is_empty());

    // Press 'a' to add first user ("alice" as Admin)
    modal.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), &conn, &temp_dir);
    assert!(modal.adding_user);
    for c in "alice".chars() {
        modal.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), &conn, &temp_dir);
    }
    // Tab to Role field (defaults to Reader -> Right -> Admin)
    modal.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &conn, &temp_dir);
    assert_eq!(modal.add_field, 1);
    assert_eq!(modal.new_token_env, "QUACK_USER_ALICE_TOKEN");
    modal.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &conn, &temp_dir);
    assert_eq!(modal.new_role, crate::quack_auth::QuackRole::Admin);

    // Enter saves user, generates 256-bit token in .env, and writes duckpack.toml
    let msg = modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &conn, &temp_dir);
    assert!(msg.is_some());
    assert!(!modal.adding_user);
    assert_eq!(modal.config.users.len(), 1);
    assert_eq!(modal.config.users[0].username, "alice");
    assert_eq!(modal.config.users[0].role, crate::quack_auth::QuackRole::Admin);
    assert!(
        crate::quack_auth::resolve_user_token(&temp_dir, "QUACK_USER_ALICE_TOKEN").is_some(),
        "Token must be generated and saved into .env"
    );

    // Admin Lockout Prevention Guard: trying to disable or demote the sole admin must be blocked!
    modal.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), &conn, &temp_dir);
    assert!(modal.config.users[0].enabled, "Sole admin cannot be disabled");
    assert!(modal.error_msg.as_deref().unwrap_or("").contains("Admin Lockout Prevention Guard"));

    modal.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), &conn, &temp_dir);
    assert_eq!(modal.config.users[0].role, crate::quack_auth::QuackRole::Admin, "Sole admin cannot be demoted");

    // Press 'e' to export post-start shell script and SQL bootstrap script
    let exp_msg = modal.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE), &conn, &temp_dir);
    assert!(exp_msg.is_some());
    assert!(temp_dir.join("scripts").join("quack_rbac_post_start.sh").exists());
    assert!(temp_dir.join("scripts").join("quack_rbac_init.sql").exists());

    // Press 'd' to deploy RBAC locally
    let dep_msg = modal.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &conn, &temp_dir);
    assert!(dep_msg.as_deref().unwrap_or("").contains("Synced 1 Quack RBAC user"));

    // Press Esc to close
    modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &conn, &temp_dir);
    assert!(!modal.is_open);

    // Verify Ratatui rendering across LiveSessions, Users, and inline Add User form without panicking
    let backend = ratatui::backend::TestBackend::new(110, 32);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    modal.is_open = true;
    modal.quack_alias = Some("target_db".to_string());
    modal.sessions.push(crate::quack_auth::LiveQuackSession {
        server_id: "srv1".to_string(),
        connection_id: "sid_1234567890abcdef".to_string(),
        client_id_hash: "ABCDEF".to_string(),
        username: "alice".to_string(),
        role: "admin".to_string(),
        revoked: false,
        state: "IDLE".to_string(),
        query: "SELECT * FROM orders".to_string(),
        cached_rows: "0".to_string(),
        query_started_at: "2026-11-19 12:00:00".to_string(),
    });
    modal.active_tab = QuackAuthTab::LiveSessions;
    terminal.draw(|f| modal.render(f)).unwrap();
    modal.active_tab = QuackAuthTab::Users;
    terminal.draw(|f| modal.render(f)).unwrap();
    modal.adding_user = true;
    terminal.draw(|f| modal.render(f)).unwrap();

    // Verify Explorer renders QuackRbacAction when is_quack = true, and hides it for local DuckDB
    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    let expanded_groups = HashSet::new();
    let expanded_tables = HashSet::new();
    let local_nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, false);
    assert!(
        !local_nodes.iter().any(|n| n.node_type == NodeType::QuackRbacAction),
        "Local DuckDB explorer should not display QuackRbacAction node"
    );
    let quack_nodes = rebuild_explorer_nodes(&meta, &expanded_groups, &expanded_tables, &conn, true);
    assert!(
        quack_nodes.iter().any(|n| n.node_type == NodeType::QuackRbacAction),
        "Quack explorer should display QuackRbacAction node"
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_workspace_failed_nodes_ctrl_a_save_and_multi_target_ctrl_u() {
    use ratatui::crossterm::event::KeyEvent;

    let temp_dir = std::env::temp_dir().join(format!(
        "dp_ide_ws_e2e_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let conn = Connection::open_in_memory().unwrap();

    // 1. Verify Ctrl+A Ctrl+S toggle + persist_to_workspace saves DuckLake-on-Quack cleanly with *_env only
    let mut attach_modal = AttachModalState::new();
    attach_modal.reset();
    attach_modal.set_provider(7); // DuckLake
    attach_modal.set_ducklake_backend(DuckLakeBackend::Quack);
    attach_modal.host = "sales-catalog.internal".to_string();
    attach_modal.port = "9494".to_string();
    attach_modal.password = "super_secret_sales_tok".to_string();
    attach_modal.data_path = "s3://lakehouse/sales/".to_string();
    attach_modal.alias = "sales_lake".to_string();
    attach_modal.disable_ssl = true;
    assert!(!attach_modal.save_to_toml);
    attach_modal.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL), &conn);
    assert!(attach_modal.save_to_toml);

    let save_msg = attach_modal
        .persist_to_workspace("sales_lake", &temp_dir, Some("prod"))
        .unwrap();
    assert!(save_msg.contains("duckpack.toml"));

    // Persist a second DuckLake-on-Quack catalog directly via workspace API
    crate::workspace::save_attachment_to_workspace(
        &temp_dir,
        Some("prod"),
        &crate::workspace::WorkspaceAttachment {
            alias: "finance_lake".to_string(),
            attach_type: "ducklake".to_string(),
            backend: Some("quack".to_string()),
            metadata: Some("quack:finance-catalog.internal:9494".to_string()),
            data_path: Some("s3://lakehouse/finance/".to_string()),
            token_env: Some("QUACK_FINANCE_TOKEN".to_string()),
            insecure: true,
            ..Default::default()
        },
        &[],
    )
    .unwrap();

    // Verify no plaintext token ever ended up in duckpack.toml
    let toml_content = std::fs::read_to_string(temp_dir.join("duckpack.toml")).unwrap();
    assert!(!toml_content.contains("super_secret_sales_tok"));
    assert!(toml_content.contains("QUACK_SALES_LAKE_TOKEN"));

    // 2. Verify Ctrl+U discovers BOTH DuckLake-on-Quack targets and cycles them with '[' and ']'
    let mut q_modal = QuackAuthModalState::new();
    q_modal.open_with_env(&conn, &temp_dir, Some("sales_lake"), Some("prod"));
    assert_eq!(q_modal.targets.len(), 2);
    assert_eq!(q_modal.target_index, 0);
    assert!(q_modal.targets[0].label.contains("sales_lake"));

    q_modal.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE), &conn, &temp_dir);
    assert_eq!(q_modal.target_index, 1);
    assert!(q_modal.targets[1].label.contains("finance_lake"));

    q_modal.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE), &conn, &temp_dir);
    assert_eq!(q_modal.target_index, 0);

    // 3. Verify Explorer renders FailedAttachment placeholder nodes for offline & missing-env catalogs
    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    let mut items = rebuild_explorer_nodes(&meta, &HashSet::new(), &HashSet::new(), &conn, false);
    let failed = vec![
        crate::workspace::FailedAttachment {
            alias: "hr_lake".to_string(),
            attach_type: "ducklake".to_string(),
            kind: crate::workspace::AttachmentIssueKind::MissingEnv(vec![
                "QUACK_HR_TOKEN".to_string(),
            ]),
            entry: crate::workspace::WorkspaceAttachment::default(),
        },
        crate::workspace::FailedAttachment {
            alias: "ops_quack".to_string(),
            attach_type: "quack".to_string(),
            kind: crate::workspace::AttachmentIssueKind::ConnectionFailed(
                "Connection refused".to_string(),
            ),
            entry: crate::workspace::WorkspaceAttachment::default(),
        },
    ];
    insert_failed_workspace_nodes(&mut items, &failed);
    assert!(items.iter().any(|n| {
        matches!(
            &n.node_type,
            NodeType::FailedAttachment { alias, is_missing_env: true } if alias == "hr_lake"
        ) && n.display.contains("QUACK_HR_TOKEN")
    }));
    assert!(items.iter().any(|n| {
        matches!(
            &n.node_type,
            NodeType::FailedAttachment { alias, is_missing_env: false } if alias == "ops_quack"
        ) && n.display.contains("offline")
    }));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_loading_spinner_formatting_layout_and_duckdb_interrupt() {
    use std::time::Duration;

    // 1. Spinner formatting cycles braille frames and switches to Cancelling
    let f0 = format_loading_spinner_line(0, "Running query", Duration::from_millis(1250), false);
    let f1 = format_loading_spinner_line(1, "Running query", Duration::from_millis(2500), false);
    let fc = format_loading_spinner_line(2, "Running query", Duration::from_millis(3100), true);
    assert!(
        f0.starts_with('⠋')
            && f0.contains("Running query...")
            && (f0.contains("1.2s") || f0.contains("1.3s"))
    );
    assert!(f1.starts_with('⠙') && f1.contains("2.5s"));
    assert!(fc.contains("Cancelling running query...") && fc.contains("3.1s"));

    // 2. Centered floating card clamps safely on both large and tiny viewports
    let large = centered_loading_rect(Rect::new(20, 10, 100, 20), 54, 4);
    assert_eq!(large.width, 54);
    assert_eq!(large.height, 4);
    assert_eq!(large.x, 43);
    assert_eq!(large.y, 18);

    let tiny = centered_loading_rect(Rect::new(0, 0, 12, 3), 54, 4);
    assert!(tiny.width <= 12 && tiny.height <= 3);

    // 3. Verify DuckDB InterruptHandle genuinely interrupts a heavy running query
    let conn = Connection::open_in_memory().unwrap();
    let handle = conn.interrupt_handle();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        handle.interrupt();
    });
    let res = conn.query_row(
        "SELECT count(*) FROM range(50000000) a, range(100) b;",
        [],
        |r| r.get::<_, i64>(0),
    );
    let _ = stopper.join();
    assert!(
        res.is_err(),
        "Expected heavy query to be interrupted via InterruptHandle"
    );
    let err_msg = res.unwrap_err().to_string();
    assert!(
        err_msg.contains("INTERRUPT Error") || err_msg.contains("Interrupted"),
        "Unexpected interrupt error message: {err_msg}"
    );

    // 4. Verify [y/N] cancel-confirmation key state transitions
    assert_eq!(handle_cancel_confirm_key(KeyCode::Char('y')), CancelConfirmAction::ConfirmCancel);
    assert_eq!(handle_cancel_confirm_key(KeyCode::Char('Y')), CancelConfirmAction::ConfirmCancel);
    assert_eq!(handle_cancel_confirm_key(KeyCode::Enter), CancelConfirmAction::ConfirmCancel);
    assert_eq!(handle_cancel_confirm_key(KeyCode::Char('n')), CancelConfirmAction::KeepRunning);
    assert_eq!(handle_cancel_confirm_key(KeyCode::Char('N')), CancelConfirmAction::KeepRunning);
    assert_eq!(handle_cancel_confirm_key(KeyCode::Esc), CancelConfirmAction::KeepRunning);
    assert_eq!(handle_cancel_confirm_key(KeyCode::Char('x')), CancelConfirmAction::Ignore);

    // 5. Verify background query eligibility guard (allows SELECT/DML; blocks TEMP/USE/SET)
    let bg_conn_primary = Connection::open_in_memory().unwrap();
    bg_conn_primary
        .execute_batch("CREATE TABLE items (id INT, label VARCHAR); INSERT INTO items VALUES (1, 'a'), (2, 'b');")
        .unwrap();
    assert!(execution::can_run_query_in_background(&bg_conn_primary, "SELECT * FROM items;"));
    assert!(!execution::can_run_query_in_background(&bg_conn_primary, "CREATE TEMP TABLE t1 (id INT);"));
    assert!(!execution::can_run_query_in_background(&bg_conn_primary, "USE memory;"));
    assert!(!execution::can_run_query_in_background(&bg_conn_primary, "SET threads = 2;"));

    // 6. Verify real background query execution on conn.try_clone() + cancellation via InterruptHandle
    let cloned = bg_conn_primary.try_clone().expect("try_clone should succeed");
    let temp_dir = std::env::temp_dir().join(format!(
        "dp_bg_query_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let req = execution::BackgroundQueryRequest {
        tab_index: 0,
        query_to_execute: "SELECT id, label FROM items ORDER BY id;".to_string(),
        target_database: String::new(),
        active_tab_is_quack: false,
        remote_quack_alias: None,
        pagination_limit: 100,
        pagination_offset: 0,
        queries_dir: temp_dir.clone(),
        db_path: ":memory:".to_string(),
        is_quack: false,
        is_remote_db: false,
        quack_disable_ssl: false,
    };
    let outcome = execution::execute_background_query(cloned, req);
    assert_eq!(outcome.column_names, vec!["id", "label"]);
    assert_eq!(outcome.query_results.len(), 2);
    assert!(outcome.status_msg.contains("Returned 2 rows"), "got: {}", outcome.status_msg);

    // Verify background heavy query cancellation via InterruptHandle returns clean cancel status
    let cloned_heavy = bg_conn_primary.try_clone().expect("try_clone heavy");
    let bg_interrupt = cloned_heavy.interrupt_handle();
    let stopper2 = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        bg_interrupt.interrupt();
    });
    let heavy_req = execution::BackgroundQueryRequest {
        tab_index: 0,
        query_to_execute: "SELECT count(*) FROM range(50000000) a, range(100) b;".to_string(),
        target_database: String::new(),
        active_tab_is_quack: false,
        remote_quack_alias: None,
        pagination_limit: 0,
        pagination_offset: 0,
        queries_dir: temp_dir.clone(),
        db_path: ":memory:".to_string(),
        is_quack: false,
        is_remote_db: false,
        quack_disable_ssl: false,
    };
    let heavy_outcome = execution::execute_background_query(cloned_heavy, heavy_req);
    let _ = stopper2.join();
    assert_eq!(heavy_outcome.status_msg, "Query cancelled by user.");

    // Once a session TEMP table exists on primary conn, background execution safely yields to primary conn
    bg_conn_primary.execute_batch("CREATE TEMP TABLE session_tmp (x INT);").unwrap();
    assert!(!execution::can_run_query_in_background(&bg_conn_primary, "SELECT * FROM session_tmp;"));

    // 7. Verify render_results_loading_pane renders ONLY inside results area without panicking
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let res_area = Rect::new(25, 16, 75, 10);
    terminal
        .draw(|f| {
            render_results_loading_pane(
                f,
                res_area,
                "Running query",
                Duration::from_millis(4200),
                3,
                true,
                false,
                false,
                None,
            );
        })
        .unwrap();
    terminal
        .draw(|f| {
            render_results_loading_pane(
                f,
                res_area,
                "Running query",
                Duration::from_millis(4200),
                3,
                true,
                true,
                false,
                Some("Tab 1"),
            );
        })
        .unwrap();

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_export_modal_formats_directory_picker_and_page_plus_copy_exports() {
    use ratatui::crossterm::event::KeyEvent;

    let temp_dir = std::env::temp_dir().join(format!(
        "dp_export_modal_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let queries_dir = temp_dir.join("queries");
    let sub_out = temp_dir.join("exports_sub");
    std::fs::create_dir_all(&queries_dir).unwrap();
    std::fs::create_dir_all(&sub_out).unwrap();

    // 1. Modal opens with CSV + FullQuery by default, cycling format updates filename extension
    let mut modal = ExportModalState::new();
    modal.open(&queries_dir, &temp_dir, 2, true);
    assert!(modal.is_open);
    assert_eq!(modal.format, ExportFormat::Csv);
    assert_eq!(modal.scope, ExportScope::FullQuery);
    assert!(modal.filename.ends_with(".csv"));

    // Cycle to Parquet -> extension auto-updates to .parquet
    modal.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(modal.format, ExportFormat::Parquet);
    assert!(modal.filename.ends_with(".parquet"));

    // Open interactive directory browser (Ctrl+B), navigate to parent -> enter exports_sub -> Space selects it!
    modal.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
    assert!(modal.browsing_dir);
    modal.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    let sub_idx = modal
        .browse_entries
        .iter()
        .position(|(lbl, _)| lbl.contains("exports_sub"))
        .expect("exports_sub should appear in directory picker");
    modal.browse_state.select(Some(sub_idx));
    modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    modal.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(!modal.browsing_dir);
    assert!(modal.directory.ends_with("exports_sub"));

    // Render both modal views headlessly to ensure zero layout panics
    let backend = ratatui::backend::TestBackend::new(110, 32);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| modal.render(f)).unwrap();
    modal.enter_directory_browser();
    terminal.draw(|f| modal.render(f)).unwrap();
    modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!modal.browsing_dir);

    // Pressing Enter produces an ExportRequest pointing inside exports_sub/*.parquet
    let req = modal
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .expect("Enter should return ExportRequest");
    assert_eq!(req.format, ExportFormat::Parquet);
    assert_eq!(req.scope, ExportScope::FullQuery);
    let out_p = req.output_path.unwrap();
    assert!(out_p.starts_with(&sub_out));
    assert!(out_p.to_string_lossy().ends_with(".parquet"));

    // 2. Test Current Page exports across CSV, JSON, NDJSON, Parquet, and TSV formatting
    let cols = vec!["id".to_string(), "note".to_string()];
    let rows = vec![
        vec!["1".to_string(), "hello, \"world\"".to_string()],
        vec!["2".to_string(), "NULL".to_string()],
    ];

    let csv_path = sub_out.join("page.csv");
    assert_eq!(
        write_current_page_export(&cols, &rows, &csv_path, ExportFormat::Csv).unwrap(),
        2
    );
    let csv_txt = std::fs::read_to_string(&csv_path).unwrap();
    assert!(csv_txt.contains("id,note\n1,\"hello, \"\"world\"\"\"\n2,NULL\n"));

    let json_path = sub_out.join("page.json");
    write_current_page_export(&cols, &rows, &json_path, ExportFormat::Json).unwrap();
    let json_txt = std::fs::read_to_string(&json_path).unwrap();
    assert!(json_txt.contains("\"note\": \"hello, \\\"world\\\"\"") && json_txt.contains("\"note\": null"));

    let ndjson_path = sub_out.join("page.jsonl");
    write_current_page_export(&cols, &rows, &ndjson_path, ExportFormat::Ndjson).unwrap();
    let ndjson_lines: Vec<_> = std::fs::read_to_string(&ndjson_path).unwrap().lines().map(|s| s.to_string()).collect();
    assert_eq!(ndjson_lines.len(), 2);

    let pq_path = sub_out.join("page.parquet");
    let pq_copy_sql =
        build_copy_export_sql("SELECT * FROM sales ORDER BY id;", &pq_path, ExportFormat::Parquet)
            .unwrap();
    assert!(pq_copy_sql.contains("FORMAT PARQUET"));
    let json_copy_sql =
        build_copy_export_sql("SELECT * FROM sales;", &json_path, ExportFormat::Json).unwrap();
    assert!(json_copy_sql.contains("FORMAT JSON, ARRAY true"));
    let ndjson_copy_sql =
        build_copy_export_sql("SELECT * FROM sales;", &ndjson_path, ExportFormat::Ndjson).unwrap();
    assert!(ndjson_copy_sql.contains("(FORMAT JSON);"));

    let tsv = format_results_as_tsv(&cols, &rows);
    assert!(tsv.starts_with("id\tnote\n1\thello, \"world\"\n"));
    assert_eq!(format_row_as_tsv(&rows[0]), "1\thello, \"world\"");

    // 3. Test full-query COPY background export end-to-end (preserving existing results!)
    let verify_conn = Connection::open_in_memory().unwrap();
    verify_conn
        .execute_batch("CREATE TABLE sales (id INT, amt DOUBLE); INSERT INTO sales VALUES (1, 10.5), (2, 20.0), (3, 30.25);")
        .unwrap();
    let full_csv = sub_out.join("full_sales.csv");
    let copy_sql =
        build_copy_export_sql("SELECT * FROM sales ORDER BY id;", &full_csv, ExportFormat::Csv)
            .unwrap();
    let bg_conn = verify_conn.try_clone().unwrap();
    let outcome = execution::execute_background_copy_export(
        bg_conn,
        0,
        String::new(),
        false,
        copy_sql,
        full_csv.clone(),
        "CSV",
        false,
    );
    assert!(outcome.preserve_results);
    assert!(
        outcome.status_msg.contains("Exported full query (CSV)"),
        "got: {}",
        outcome.status_msg
    );
    let exported_csv = std::fs::read_to_string(&full_csv).unwrap();
    assert!(exported_csv.contains("id,amt\n1,10.5\n2,20.0\n3,30.25\n") || exported_csv.contains("1,10.5"));

    // Also verify Parquet page export end-to-end when the parquet extension is available locally
    if write_current_page_export(&cols, &rows, &pq_path, ExportFormat::Parquet).is_ok() {
        let pq_cnt: i64 = verify_conn
            .query_row(
                &format!("SELECT count(*) FROM read_parquet('{}');", pq_path.display()),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pq_cnt, 2);
    }

    // Also verify redesigned Help modal renders cleanly in both 2-column wide & 1-column narrow layouts
    let wide_backend = ratatui::backend::TestBackend::new(130, 36);
    let mut wide_term = ratatui::Terminal::new(wide_backend).unwrap();
    wide_term.draw(|f| {
        let _ = render_help_modal(f, 0);
    }).unwrap();
    let narrow_backend = ratatui::backend::TestBackend::new(80, 22);
    let mut narrow_term = ratatui::Terminal::new(narrow_backend).unwrap();
    narrow_term.draw(|f| {
        let max_s = render_help_modal(f, 0);
        assert!(max_s > 0, "Narrow help modal should be scrollable");
    }).unwrap();

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_deferred_async_workspace_attach_worker_and_lazy_nodes() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let temp_dir = std::env::temp_dir().join(format!("duckpack_async_ws_{}", ts));
    std::fs::create_dir_all(&temp_dir).unwrap();

    // Seed two real local DuckDB files (one eager, one lazy)
    let eager_db = temp_dir.join("sales.duckdb");
    let lazy_db = temp_dir.join("archive.duckdb");
    {
        let c1 = Connection::open(&eager_db).unwrap();
        c1.execute_batch("CREATE TABLE orders (id INTEGER, total DOUBLE);").unwrap();
        let c2 = Connection::open(&lazy_db).unwrap();
        c2.execute_batch("CREATE TABLE old_orders (id INTEGER);").unwrap();
    }

    let toml_content = format!(
        r#"[project]
name = "async_ws_test"

[[attach]]
alias = "sales_db"
type = "duckdb"
path = "{}"
default = true

[[attach]]
alias = "missing_tok"
type = "quack"
host = "127.0.0.1"
port = 19999
token_env = "DUCKPACK_UNSET_ASYNC_WS_TOKEN"

[[attach]]
alias = "archive_db"
type = "duckdb"
path = "{}"
lazy = true
"#,
        eager_db.to_string_lossy().replace('\\', "/"),
        lazy_db.to_string_lossy().replace('\\', "/"),
    );
    std::fs::write(temp_dir.join("duckpack.toml"), toml_content).unwrap();

    // 1. Deferred session opener validates TOML upfront without blocking on ATTACH
    let spec = crate::engine::TargetSpec {
        db: ":memory:".to_string(),
        token: None,
        disable_ssl: false,
        catalogs: vec![],
        is_quack: false,
        is_motherduck: false,
    };
    let opened = crate::session::open_explore_session_deferred(
        &temp_dir,
        None,
        &spec,
        None,
        None,
        false,
    )
    .unwrap();
    let plan = opened
        .deferred_workspace
        .expect("Deferred workspace plan should be present");
    assert_eq!(plan.config.attachments.len(), 3);
    assert!(!plan.config.attachments[0].lazy);
    assert!(plan.config.attachments[2].lazy);

    // Confirm sales_db is NOT attached synchronously yet (instant boot!)
    let initial_meta = load_explorer_metadata(&opened.conn, &temp_dir, false);
    assert!(
        !initial_meta.databases.iter().any(|d| d.name == "sales_db"),
        "Deferred session must not attach catalogs before TUI opens"
    );

    // 2. Verify upfront missing-env detection & Explorer node rendering for Connecting/Waiting/Lazy
    let missing = crate::workspace::check_missing_env_vars(
        &plan.config.attachments[1],
        &temp_dir,
        None,
    );
    assert_eq!(missing, vec!["DUCKPACK_UNSET_ASYNC_WS_TOKEN".to_string()]);

    let pending = vec![
        PendingWorkspaceNode {
            entry: plan.config.attachments[0].clone(),
            state: PendingAttachState::Connecting,
        },
        PendingWorkspaceNode {
            entry: plan.config.attachments[1].clone(),
            state: PendingAttachState::Waiting,
        },
        PendingWorkspaceNode {
            entry: plan.config.attachments[2].clone(),
            state: PendingAttachState::Lazy,
        },
    ];
    let mut col_cache = ExplorerColumnCache::new();
    let empty_refreshing = HashSet::new();
    let mut items = rebuild_explorer_nodes_with_mode(
        &initial_meta,
        &HashSet::new(),
        &HashSet::new(),
        &opened.conn,
        false,
        true,
        &mut col_cache,
        &empty_refreshing,
    );
    insert_pending_workspace_nodes(&mut items, &pending, 0);
    assert!(items.iter().any(|n| {
        matches!(
            &n.node_type,
            NodeType::PendingAttachment { alias, state: PendingAttachState::Connecting, .. } if alias == "sales_db"
        ) && n.display.contains("connecting...")
    }));
    assert!(items.iter().any(|n| {
        matches!(
            &n.node_type,
            NodeType::PendingAttachment { alias, state: PendingAttachState::Waiting, .. } if alias == "missing_tok"
        ) && n.display.contains("waiting...")
    }));
    assert!(items.iter().any(|n| {
        matches!(
            &n.node_type,
            NodeType::PendingAttachment { alias, state: PendingAttachState::Lazy, .. } if alias == "archive_db"
        ) && n.display.contains("Enter to connect")
    }));
    // Render styled lines cleanly
    for item in &items {
        let line = render_explorer_node_line(item, 0);
        assert!(!line.spans.is_empty());
    }

    // 3. Seed two more DuckDB files so we test TRUE PARALLEL fan-out (3 concurrent attaches + 1 failure)
    let hr_db = temp_dir.join("hr.duckdb");
    let fin_db = temp_dir.join("finance.duckdb");
    {
        let c3 = Connection::open(&hr_db).unwrap();
        c3.execute_batch("CREATE TABLE employees (emp_id INTEGER, dept VARCHAR);").unwrap();
        let c4 = Connection::open(&fin_db).unwrap();
        c4.execute_batch("CREATE TABLE ledger (entry_id INTEGER, amount DOUBLE);").unwrap();
    }
    let hr_entry = crate::workspace::WorkspaceAttachment {
        alias: "hr_db".to_string(),
        attach_type: "duckdb".to_string(),
        path: Some(hr_db.to_string_lossy().to_string()),
        ..Default::default()
    };
    let fin_entry = crate::workspace::WorkspaceAttachment {
        alias: "fin_db".to_string(),
        attach_type: "duckdb".to_string(),
        path: Some(fin_db.to_string_lossy().to_string()),
        ..Default::default()
    };

    let worker = execution::WorkspaceAttachWorker::spawn(
        &opened.conn,
        temp_dir.clone(),
        None,
        false,
    )
    .unwrap();
    assert!(worker.send(execution::WorkspaceAttachCmd::AttachStartup {
        secrets_config: plan.config.clone(),
        entries: vec![
            plan.config.attachments[0].clone(),
            hr_entry,
            fin_entry,
            plan.config.attachments[1].clone(), // missing env var -> immediate Failed
        ],
    }));

    let mut live_meta = initial_meta;
    let mut connected_aliases: HashSet<String> = HashSet::new();
    let mut warmed_terms: Vec<String> = Vec::new();
    let mut saw_failed_missing = false;
    let mut saw_idle = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !saw_idle && std::time::Instant::now() < deadline {
        if let Ok(ev) = worker.ev_rx.recv_timeout(Duration::from_millis(500)) {
            match ev {
                execution::WorkspaceAttachEvent::Connected {
                    alias,
                    is_default,
                    db_info,
                    ..
                } => {
                    if alias == "sales_db" {
                        assert!(is_default);
                        assert!(db_info.tables.iter().any(|t| t.name == "orders"));
                    }
                    merge_database_into_metadata(&mut live_meta, *db_info);
                    connected_aliases.insert(alias);
                }
                execution::WorkspaceAttachEvent::ColumnsWarmed { terms, .. } => {
                    warmed_terms.extend(terms.clone());
                    merge_dictionary_terms(&mut live_meta, terms);
                }
                execution::WorkspaceAttachEvent::Failed { failed }
                    if failed.alias == "missing_tok" =>
                {
                    saw_failed_missing = true;
                }
                execution::WorkspaceAttachEvent::BatchIdle => {
                    saw_idle = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_idle, "Parallel attach batch should finish cleanly");
    assert!(saw_failed_missing, "Missing-env entry should emit Failed without stalling siblings");
    assert!(connected_aliases.contains("sales_db"));
    assert!(connected_aliases.contains("hr_db"));
    assert!(connected_aliases.contains("fin_db"));
    assert!(
        warmed_terms.iter().any(|t| t == "orders.total")
            && warmed_terms.iter().any(|t| t == "employees.dept")
            && warmed_terms.iter().any(|t| t == "ledger.amount"),
        "Deferred column warming should populate autocomplete terms for all parallel catalogs: {:?}",
        warmed_terms
    );

    // 4. Verify Explorer column cache avoids re-querying DuckDB on subsequent rebuilds
    let mut exp_groups = HashSet::new();
    exp_groups.insert("db:sales_db".to_string());
    exp_groups.insert("sales_db:Tables".to_string());
    let mut exp_tables = HashSet::new();
    exp_tables.insert("sales_db.main.orders".to_string());
    let nodes_cached = rebuild_explorer_nodes_with_mode(
        &live_meta,
        &exp_groups,
        &exp_tables,
        &opened.conn,
        false,
        true,
        &mut col_cache,
        &empty_refreshing,
    );
    assert!(nodes_cached.iter().any(|n| n.name == "total"));
    assert!(
        col_cache.contains_key(&(
            "sales_db".to_string(),
            "main".to_string(),
            "orders".to_string()
        )),
        "Expanded table columns must be cached in ExplorerColumnCache"
    );

    // 5. Verify lazy DuckLake Snapshots placeholder renders "(Enter to load)" when snapshots_loaded=false
    let lazy_lake = crate::catalog::DatabaseInfo {
        name: "lazy_lake".to_string(),
        db_type: "ducklake".to_string(),
        path: Some("ducklake:meta".to_string()),
        is_active: false,
        readonly: false,
        tables: vec![],
        views: vec![],
        triggers: vec![],
        snapshots: vec![],
        snapshots_loaded: false,
    };
    merge_database_into_metadata(&mut live_meta, lazy_lake);
    exp_groups.insert("db:lazy_lake".to_string());
    let lake_nodes = rebuild_explorer_nodes_with_mode(
        &live_meta,
        &exp_groups,
        &HashSet::new(),
        &opened.conn,
        false,
        true,
        &mut col_cache,
        &empty_refreshing,
    );
    assert!(lake_nodes
        .iter()
        .any(|n| n.display.contains("Snapshots (Enter to load)")));

    // 6. Trigger on-demand lazy connect via AttachSingle
    assert!(worker.send(execution::WorkspaceAttachCmd::AttachSingle {
        entry: plan.config.attachments[2].clone(),
        reload_env_and_secrets: false,
        select_as_active: true,
    }));

    let mut saw_connected_archive = false;
    let mut saw_lazy_idle = false;
    let deadline2 = std::time::Instant::now() + Duration::from_secs(5);
    while !saw_lazy_idle && std::time::Instant::now() < deadline2 {
        if let Ok(ev) = worker.ev_rx.recv_timeout(Duration::from_millis(500)) {
            match ev {
                execution::WorkspaceAttachEvent::Connected {
                    alias,
                    select_as_active,
                    db_info,
                    ..
                } if alias == "archive_db" => {
                    assert!(select_as_active);
                    assert!(db_info.tables.iter().any(|t| t.name == "old_orders"));
                    saw_connected_archive = true;
                }
                execution::WorkspaceAttachEvent::BatchIdle => {
                    saw_lazy_idle = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_connected_archive && saw_lazy_idle);

    // Main connection immediately sees all 4 attached catalogs!
    let count: i64 = opened
        .conn
        .query_row(
            "SELECT count(*) FROM duckdb_databases() WHERE database_name IN ('sales_db', 'hr_db', 'fin_db', 'archive_db');",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 4);

    worker.shutdown();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_scoped_async_catalog_refresh_and_lazy_by_default_batch_connect() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let temp_dir = std::env::temp_dir().join(format!("duckpack_scoped_ref_{}", ts));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let primary_db = temp_dir.join("primary.duckdb");
    let lake_a = temp_dir.join("lake_a.duckdb");
    let lake_b = temp_dir.join("lake_b.duckdb");
    let eager_sec = temp_dir.join("eager_sec.duckdb");
    {
        Connection::open(&primary_db)
            .unwrap()
            .execute_batch("CREATE TABLE t_primary (id INT);")
            .unwrap();
        Connection::open(&lake_a)
            .unwrap()
            .execute_batch("CREATE TABLE t_a (id INT);")
            .unwrap();
        Connection::open(&lake_b)
            .unwrap()
            .execute_batch("CREATE TABLE t_b (id INT);")
            .unwrap();
        Connection::open(&eager_sec)
            .unwrap()
            .execute_batch("CREATE TABLE t_eager (id INT);")
            .unwrap();
    }

    // 1. Verify [workspace] lazy_by_default = true + default auto-eager + explicit lazy = false + env override
    let toml_content = format!(
        r#"[project]
name = "lazy_default_ws"

[workspace]
lazy_by_default = true

[[attach]]
alias = "primary_db"
type = "duckdb"
path = "{}"
default = true

[[attach]]
alias = "eager_sec"
type = "duckdb"
path = "{}"
lazy = false

[[attach]]
alias = "lake_a"
type = "duckdb"
path = "{}"

[[attach]]
alias = "lake_b"
type = "duckdb"
path = "{}"

[env.dev]
lazy_by_default = false
"#,
        primary_db.to_string_lossy().replace('\\', "/"),
        eager_sec.to_string_lossy().replace('\\', "/"),
        lake_a.to_string_lossy().replace('\\', "/"),
        lake_b.to_string_lossy().replace('\\', "/"),
    );
    std::fs::write(temp_dir.join("duckpack.toml"), toml_content).unwrap();

    let cfg_default = crate::workspace::load_workspace_config(&temp_dir, None).unwrap();
    assert!(cfg_default.lazy_by_default);
    assert!(!cfg_default.attachments[0].lazy, "default=true should connect eagerly unless lazy=true");
    assert!(!cfg_default.attachments[1].lazy, "explicit lazy=false should override lazy_by_default");
    assert!(cfg_default.attachments[2].lazy, "lake_a should inherit lazy_by_default=true");
    assert!(cfg_default.attachments[3].lazy, "lake_b should inherit lazy_by_default=true");

    let cfg_dev = crate::workspace::load_workspace_config(&temp_dir, Some("dev")).unwrap();
    assert!(!cfg_dev.lazy_by_default);
    assert!(
        cfg_dev.attachments.iter().all(|a| !a.lazy),
        "[env.dev] lazy_by_default=false should make all inherited attachments eager"
    );

    // 2. Verify AttachBatch connects all lazy catalogs in parallel & RefreshCatalog updates a single catalog
    let conn = Connection::open_in_memory().unwrap();
    let worker =
        execution::WorkspaceAttachWorker::spawn(&conn, temp_dir.clone(), None, false).unwrap();

    let lazy_batch: Vec<_> = cfg_default
        .attachments
        .iter()
        .filter(|a| a.lazy)
        .cloned()
        .collect();
    assert_eq!(lazy_batch.len(), 2);
    assert!(worker.send(execution::WorkspaceAttachCmd::AttachBatch {
        entries: lazy_batch,
    }));

    let mut meta = load_explorer_metadata_with_options(&conn, &temp_dir, false, false, false);
    let mut connected_lazy = HashSet::new();
    let mut batch_idle = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !batch_idle && std::time::Instant::now() < deadline {
        if let Ok(ev) = worker.ev_rx.recv_timeout(Duration::from_millis(500)) {
            match ev {
                execution::WorkspaceAttachEvent::Connected { alias, db_info, .. } => {
                    merge_database_into_metadata(&mut meta, *db_info);
                    connected_lazy.insert(alias);
                }
                execution::WorkspaceAttachEvent::BatchIdle => batch_idle = true,
                _ => {}
            }
        }
    }
    assert!(batch_idle);
    assert!(connected_lazy.contains("lake_a") && connected_lazy.contains("lake_b"));

    // Create a brand new table in lake_a and run SCOPED RefreshCatalog for ONLY lake_a
    conn.execute_batch("CREATE TABLE lake_a.main.t_a_new (x INT);")
        .unwrap();
    assert!(worker.send(execution::WorkspaceAttachCmd::RefreshCatalog {
        alias: "lake_a".to_string(),
        db_type: "duckdb".to_string(),
        include_snapshots: false,
    }));

    let mut refreshed_a = false;
    let deadline2 = std::time::Instant::now() + Duration::from_secs(5);
    while !refreshed_a && std::time::Instant::now() < deadline2 {
        if let Ok(ev) = worker.ev_rx.recv_timeout(Duration::from_millis(500)) {
            if let execution::WorkspaceAttachEvent::CatalogRefreshed {
                alias,
                db_info: Some(info),
            } = ev
            {
                assert_eq!(alias, "lake_a");
                assert!(info.tables.iter().any(|t| t.name == "t_a_new"));
                merge_database_into_metadata(&mut meta, *info);
                refreshed_a = true;
            }
        }
    }
    assert!(refreshed_a, "Scoped RefreshCatalog should discover new table in lake_a");

    // 3. Verify selected_catalog_for_explorer_node & [⏳ refreshing...] badge rendering
    let mut exp_groups = HashSet::new();
    exp_groups.insert("db:lake_a".to_string());
    exp_groups.insert("lake_a:Tables".to_string());
    let mut exp_tables = HashSet::new();
    exp_tables.insert("lake_a.main.t_a_new".to_string());
    let mut col_cache = ExplorerColumnCache::new();
    let mut refreshing = HashSet::new();
    refreshing.insert("lake_a".to_string());
    let nodes = rebuild_explorer_nodes_with_mode(
        &meta,
        &exp_groups,
        &exp_tables,
        &conn,
        false,
        true,
        &mut col_cache,
        &refreshing,
    );
    let db_idx = nodes.iter().position(|n| n.name == "db:lake_a").unwrap();
    let grp_idx = nodes.iter().position(|n| n.name == "lake_a:Tables").unwrap();
    let tbl_idx = nodes.iter().position(|n| n.name == "t_a_new").unwrap();
    let col_idx = nodes.iter().position(|n| n.name == "x").unwrap();

    assert!(
        nodes[db_idx].display.contains("refreshing..."),
        "Refreshing catalog should display live badge: {}",
        nodes[db_idx].display
    );
    assert_eq!(selected_catalog_for_explorer_node(&nodes, db_idx).as_deref(), Some("lake_a"));
    assert_eq!(selected_catalog_for_explorer_node(&nodes, grp_idx).as_deref(), Some("lake_a"));
    assert_eq!(selected_catalog_for_explorer_node(&nodes, tbl_idx).as_deref(), Some("lake_a"));
    assert_eq!(selected_catalog_for_explorer_node(&nodes, col_idx).as_deref(), Some("lake_a"));

    // 4. Verify Expand All / Collapse All helpers for Database & Project modes
    collapse_all_explorer_nodes(&mut exp_groups, &mut exp_tables);
    assert!(exp_groups.is_empty() && exp_tables.is_empty());
    expand_all_explorer_groups(&meta, true, &mut exp_groups);
    assert!(exp_groups.contains("db:lake_a") && exp_groups.contains("lake_a:Tables"));
    assert!(exp_groups.contains("db:lake_b") && exp_groups.contains("lake_b:Tables"));
    assert!(!exp_groups.contains("Secrets & Cloud Buckets"), "Expand All must not trigger S3 glob scans");

    let mut proj_groups = HashSet::new();
    expand_all_project_groups(&mut proj_groups);
    assert_eq!(proj_groups.len(), 8);
    assert!(proj_groups.contains("proj:tables") && proj_groups.contains("proj:views"));
    collapse_all_project_groups(&mut proj_groups);
    assert!(proj_groups.is_empty());

    worker.shutdown();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_sql_intellisense_context_aliases_ctes_functions_and_popup_render() {
    use crate::ide::intellisense::{
        ColumnValueCache, CompletionKind, IntellisenseState, cursor_in_string_or_comment,
        render_intellisense_popup,
    };

    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE SCHEMA mart;
         CREATE TABLE customers (id INT PRIMARY KEY, tier VARCHAR);
         CREATE TABLE orders (
             order_id BIGINT PRIMARY KEY,
             customer_id INT REFERENCES customers(id),
             status VARCHAR,
             total_amount DOUBLE
         );
         CREATE TABLE shipments (shipment_id BIGINT, order_id BIGINT, carrier VARCHAR);
         CREATE TABLE mart.daily_rev (rev_date DATE, net_revenue DOUBLE);
         INSERT INTO customers VALUES (1, 'gold'), (2, 'silver');
         INSERT INTO orders VALUES
             (101, 1, 'pending', 49.99),
             (102, 1, 'shipped', 120.00),
             (103, 2, 'cancelled', 15.00);",
    )
    .unwrap();
    let temp_dir = std::env::temp_dir().join(format!(
        "duckpack_intellisense_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    let funcs = load_duckdb_functions(&conn);
    assert!(
        funcs.iter().any(|f| f.name.eq_ignore_ascii_case("strftime")),
        "Live duckdb_functions() loader must discover built-in functions like strftime"
    );
    assert!(
        meta.foreign_keys.iter().any(|fk| {
            fk.from_table == "orders"
                && fk.from_column == "customer_id"
                && fk.to_table == "customers"
                && fk.to_column == "id"
        }),
        "Foreign key metadata should be loaded from duckdb_constraints()"
    );

    let lazy_pending = vec![PendingWorkspaceNode {
        entry: crate::workspace::WorkspaceAttachment {
            alias: "archive_lake".to_string(),
            attach_type: "ducklake".to_string(),
            lazy: true,
            ..Default::default()
        },
        state: PendingAttachState::Lazy,
    }];
    let mut value_cache = ColumnValueCache::new();
    let mut is = IntellisenseState::new();

    // 1. Table alias resolution even when cursor is in SELECT ABOVE the FROM clause!
    let lines_alias = vec![
        "SELECT o.tot".to_string(),
        "FROM orders o".to_string(),
    ];
    is.update(&lines_alias, 0, 12, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert_eq!(is.replace_len, 3);
    assert_eq!(is.items[0].label, "total_amount");
    assert_eq!(is.items[0].kind, CompletionKind::Column);
    assert!(is.items[0].detail.contains("DOUBLE"));

    // 2. Clause-aware FROM completion prioritizes CTEs & tables
    let lines_cte = vec![
        "WITH recent_orders AS (SELECT order_id, total_amount AS amt FROM orders)".to_string(),
        "SELECT * FROM rec".to_string(),
    ];
    is.update(&lines_cte, 1, 17, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert_eq!(is.items[0].label, "recent_orders");
    assert_eq!(is.items[0].kind, CompletionKind::Cte);

    // 3. CTE dot completion resolves projected column alias `amt`!
    let lines_cte_dot = vec![
        "WITH recent_orders AS (SELECT order_id, total_amount AS amt FROM orders)".to_string(),
        "SELECT r.a FROM recent_orders r".to_string(),
    ];
    is.update(&lines_cte_dot, 1, 10, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert!(is.items.iter().any(|it| it.label == "amt" && it.kind == CompletionKind::Column));

    // 4. Multi-part dot chain (`memory.mart.` -> `daily_rev`)
    let lines_dot_chain = vec!["SELECT * FROM memory.mart.".to_string()];
    is.update(&lines_dot_chain, 0, 26, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert!(is.items.iter().any(|it| it.label == "daily_rev" && it.kind == CompletionKind::Table));

    // 5. Lazy catalog dot hint (`archive_lake.` shows non-insertable hint, never blocks!)
    let lines_lazy = vec!["SELECT * FROM archive_lake.".to_string()];
    is.update(&lines_lazy, 0, 27, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert!(is.items[0].is_hint && is.items[0].label.contains("lazy"));

    // 6. Suppresses auto-trigger inside strings & comments (manual Ctrl+Space still works)
    let lines_str = vec!["SELECT 'orders.'".to_string()];
    assert!(cursor_in_string_or_comment(&lines_str, 0, 15));
    is.update(&lines_str, 0, 15, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(!is.is_open, "Auto-trigger must stay silent inside string literals");

    let lines_comment = vec!["-- SELECT ord".to_string()];
    assert!(cursor_in_string_or_comment(&lines_comment, 0, 13));
    is.update(&lines_comment, 0, 13, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(!is.is_open, "Auto-trigger must stay silent inside SQL comments");

    // 7. Function acceptance inserts `strftime()` and places cursor inside parentheses `strftime(|)`
    let mut tab = EditorTab::new("memory".to_string());
    tab.textarea.insert_str("SELECT strft");
    let lines_fn: Vec<String> = tab.textarea.lines().to_vec();
    let cur = tab.textarea.cursor();
    is.update(&lines_fn, cur.0, cur.1, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    let strf_idx = is
        .items
        .iter()
        .position(|it| it.label.eq_ignore_ascii_case("strftime"))
        .expect("strftime should appear in IntelliSense");
    is.selected_index = strf_idx;
    let _ = accept_intellisense_selection(&mut tab, &mut is);
    assert_eq!(tab.textarea.lines()[0], "SELECT strftime()");
    assert_eq!(
        tab.textarea.cursor(),
        (0, "SELECT strftime(".len()),
        "Cursor should be positioned inside function parentheses"
    );

    // 8. Smart `JOIN ... ON ` suggestions: Tier 1 declared FK (`o.customer_id = c.id`) & Tier 2 shared key (`o.order_id = s.order_id`)
    let lines_join_fk = vec!["SELECT * FROM orders o JOIN customers c ON ".to_string()];
    is.update(&lines_join_fk, 0, lines_join_fk[0].len(), &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open, "JOIN ... ON should auto-trigger IntelliSense");
    assert_eq!(is.items[0].kind, CompletionKind::JoinCondition);
    assert_eq!(is.items[0].label, "o.customer_id = c.id");
    assert_eq!(is.items[0].detail, "FK join");

    let lines_join_shared = vec!["SELECT * FROM orders o JOIN shipments s ON ".to_string()];
    is.update(&lines_join_shared, 0, lines_join_shared[0].len(), &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert_eq!(is.items[0].label, "o.order_id = s.order_id");
    assert_eq!(is.items[0].detail, "matching key");

    // 9. Async bounded `IN (...)` value suggestions: cache miss emits sample request, cache hit quotes & excludes used!
    let lines_in = vec!["SELECT * FROM orders o WHERE o.status IN (".to_string()];
    let req = is.update(
        &lines_in,
        0,
        lines_in[0].len(),
        &meta,
        &funcs,
        "memory",
        &lazy_pending,
        &[],
        &value_cache,
        false,
    );
    let req = req.expect("Cache miss inside IN (...) must emit a ValueSampleRequest");
    assert_eq!(req.table, "orders");
    assert_eq!(req.column, "status");
    assert!(is.is_open && is.items[0].is_hint, "Should show non-blocking sampling hint while loading");

    let sampled = sample_distinct_column_values(&conn, &req.database, &req.schema, &req.table, &req.column, false);
    assert_eq!(sampled, vec!["cancelled", "pending", "shipped"]);
    value_cache.insert(
        ("memory".to_string(), "main".to_string(), "orders".to_string(), "status".to_string()),
        sampled,
    );

    // After cache populated + `'pending', ` already entered -> suggests remaining quoted values only!
    let lines_in_2 = vec!["SELECT * FROM orders o WHERE o.status IN ('pending', ".to_string()];
    let req2 = is.update(
        &lines_in_2,
        0,
        lines_in_2[0].len(),
        &meta,
        &funcs,
        "memory",
        &lazy_pending,
        &[],
        &value_cache,
        false,
    );
    assert!(req2.is_none(), "Cache hit should not trigger another DB sample");
    assert!(is.is_open);
    let labels: Vec<&str> = is.items.iter().map(|it| it.label.as_str()).collect();
    assert_eq!(labels, vec!["'cancelled'", "'shipped'"]);

    // Numeric column (`customer_id`) stays unquoted!
    let num_vals = sample_distinct_column_values(&conn, "memory", "main", "orders", "customer_id", false);
    assert_eq!(num_vals, vec!["1", "2"]);
    value_cache.insert(
        ("memory".to_string(), "main".to_string(), "orders".to_string(), "customer_id".to_string()),
        num_vals,
    );
    let lines_in_num = vec!["SELECT * FROM orders o WHERE o.customer_id IN (".to_string()];
    is.update(&lines_in_num, 0, lines_in_num[0].len(), &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    let num_labels: Vec<&str> = is.items.iter().map(|it| it.label.as_str()).collect();
    assert_eq!(num_labels, vec!["1", "2"]);

    // 9b. `WHERE x = ` / `!= ` / `<> ` equality value suggestions (reuses same cache, never hijacks JOIN ON or `alias.`)
    let lines_eq = vec!["SELECT * FROM orders o WHERE o.status = ".to_string()];
    is.update(&lines_eq, 0, lines_eq[0].len(), &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    let eq_labels: Vec<&str> = is.items.iter().map(|it| it.label.as_str()).collect();
    assert_eq!(eq_labels, vec!["'cancelled'", "'pending'", "'shipped'"]);

    let lines_neq_partial = vec!["SELECT * FROM orders o WHERE o.status != 'pe".to_string()];
    is.update(&lines_neq_partial, 0, lines_neq_partial[0].len(), &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert_eq!(is.items[0].label, "'pending'");
    assert_eq!(is.replace_len, 3, "Should replace `'pe` cleanly without doubling quotes");

    // Ensure `WHERE o.customer_id = c.` still triggers table alias column completion, NOT value suggestions!
    let lines_eq_alias = vec!["SELECT * FROM orders o, customers c WHERE o.customer_id = c.".to_string()];
    is.update(&lines_eq_alias, 0, lines_eq_alias[0].len(), &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    assert!(
        is.items.iter().any(|it| it.label == "id" && it.kind == CompletionKind::Column),
        "Dot after '=' must still complete columns on alias 'c.'"
    );

    // 9c. CTE-safe multi-statement splitter (`statement_span_at_cursor`)
    let multi_lines = vec![
        "WITH cte1 AS (SELECT 1 AS id),".to_string(),
        "     cte2 AS (SELECT id FROM cte1)".to_string(),
        "SELECT * FROM cte2 WHERE label <> 'a;b'; -- comment; ignored".to_string(),
        "".to_string(),
        "SELECT * FROM orders LIMIT 5;".to_string(),
    ];
    let sp1 = crate::ide::intellisense::statement_span_at_cursor(&multi_lines, 1, 10).unwrap();
    assert_eq!(sp1.index, 1);
    assert_eq!(sp1.total, 2);
    assert!(sp1.sql.starts_with("WITH cte1") && sp1.sql.contains("'a;b';"));

    let sp2 = crate::ide::intellisense::statement_span_at_cursor(&multi_lines, 4, 5).unwrap();
    assert_eq!(sp2.index, 2);
    assert_eq!(sp2.total, 2);
    assert_eq!(sp2.sql, "SELECT * FROM orders LIMIT 5;");

    // Single statement with trailing semicolon still reports total == 1
    let single_lines = vec!["SELECT 42;".to_string()];
    let sp_single = crate::ide::intellisense::statement_span_at_cursor(&single_lines, 0, 5).unwrap();
    assert_eq!(sp_single.index, 1);
    assert_eq!(sp_single.total, 1);

    // 10. Popup renderer works cleanly both below cursor and flipped above near bottom of Editor
    is.update(&lines_alias, 0, 12, &meta, &funcs, "memory", &lazy_pending, &[], &value_cache, false);
    assert!(is.is_open);
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            let ed_rect = Rect::new(20, 2, 78, 16);
            render_intellisense_popup(f, &mut is, ed_rect, 1, 12);
            assert!(is.popup_rect.y >= 4, "Popup should render below cursor row 1");
            // Near bottom edge -> flips above cursor
            render_intellisense_popup(f, &mut is, ed_rect, 13, 12);
            assert!(is.popup_rect.y < 15, "Popup should flip above cursor near bottom edge");
        })
        .unwrap();

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_live_sql_diagnostics_and_quick_fixes() {
    use crate::ide::execution::{WorkspaceAttachCmd, WorkspaceAttachEvent, WorkspaceAttachWorker};
    use crate::ide::intellisense::{
        is_safe_for_live_prepare, parse_duckdb_diagnostic, statement_span_at_cursor, CompletionKind,
        IntellisenseState,
    };

    let temp_dir = std::env::temp_dir().join(format!(
        "dp_ide_lint_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();

    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE clients ("ClientID" BIGINT PRIMARY KEY, "ClientName" VARCHAR);
        INSERT INTO clients VALUES (1, 'Acme Corp');
        "#,
    )
    .unwrap();

    let meta = load_explorer_metadata(&conn, &temp_dir, false);
    let funcs = load_duckdb_functions(&conn);

    // 1. Safety guardrail: read-only & read-only typos allowed; DDL/DML/remote/lazy rejected
    let lazy_pending = vec![PendingWorkspaceNode {
        entry: crate::workspace::WorkspaceAttachment {
            alias: "archive_lake".to_string(),
            attach_type: "ducklake".to_string(),
            lazy: true,
            ..Default::default()
        },
        state: PendingAttachState::Lazy,
    }];
    assert!(is_safe_for_live_prepare("SELECT ClientID FROM clients", &lazy_pending, &[]));
    assert!(is_safe_for_live_prepare("WITH x AS (SELECT 1) SELECT * FROM x", &lazy_pending, &[]));
    assert!(is_safe_for_live_prepare("SELEC * FROM clients", &lazy_pending, &[]));
    assert!(!is_safe_for_live_prepare("DROP TABLE clients", &lazy_pending, &[]));
    assert!(!is_safe_for_live_prepare("DELETE FROM clients WHERE 1=1", &lazy_pending, &[]));
    assert!(!is_safe_for_live_prepare("INSERT INTO clients VALUES (2, 'X')", &lazy_pending, &[]));
    assert!(!is_safe_for_live_prepare("SELECT * FROM read_parquet('s3://bucket/a.parquet')", &lazy_pending, &[]));
    assert!(!is_safe_for_live_prepare("SELECT * FROM mssql_scan('db', 'SELECT 1')", &lazy_pending, &[]));
    assert!(!is_safe_for_live_prepare("SELECT * FROM archive_lake.orders", &lazy_pending, &[]));

    // 2. Column typo: `client_id` -> `ClientID` via real DuckDB prepare()
    let col_lines = vec!["SELECT client_id FROM clients".to_string()];
    let col_err = conn.prepare(&col_lines[0]).unwrap_err().to_string();
    let col_diag = parse_duckdb_diagnostic(&col_err, 0, &col_lines, &meta, &funcs, "memory");
    assert_eq!(col_diag.row, 0);
    assert_eq!(col_diag.bad_token.as_deref(), Some("client_id"));
    assert_eq!(col_diag.col, 7, "Should point exactly at 'client_id'");
    assert!(
        col_diag.fixes.iter().any(|f| f == "ClientID"),
        "Expected 'ClientID' in fixes, got {:?}",
        col_diag.fixes
    );

    // 3. Apply Quick-Fix via open_quick_fixes + accept_intellisense_selection -> valid SQL!
    let mut tab = EditorTab::new("memory".to_string());
    tab.load_content(&col_lines[0], None);
    let tok_len = col_diag.bad_token.as_deref().unwrap().chars().count();
    tab.textarea.move_cursor(tui_textarea::CursorMove::Jump(
        col_diag.row as u16,
        (col_diag.col + tok_len) as u16,
    ));
    let mut is = IntellisenseState::new();
    assert!(is.open_quick_fixes(&col_diag));
    assert_eq!(is.items[0].kind, CompletionKind::QuickFix);
    assert_eq!(is.items[0].label, "ClientID");
    assert!(is.user_navigated, "Quick-fix popup should allow immediate Enter or Tab");
    let msg = accept_intellisense_selection(&mut tab, &mut is);
    assert!(msg.is_none());
    let fixed_sql = tab.textarea.lines().join("\n");
    assert_eq!(fixed_sql, "SELECT ClientID FROM clients");
    assert!(
        conn.prepare(&fixed_sql).is_ok(),
        "Fixed SQL should prepare cleanly: {fixed_sql}"
    );

    // 4. Table typo (`clints` -> `clients`) & multi-statement row offset
    let multi_lines = vec![
        "SELECT 1;".to_string(),
        "".to_string(),
        "SELECT * FROM clints".to_string(),
    ];
    let sp2 = statement_span_at_cursor(&multi_lines, 2, 10).unwrap();
    assert_eq!(sp2.start_row, 2);
    let tbl_err = conn.prepare(&sp2.sql).unwrap_err().to_string();
    let tbl_diag = parse_duckdb_diagnostic(&tbl_err, sp2.start_row, &multi_lines, &meta, &funcs, "memory");
    assert_eq!(tbl_diag.row, 2, "Diagnostic row must include multi-statement offset");
    assert!(
        tbl_diag.fixes.iter().any(|f| f == "clients"),
        "Expected 'clients' in table typo fixes, got {:?}",
        tbl_diag.fixes
    );

    // 5. Syntax typo (`SELEC` -> `SELECT`)
    let syn_lines = vec!["SELEC * FROM clients".to_string()];
    let syn_err = conn.prepare(&syn_lines[0]).unwrap_err().to_string();
    let syn_diag = parse_duckdb_diagnostic(&syn_err, 0, &syn_lines, &meta, &funcs, "memory");
    assert!(
        syn_diag.fixes.iter().any(|f| f == "SELECT"),
        "Expected 'SELECT' in syntax typo fixes, got {:?}",
        syn_diag.fixes
    );

    // 6. End-to-end background ValidateSql worker command (including DB switching back & forth!)
    let db2_path = temp_dir.join("second_db.duckdb");
    conn.execute_batch(&format!(
        "ATTACH '{}' AS second_db; CREATE TABLE second_db.invoices (invoice_id INT);",
        db2_path.to_string_lossy().replace('\'', "''")
    ))
    .unwrap();
    let worker = WorkspaceAttachWorker::spawn(&conn, temp_dir.clone(), None, false).unwrap();
    assert!(worker.send(WorkspaceAttachCmd::ValidateSql {
        generation: 1,
        tab_index: 0,
        target_database: "memory".to_string(),
        stmt_start_row: 0,
        sql: "SELECT client_id FROM clients".to_string(),
    }));
    let ev1 = worker
        .ev_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("Expected SqlValidated event for broken SQL");
    match ev1 {
        WorkspaceAttachEvent::SqlValidated {
            generation,
            error,
            ..
        } => {
            assert_eq!(generation, 1);
            assert!(error.is_some(), "Expected error for invalid column");
        }
        _ => panic!("Unexpected WorkspaceAttachEvent variant"),
    }

    assert!(worker.send(WorkspaceAttachCmd::ValidateSql {
        generation: 2,
        tab_index: 0,
        target_database: "memory".to_string(),
        stmt_start_row: 0,
        sql: "SELECT ClientID FROM clients".to_string(),
    }));
    let ev2 = worker
        .ev_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("Expected SqlValidated event for valid SQL");
    match ev2 {
        WorkspaceAttachEvent::SqlValidated {
            generation,
            error,
            ..
        } => {
            assert_eq!(generation, 2);
            assert!(error.is_none(), "Expected None for valid SQL, got {:?}", error);
        }
        _ => panic!("Unexpected WorkspaceAttachEvent variant"),
    }

    // Switching to wrong DB reports table missing; switching back to right DB clears the error!
    assert!(worker.send(WorkspaceAttachCmd::ValidateSql {
        generation: 3,
        tab_index: 0,
        target_database: "memory".to_string(),
        stmt_start_row: 0,
        sql: "SELECT invoice_id FROM invoices".to_string(),
    }));
    match worker.ev_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap() {
        WorkspaceAttachEvent::SqlValidated { generation: 3, error, .. } => {
            assert!(error.is_some(), "Expected error when querying second_db table from memory");
        }
        _ => panic!("Unexpected WorkspaceAttachEvent variant"),
    }
    assert!(worker.send(WorkspaceAttachCmd::ValidateSql {
        generation: 4,
        tab_index: 0,
        target_database: "second_db".to_string(),
        stmt_start_row: 0,
        sql: "SELECT invoice_id FROM invoices".to_string(),
    }));
    match worker.ev_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap() {
        WorkspaceAttachEvent::SqlValidated { generation: 4, error, .. } => {
            assert!(error.is_none(), "Switching back to second_db must clear error, got {:?}", error);
        }
        _ => panic!("Unexpected WorkspaceAttachEvent variant"),
    }
    worker.shutdown();

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_editor_tab_indent_dedent_block_and_auto_indent() {
    use tui_textarea::{CursorMove, TextArea};

    // 1. Soft-tab 4-space alignment on single cursor (col 0 -> +4, col 2 -> +2 to col 4)
    let mut ta = TextArea::from(["SELECT"]);
    ta.move_cursor(CursorMove::Jump(0, 0));
    assert!(indent_editor(&mut ta));
    assert_eq!(ta.lines(), &["    SELECT"]);
    assert_eq!(ta.cursor(), (0, 4));

    let mut ta2 = TextArea::from(["  WHERE"]);
    ta2.move_cursor(CursorMove::Jump(0, 2));
    assert!(indent_editor(&mut ta2));
    assert_eq!(ta2.lines(), &["    WHERE"]);
    assert_eq!(ta2.cursor(), (0, 4));

    // 2. Shift+Tab single-line dedent removes up to 4 spaces (or 1 leading tab) and shifts cursor
    assert!(dedent_editor(&mut ta));
    assert_eq!(ta.lines(), &["SELECT"]);
    assert_eq!(ta.cursor(), (0, 0));
    assert!(!dedent_editor(&mut ta), "No leading whitespace -> no-op");

    let mut ta_tab = TextArea::from(["\tFROM orders"]);
    ta_tab.move_cursor(CursorMove::Jump(0, 5));
    assert!(dedent_editor(&mut ta_tab));
    assert_eq!(ta_tab.lines(), &["FROM orders"]);
    assert_eq!(ta_tab.cursor(), (0, 4));

    // 3. Multi-line block indent & dedent skips blank lines and preserves selection
    let mut blk = TextArea::from(["SELECT", "id,", "", "name", "FROM users"]);
    blk.move_cursor(CursorMove::Jump(1, 0));
    blk.start_selection();
    blk.move_cursor(CursorMove::Jump(3, 4));
    assert!(indent_editor(&mut blk));
    assert_eq!(
        blk.lines(),
        &["SELECT", "    id,", "", "    name", "FROM users"]
    );
    assert_eq!(blk.selection_range(), Some(((1, 4), (3, 8))));

    // Dedent back while keeping selection intact
    assert!(dedent_editor(&mut blk));
    assert_eq!(blk.lines(), &["SELECT", "id,", "", "name", "FROM users"]);
    assert_eq!(blk.selection_range(), Some(((1, 0), (3, 4))));

    // 4. Auto-indent on Enter copies leading whitespace up to cursor
    let mut auto = TextArea::from(["    AND status = 'open'"]);
    auto.move_cursor(CursorMove::Jump(0, 23));
    assert!(insert_auto_indented_newline(&mut auto));
    assert_eq!(auto.lines(), &["    AND status = 'open'", "    "]);
    assert_eq!(auto.cursor(), (1, 4));
}

#[test]
fn test_column_profiler_summarize_histograms_top_values_and_render() {
    use crate::ide::modals::profiler::{
        compute_in_memory_profile, format_null_bar, render_sparkline,
        run_column_distribution_on_conn, run_summarize_on_conn, ColumnDistribution,
        ProfilerModalAction, ProfilerModalState, ProfilerSource,
    };
    use ratatui::crossterm::event::KeyEvent;

    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE sales (
            amount DOUBLE,
            status VARCHAR,
            created_at DATE
        );
        INSERT INTO sales
        SELECT
            CASE WHEN i <= 25 THEN i * 10.5 ELSE NULL END,
            CASE
                WHEN i <= 15 THEN 'shipped'
                WHEN i <= 23 THEN 'pending'
                WHEN i <= 27 THEN 'cancelled'
                ELSE NULL
            END,
            CASE WHEN i <= 25 THEN DATE '2026-01-01' + CAST(i AS INTEGER) ELSE NULL END
        FROM range(1, 31) t(i);
        "#,
    )
    .unwrap();

    // 1. Full-table SUMMARIZE stats
    let table_src = ProfilerSource::Table {
        label: "memory.sales".to_string(),
        from_expr: "\"memory\".\"sales\"".to_string(),
        target_database: "memory".to_string(),
        is_temporary: false,
        single_column: None,
    };
    let stats = run_summarize_on_conn(&conn, &table_src, true).unwrap();
    assert_eq!(stats.len(), 3);
    assert_eq!(stats[0].name, "amount");
    assert_eq!(stats[0].count, 30);
    assert!(
        (stats[0].null_percentage - 16.67).abs() < 0.5,
        "Expected ~16.67% nulls for amount, got {}",
        stats[0].null_percentage
    );

    // 2. Numeric 16-bin histogram sparkline
    let amount_dist = run_column_distribution_on_conn(&conn, &table_src, &stats[0], true).unwrap();
    match &amount_dist {
        ColumnDistribution::NumericHistogram {
            bins,
            non_null_count,
            peak_count,
            ..
        } => {
            assert_eq!(bins.len(), 16);
            assert_eq!(*non_null_count, 25);
            assert!(*peak_count >= 1);
            let spark = render_sparkline(bins);
            assert_eq!(spark.chars().count(), 16);
            assert!(spark.chars().any(|c| c == '█'));
        }
        other => panic!("Expected NumericHistogram for amount, got {:?}", other),
    }

    // 3. Categorical Top-N frequency distribution
    let status_dist = run_column_distribution_on_conn(&conn, &table_src, &stats[1], true).unwrap();
    match &status_dist {
        ColumnDistribution::TopValues {
            entries,
            non_null_count,
        } => {
            assert_eq!(*non_null_count, 27);
            assert_eq!(entries[0], ("shipped".to_string(), 15));
            assert_eq!(entries[1], ("pending".to_string(), 8));
            assert_eq!(entries[2], ("cancelled".to_string(), 4));
        }
        other => panic!("Expected TopValues for status, got {:?}", other),
    }

    // 4. Temporal 16-bin histogram
    let date_dist = run_column_distribution_on_conn(&conn, &table_src, &stats[2], true).unwrap();
    assert!(
        matches!(date_dist, ColumnDistribution::NumericHistogram { non_null_count: 25, .. }),
        "Expected temporal NumericHistogram for created_at, got {:?}",
        date_dist
    );

    // 5. Single-column pruned SUMMARIZE
    let col_src = ProfilerSource::Table {
        label: "sales.status".to_string(),
        from_expr: "\"memory\".\"sales\"".to_string(),
        target_database: "memory".to_string(),
        is_temporary: false,
        single_column: Some("status".to_string()),
    };
    let single_stats = run_summarize_on_conn(&conn, &col_src, true).unwrap();
    assert_eq!(single_stats.len(), 1);
    assert_eq!(single_stats[0].name, "status");

    // 6. Null bar visual helpers
    let (bar0, col0) = format_null_bar(0.0, 6);
    assert_eq!(bar0, "░░░░░░");
    assert_eq!(col0, Color::Green);
    let (bar50, col50) = format_null_bar(50.0, 6);
    assert_eq!(bar50, "███░░░");
    assert_eq!(col50, Color::LightRed);

    // 7. In-memory Results fallback
    let (mem_stats, mem_dists) = compute_in_memory_profile(
        &["score".to_string(), "tier".to_string()],
        &[
            vec!["10".to_string(), "gold".to_string()],
            vec!["20".to_string(), "gold".to_string()],
            vec!["NULL".to_string(), "silver".to_string()],
        ],
    );
    assert_eq!(mem_stats.len(), 2);
    assert_eq!(mem_stats[0].col_type, "NUMERIC");
    assert!((mem_stats[0].null_percentage - 33.33).abs() < 0.5);
    assert!(mem_dists.contains_key("tier"));

    // 8. Async ProfilerModalState lifecycle + Ratatui render + 'q' SUMMARIZE SQL handoff
    let mut modal = ProfilerModalState::new();
    modal.open_for_source(table_src, &conn);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while modal.is_loading() && std::time::Instant::now() < deadline {
        modal.poll_background();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!modal.is_loading());
    assert_eq!(modal.stats.len(), 3);

    // Trigger Enter to load distribution for selected column (`amount`)
    modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &conn);
    let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while modal.is_loading() && std::time::Instant::now() < deadline2 {
        modal.poll_background();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(modal.distributions.contains_key("amount"));

    let backend = ratatui::backend::TestBackend::new(110, 32);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| modal.render(f)).unwrap();

    // Press 'q' -> emits SUMMARIZE SQL and closes modal
    match modal.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &conn) {
        ProfilerModalAction::InsertSummarizeSql(sql) => {
            assert!(sql.starts_with("SUMMARIZE SELECT * FROM \"memory\".\"sales\""));
            assert!(!modal.is_open);
        }
        _ => panic!("Expected InsertSummarizeSql action on 'q'"),
    }
}
