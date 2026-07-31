// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the released tenants/tenant_id -> orgs/org_id
//! database upgrade.

use ah_local_db::{Database, PoolConfig, PostgresConfig, SessionStore, TenantContext, TenantId};
use sha2::{Digest, Sha384};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{AnyPool, Executor, Row};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::str::FromStr;
use tempfile::TempDir;

const PRE_RENAME_MAX_VERSION: i64 = 20260719000003;
const RENAME_VERSION: i64 = 20260721000001;
const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";
const RELEASED_INITIAL_SQLITE_SHA384: &str = "14f9c7b560dec7c3efea53ea623eff2f526c2723ab75b64ab8120ad62101022891613ef0859c559b30eda0e590a004ca";
const RELEASED_POSTGRES_M2_SHA384: &str = "0649a8fa7ba857ad55077aece11f48c5faa6cc4143ea651d8a6b5d3f5a4ca87c313bcfd2141e4584ef2e6bfa6fe75dad";
const RELEASED_MIGRATION_MANIFEST_SHA384: &str = "14ae1edd24c239671e7cd62164e23996273b0f249a66c767f74f641e3ee415ef5066d51a2d69596b27094a37ff521d90";
const E7D_SQLITE_CHECKSUM_MANIFEST: &str =
    include_str!("../migration-compatibility/e7d62955a-sqlite.sha384");
const E7D_POSTGRES_CHECKSUM_MANIFEST: &str =
    include_str!("../migration-compatibility/e7d62955a-postgres.sha384");
const E7D_SQLITE_CHECKSUM_MANIFEST_SHA384: &str = "dfa228404462734cc018075d3679b189cf5978126106a02421ce9ebe9c9812f81503b14bf1b09d09745e627386058da4";
const E7D_POSTGRES_CHECKSUM_MANIFEST_SHA384: &str = "f7f3fb8d45f172f5655b260780e2e0528741bf8dcdb83a62182670d561e2321ef6700576f1660a14245a04b44ae87bf7";

static SQLITE_MIGRATOR: Migrator = sqlx::migrate!("./migrations");
static POSTGRES_MIGRATOR: Migrator = sqlx::migrate!("./migrations/postgres");

const SQLITE_RENAMED_TABLES: &[&str] = &[
    "agents",
    "audit_events",
    "channel_messages",
    "channel_secrets",
    "channels",
    "chat_org_installs",
    "chat_project_bindings",
    "chat_rbac_mappings",
    "chat_room_bindings",
    "chat_user_bindings",
    "cloud_image_intents",
    "delegated_agent_cost_ledger",
    "delegated_agent_outbound_counters",
    "delegated_agent_workspace_templates",
    "delegated_agents",
    "drafts",
    "events",
    "executor_gateways",
    "feedback_requests",
    "fs_snapshots",
    "hosted_executor_assignments",
    "image_gc_reconciliation_runs",
    "instance_leases",
    "login_requests",
    "repos",
    "repository_catalog",
    "runtimes",
    "scheduled_task_run_extras",
    "scheduled_task_runs",
    "scheduled_tasks",
    "scheduled_tasks_wakeup_signals",
    "session_suggestions",
    "sessions",
    "share_grants",
    "start_token_uses",
    "starting_points",
    "task_launch_params",
    "tasks",
    "tenant_data_keys",
    "vault_devices",
    "vault_objects",
    "vault_team_members",
    "workspaces",
];

const POSTGRES_RENAMED_TABLES: &[&str] = &[
    "agents",
    "audit_events",
    "cloud_image_intents",
    "drafts",
    "events",
    "executor_gateways",
    "feedback_requests",
    "fs_snapshots",
    "hosted_executor_assignments",
    "image_gc_reconciliation_runs",
    "instance_leases",
    "login_requests",
    "repos",
    "runtimes",
    "session_suggestions",
    "sessions",
    "share_grants",
    "starting_points",
    "task_launch_params",
    "tasks",
    "vault_devices",
    "vault_objects",
    "vault_team_members",
    "workspaces",
];

struct TestLog {
    path: PathBuf,
    file: File,
    external_logs: Vec<PathBuf>,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-local-db-test-logs");
        std::fs::create_dir_all(&dir).expect("create migration test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create migration test log");
        Self {
            path,
            file,
            external_logs: Vec::new(),
        }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write migration test log");
    }

    fn attach_external(&mut self, path: PathBuf) {
        self.external_logs.push(path);
    }

    fn capture_external_logs(&mut self) {
        for path in std::mem::take(&mut self.external_logs) {
            match std::fs::read_to_string(&path) {
                Ok(contents) => {
                    let _ = writeln!(
                        self.file,
                        "--- external log: {} ---\n{}",
                        path.display(),
                        contents
                    );
                }
                Err(error) => {
                    let _ = writeln!(
                        self.file,
                        "failed to read external log {}: {error}",
                        path.display()
                    );
                }
            }
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        self.capture_external_logs();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

fn migrator_through(source: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            source
                .iter()
                .filter(|migration| migration.version <= version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
}

fn checksum_hex(bytes: &[u8]) -> String {
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut value, "{byte:02x}").expect("format checksum byte");
    }
    value
}

fn decode_checksum_hex(value: &str) -> Vec<u8> {
    assert_eq!(value.len(), 96, "fixture checksum must be SHA-384");
    (0..value.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&value[index..index + 2], 16)
                .expect("fixture checksum must be hexadecimal")
        })
        .collect()
}

fn compatibility_checksums(
    manifest: &'static str,
    expected_sha384: &str,
    expected_count: usize,
) -> Vec<(i64, Vec<u8>)> {
    assert_eq!(
        checksum_hex(&Sha384::digest(manifest.as_bytes())),
        expected_sha384,
        "short-lived compatibility manifest changed"
    );
    let entries: Vec<(i64, Vec<u8>)> = manifest
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (checksum, filename) =
                line.split_once("  ").expect("compatibility manifest format");
            let version = filename
                .split_once('_')
                .expect("compatibility migration filename")
                .0
                .parse()
                .expect("compatibility migration version");
            (version, decode_checksum_hex(checksum))
        })
        .collect();
    assert_eq!(
        entries.len(),
        expected_count,
        "short-lived compatibility manifest entry count"
    );
    assert!(
        entries.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "short-lived compatibility manifest must be strictly version-sorted"
    );
    entries
}

fn current_up_migration(source: &Migrator, version: i64) -> &sqlx::migrate::Migration {
    source
        .iter()
        .find(|migration| {
            migration.version == version && migration.migration_type.is_up_migration()
        })
        .unwrap_or_else(|| panic!("current up migration {version}"))
}

/// Drain a capture file created by [`run_command`] back into memory.
fn read_captured_stream(file: &mut File, label: &str, stream: &str) -> Vec<u8> {
    file.seek(SeekFrom::Start(0))
        .unwrap_or_else(|error| panic!("rewind {label} {stream} capture: {error}"));
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)
        .unwrap_or_else(|error| panic!("read {label} {stream} capture: {error}"));
    buffer
}

