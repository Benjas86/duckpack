[← Docs Index](./index.md)

# Terminal IDE Guide

DuckPack ships a built-in, zero-dependency Terminal IDE (built with Ratatui & Crossterm) for live database exploration, multi-catalog querying, cloud bucket browsing, DuckLake time travel, Quack RBAC management, and in-IDE declarative authoring.

```bash
# Explore a local database
duckpack explore --db local.duckdb

# Explore a multi-catalog Workspace defined via [[attach]] in duckpack.toml
duckpack explore

# Explore a specific environment profile
duckpack explore --env staging

# Or jump directly from `duckpack apply` by pressing 'e'
```

```text
┌ Explorer (25%) [W: Width | +/-: Resize | R: Refresh | q: Query] ──┬─ [Tab 1: cross_join.sql] ── [+ New] ── [❌ Close] ────┐
│ ▼ 📁 target_db [Active] (quack)                                    │ SELECT                                                │
│   ▼ 📦 Tables (2)                                                  │   ro.order_id,                                        │
│     ├─ customers (1,450 rows)                                      │   ro.amount,                                          │
│     │  ├─ 🔑 customer_id (BIGINT) [PK]                             │   lu.user_email                                       │
│     │  └─ email (VARCHAR)                                          │ FROM target_db.orders ro                              │
│     └─ orders (8,920 rows)                                         │ JOIN memory.local_users lu                            │
│        ├─ 🔑 order_id (BIGINT) [PK]                                │   ON ro.customer_id = lu.id                           │
│        └─ 🔗 customer_id (BIGINT) [FK -> cust...]                  │ LIMIT 100;                                            │
│   ▼ 👁️ Views (1)                                                   │                                                       │
│     └─ active_orders                                               │                                                       │
│ ▼ 📁 memory (duckdb)                                               │                                                       │
│   ▼ 📦 Tables (1)                                                  │                                                       │
│     └─ local_users (50 rows)                                       │                                                       │
├────────────────────────────────────────────────────────────────────┴───────────────────────────────────────────────────────┤
│ Query Results [Page 1/1] (Showing 50 rows)                                                                                 │
│ order_id │ amount  │ user_email                                                                                            │
│ 1001     │ 149.99  │ alice@example.com                                                                                     │
│ 1002     │ 89.50   │ bob@example.com                                                                                       │
└────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

---

## Keyboard Shortcuts Cheat Sheet

| Scope | Shortcut | Action |
| :--- | :--- | :--- |
| **Global / Navigation** | `Alt+1` / `2` / `3` | Jump focus directly to **Explorer** (`1`), **Editor** (`2`), or **Results** (`3`) |
| | `Alt+◄/►/▲/▼` | Directional pane switching (`Tab` / `Shift+Tab` also cycle panes when in Explorer or Results) |
| | `?` | Toggle the built-in Help Modal |
| | `F3` / `1` | Switch Explorer to **Database Catalog** view (`target_db`, `memory`, attached DBs) |
| | `F4` / `2` | Switch Explorer to **Project Files** view (`schemas/`, `sequences/`, `tables/`, `views/`, `macros/`, `triggers/`, `queries/`, `seeds/`, `duckpack.toml`) |
| | `F6` / `Ctrl+D` | **In-IDE Declarative Diff & Apply** modal with `Space` selection & dependency locks |
| | `Ctrl+B` / `v` | **Validate Project** SQL syntax and dependencies against Shadow DB |
| | `Alt+W` | Cycle Explorer width presets (`25%` → `35%` → `50%`) |
| | `Alt+]` / `Alt+[` | Widen / narrow Explorer pane by 5% |
| | `Esc` | Dismiss autocomplete / prompt **`[y/N]` to cancel a running query** / close modal / confirm quit IDE |
| **Editor** | `Ctrl+E` / `F5` | **Execute query** in background (or execute highlighted selection only) while Explorer/Editor/Tabs remain responsive |
| | `F9` / `Alt+Enter` | **Run Statement at Cursor:** executes only the `;`-delimited statement under your cursor (CTE-, string-, and comment-safe; also clickable via **`▶ Stmt N/M (F9)`** in the Editor bottom bar when 2+ statements exist) |
| | `Shift + Arrows` | Highlight a sub-statement to run only the selected SQL on `Ctrl+E` |
| | `F2` | **Database Quick-Picker:** switch active tab's target catalog (`▲`/`▼` or `j`/`k`, `Enter`) |
| | `Ctrl+Space` / `Alt+I` | **SQL IntelliSense Dropdown:** context-aware floating popup (auto-opens on `.` and 2+ chars; `Tab` accepts, `↑`/`↓` + `Enter` picks, `Esc` dismisses; `Alt+I` toggles auto-trigger) |
| | `F8` / `Alt+.` / `Alt+L` | **Live SQL Diagnostics & Quick-Fix:** debounced background syntax & binder checks (`conn.prepare()`, zero execution); `F8` jumps to error, `Alt+.` opens `🔧` Quick-Fix suggestions (or click the red diagnostics bar / press `Ctrl+Space` on the typo), `Alt+L` toggles live checking |
| | `Tab` / `Shift+Tab` | **SQL Indentation:** 4-space soft-tab indent / unindent (supports multi-line block indent on selections, auto-indent on `Enter`; `Tab` still accepts IntelliSense when popup is open) |
| | `Ctrl+F` | **Auto-format** SQL statement (4-space indent) |
| | `Ctrl+S` | **Save** active query or project file to disk (clears dirty `*` badge) |
| | `Ctrl+Y` / `Ctrl+C` | **Copy** selection to OS system clipboard |
| | `Ctrl+V` | **Paste** from OS system clipboard |
| | `Ctrl+G` | **Schema Visualizer:** ASCII relationship tree + copies Mermaid.js ERD to clipboard |
| **Tabs** | `Ctrl+T` | Open new blank query tab (inherits active tab's target database) |
| | `Ctrl+W` | Close active query tab |
| | `Ctrl+N` / `Ctrl+P` | Switch to **Next** / **Previous** tab |
| **Explorer** | `Up` / `Down` | Navigate catalogs, groups, tables, columns, snapshots, buckets, and project files |
| | `Enter` / `Space` | Expand/collapse folder, open SQL file, connect a `💤` lazy catalog, or retry an offline/missing-env workspace node |
| | `Shift+E` / `c` (`C`) | **Expand All** catalog/project groups / **Collapse All** groups & expanded tables (also clickable via pinned **`[▼ Expand (E)]`** / **`[▶ Collapse (C)]`** buttons at the top of Explorer) |
| | `a` / `n` | **Quick Add Asset Modal** (Project mode: Table, View, Macro, Trigger, Sequence, Schema, Query, Seed) |
| | `W` / `w` | Cycle Explorer width presets (`25%` → `35%` → `50%` → `25%`) |
| | `+` / `=` / `]` | Widen Explorer by +5% (up to 60%) |
| | `-` / `[` | Narrow Explorer by -5% (down to 15%) |
| | `Left` / `Right` / `h` / `l` | Scroll Explorer horizontally (4 chars) |
| | `Shift + Left` / `Right` | Fast horizontal scroll (10 chars) |
| | `Home` | Snap horizontal scroll back to column 0 |
| | `q` / `s` | Generate catalog-qualified `SELECT` query into editor (or query a DuckLake snapshot) |
| | `i` | **Column Stats Profiler:** async `SUMMARIZE` modal with Null-% bars, quartiles, and ASCII sparkline histograms / Top-N frequency charts (`Enter` drills into column, `f` toggles 100k Sample ↔ Full Exact, `q` opens `SUMMARIZE` SQL, `Esc` cancels/closes) |
| | `t` | **DuckLake Time-Travel Modal:** `AT (VERSION => N)`, `AT (TIMESTAMP => TIMESTAMPTZ '...')`, `ducklake_table_changes(...)` |
| | `Ctrl+A` | **Attach Database** modal with Provider Presets & optional `Ctrl+S` save to `duckpack.toml` |
| | `Ctrl+K` | **Cloud Secrets & S3 Buckets** modal with masked keys & optional `Ctrl+S` save to `duckpack.toml` |
| | `Ctrl+U` | **Quack RBAC & Live Session Monitor** (`←`/`→` or `[`/`]` cycles attached Quack & DuckLake-on-Quack servers; read-only server audit view with `[y/N]` break-glass disable/role override, self-lockout protection, and Admin-Only enforcement) |
| | `d` | **Detach** selected database from session (workspace catalogs become `💤` lazy nodes so you can reconnect anytime) |
| | `b` | **Cycle Target Catalog** for diff/apply operations |
| | `r` / `Shift+R` | **Scoped Async Refresh (`r`)** refreshes only the selected catalog in the background (or retries a lazy/offline node); **`Shift+R`** refreshes **all** attached catalogs & external DB caches |
| | `Shift+A` | **Connect All Lazy** workspace catalogs in parallel (Database mode) |
| **In-IDE Diff & Apply** | `Space` | Toggle item `[x]` / `[ ]` with automatic dependency locking `[L]` |
| | `a` | Toggle all eligible items |
| | `w` | Toggle **Allow Lake Rewrite** (`[OFF/ON]`) for DuckLake copy-and-swap rewrites |
| | `Enter` | Apply selected changes directly |
| | `Esc` | Close diff review without applying |
| **Results Grid** | `Arrows` | Scroll rows vertically and columns horizontally |
| | `Shift + ◄ / ►` | Fast horizontal column scrolling across wide tables |
| | `Home` / `End` | Jump to first / last column |
| | `PgUp` / `PgDn` | Fast vertical page scroll |
| | `n` / `p` | Next / Previous result page (`l` cycles Page Limit: 500 / 2k / 10k / 50k / All) |
| | `i` | **Profile Query Results:** open the Column Stats Profiler on the active query (or loaded page) |
| | `y` / `Ctrl+C` | Copy selected Results row as TSV to the system clipboard (Excel/Sheets ready) |
| | `Ctrl+O` | **Export Results Modal:** choose **CSV**, **Parquet**, **JSON**, **NDJSON**, or **Clipboard (TSV)**, **Full Query (`COPY`)** vs **Current Page**, plus an interactive **Directory Picker** (`Ctrl+B` / `F2`) and folder presets (`Ctrl+P`) |
| **Mouse** | Wheel / `Shift+Wheel` | Vertical and horizontal scrolling in focused pane |
| | Click | Switch tabs, click `[+ New]` / `[❌ Close]`, toggle `[F3: DB]` / `[F4: Project]`, click `[▼ Expand (E)]` / `[▶ Collapse (C)]`, click `[+ Attach]` |

---

## Key IDE Workflows

### Dual-Mode Explorer: Live Catalog (`F3`) vs. Project Authoring (`F4`)

- **`[F3: DB]` (Database Catalog Mode):** Browse every attached database (`📁` DuckDB, `🌊` DuckLake, `🔌` MSSQL/Postgres/MySQL/SQLite, remote Quack `target_db`), including `[temp]` session tables/views, `📸 Snapshots (N)` for DuckLake, `🔐 Secrets & Cloud`, and `🛡️ Quack RBAC & Sessions (Ctrl+U)`.
- **`[F4: Project]` (Project Authoring Mode):** Browse and edit declarative SQL files across all canonical categories (`schemas/`, `sequences/`, `tables/`, `views/`, `macros/`, `triggers/`, `queries/`, `seeds/`, `duckpack.toml`).
  - **Passive Git Badges:** Header displays current branch (e.g. `Project (main*)`), and files show `[M]`, `[+]`, `[D]` status without DuckPack ever touching your Git index.
  - **Guided Scaffolding (`a`/`n`):** Creates missing directories automatically, writes boilerplate SQL/CSV, and opens the new file in a tab.
  - **Live Validation (`Ctrl+B`/`v`) & Diff/Apply (`F6`/`Ctrl+D`):** Validate against Shadow DB and selectively apply changes without leaving the IDE.

### Visual PK / FK Indicators & Data Type Colouring

Columns in the Explorer tree introspect `duckdb_constraints()` (scoped strictly per catalog and schema):

```text
🔑 customer_id (BIGINT) [PK]
🔗 user_id (INTEGER) [FK -> users.user_id]
🔑🔗 tenant_id (BIGINT) [PK, FK -> tenants.id]
```

### Per-Tab Database Context (`F2`)

Each editor tab tracks its own target database context independently:
- The tab strip shows the active catalog badge (`report.sql (sales_lake) * | scratch.sql (memory)`).
- Switching tabs automatically runs `USE "<catalog>"` and scopes `Ctrl+Space` autocomplete suggestions to that catalog first.
- Press **`F2`** anytime to switch the current tab's database context while keeping full cross-database `JOIN` capability.

### Live External Catalog Refresh (`r` Scoped vs `Shift+R` All)

- Pressing **`r`** on a catalog (or any table, view, column, or snapshot inside it) performs a **scoped asynchronous refresh** for **only that catalog** in the background (showing `[⏳ refreshing...]` on that node without freezing the editor or touching sibling catalogs).
- Pressing **`Shift+R`** runs a **full refresh** across all attached catalogs, macros, queries, secrets, and cloud buckets.
- External engine caches are invalidated automatically before reloading metadata:
  - **Quack:** `CALL quack_clear_cache();` (in-place refresh preserving per-alias `TOKEN`/`CLIENT_ID`)
  - **MSSQL:** `SELECT mssql_invalidate_cache('<alias>');` + `SELECT mssql_refresh_cache('<alias>');`
  - **PostgreSQL:** `CALL postgres_clear_cache();`
  - **MySQL:** `CALL mysql_clear_cache();`
  - **MotherDuck:** `REFRESH DATABASES;`

### Instant Async Workspace Startup, Lazy Catalogs & Resilient Placeholders

When launching `duckpack explore` with declarative `[[attach]]` entries in `duckpack.toml`, DuckPack validates TOML/secret hygiene upfront and opens the Terminal IDE immediately. Extensions and `[[secrets]]` pre-load once, then up to **6 catalogs attach in parallel** with incremental per-catalog metadata discovery (no $O(N^2)$ re-scans), deferred background column autocomplete warming, lazy-loaded `📸 Snapshots (Enter to load)` (also loaded automatically on `t`), and an in-memory Explorer column cache. The sidebar shows live connection state for every declared catalog:
- `⠋ sales_lake (ducklake — connecting...)` — currently connecting in parallel
- `○ hr_lake (ducklake — waiting...)` — queued when more than 6 catalogs attach at once
- `💤 archive_lake (ducklake — Enter to connect)` — declared with `lazy = true` (or detached via `d`); connects on demand in the background when you press **`Enter`** or **`r`**
- `⚠️ ops_quack (offline — Enter/r to retry)` — unreachable server; never blocks other catalogs
- `🔒 finance_lake (missing QUACK_FINANCE_TOKEN)` — missing env var detected upfront

Press **`Enter`** or **`r`** on any lazy, offline, or missing-env node to connect/retry it asynchronously without freezing the editor, or press **`Shift+A`** to connect **all** lazy catalogs in parallel (pair with `[workspace] lazy_by_default = true` in `duckpack.toml` for large multi-DuckLake workspaces).

### Context-Aware SQL IntelliSense (`Ctrl+Space` / Auto-Trigger / `Alt+I`)

DuckPack includes a floating VS Code / SSMS-style SQL IntelliSense dropdown anchored to your cursor in the Editor:
- **Auto-Trigger:** Opens automatically when typing `.` (dot) or 2+ identifier characters (suppressed inside `'string literals'` and `--` / `/* */` comments). Press **`Ctrl+Space`** to open manually anytime, or **`Alt+I`** to toggle auto-trigger on/off.
- **Non-Intrusive Acceptance:** Press **`Tab`** to accept immediately, **`↑`/`↓`** (or `PgUp`/`PgDn`) + **`Enter`** to pick from the list (pressing `Enter` without navigating inserts a normal newline and dismisses), **`Esc`** to dismiss, or click any row with the mouse.
- **SQL Context Intelligence:**
  - **Clause-aware ranking:** Prioritizes CTEs, tables, views, catalogs, and table functions after `FROM`/`JOIN`, and referenced table columns + scalar/aggregate functions in `SELECT`/`WHERE`/`ON`/`GROUP BY`/`ORDER BY`/`QUALIFY`.
  - **Table alias resolution:** `SELECT o.<cursor> FROM sales_lake.orders o` resolves `o` directly to columns of `sales_lake.orders` (with SQL data types).
  - **Smart `JOIN ... ON` suggestions:** Typing `JOIN customers c ON ` automatically suggests join predicates ranked by declared foreign keys (`🔗 FK join`), matching key columns (`o.customer_id = c.customer_id`), and singularized table-key heuristics (`o.customer_id = c.id`) using your aliases — 100% in-memory.
  - **Async `IN (...)` & `= ` value suggestions:** Typing `WHERE o.status IN (` (or after `,`) or `WHERE o.status = ` / `!= ` / `<> ` asynchronously samples up to 25 distinct values from a safe 1-column `LIMIT 10000` slice (Parquet column-pruned for DuckLake/S3, cached in memory until `r` refresh), auto-quoting strings/dates (`'pending'`) while keeping numbers unquoted, excluding values already in an `IN` list, and never hijacking `JOIN ... ON` or `alias.` column completion.
  - **Multi-part dot chains:** Browse `catalog.`, `catalog.schema.`, and `catalog.schema.table.` inline; typing `lazy_catalog.` shows a non-blocking hint to connect it in Explorer.
  - **CTE awareness:** Tracks `WITH cte AS (...)` names and projected columns.
  - **Live DuckDB + extension functions & snippets:** Queries `duckdb_functions()` asynchronously in the background (so `strftime()`, `read_parquet()`, `ducklake_snapshots()`, etc. appear with parameter signatures and return types, auto-placing the cursor inside `()`), plus UPPERCASE SQL keywords, data types, and common DuckDB snippets (`QUALIFY row_number()`, `AT (VERSION => ...)`, etc.).

### Live Pre-Execution SQL Diagnostics & Quick-Fixes (`F8` / `Alt+.` / `Alt+L`)

After ~400ms of typing idle, DuckPack runs DuckDB's real Parser + Binder via `conn.prepare()` on a cloned background connection (read-only statements only, **zero data scanned**, automatically skipping S3/HTTP/remote passthroughs and unattached lazy/offline catalogs):
- **Inline Red Highlight & Diagnostics Bar:** When a syntax or binding error is detected (e.g., `client_id` instead of `ClientID`, a misspelled table name, or `SELEC`), DuckPack underlines the offending token in bold red and shows a 1-line red diagnostics strip at the bottom of the Editor (taking 0 rows when your SQL is valid).
- **Jump & One-Key Quick-Fix:** Press **`F8`** to jump directly to the error, or press **`Alt+.`** (or click the red diagnostics bar, or press `Ctrl+Space` on the broken token) to open ranked **`🔧` Quick-Fix** suggestions powered by DuckDB's `Candidate bindings` / `Did you mean` + fuzzy Jaro-Winkler matching (`Enter`/`Tab` applies the fix immediately).
- **Toggle Anytime:** Press **`Alt+L`** to toggle live SQL diagnostics on/off.

### On-Demand Table & Column Stats Profiler (`i`)

Press **`i`** on any **table**, **view**, or **column** in Explorer (or inside the **Results** pane) to open the async **Column Stats Profiler** without leaving the TUI:
- **Fast & Safe by Default:** Runs DuckDB's `SUMMARIZE` asynchronously on a cloned connection in **100k Sample** mode (instant on local tables and safe on multi-GB DuckLakes/S3/MSSQL), with **`f`** to toggle **Full Exact** scan and **`Esc`** to cancel mid-flight.
- **Visual Column Overview:** Shows color-coded types, visual **Null-% progress bars** (`██░░░░ 24.0%`), `approx_unique`, `min`, `median (p50)`, `max`, `Q25`/`Q75`, `avg`, and `stddev`.
- **Single-Column Distribution Charts (`Enter`):** Runs a single-column query (Parquet column-pruned for DuckLake/S3, cached per column) to render **16-bin ASCII sparkline histograms** (`▁▂▄█▇▅▃▁`) for numeric and temporal columns, or **Top-6 frequency bars** for categorical/string columns. Pressing **`i`** directly on a column in Explorer profiles only that column and loads its chart automatically.
- **SQL Handoff (`q`):** Opens the exact `SUMMARIZE ...;` query in a new Editor tab if you want to refine or export it.

### Non-Blocking Background Queries & Guarded Cancellation (`Esc` → `[y/N]`)

- Standard `SELECT` / DML queries execute on a cloned background DuckDB connection (`conn.try_clone()`) so **only the Results pane** transitions to an animated braille spinner + live elapsed timer (with a `⏳` badge on the running tab).
- While a query runs, you can keep editing SQL, formatting (`Ctrl+F`), saving (`Ctrl+S`), opening/switching tabs (`Ctrl+T` / `Ctrl+N` / `Ctrl+P`), and browsing **Project Files (`F4`)**. Conflicting DB actions (`F5`, pagination, DB catalog refreshes/attaches, closing the running tab) are safely blocked until the run finishes or is cancelled.
- Pressing **`Esc`** opens an in-pane **`[y/N]` cancel confirmation** (`y`/`Enter` interrupts DuckDB immediately via `InterruptHandle`; `n`/`Esc` keeps the query running) so accidental `Esc` taps never abort long-running analytical queries.
- Session-scoped operations (`TEMP` tables/views, `USE`, `SET`, `ATTACH`) automatically run on the primary connection while keeping Explorer, Tabs, and Editor visible.

### Multi-Format Results Export & Directory Picker (`Ctrl+O`)

Press **`Ctrl+O`** to open the interactive **Export Query Results** modal:
- **Formats:** `CSV`, `Parquet`, `JSON` (pretty array), `NDJSON` (`.jsonl`), or `Clipboard (TSV)` (with header).
- **Scope:**
  - **Full Query (`COPY`):** Re-executes the active query wrapped in client-side `COPY (...) TO '<path>' (...)` to export **all rows** (no pagination limit), running on the non-blocking background worker with live spinner & `[y/N]` cancel without clearing your Results grid.
  - **Current Page:** Instant in-memory export of currently loaded rows (including Parquet).
- **Location Picker:** Type any directory path (with `~` expansion), press **`Ctrl+P`** to cycle presets (`queries/`, project root, `~/Downloads`, `~`), or press **`Ctrl+B` / `F2`** to open the interactive folder browser (`↑`/`↓` navigate, `Enter` open, `Backspace` up, `Space`/`s` select folder, `.` toggle hidden dirs). Filename extensions update automatically when switching formats, and existing files display an overwrite warning.
- **Quick Row Copy:** Focus the Results pane and press **`y`** (or `Ctrl+C`) to copy the highlighted row as TSV directly to your clipboard.