/// Run one of the PostgreSQL command-line tools, recording its full output in
/// the per-test log and asserting it succeeded.
///
/// stdout/stderr are captured through temporary FILES rather than the pipes
/// that `Command::output()` would set up. That is load-bearing on Windows:
/// `pg_ctl start` does not exec the postmaster directly, it launches it via
/// `cmd.exe` (so the shell can apply the `-l` redirection) and it does so with
/// `bInheritHandles = TRUE`. The intermediate `cmd.exe` therefore inherits
/// whatever stdout/stderr handles `pg_ctl` was given, and it stays alive for as
/// long as the server does. With pipes, `Command::output()` reads both pipes
/// until EOF, and EOF never arrives while that `cmd.exe` holds the write ends -
/// so the call blocks for the entire lifetime of the cluster even though
/// `pg_ctl` itself exited in well under a second. Files have no such EOF
/// handshake: `status()` returns as soon as the tool exits, and the captured
/// bytes are still there to be read afterwards.
fn run_command(log: &mut TestLog, label: &str, command: &mut Command) -> Output {
    log.record(format!("running {label}: {command:?}"));
    let mut stdout_capture = tempfile::tempfile()
        .unwrap_or_else(|error| panic!("create {label} stdout capture: {error}"));
    let mut stderr_capture = tempfile::tempfile()
        .unwrap_or_else(|error| panic!("create {label} stderr capture: {error}"));
    let stdout_handle = stdout_capture
        .try_clone()
        .unwrap_or_else(|error| panic!("clone {label} stdout capture: {error}"));
    let stderr_handle = stderr_capture
        .try_clone()
        .unwrap_or_else(|error| panic!("clone {label} stderr capture: {error}"));
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_handle))
        .stderr(Stdio::from(stderr_handle))
        .status()
        .unwrap_or_else(|error| panic!("failed to launch {label}: {error}"));
    let output = Output {
        status,
        stdout: read_captured_stream(&mut stdout_capture, label, "stdout"),
        stderr: read_captured_stream(&mut stderr_capture, label, "stderr"),
    };
    log.record(format!(
        "{label} status={}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "{label} failed with {}",
        output.status
    );
    output
}

struct EphemeralPostgres {
    data: TempDir,
    _socket: TempDir,
    url: String,
    fresh_url: String,
    rollback_url: String,
}

impl EphemeralPostgres {
    fn start(log: &mut TestLog) -> Self {
        let data = tempfile::tempdir().expect("create PostgreSQL data directory");
        let socket = tempfile::tempdir().expect("create PostgreSQL socket directory");
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve PostgreSQL test port");
        let port = listener.local_addr().expect("read PostgreSQL test port").port();
        drop(listener);

        run_command(
            log,
            "initdb",
            Command::new("initdb").arg("-D").arg(data.path()).args([
                "--username=postgres",
                "--auth-local=trust",
                "--auth-host=trust",
                "--encoding=UTF8",
                "--no-locale",
            ]),
        );

        let server_log = log.path.with_extension("postgres.log");
        log.attach_external(server_log.clone());
        run_command(
            log,
            "pg_ctl start",
            Command::new("pg_ctl")
                .arg("-D")
                .arg(data.path())
                .arg("-l")
                .arg(&server_log)
                .arg("-w")
                .arg("-o")
                .arg(format!(
                    "-p {port} -k {} -c listen_addresses=127.0.0.1 \
                     -c fsync=off -c full_page_writes=off -c synchronous_commit=off",
                    socket.path().display()
                ))
                .arg("start"),
        );
        run_command(
            log,
            "createdb",
            Command::new("createdb")
                .args(["-h", "127.0.0.1", "-p"])
                .arg(port.to_string())
                .args(["-U", "postgres", "ah_migration_test"]),
        );
        run_command(
            log,
            "createdb fresh",
            Command::new("createdb")
                .args(["-h", "127.0.0.1", "-p"])
                .arg(port.to_string())
                .args(["-U", "postgres", "ah_migration_fresh"]),
        );
        run_command(
            log,
            "createdb rollback",
            Command::new("createdb")
                .args(["-h", "127.0.0.1", "-p"])
                .arg(port.to_string())
                .args(["-U", "postgres", "ah_migration_rollback"]),
        );

        Self {
            data,
            _socket: socket,
            url: format!("postgres://postgres@127.0.0.1:{port}/ah_migration_test"),
            fresh_url: format!("postgres://postgres@127.0.0.1:{port}/ah_migration_fresh"),
            rollback_url: format!("postgres://postgres@127.0.0.1:{port}/ah_migration_rollback"),
        }
    }
}

impl Drop for EphemeralPostgres {
    fn drop(&mut self) {
        // Same rationale as `run_command`: never hand this process a pipe that
        // a surviving PostgreSQL grandchild could keep open. Teardown discards
        // the output anyway, so route it straight to the null device and wait
        // only on the tool's own exit.
        let _ = Command::new("pg_ctl")
            .arg("-D")
            .arg(self.data.path())
            .args(["-m", "immediate", "stop"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

async fn sqlite_columns(pool: &AnyPool, table: &str) -> Vec<String> {
    sqlx::query(&format!("PRAGMA table_info(\"{table}\")"))
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect {table} columns: {error}"))
        .iter()
        .map(|row| row.get::<String, _>("name"))
        .collect()
}

async fn assert_current_sqlite_schema(pool: &AnyPool) {
    let orgs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='orgs'")
            .fetch_one(pool)
            .await
            .expect("inspect orgs table");
    let tenants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tenants'",
    )
    .fetch_one(pool)
    .await
    .expect("inspect tenants table");
    assert_eq!(
        (orgs, tenants),
        (1, 0),
        "root isolation table was not renamed exactly once"
    );

    for table in SQLITE_RENAMED_TABLES {
        let columns = sqlite_columns(pool, table).await;
        assert!(
            columns.iter().any(|column| column == "org_id"),
            "{table} is missing org_id: {columns:?}"
        );
        assert!(
            columns.iter().all(|column| column != "tenant_id"),
            "{table} retained tenant_id: {columns:?}"
        );
    }

    let all_tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .fetch_all(pool)
            .await
            .expect("list all SQLite tables");
    let mut tables_with_legacy_column = Vec::new();
    for table in all_tables {
        if sqlite_columns(pool, &table).await.iter().any(|column| column == "tenant_id") {
            tables_with_legacy_column.push(table);
        }
    }
    assert!(
        tables_with_legacy_column.is_empty(),
        "current SQLite schema retained tenant_id columns: {tables_with_legacy_column:?}"
    );

    let legacy_fk_count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM sqlite_master AS objects
        JOIN pragma_foreign_key_list(objects.name) AS foreign_keys
        WHERE objects.type = 'table' AND foreign_keys."table" = 'tenants'
        "#,
    )
    .fetch_one(pool)
    .await
    .expect("inspect renamed foreign keys");
    assert_eq!(legacy_fk_count, 0, "foreign keys still target tenants");

    for index in [
        "idx_sessions_tenant_status",
        "idx_repository_catalog_tenant",
        "idx_vault_devices_user_tenant_device",
    ] {
        let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = ?")
            .bind(index)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|error| panic!("inspect {index}: {error}"));
        assert!(sql.contains("org_id"), "{index} was not rewritten: {sql}");
        assert!(
            !sql.contains("tenant_id"),
            "{index} retained tenant_id: {sql}"
        );
    }

    SessionStore::validate_list_schema(pool)
        .await
        .expect("current session-list code must prepare against migrated schema");
}

async fn sqlite_schema(pool: &AnyPool) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        r#"
        SELECT type, name, tbl_name, COALESCE(sql, '')
        FROM sqlite_master
        WHERE name NOT LIKE 'sqlite_%'
          AND name NOT LIKE 'migration_%'
        ORDER BY type, name
        "#,
    )
    .fetch_all(pool)
    .await
    .expect("read canonical SQLite schema")
}

async fn assert_current_postgres_schema(pool: &AnyPool) {
    SessionStore::validate_list_schema(pool)
        .await
        .expect("current session-list code must prepare on PostgreSQL");

    let root_tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name IN ('orgs', 'tenants') \
         ORDER BY table_name",
    )
    .fetch_all(pool)
    .await
    .expect("inspect PostgreSQL isolation root tables");
    assert_eq!(root_tables, vec!["orgs".to_string()]);

    let legacy_columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND column_name = 'tenant_id' \
         ORDER BY table_name",
    )
    .fetch_all(pool)
    .await
    .expect("inspect PostgreSQL legacy isolation columns");
    assert!(
        legacy_columns.is_empty(),
        "current PostgreSQL schema retained tenant_id columns: {legacy_columns:?}"
    );

    for table in POSTGRES_RENAMED_TABLES {
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = $1 ORDER BY ordinal_position",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect upgraded PostgreSQL {table}: {error}"));
        assert!(
            columns.iter().any(|column| column == "org_id"),
            "{table}: {columns:?}"
        );
    }

    let legacy_generated_constraints: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT relation.relname::text, constraint_record.conname::text
        FROM pg_constraint AS constraint_record
        JOIN pg_class AS relation ON relation.oid = constraint_record.conrelid
        JOIN pg_namespace AS namespace_record ON namespace_record.oid = relation.relnamespace
        WHERE namespace_record.nspname = current_schema()
          AND (
              constraint_record.conname IN ('tenants_pkey', 'tenants_slug_key')
              OR constraint_record.conname LIKE '%_tenant_id_fkey'
          )
        ORDER BY relation.relname, constraint_record.conname
        "#,
    )
    .fetch_all(pool)
    .await
    .expect("inspect PostgreSQL generated tenant constraint names");
    assert!(
        legacy_generated_constraints.is_empty(),
        "generated PostgreSQL constraints retained released names: \
         {legacy_generated_constraints:?}"
    );
}

async fn postgres_constraints(pool: &AnyPool) -> Vec<(String, String, String)> {
    sqlx::query_as(
        r#"
        SELECT relation.relname::text,
               constraint_record.conname::text,
               pg_get_constraintdef(constraint_record.oid)::text
        FROM pg_constraint AS constraint_record
        JOIN pg_class AS relation ON relation.oid = constraint_record.conrelid
        JOIN pg_namespace AS namespace_record ON namespace_record.oid = relation.relnamespace
        WHERE namespace_record.nspname = current_schema()
        ORDER BY relation.relname, constraint_record.conname
        "#,
    )
    .fetch_all(pool)
    .await
    .expect("read PostgreSQL constraints")
}

async fn postgres_indexes(pool: &AnyPool) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT tablename::text, indexname::text, indexdef::text \
         FROM pg_indexes WHERE schemaname = current_schema() \
         ORDER BY tablename, indexname",
    )
    .fetch_all(pool)
    .await
    .expect("read PostgreSQL indexes")
}

async fn seed_released_sqlite(pool: &sqlx::SqlitePool) {
    for (id, name, slug) in [
        (ORG_A, "Released A", "released-a"),
        (ORG_B, "Released B", "released-b"),
    ] {
        sqlx::query("INSERT INTO tenants (id, name, slug) VALUES (?, ?, ?)")
            .bind(id)
            .bind(name)
            .bind(slug)
            .execute(pool)
            .await
            .expect("insert released tenant");
    }

    for (org_id, suffix) in [(ORG_A, "a"), (ORG_B, "b")] {
        sqlx::query("INSERT INTO tasks (id, prompt, tenant_id) VALUES (?, ?, ?)")
            .bind(format!("task-{suffix}"))
            .bind(format!("prompt-{suffix}"))
            .bind(org_id)
            .execute(pool)
            .await
            .expect("insert released task");
        sqlx::query(
            "INSERT INTO sessions (id, task_id, status, started_at, tenant_id) \
             VALUES (?, ?, 'running', ?, ?)",
        )
        .bind(format!("session-{suffix}"))
        .bind(format!("task-{suffix}"))
        .bind(format!(
            "2026-07-20T00:00:0{}Z",
            if suffix == "a" { 1 } else { 2 }
        ))
        .bind(org_id)
        .execute(pool)
        .await
        .expect("insert released session");
        sqlx::query(
            "INSERT INTO task_launch_params (session_id, prompt, tenant_id) VALUES (?, ?, ?)",
        )
        .bind(format!("session-{suffix}"))
        .bind(format!("launch-{suffix}"))
        .bind(org_id)
        .execute(pool)
        .await
        .expect("insert released task launch parameters");
        sqlx::query(
            r#"
            INSERT INTO repository_catalog (
                id, tenant_id, name, path, vcs_type, last_accessed,
                state, created_at, updated_at
            ) VALUES (?, ?, ?, '/shared/path', 'git', 1, 'healthy', 1, 1)
            "#,
        )
        .bind(format!("catalog-{suffix}"))
        .bind(org_id)
        .bind(format!("catalog-{suffix}"))
        .execute(pool)
        .await
        .expect("insert tenant-scoped repository catalog row");
        sqlx::query(
            "INSERT INTO tenant_data_keys (
                tenant_id, wrapped_dek_nonce, wrapped_dek_ciphertext, created_at, updated_at
             ) VALUES (?, ?, ?, '2026-07-20T00:00:00Z', '2026-07-20T00:00:00Z')",
        )
        .bind(org_id)
        .bind(vec![1_u8])
        .bind(vec![2_u8])
        .execute(pool)
        .await
        .expect("insert tenant data key");
    }

    sqlx::query(
        "CREATE VIEW migration_session_scope AS \
         SELECT id, tenant_id AS scope_id FROM sessions",
    )
    .execute(pool)
    .await
    .expect("create released dependent view");
    sqlx::query("CREATE TABLE migration_trigger_audit (session_id TEXT, scope_id TEXT)")
        .execute(pool)
        .await
        .expect("create migration trigger audit table");
    sqlx::query(
        r#"
        CREATE TRIGGER migration_session_scope_trigger
        AFTER INSERT ON sessions
        BEGIN
            INSERT INTO migration_trigger_audit (session_id, scope_id)
            VALUES (NEW.id, NEW.tenant_id);
        END
        "#,
    )
    .execute(pool)
    .await
    .expect("create released dependent trigger");
}

async fn convert_sqlite_fixture_to_short_lived_e7d(pool: &sqlx::SqlitePool) {
    let mut connection = pool.acquire().await.expect("acquire short-lived SQLite fixture");
    connection
        .execute(include_str!(
            "../migrations/20260721000001_rename_tenants_to_orgs.up.sql"
        ))
        .await
        .expect("apply exact tenant-to-org SQL without recording the later migration");
    drop(connection);

    for (version, checksum) in compatibility_checksums(
        E7D_SQLITE_CHECKSUM_MANIFEST,
        E7D_SQLITE_CHECKSUM_MANIFEST_SHA384,
        31,
    ) {
        let result = sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
            .bind(checksum)
            .bind(version)
            .execute(pool)
            .await
            .unwrap_or_else(|error| panic!("write e7d62955a SQLite checksum {version}: {error}"));
        assert_eq!(
            result.rows_affected(),
            1,
            "short-lived SQLite fixture must contain migration {version}"
        );
    }
}

async fn convert_postgres_fixture_to_short_lived_e7d(pool: &sqlx::PgPool) {
    let mut connection = pool.acquire().await.expect("acquire short-lived PostgreSQL fixture");
    connection
        .execute(include_str!(
            "../migrations/postgres/20260721000001_rename_tenants_to_orgs.up.sql"
        ))
        .await
        .expect("apply exact PostgreSQL tenant-to-org SQL without recording the later migration");
    drop(connection);

    for (version, checksum) in compatibility_checksums(
        E7D_POSTGRES_CHECKSUM_MANIFEST,
        E7D_POSTGRES_CHECKSUM_MANIFEST_SHA384,
        16,
    ) {
        let result = sqlx::query("UPDATE _sqlx_migrations SET checksum = $1 WHERE version = $2")
            .bind(checksum)
            .bind(version)
            .execute(pool)
            .await
            .unwrap_or_else(|error| {
                panic!("write e7d62955a PostgreSQL checksum {version}: {error}")
            });
        assert_eq!(
            result.rows_affected(),
            1,
            "short-lived PostgreSQL fixture must contain migration {version}"
        );
    }
}

async fn assert_sqlite_compatibility_metadata_is_current(pool: &AnyPool) {
    for (version, _) in compatibility_checksums(
        E7D_SQLITE_CHECKSUM_MANIFEST,
        E7D_SQLITE_CHECKSUM_MANIFEST_SHA384,
        31,
    ) {
        let stored: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(version)
                .fetch_one(pool)
                .await
                .unwrap_or_else(|error| {
                    panic!("read repaired SQLite migration {version}: {error}")
                });
        assert_eq!(
            stored.as_slice(),
            current_up_migration(&SQLITE_MIGRATOR, version).checksum.as_ref(),
            "SQLite migration {version} did not reach its immutable checksum"
        );
    }
    let rename: (String, i64, Vec<u8>) = sqlx::query_as(
        "SELECT description, CAST(success AS INTEGER), checksum \
         FROM _sqlx_migrations WHERE version = ?",
    )
    .bind(RENAME_VERSION)
    .fetch_one(pool)
    .await
    .expect("read synthetic SQLite rename record");
    let current = current_up_migration(&SQLITE_MIGRATOR, RENAME_VERSION);
    assert_eq!(rename.0, current.description);
    assert_eq!(rename.1, 1);
    assert_eq!(rename.2.as_slice(), current.checksum.as_ref());
}

async fn assert_postgres_compatibility_metadata_is_current(pool: &AnyPool) {
    for (version, _) in compatibility_checksums(
        E7D_POSTGRES_CHECKSUM_MANIFEST,
        E7D_POSTGRES_CHECKSUM_MANIFEST_SHA384,
        16,
    ) {
        let stored: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = $1")
                .bind(version)
                .fetch_one(pool)
                .await
                .unwrap_or_else(|error| {
                    panic!("read repaired PostgreSQL migration {version}: {error}")
                });
        assert_eq!(
            stored.as_slice(),
            current_up_migration(&POSTGRES_MIGRATOR, version).checksum.as_ref(),
            "PostgreSQL migration {version} did not reach its immutable checksum"
        );
    }
    let rename: (String, bool, Vec<u8>) = sqlx::query_as(
        "SELECT description, success, checksum FROM _sqlx_migrations WHERE version = $1",
    )
    .bind(RENAME_VERSION)
    .fetch_one(pool)
    .await
    .expect("read synthetic PostgreSQL rename record");
    let current = current_up_migration(&POSTGRES_MIGRATOR, RENAME_VERSION);
    assert_eq!(rename.0, current.description);
    assert!(rename.1);
    assert_eq!(rename.2.as_slice(), current.checksum.as_ref());
}

#[test]
fn restored_historical_migrations_match_immutable_checksum_manifest() {
    let mut log = TestLog::new("pre-e7-migration-checksums");
    let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root");
    let manifest = include_str!("fixtures/pre_e7_migration_checksums.sha384");
    assert_eq!(
        checksum_hex(&Sha384::digest(manifest.as_bytes())),
        RELEASED_MIGRATION_MANIFEST_SHA384,
        "released migration manifest changed; its exact 56-entry history is immutable"
    );
    let mut checked = 0;
    let mut seen = HashSet::new();
    let mut previous_path: Option<&str> = None;

    for line in manifest.lines().filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let (expected, relative_path) =
            line.split_once("  ").expect("checksum manifest line must use two spaces");
        assert!(
            seen.insert(relative_path),
            "duplicate released migration manifest entry: {relative_path}"
        );
        if let Some(previous) = previous_path {
            assert!(
                previous < relative_path,
                "released migration manifest must be strictly path-sorted: \
                 {previous} before {relative_path}"
            );
        }
        previous_path = Some(relative_path);
        let path = repository_root.join(relative_path);
        let canonical_path = path
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonicalize {}: {error}", path.display()));
        assert!(
            canonical_path.starts_with(&repository_root),
            "released migration path escapes repository root: {relative_path}"
        );
        let bytes = std::fs::read(&canonical_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", canonical_path.display()));
        let actual = checksum_hex(&Sha384::digest(&bytes));
        log.record(format!("{actual}  {relative_path}"));
        assert_eq!(
            actual, expected,
            "released migration changed: {relative_path}; add a forward migration instead"
        );
        checked += 1;
    }

    assert_eq!(
        checked, 56,
        "manifest must cover every migration changed by e7d62955a"
    );
    log.record("all 56 restored migration files matched their released SHA-384 checksums");
}

#[tokio::test]
async fn released_sqlite_database_upgrades_and_matches_fresh_schema() {
    let mut log = TestLog::new("released-sqlite-tenant-to-org-upgrade");
    let temp = tempfile::tempdir().expect("create SQLite migration tempdir");
    let released_path = temp.path().join("released.sqlite");
    let released_url = format!("sqlite:{}", released_path.display());
    let released_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&released_url)
                .expect("parse released SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open released SQLite fixture");

    migrator_through(&SQLITE_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&released_pool)
        .await
        .expect("apply all released pre-rename SQLite migrations");
    let initial_checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
            .bind(20260208000001_i64)
            .fetch_one(&released_pool)
            .await
            .expect("read released initial migration checksum");
    assert_eq!(
        checksum_hex(&initial_checksum),
        RELEASED_INITIAL_SQLITE_SHA384
    );
    seed_released_sqlite(&released_pool).await;
    log.record("created pre-e7 SQLite schema with authentic SQLx checksums and two org datasets");
    released_pool.close().await;

    let upgraded = Database::open(&released_url, &PoolConfig::default())
        .await
        .expect("current Database::open must upgrade released SQLite database");
    assert_current_sqlite_schema(upgraded.pool()).await;

    let rename_applied: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ? AND success = 1",
    )
    .bind(RENAME_VERSION)
    .fetch_one(upgraded.pool())
    .await
    .expect("inspect rename migration metadata");
    assert_eq!(rename_applied, 1);

    for (org_id, expected_session) in [(ORG_A, "session-a"), (ORG_B, "session-b")] {
        let context =
            TenantContext::new(TenantId::new(org_id).expect("fixture org id must be a UUID"));
        let sessions = SessionStore::new(upgraded.pool(), &context)
            .list()
            .await
            .expect("list upgraded sessions through current store");
        assert_eq!(
            sessions.len(),
            1,
            "org-scoped session list leaked or lost data"
        );
        assert_eq!(sessions[0].id, expected_session);
    }

    let catalogs: Vec<(String, String)> =
        sqlx::query_as("SELECT org_id, path FROM repository_catalog ORDER BY org_id")
            .fetch_all(upgraded.pool())
            .await
            .expect("read upgraded repository relationships");
    assert_eq!(
        catalogs,
        vec![
            (ORG_A.to_string(), "/shared/path".to_string()),
            (ORG_B.to_string(), "/shared/path".to_string()),
        ],
        "org-scoped uniqueness/data relationships were not preserved"
    );
    let key_orgs: Vec<String> =
        sqlx::query_scalar("SELECT org_id FROM tenant_data_keys ORDER BY org_id")
            .fetch_all(upgraded.pool())
            .await
            .expect("read upgraded data-key relationships");
    assert_eq!(key_orgs, vec![ORG_A.to_string(), ORG_B.to_string()]);

    for object in ["migration_session_scope", "migration_session_scope_trigger"] {
        let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = ?")
            .bind(object)
            .fetch_one(upgraded.pool())
            .await
            .unwrap_or_else(|error| panic!("read rewritten {object}: {error}"));
        assert!(sql.contains("org_id"), "{object} was not rewritten: {sql}");
        assert!(
            !sql.contains("tenant_id"),
            "{object} retained tenant_id: {sql}"
        );
    }
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) \
         VALUES ('session-after-upgrade', 'running', '2026-07-21T00:00:00Z', ?)",
    )
    .bind(ORG_A)
    .execute(upgraded.pool())
    .await
    .expect("insert through rewritten trigger");
    let trigger_scope: String = sqlx::query_scalar(
        "SELECT scope_id FROM migration_trigger_audit WHERE session_id = 'session-after-upgrade'",
    )
    .fetch_one(upgraded.pool())
    .await
    .expect("read rewritten trigger output");
    assert_eq!(trigger_scope, ORG_A);
    log.record(
        "upgrade preserved data isolation, indexes, foreign keys, view, and trigger behavior",
    );

    let fresh = Database::open_in_memory().await.expect("migrate fresh SQLite schema");
    assert_current_sqlite_schema(fresh.pool()).await;
    assert_eq!(
        sqlite_schema(upgraded.pool()).await,
        sqlite_schema(fresh.pool()).await,
        "upgraded and fresh SQLite schemas diverged"
    );
    let fresh_initial_checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
            .bind(20260208000001_i64)
            .fetch_one(fresh.pool())
            .await
            .expect("read fresh initial migration checksum");
    assert_eq!(
        checksum_hex(&fresh_initial_checksum),
        RELEASED_INITIAL_SQLITE_SHA384
    );
    let fresh_rename_applied: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ? AND success = 1",
    )
    .bind(RENAME_VERSION)
    .fetch_one(fresh.pool())
    .await
    .expect("inspect fresh rename migration");
    assert_eq!(fresh_rename_applied, 1);
    log.record("fresh SQLite schema passed current session-list and org schema expectations");
}

#[tokio::test]
async fn short_lived_e7d_sqlite_database_repairs_atomically_under_concurrent_opens() {
    let mut log = TestLog::new("short-lived-e7d-sqlite-upgrade");
    let temp = tempfile::tempdir().expect("create short-lived SQLite tempdir");
    let path = temp.path().join("short-lived.sqlite");
    let url = format!("sqlite:{}", path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse short-lived SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open short-lived SQLite fixture");
    migrator_through(&SQLITE_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("create released SQLite schema");
    seed_released_sqlite(&pool).await;
    convert_sqlite_fixture_to_short_lived_e7d(&pool).await;
    pool.close().await;
    log.record("reconstructed exact e7d62955a SQLite checksums over an org_id schema");

    let first_open = Database::open(&url, &PoolConfig::default());
    let second_open = Database::open(&url, &PoolConfig::default());
    let (first, second) = tokio::join!(first_open, second_open);
    let first = first.expect("first concurrent production open must repair short-lived SQLite");
    let second = second.expect("second concurrent production open must observe completed repair");
    assert_current_sqlite_schema(first.pool()).await;
    assert_current_sqlite_schema(second.pool()).await;
    assert_sqlite_compatibility_metadata_is_current(first.pool()).await;

    for (org_id, expected_session) in [(ORG_A, "session-a"), (ORG_B, "session-b")] {
        let context =
            TenantContext::new(TenantId::new(org_id).expect("fixture org id must be a UUID"));
        let sessions = SessionStore::new(first.pool(), &context)
            .list()
            .await
            .expect("read short-lived SQLite data through current store");
        assert_eq!(
            sessions.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
            vec![expected_session],
            "short-lived SQLite repair leaked or lost org data"
        );
    }
    let fresh = Database::open_in_memory().await.expect("create fresh comparison schema");
    assert_eq!(
        sqlite_schema(first.pool()).await,
        sqlite_schema(fresh.pool()).await,
        "repaired short-lived and fresh SQLite schemas diverged"
    );
    log.record("concurrent opens serialized; checksums, data, isolation, and schema all matched");
}

#[tokio::test]
async fn short_lived_e7d_sqlite_unknown_checksum_rejects_without_partial_repair() {
    let mut log = TestLog::new("short-lived-e7d-sqlite-rejection");
    let temp = tempfile::tempdir().expect("create rejected SQLite tempdir");
    let path = temp.path().join("rejected.sqlite");
    let url = format!("sqlite:{}", path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse rejected SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open rejected SQLite fixture");
    migrator_through(&SQLITE_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("create released SQLite schema");
    convert_sqlite_fixture_to_short_lived_e7d(&pool).await;
    let unknown_checksum = vec![0x5a_u8; 48];
    sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
        .bind(&unknown_checksum)
        .bind(20260719000001_i64)
        .execute(&pool)
        .await
        .expect("inject unknown SQLite checksum");
    let before: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("snapshot rejected SQLite metadata");
    pool.close().await;

    let error = Database::open(&url, &PoolConfig::default())
        .await
        .expect_err("unknown short-lived SQLite checksum must be rejected");
    assert!(
        error.to_string().contains("has an unknown checksum"),
        "unexpected short-lived SQLite rejection: {error}"
    );

    let inspection = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("reopen rejected SQLite database without migrations");
    let after: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&inspection)
            .await
            .expect("inspect rejected SQLite metadata");
    assert_eq!(
        after, before,
        "failed SQLite compatibility repair partially mutated migration metadata"
    );
    let rename_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ?")
            .bind(RENAME_VERSION)
            .fetch_one(&inspection)
            .await
            .expect("inspect rejected SQLite rename metadata");
    assert_eq!(
        rename_rows, 0,
        "failed repair recorded the rename migration"
    );
    let roots: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master \
         WHERE type = 'table' AND name IN ('orgs', 'tenants') ORDER BY name",
    )
    .fetch_all(&inspection)
    .await
    .expect("inspect rejected SQLite isolation root");
    assert_eq!(roots, vec!["orgs".to_string()]);
    log.record("unknown checksum rejected and all migration metadata rolled back byte-for-byte");
}

#[tokio::test]
async fn short_lived_e7d_sqlite_mixed_checksums_reject_without_partial_repair() {
    let mut log = TestLog::new("short-lived-e7d-sqlite-mixed-checksum-rejection");
    let temp = tempfile::tempdir().expect("create mixed-checksum SQLite tempdir");
    let path = temp.path().join("mixed-checksums.sqlite");
    let url = format!("sqlite:{}", path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse mixed-checksum SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open mixed-checksum SQLite fixture");
    migrator_through(&SQLITE_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("create released SQLite schema");
    convert_sqlite_fixture_to_short_lived_e7d(&pool).await;

    let restored = current_up_migration(&SQLITE_MIGRATOR, 20260719000001);
    sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
        .bind(restored.checksum.as_ref())
        .bind(restored.version)
        .execute(&pool)
        .await
        .expect("inject one immutable checksum into short-lived SQLite metadata");
    let before: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("snapshot mixed-checksum SQLite metadata");
    pool.close().await;

    let error = Database::open(&url, &PoolConfig::default())
        .await
        .expect_err("mixed short-lived and immutable SQLite checksums must be rejected");
    assert!(
        error
            .to_string()
            .contains("mixes short-lived e7d62955a and immutable checksums"),
        "unexpected mixed-checksum SQLite rejection: {error}"
    );

    let inspection = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("reopen rejected mixed-checksum SQLite database");
    let after: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&inspection)
            .await
            .expect("inspect rejected mixed-checksum SQLite metadata");
    assert_eq!(
        after, before,
        "mixed-checksum SQLite rejection partially mutated migration metadata"
    );
    let rename_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ?")
            .bind(RENAME_VERSION)
            .fetch_one(&inspection)
            .await
            .expect("inspect mixed-checksum SQLite rename metadata");
    assert_eq!(
        rename_rows, 0,
        "mixed-checksum rejection recorded the rename migration"
    );
    log.record("mixed e7d/current SQLite checksums were rejected without metadata mutation");
}

#[tokio::test]
async fn sqlite_rename_migration_rolls_back_to_released_schema() {
    let mut log = TestLog::new("sqlite-tenant-to-org-rollback");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("open rollback SQLite database");
    let through_rename = migrator_through(&SQLITE_MIGRATOR, RENAME_VERSION);
    through_rename.run(&pool).await.expect("migrate through tenant-to-org rename");
    through_rename
        .undo(&pool, PRE_RENAME_MAX_VERSION)
        .await
        .expect("revert tenant-to-org rename");

    let tenants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tenants'",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect restored tenants table");
    assert_eq!(tenants, 1);
    for table in SQLITE_RENAMED_TABLES {
        let columns: Vec<String> = sqlx::query(&format!("PRAGMA table_info(\"{table}\")"))
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|error| panic!("inspect rolled-back {table}: {error}"))
            .iter()
            .map(|row| row.get("name"))
            .collect();
        assert!(columns.iter().any(|column| column == "tenant_id"));
        assert!(columns.iter().all(|column| column != "org_id"));
    }
    log.record("rollback restored tenants and all 43 tenant_id columns");
}

#[tokio::test]
async fn released_postgres_database_upgrades_without_checksum_repair_or_skips() {
    let mut log = TestLog::new("released-postgres-tenant-to-org-upgrade");
    let postgres = EphemeralPostgres::start(&mut log);
    let released_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("connect to mandatory ephemeral PostgreSQL");

    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&released_pool)
        .await
        .expect("apply all released pre-rename PostgreSQL migrations");
    let m2_checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = $1")
            .bind(20260208000002_i64)
            .fetch_one(&released_pool)
            .await
            .expect("read released PostgreSQL M2 checksum");
    assert_eq!(checksum_hex(&m2_checksum), RELEASED_POSTGRES_M2_SHA384);

    for (id, name, slug) in [
        (ORG_A, "Released A", "released-a"),
        (ORG_B, "Released B", "released-b"),
    ] {
        sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1::uuid, $2, $3)")
            .bind(id)
            .bind(name)
            .bind(slug)
            .execute(&released_pool)
            .await
            .expect("insert released PostgreSQL tenant");
    }
    for (org_id, suffix) in [(ORG_A, "a"), (ORG_B, "b")] {
        sqlx::query("INSERT INTO tasks (id, prompt, tenant_id) VALUES ($1, $2, $3::uuid)")
            .bind(format!("task-{suffix}"))
            .bind(format!("prompt-{suffix}"))
            .bind(org_id)
            .execute(&released_pool)
            .await
            .expect("insert released PostgreSQL task");
        sqlx::query(
            "INSERT INTO sessions (id, task_id, status, started_at, tenant_id) \
             VALUES ($1, $2, 'running', $3, $4::uuid)",
        )
        .bind(format!("session-{suffix}"))
        .bind(format!("task-{suffix}"))
        .bind(format!(
            "2026-07-20T00:00:0{}Z",
            if suffix == "a" { 1 } else { 2 }
        ))
        .bind(org_id)
        .execute(&released_pool)
        .await
        .expect("insert released PostgreSQL session");
        sqlx::query(
            "INSERT INTO cloud_image_intents \
             (tenant_id, logical_artifact_id, intent_json, updated_at) \
             VALUES ($1::uuid, $2, '{}', '2026-07-20T00:00:00Z')",
        )
        .bind(org_id)
        .bind(format!("artifact-{suffix}"))
        .execute(&released_pool)
        .await
        .expect("insert released PostgreSQL FK row");
    }
    sqlx::query(
        "CREATE VIEW migration_session_scope AS \
         SELECT id, tenant_id AS scope_id FROM sessions",
    )
    .execute(&released_pool)
    .await
    .expect("create released PostgreSQL dependent view");
    released_pool.close().await;
    log.record("created pre-e7 PostgreSQL schema with authentic SQLx checksums and data");

    let upgraded = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect("current PostgreSQL open path must upgrade released database");
    assert_current_postgres_schema(upgraded.pool()).await;

    for constraint in [
        "orgs_pkey",
        "orgs_slug_key",
        "agents_org_id_fkey",
        "cloud_image_intents_org_id_fkey",
    ] {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pg_constraint WHERE conname = $1")
                .bind(constraint)
                .fetch_one(upgraded.pool())
                .await
                .unwrap_or_else(|error| panic!("inspect {constraint}: {error}"));
        assert_eq!(
            count, 1,
            "generated constraint name was not migrated: {constraint}"
        );
    }

    let view_sql: String =
        sqlx::query_scalar("SELECT pg_get_viewdef('migration_session_scope'::regclass, true)")
            .fetch_one(upgraded.pool())
            .await
            .expect("read rewritten PostgreSQL view");
    assert!(
        view_sql.contains("org_id"),
        "view was not rewritten: {view_sql}"
    );
    assert!(
        !view_sql.contains("tenant_id"),
        "view retained tenant_id: {view_sql}"
    );

    for (org_id, expected_session) in [(ORG_A, "session-a"), (ORG_B, "session-b")] {
        let context =
            TenantContext::new(TenantId::new(org_id).expect("fixture org id must be a UUID"));
        let sessions = SessionStore::new(upgraded.pool(), &context)
            .list()
            .await
            .expect("list upgraded PostgreSQL sessions through current store");
        assert_eq!(
            sessions.len(),
            1,
            "PostgreSQL org isolation leaked or lost rows"
        );
        assert_eq!(sessions[0].id, expected_session);
    }
    let intent_orgs: Vec<String> =
        sqlx::query_scalar("SELECT CAST(org_id AS TEXT) FROM cloud_image_intents ORDER BY org_id")
            .fetch_all(upgraded.pool())
            .await
            .expect("read upgraded PostgreSQL FK data");
    assert_eq!(intent_orgs, vec![ORG_A.to_string(), ORG_B.to_string()]);
    log.record("PostgreSQL upgrade preserved checksums, constraints, view, data, and isolation");

    let fresh = Database::open_postgres(&postgres.fresh_url, &PostgresConfig::default())
        .await
        .expect("migrate fresh PostgreSQL database through production open path");
    assert_current_postgres_schema(fresh.pool()).await;
    assert_eq!(
        postgres_constraints(upgraded.pool()).await,
        postgres_constraints(fresh.pool()).await,
        "upgraded and fresh PostgreSQL constraints diverged"
    );
    assert_eq!(
        postgres_indexes(upgraded.pool()).await,
        postgres_indexes(fresh.pool()).await,
        "upgraded and fresh PostgreSQL indexes diverged"
    );
    fresh.close().await;
    log.record("fresh PostgreSQL schema matched upgraded constraints and indexes exactly");

    let rollback_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.rollback_url)
        .await
        .expect("connect to mandatory PostgreSQL rollback database");
    let through_rename = migrator_through(&POSTGRES_MIGRATOR, RENAME_VERSION);
    through_rename
        .run(&rollback_pool)
        .await
        .expect("migrate PostgreSQL rollback fixture through rename");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_A)
        .bind("Rollback A")
        .bind("rollback-a")
        .execute(&rollback_pool)
        .await
        .expect("insert org before PostgreSQL rollback");
    sqlx::query("INSERT INTO tasks (id, prompt, org_id) VALUES ($1, $2, $3::uuid)")
        .bind("rollback-task")
        .bind("rollback prompt")
        .bind(ORG_A)
        .execute(&rollback_pool)
        .await
        .expect("insert org-scoped task before PostgreSQL rollback");
    through_rename
        .undo(&rollback_pool, PRE_RENAME_MAX_VERSION)
        .await
        .expect("revert PostgreSQL tenant-to-org rename");

    let restored_tenants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name = 'tenants'",
    )
    .fetch_one(&rollback_pool)
    .await
    .expect("inspect restored PostgreSQL tenants table");
    assert_eq!(restored_tenants, 1);
    for table in POSTGRES_RENAMED_TABLES {
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = $1 ORDER BY ordinal_position",
        )
        .bind(table)
        .fetch_all(&rollback_pool)
        .await
        .unwrap_or_else(|error| panic!("inspect rolled-back PostgreSQL {table}: {error}"));
        assert!(
            columns.iter().any(|column| column == "tenant_id"),
            "{table}: {columns:?}"
        );
        assert!(
            columns.iter().all(|column| column != "org_id"),
            "{table}: {columns:?}"
        );
    }
    for constraint in [
        "tenants_pkey",
        "tenants_slug_key",
        "agents_tenant_id_fkey",
        "cloud_image_intents_tenant_id_fkey",
    ] {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pg_constraint WHERE conname = $1")
                .bind(constraint)
                .fetch_one(&rollback_pool)
                .await
                .unwrap_or_else(|error| panic!("inspect rolled-back {constraint}: {error}"));
        assert_eq!(count, 1, "constraint name was not restored: {constraint}");
    }
    let rolled_back_task: (String, String) =
        sqlx::query_as("SELECT id, CAST(tenant_id AS TEXT) FROM tasks WHERE id = $1")
            .bind("rollback-task")
            .fetch_one(&rollback_pool)
            .await
            .expect("read tenant-scoped task after PostgreSQL rollback");
    assert_eq!(
        rolled_back_task,
        ("rollback-task".to_string(), ORG_A.to_string())
    );
    rollback_pool.close().await;
    log.record("PostgreSQL rollback restored all 24 tenant_id columns and constraint names");
}

#[tokio::test]
async fn short_lived_e7d_postgres_database_repairs_atomically_under_concurrent_opens() {
    let mut log = TestLog::new("short-lived-e7d-postgres-upgrade");
    let postgres = EphemeralPostgres::start(&mut log);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("connect to short-lived PostgreSQL fixture");
    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("create released PostgreSQL schema");
    for (id, name, slug) in [
        (ORG_A, "Short lived A", "short-lived-a"),
        (ORG_B, "Short lived B", "short-lived-b"),
    ] {
        sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1::uuid, $2, $3)")
            .bind(id)
            .bind(name)
            .bind(slug)
            .execute(&pool)
            .await
            .expect("insert short-lived PostgreSQL tenant");
    }
    for (org_id, suffix) in [(ORG_A, "a"), (ORG_B, "b")] {
        sqlx::query("INSERT INTO tasks (id, prompt, tenant_id) VALUES ($1, $2, $3::uuid)")
            .bind(format!("e7-task-{suffix}"))
            .bind(format!("e7 prompt {suffix}"))
            .bind(org_id)
            .execute(&pool)
            .await
            .expect("insert short-lived PostgreSQL task");
        sqlx::query(
            "INSERT INTO sessions (id, task_id, status, started_at, tenant_id) \
             VALUES ($1, $2, 'running', $3, $4::uuid)",
        )
        .bind(format!("e7-session-{suffix}"))
        .bind(format!("e7-task-{suffix}"))
        .bind(format!(
            "2026-07-22T00:00:0{}Z",
            if suffix == "a" { 1 } else { 2 }
        ))
        .bind(org_id)
        .execute(&pool)
        .await
        .expect("insert short-lived PostgreSQL session");
    }
    convert_postgres_fixture_to_short_lived_e7d(&pool).await;
    pool.close().await;
    log.record("reconstructed exact e7d62955a PostgreSQL checksums over an org_id schema");

    let config = PostgresConfig::default();
    let first_open = Database::open_postgres(&postgres.url, &config);
    let second_open = Database::open_postgres(&postgres.url, &config);
    let (first, second) = tokio::join!(first_open, second_open);
    let first = first.expect("first concurrent production open must repair short-lived PostgreSQL");
    let second = second.expect("second concurrent production open must observe PostgreSQL repair");
    assert_current_postgres_schema(first.pool()).await;
    assert_current_postgres_schema(second.pool()).await;
    assert_postgres_compatibility_metadata_is_current(first.pool()).await;

    for (org_id, expected_session) in [(ORG_A, "e7-session-a"), (ORG_B, "e7-session-b")] {
        let context =
            TenantContext::new(TenantId::new(org_id).expect("fixture org id must be a UUID"));
        let sessions = SessionStore::new(first.pool(), &context)
            .list()
            .await
            .expect("read short-lived PostgreSQL data through current store");
        assert_eq!(
            sessions.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
            vec![expected_session],
            "short-lived PostgreSQL repair leaked or lost org data"
        );
    }
    let fresh = Database::open_postgres(&postgres.fresh_url, &PostgresConfig::default())
        .await
        .expect("create fresh PostgreSQL comparison schema");
    assert_eq!(
        postgres_constraints(first.pool()).await,
        postgres_constraints(fresh.pool()).await,
        "repaired short-lived and fresh PostgreSQL constraints diverged"
    );
    assert_eq!(
        postgres_indexes(first.pool()).await,
        postgres_indexes(fresh.pool()).await,
        "repaired short-lived and fresh PostgreSQL indexes diverged"
    );
    log.record(
        "concurrent opens serialized; checksums, data, isolation, constraints, and indexes matched",
    );
}

#[tokio::test]
async fn short_lived_e7d_postgres_unknown_checksum_rejects_without_partial_repair() {
    let mut log = TestLog::new("short-lived-e7d-postgres-rejection");
    let postgres = EphemeralPostgres::start(&mut log);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("connect to rejected PostgreSQL fixture");
    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("create released PostgreSQL schema");
    convert_postgres_fixture_to_short_lived_e7d(&pool).await;
    let unknown_checksum = vec![0xa5_u8; 48];
    sqlx::query("UPDATE _sqlx_migrations SET checksum = $1 WHERE version = $2")
        .bind(&unknown_checksum)
        .bind(20260719000001_i64)
        .execute(&pool)
        .await
        .expect("inject unknown PostgreSQL checksum");
    let before: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("snapshot rejected PostgreSQL metadata");
    pool.close().await;

    let error = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect_err("unknown short-lived PostgreSQL checksum must be rejected");
    assert!(
        error.to_string().contains("has an unknown checksum"),
        "unexpected short-lived PostgreSQL rejection: {error}"
    );

    let inspection = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("reopen rejected PostgreSQL database without migrations");
    let after: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&inspection)
            .await
            .expect("inspect rejected PostgreSQL metadata");
    assert_eq!(
        after, before,
        "failed PostgreSQL compatibility repair partially mutated migration metadata"
    );
    let rename_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(&inspection)
            .await
            .expect("inspect rejected PostgreSQL rename metadata");
    assert_eq!(
        rename_rows, 0,
        "failed repair recorded the rename migration"
    );
    let roots: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() \
           AND table_name IN ('orgs', 'tenants') ORDER BY table_name",
    )
    .fetch_all(&inspection)
    .await
    .expect("inspect rejected PostgreSQL isolation root");
    assert_eq!(roots, vec!["orgs".to_string()]);
    log.record("unknown checksum rejected and all migration metadata rolled back byte-for-byte");
}

#[tokio::test]
async fn short_lived_e7d_postgres_mixed_checksums_reject_without_partial_repair() {
    let mut log = TestLog::new("short-lived-e7d-postgres-mixed-checksum-rejection");
    let postgres = EphemeralPostgres::start(&mut log);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("connect to mixed-checksum PostgreSQL fixture");
    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("create released PostgreSQL schema");
    convert_postgres_fixture_to_short_lived_e7d(&pool).await;

    let restored = current_up_migration(&POSTGRES_MIGRATOR, 20260719000001);
    sqlx::query("UPDATE _sqlx_migrations SET checksum = $1 WHERE version = $2")
        .bind(restored.checksum.as_ref())
        .bind(restored.version)
        .execute(&pool)
        .await
        .expect("inject one immutable checksum into short-lived PostgreSQL metadata");
    let before: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("snapshot mixed-checksum PostgreSQL metadata");
    pool.close().await;

    let error = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect_err("mixed short-lived and immutable PostgreSQL checksums must be rejected");
    assert!(
        error
            .to_string()
            .contains("mixes short-lived e7d62955a and immutable checksums"),
        "unexpected mixed-checksum PostgreSQL rejection: {error}"
    );

    let inspection = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("reopen rejected mixed-checksum PostgreSQL database");
    let after: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&inspection)
            .await
            .expect("inspect rejected mixed-checksum PostgreSQL metadata");
    assert_eq!(
        after, before,
        "mixed-checksum PostgreSQL rejection partially mutated migration metadata"
    );
    let rename_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(&inspection)
            .await
            .expect("inspect mixed-checksum PostgreSQL rename metadata");
    assert_eq!(
        rename_rows, 0,
        "mixed-checksum rejection recorded the rename migration"
    );
    log.record("mixed e7d/current PostgreSQL checksums were rejected without metadata mutation");
}
