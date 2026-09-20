// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the released tenants/tenant_id -> orgs/org_id
//! database upgrade.

use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SessionRecord, SessionStore, TenantContext, TenantId,
    expand_postgres_org_schema, migrate_postgres_to_current,
};
use sha2::{Digest, Sha384};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::migrate::{Migration, Migrator};
use sqlx::postgres::PgPoolOptions;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{AnyPool, Executor, Row};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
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
const PRE_AGENTHARBORFS_RENAME_MAX_VERSION: i64 = 20260909000001;
const AGENTHARBORFS_RENAME_VERSION: i64 = 20260914000001;
/// `20260903000001_add_session_supervision_ledger` reached the tree on
/// 2026-09-18 (commit 2680732463) numbered BELOW the 2026-09-14 branch-column
/// rename, so it is a back-dated version: released histories exist both with and
/// without it, and the ones without it applied the rename first.
const SUPERVISION_LEDGER_VERSION: i64 = 20260903000001;
/// The relocated legacy backfill. It must sort strictly above the rename so the
/// branch column it reads is unambiguously `agentharborfs_branch_id`.
const LEGACY_SESSION_BACKFILL_VERSION: i64 = 20260919000001;
const POSTGRES_START_ATTEMPTS: usize = 8;
const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";
const ORG_C: &str = "33333333-3333-4333-8333-333333333333";
const ORG_D: &str = "44444444-4444-4444-8444-444444444444";
const RELEASED_INITIAL_SQLITE_SHA384: &str = "14f9c7b560dec7c3efea53ea623eff2f526c2723ab75b64ab8120ad62101022891613ef0859c559b30eda0e590a004ca";
const RELEASED_POSTGRES_M2_SHA384: &str = "0649a8fa7ba857ad55077aece11f48c5faa6cc4143ea651d8a6b5d3f5a4ca87c313bcfd2141e4584ef2e6bfa6fe75dad";
const RELEASED_MIGRATION_MANIFEST_SHA384: &str = "14ae1edd24c239671e7cd62164e23996273b0f249a66c767f74f641e3ee415ef5066d51a2d69596b27094a37ff521d90";
const PRE_AGENTHARBORFS_REBRAND_MIGRATION_MANIFEST_SHA384: &str = "d43fbf31a521cf93524b4b91d359443cb23bf6e3c3ee3c93085e9a436e27cdd0aeb64a9b9bf71174804c965ae405d5c1";
/// The exact bytes `20260903000001_add_session_supervision_ledger` shipped with
/// in commit 2680732463, before its legacy backfill moved to
/// `20260919000001_backfill_legacy_session_obligations`. Databases that applied
/// the original still carry these bytes' SHA-384 in `_sqlx_migrations`, so the
/// fixture is what a test needs to rebuild that history, and its checksum is the
/// value `SESSION_SUPERVISION_LEDGER_REWRITE` must repair from.
const RELEASED_SUPERVISION_LEDGER_SQLITE: &str =
    include_str!("fixtures/20260903000001_add_session_supervision_ledger.released-sqlite.up.sql");
const RELEASED_SUPERVISION_LEDGER_POSTGRES: &str =
    include_str!("fixtures/20260903000001_add_session_supervision_ledger.released-postgres.up.sql");
const RELEASED_SUPERVISION_LEDGER_SQLITE_SHA384: &str = "84680d2fc66d358ed7fbd99eda6acdcfa95ad559fd8356565e6d78c111e264d8e59837017043deee7b1022222f73486d";
const RELEASED_SUPERVISION_LEDGER_POSTGRES_SHA384: &str = "ee945a63ebcf0e02260fd2de20ceb0cb1d671a7ac59225d33cad64356f2260bcaee910185c6e377b3a77f30919ff2ded";
const E7D_SQLITE_CHECKSUM_MANIFEST: &str =
    include_str!("../migration-compatibility/e7d62955a-sqlite.sha384");
const E7D_POSTGRES_CHECKSUM_MANIFEST: &str =
    include_str!("../migration-compatibility/e7d62955a-postgres.sha384");
const E7D_SQLITE_CHECKSUM_MANIFEST_SHA384: &str = "dfa228404462734cc018075d3679b189cf5978126106a02421ce9ebe9c9812f81503b14bf1b09d09745e627386058da4";
const E7D_POSTGRES_CHECKSUM_MANIFEST_SHA384: &str = "f7f3fb8d45f172f5655b260780e2e0528741bf8dcdb83a62182670d561e2321ef6700576f1660a14245a04b44ae87bf7";
/// Repository-relative root of every migration file this crate's migrators
/// load and checksum: the SQLite set directly under it and the PostgreSQL set
/// in its `postgres/` subdirectory.
const ISSUED_MIGRATION_ROOT: &str = "crates/ah-local-db/migrations";
/// SHA-384 of `fixtures/issued_migration_checksums.sha384`, the manifest that
/// pins the bytes of EVERY file under [`ISSUED_MIGRATION_ROOT`]. The two older
/// manifests each pin only the subset one incident touched, which is exactly
/// how 33 of the 48 files commit 401c94800 rewrote slipped past both of them.
/// Adding a migration appends one line to the manifest and updates this value;
/// any other change to the manifest is a deliberate, reviewable act.
const ISSUED_MIGRATION_MANIFEST_SHA384: &str = "ed3ebd7cacf76a80bab55e3ae384e96a77ac4fa84ae17a7a1ab833c82650b7ce8251b8ff04a8d4309eef49525dd1d664";
/// The recorded checksums of the comment-rewritten bytes commit 401c94800
/// shipped (2026-09-18). `Database::open` maps them forward to the restored
/// issued checksums; these copies let the tests prove the manifests are the
/// ones the library compiled in and that every entry still differs from the
/// tree, i.e. that no listed file is still rewritten.
const REWRITTEN_401C94800_SQLITE_MANIFEST: &str =
    include_str!("../migration-compatibility/401c94800-sqlite.sha384");
const REWRITTEN_401C94800_POSTGRES_MANIFEST: &str =
    include_str!("../migration-compatibility/401c94800-postgres.sha384");
const REWRITTEN_401C94800_SQLITE_MANIFEST_SHA384: &str = "0fb8efce1a067d9d7ec2366c819cd5ba906a782c1dfe3cb0a4b11f5c28abc1c829322b172c21a55b0e6e02f4c53113a5";
const REWRITTEN_401C94800_POSTGRES_MANIFEST_SHA384: &str = "a0d7a77ced14a67a3a0116b88250541fa6d4b00ddc164f26c1ed0d40f169858fdced384bd91b371227218a8cabfbd561";
const REWRITTEN_401C94800_SQLITE_MIGRATION_COUNT: usize = 32;
const REWRITTEN_401C94800_POSTGRES_MIGRATION_COUNT: usize = 16;
/// The exact bytes of two 401c94800-rewritten migrations, one per backend, so a
/// test can run the migrator a 401c94800-era binary ran and record the checksum
/// such a database really holds. `20260608000001` exists for SQLite only and
/// `20260709000001` was rewritten for PostgreSQL only, which also exercises the
/// per-backend shape of the rewrite manifests.
const REWRITTEN_401C94800_EXECUTOR_FEATURES_SQLITE: &str =
    include_str!("fixtures/20260608000001_add_executor_features.401c94800-sqlite.up.sql");
const REWRITTEN_401C94800_RESOURCE_INTENTS_POSTGRES: &str =
    include_str!("fixtures/20260709000001_add_resource_intents.401c94800-postgres.up.sql");
const REWRITTEN_401C94800_EXECUTOR_FEATURES_SQLITE_SHA384: &str = "8dbac10855841cb2b326d66a219accb48063af44c2e13c37d94c448cb28fbbfac366a8881df26b89b6d1c5738bb3f489";
const REWRITTEN_401C94800_RESOURCE_INTENTS_POSTGRES_SHA384: &str = "bda46598e059876b5b04f3620542846c9d31da8d4fbf396e2a89e724258c07415a314eeef980451924c1cd2ba12eb4b4";
const EXECUTOR_FEATURES_VERSION: i64 = 20260608000001;
const RESOURCE_INTENTS_VERSION: i64 = 20260709000001;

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

const POSTGRES_HOSTED_PARITY_TABLES: &[&str] = &[
    "channel_messages",
    "channel_secrets",
    "channels",
    "chat_rbac_mappings",
    "chat_room_bindings",
    "chat_user_bindings",
    "scheduled_task_run_extras",
    "scheduled_task_runs",
    "scheduled_tasks",
    "scheduled_tasks_wakeup_signals",
    "start_token_uses",
    "tenant_data_keys",
];

/// Product-owned indexes added after the tenant-key compatibility expansion.
/// They mention `org_id` but are not clones of a released `tenant_id` index.
const POSTGRES_ADDITIVE_ORG_INDEXES: &[&str] = &[
    "idx_drafts_team",
    "idx_issued_svids_team",
    "idx_repos_team",
    "idx_sessions_id_org_delivery",
    "idx_sessions_team",
    "idx_starting_points_team",
    "idx_tasks_team",
    "idx_workspaces_team",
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

/// Build a migrator from an arbitrary subset of `source`.
///
/// A back-dated migration file leaves a *gap* in released histories rather than
/// a prefix: the version is low, but installations that upgraded before the file
/// existed skipped it and applied everything above it. Reproducing that state
/// needs a predicate, not a ceiling.
fn migrator_selecting(source: &Migrator, keep: impl Fn(i64) -> bool) -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            source.iter().filter(|migration| keep(migration.version)).cloned().collect(),
        ),
        ..Migrator::DEFAULT
    }
}

fn migrator_through(source: &Migrator, version: i64) -> Migrator {
    migrator_selecting(source, |candidate| candidate <= version)
}

/// The migrator a binary built from a different tree state ran: `source` with
/// the up migration `version` carrying `sql` instead of the current file, and
/// therefore SQLx's checksum of *those* bytes. Running it records exactly the
/// `_sqlx_migrations` row a database that applied the other bytes holds.
fn migrator_with_up_sql(source: &Migrator, version: i64, sql: &'static str) -> Migrator {
    let mut replaced = false;
    let migrations = source
        .iter()
        .map(|migration| {
            if migration.version == version && migration.migration_type.is_up_migration() {
                replaced = true;
                Migration::new(
                    migration.version,
                    migration.description.clone(),
                    migration.migration_type,
                    Cow::Borrowed(sql),
                    migration.no_tx,
                )
            } else {
                migration.clone()
            }
        })
        .collect();
    assert!(
        replaced,
        "up migration {version} is not in the source migrator"
    );
    Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    }
}

async fn reset_to_released_postgres_schema(pool: &sqlx::PgPool) {
    pool.execute("DROP SCHEMA public CASCADE")
        .await
        .expect("drop prior hostile PostgreSQL fixture");
    pool.execute("CREATE SCHEMA public")
        .await
        .expect("recreate hostile PostgreSQL fixture schema");
    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(pool)
        .await
        .expect("apply released migrations to hostile PostgreSQL fixture");
}

async fn assert_legacy_catalog_rejected_without_mutation(pool: &sqlx::PgPool, label: &str) {
    let error = match expand_postgres_org_schema(pool).await {
        Ok(()) => panic!("{label} must reject expansion"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("catalog fingerprint"),
        "unexpected {label} rejection: {error}"
    );
    let org_roots: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name = 'orgs'",
    )
    .fetch_one(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect {label} roots: {error}"));
    let org_columns: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = ANY($1::text[]) \
           AND column_name = 'org_id'",
    )
    .bind(POSTGRES_RENAMED_TABLES)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect {label} columns: {error}"));
    let rename_record: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|error| panic!("inspect {label} metadata: {error}"));
    assert_eq!((org_roots, org_columns, rename_record), (0, 0, 0));
}

async fn assert_expanded_catalog_rejected_without_repair(pool: &sqlx::PgPool, label: &str) {
    let error = match expand_postgres_org_schema(pool).await {
        Ok(()) => panic!("{label} must reject repeated expansion"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("catalog fingerprint"),
        "unexpected {label} rejection: {error}"
    );
    let rename_record: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|error| panic!("inspect {label} metadata: {error}"));
    assert_eq!(rename_record, 0, "{label} advanced migration metadata");
}

async fn reset_and_expand_postgres_schema(pool: &sqlx::PgPool) {
    reset_to_released_postgres_schema(pool).await;
    expand_postgres_org_schema(pool)
        .await
        .expect("create authentic expanded hostile-state fixture");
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
fn capture_command(log: &mut TestLog, label: &str, command: &mut Command) -> Output {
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
    output
}

fn run_command(log: &mut TestLog, label: &str, command: &mut Command) -> Output {
    let output = capture_command(log, label, command);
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
        Self::start_with_port_allocator(log, reserve_postgres_port)
    }

    fn start_with_port_allocator(
        log: &mut TestLog,
        mut allocate_port: impl FnMut() -> u16,
    ) -> Self {
        let data = tempfile::tempdir().expect("create PostgreSQL data directory");
        let socket = tempfile::tempdir().expect("create PostgreSQL socket directory");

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
        let port = (1..=POSTGRES_START_ATTEMPTS)
            .find_map(|attempt| {
                let port = allocate_port();
                match std::fs::remove_file(&server_log) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => panic!("remove stale PostgreSQL server log: {error}"),
                }
                let output = capture_command(
                    log,
                    &format!("pg_ctl start attempt {attempt}"),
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
                if output.status.success() {
                    return Some(port);
                }

                let server_output = std::fs::read_to_string(&server_log).unwrap_or_default();
                log.record(format!(
                    "pg_ctl start attempt {attempt} server output:\n{server_output}"
                ));
                let bind_collision = server_output.lines().any(|line| {
                    line.contains("could not bind") || line.contains("Address already in use")
                });
                assert!(
                    bind_collision,
                    "pg_ctl start failed with {} for a reason other than a port collision",
                    output.status
                );
                log.record(format!(
                    "PostgreSQL test port {port} was claimed before startup; retrying"
                ));
                None
            })
            .unwrap_or_else(|| {
                panic!(
                    "PostgreSQL test port collided on all {POSTGRES_START_ATTEMPTS} startup attempts"
                )
            });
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

fn reserve_postgres_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve PostgreSQL test port");
    listener.local_addr().expect("read PostgreSQL test port").port()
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

#[test]
fn ephemeral_postgres_retries_a_port_claimed_before_server_start() {
    let mut log = TestLog::new("postgres-port-collision-retry");
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind deterministic collision port");
    let collision_port = listener.local_addr().expect("read collision port").port();
    let mut listener = Some(listener);
    let mut allocation_count = 0usize;

    let postgres = EphemeralPostgres::start_with_port_allocator(&mut log, || {
        allocation_count += 1;
        if allocation_count == 1 {
            collision_port
        } else {
            drop(listener.take());
            reserve_postgres_port()
        }
    });

    assert_eq!(
        allocation_count, 2,
        "fixture must retry exactly once after the deterministic collision"
    );
    assert!(
        postgres.url.starts_with("postgres://postgres@127.0.0.1:"),
        "fixture did not finish with a usable PostgreSQL URL"
    );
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
    assert_eq!(
        legacy_columns,
        POSTGRES_HOSTED_PARITY_TABLES
            .iter()
            .map(|table| ((*table).to_string(), "tenant_id".to_string()))
            .collect::<Vec<_>>(),
        "only the hosted rolling-compatibility catalog may retain tenant_id columns"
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

async fn assert_expanded_postgres_schema(pool: &AnyPool) {
    SessionStore::validate_list_schema(pool)
        .await
        .expect("current session-list code must prepare on expanded PostgreSQL");

    let roots: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name IN ('orgs', 'tenants') \
         ORDER BY table_name",
    )
    .fetch_all(pool)
    .await
    .expect("inspect expanded PostgreSQL roots");
    assert_eq!(roots, vec!["orgs".to_string(), "tenants".to_string()]);

    for table in POSTGRES_RENAMED_TABLES {
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = $1 \
               AND column_name IN ('tenant_id', 'org_id') ORDER BY column_name",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect expanded PostgreSQL {table}: {error}"));
        assert_eq!(
            keys,
            vec!["org_id".to_string(), "tenant_id".to_string()],
            "{table} must keep both isolation keys during rollout"
        );

        let divergent: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM \"{table}\" \
             WHERE tenant_id IS DISTINCT FROM org_id)"
        ))
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect expanded PostgreSQL {table} values: {error}"));
        assert!(!divergent, "{table} has divergent tenant/org keys");
    }
}

async fn assert_cloned_postgres_tenant_keys(pool: &sqlx::PgPool) {
    for table in POSTGRES_RENAMED_TABLES {
        let mut tenant_indexes: Vec<String> = sqlx::query_scalar(
            "SELECT substring(pg_get_indexdef(index_record.indexrelid) FROM ' ON .*') \
             FROM pg_index index_record \
             JOIN pg_class table_class ON table_class.oid = index_record.indrelid \
             JOIN pg_namespace namespace_record ON namespace_record.oid = table_class.relnamespace \
             JOIN pg_attribute tenant_column \
               ON tenant_column.attrelid = table_class.oid \
              AND tenant_column.attname = 'tenant_id' \
             WHERE namespace_record.nspname = current_schema() \
               AND table_class.relname = $1 \
               AND tenant_column.attnum = ANY(index_record.indkey) \
               AND index_record.indexprs IS NULL",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect {table} tenant indexes: {error}"));
        tenant_indexes = tenant_indexes
            .into_iter()
            .map(|definition| definition.replace("tenant_id", "org_id"))
            .collect();
        tenant_indexes.sort();

        let mut org_indexes: Vec<String> = sqlx::query_scalar(
            "SELECT substring(pg_get_indexdef(index_record.indexrelid) FROM ' ON .*') \
             FROM pg_index index_record \
             JOIN pg_class table_class ON table_class.oid = index_record.indrelid \
             JOIN pg_class index_class ON index_class.oid = index_record.indexrelid \
             JOIN pg_namespace namespace_record ON namespace_record.oid = table_class.relnamespace \
             JOIN pg_attribute org_column \
               ON org_column.attrelid = table_class.oid \
              AND org_column.attname = 'org_id' \
             WHERE namespace_record.nspname = current_schema() \
               AND table_class.relname = $1 \
               AND index_class.relname <> ALL($2) \
               AND org_column.attnum = ANY(index_record.indkey) \
               AND index_record.indexprs IS NULL",
        )
        .bind(table)
        .bind(POSTGRES_ADDITIVE_ORG_INDEXES)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect {table} org indexes: {error}"));
        // Current-serving schema-only preparation also installs product-owned
        // team-scope and durable-delivery indexes. They are independent
        // additive indexes, not clones of a released tenant-key index, so
        // exclude them from this exact tenant/org clone comparison.
        org_indexes.sort();
        assert_eq!(
            org_indexes, tenant_indexes,
            "{table} must clone every simple tenant-key index exactly once"
        );

        let mut tenant_foreign_keys: Vec<String> = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(constraint_record.oid) \
             FROM pg_constraint constraint_record \
             JOIN pg_class table_class ON table_class.oid = constraint_record.conrelid \
             JOIN pg_namespace namespace_record ON namespace_record.oid = table_class.relnamespace \
             JOIN pg_class parent_class ON parent_class.oid = constraint_record.confrelid \
             JOIN pg_attribute tenant_column \
               ON tenant_column.attrelid = table_class.oid \
              AND tenant_column.attname = 'tenant_id' \
             WHERE namespace_record.nspname = current_schema() \
               AND table_class.relname = $1 AND constraint_record.contype = 'f' \
               AND tenant_column.attnum = ANY(constraint_record.conkey) \
               AND parent_class.relname = 'tenants'",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect {table} tenant foreign keys: {error}"));
        tenant_foreign_keys = tenant_foreign_keys
            .into_iter()
            .map(|definition| {
                definition
                    .replace("tenant_id", "org_id")
                    .replace("REFERENCES tenants", "REFERENCES orgs")
                    .replace("REFERENCES public.tenants", "REFERENCES public.orgs")
            })
            .collect();
        tenant_foreign_keys.sort();

        let mut org_foreign_keys: Vec<String> = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(constraint_record.oid) \
             FROM pg_constraint constraint_record \
             JOIN pg_class table_class ON table_class.oid = constraint_record.conrelid \
             JOIN pg_namespace namespace_record ON namespace_record.oid = table_class.relnamespace \
             JOIN pg_class parent_class ON parent_class.oid = constraint_record.confrelid \
             JOIN pg_attribute org_column \
               ON org_column.attrelid = table_class.oid \
              AND org_column.attname = 'org_id' \
             WHERE namespace_record.nspname = current_schema() \
               AND table_class.relname = $1 AND constraint_record.contype = 'f' \
               AND org_column.attnum = ANY(constraint_record.conkey) \
               AND parent_class.relname = 'orgs'",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect {table} org foreign keys: {error}"));
        org_foreign_keys.sort();
        assert_eq!(
            org_foreign_keys, tenant_foreign_keys,
            "{table} must clone every tenant-root foreign key exactly once"
        );
    }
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
async fn postgres_additive_org_expansion_supports_mixed_serving_versions() {
    let mut log = TestLog::new("postgres-additive-org-expansion");
    let postgres = EphemeralPostgres::start(&mut log);
    let released_pool = PgPoolOptions::new()
        .max_connections(4)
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
    log.record("created pre-e7 PostgreSQL schema with authentic SQLx checksums and data");

    let before_tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() ORDER BY table_name",
    )
    .fetch_all(&released_pool)
    .await
    .expect("inventory released PostgreSQL tables");
    let before_columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() ORDER BY table_name, ordinal_position",
    )
    .fetch_all(&released_pool)
    .await
    .expect("inventory released PostgreSQL columns");

    let (first_expand, second_expand) = tokio::join!(
        expand_postgres_org_schema(&released_pool),
        expand_postgres_org_schema(&released_pool)
    );
    first_expand.expect("first schema-only expansion");
    second_expand.expect("concurrent schema-only expansion must serialize and repeat safely");
    expand_postgres_org_schema(&released_pool)
        .await
        .expect("repeated schema-only expansion must be idempotent");
    assert_cloned_postgres_tenant_keys(&released_pool).await;

    let rename_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(&released_pool)
            .await
            .expect("inspect unrecorded rename metadata");
    assert_eq!(
        rename_records, 0,
        "schema-only expansion must remain restartable by the pre-rename embedded manifest"
    );
    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&released_pool)
        .await
        .expect("the pre-rename embedded manifest must restart after expansion");

    for (version, checksum) in sqlx::query_as::<_, (i64, Vec<u8>)>(
        "SELECT version, checksum FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(&released_pool)
    .await
    .expect("read expanded immutable migration metadata")
    {
        assert_eq!(
            checksum.as_slice(),
            current_up_migration(&POSTGRES_MIGRATOR, version).checksum.as_ref(),
            "schema-only expansion changed immutable migration {version}"
        );
    }

    let after_tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() ORDER BY table_name",
    )
    .fetch_all(&released_pool)
    .await
    .expect("inventory expanded PostgreSQL tables");
    for table in &before_tables {
        assert!(
            after_tables.contains(table),
            "expansion dropped table {table}"
        );
    }
    let after_columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() ORDER BY table_name, ordinal_position",
    )
    .fetch_all(&released_pool)
    .await
    .expect("inventory expanded PostgreSQL columns");
    for column in &before_columns {
        assert!(
            after_columns.contains(column),
            "expansion dropped column {column:?}"
        );
    }

    // Both root names are real writable tables. Their AFTER triggers mirror
    // inserts, updates, and deletes in both directions without recursive loops.
    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_C)
        .bind("Root C")
        .bind("root-c")
        .execute(&released_pool)
        .await
        .expect("legacy root insert");
    let org_c_name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = $1::uuid")
        .bind(ORG_C)
        .fetch_one(&released_pool)
        .await
        .expect("read legacy root insert through current root");
    assert_eq!(org_c_name, "Root C");
    sqlx::query("UPDATE orgs SET name = 'Root C current' WHERE id = $1::uuid")
        .bind(ORG_C)
        .execute(&released_pool)
        .await
        .expect("current root update");
    let tenant_c_name: String = sqlx::query_scalar("SELECT name FROM tenants WHERE id = $1::uuid")
        .bind(ORG_C)
        .fetch_one(&released_pool)
        .await
        .expect("read current root update through legacy root");
    assert_eq!(tenant_c_name, "Root C current");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_D)
        .bind("Root D")
        .bind("root-d")
        .execute(&released_pool)
        .await
        .expect("current root insert");
    let tenant_d: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tenants WHERE id = $1::uuid")
        .bind(ORG_D)
        .fetch_one(&released_pool)
        .await
        .expect("read current root insert through legacy root");
    assert_eq!(tenant_d, 1);
    sqlx::query("DELETE FROM tenants WHERE id = $1::uuid")
        .bind(ORG_D)
        .execute(&released_pool)
        .await
        .expect("legacy root delete");
    let org_d: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE id = $1::uuid")
        .bind(ORG_D)
        .fetch_one(&released_pool)
        .await
        .expect("read legacy root delete through current root");
    assert_eq!(org_d, 0);

    sqlx::query("CREATE TABLE nested_root_source (id UUID PRIMARY KEY)")
        .execute(&released_pool)
        .await
        .expect("create nested root-write source");
    sqlx::query(
        "CREATE FUNCTION nested_root_write_fn() RETURNS trigger LANGUAGE plpgsql \
         SET search_path = pg_catalog AS $nested$ BEGIN \
           INSERT INTO public.tenants (id, name, slug) \
           VALUES (NEW.id, 'Nested root', 'nested-root'); \
           RETURN NEW; \
         END $nested$",
    )
    .execute(&released_pool)
    .await
    .expect("create nested root-write function");
    sqlx::query(
        "CREATE TRIGGER nested_root_write AFTER INSERT ON nested_root_source \
         FOR EACH ROW EXECUTE FUNCTION nested_root_write_fn()",
    )
    .execute(&released_pool)
    .await
    .expect("create nested root-write trigger");
    sqlx::query("INSERT INTO nested_root_source (id) VALUES ($1::uuid)")
        .bind(ORG_D)
        .execute(&released_pool)
        .await
        .expect("perform nested legacy root write");
    let nested_org: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = $1::uuid")
        .bind(ORG_D)
        .fetch_one(&released_pool)
        .await
        .expect("nested legacy root write must mirror to orgs");
    assert_eq!(nested_org, "Nested root");
    sqlx::query("DROP TABLE nested_root_source CASCADE")
        .execute(&released_pool)
        .await
        .expect("drop nested root-write source");
    sqlx::query("DROP FUNCTION nested_root_write_fn()")
        .execute(&released_pool)
        .await
        .expect("drop nested root-write function");

    // A single-key write from either serving generation is completed by the
    // compatibility trigger. Explicitly divergent dual-key writes fail before
    // constraints and leave the prior row untouched.
    sqlx::query("INSERT INTO tasks (id, prompt, tenant_id) VALUES ('old-task', 'old', $1::uuid)")
        .bind(ORG_A)
        .execute(&released_pool)
        .await
        .expect("legacy child insert");
    let old_task_org: String =
        sqlx::query_scalar("SELECT org_id::text FROM tasks WHERE id = 'old-task'")
            .fetch_one(&released_pool)
            .await
            .expect("read legacy child insert through current key");
    assert_eq!(old_task_org, ORG_A);
    sqlx::query("INSERT INTO tasks (id, prompt, org_id) VALUES ('new-task', 'new', $1::uuid)")
        .bind(ORG_B)
        .execute(&released_pool)
        .await
        .expect("current child insert");
    let new_task_tenant: String =
        sqlx::query_scalar("SELECT tenant_id::text FROM tasks WHERE id = 'new-task'")
            .fetch_one(&released_pool)
            .await
            .expect("read current child insert through legacy key");
    assert_eq!(new_task_tenant, ORG_B);
    sqlx::query("UPDATE tasks SET org_id = $1::uuid WHERE id = 'old-task'")
        .bind(ORG_B)
        .execute(&released_pool)
        .await
        .expect("current child update");
    sqlx::query("UPDATE tasks SET tenant_id = $1::uuid WHERE id = 'new-task'")
        .bind(ORG_A)
        .execute(&released_pool)
        .await
        .expect("legacy child update");
    let dual_tasks: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id, tenant_id::text, org_id::text FROM tasks \
         WHERE id IN ('old-task', 'new-task') ORDER BY id",
    )
    .fetch_all(&released_pool)
    .await
    .expect("read synchronized child updates");
    assert_eq!(
        dual_tasks,
        vec![
            ("new-task".to_string(), ORG_A.to_string(), ORG_A.to_string()),
            ("old-task".to_string(), ORG_B.to_string(), ORG_B.to_string()),
        ]
    );
    let mismatch_insert = sqlx::query(
        "INSERT INTO tasks (id, prompt, tenant_id, org_id) \
         VALUES ('bad-task', 'bad', $1::uuid, $2::uuid)",
    )
    .bind(ORG_A)
    .bind(ORG_B)
    .execute(&released_pool)
    .await;
    assert!(
        mismatch_insert.is_err(),
        "divergent child insert was accepted"
    );
    let bad_tasks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE id = 'bad-task'")
        .fetch_one(&released_pool)
        .await
        .expect("inspect rejected child insert");
    assert_eq!(bad_tasks, 0);
    for (id, tenant_id, org_id) in [
        (
            "bad-nil-tenant",
            "00000000-0000-0000-0000-000000000000",
            ORG_A,
        ),
        ("bad-nil-org", ORG_A, "00000000-0000-0000-0000-000000000000"),
    ] {
        let result = sqlx::query(
            "INSERT INTO tasks (id, prompt, tenant_id, org_id) \
             VALUES ($1, 'bad nil', $2::uuid, $3::uuid)",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(org_id)
        .execute(&released_pool)
        .await;
        assert!(
            result.is_err(),
            "explicit nil divergence was accepted for {id}"
        );
    }
    sqlx::query("INSERT INTO tasks (id, prompt) VALUES ('default-task', 'default')")
        .execute(&released_pool)
        .await
        .expect("omitting both keys must preserve the released nil default");
    let default_keys: (String, String) =
        sqlx::query_as("SELECT tenant_id::text, org_id::text FROM tasks WHERE id = 'default-task'")
            .fetch_one(&released_pool)
            .await
            .expect("read compatibility nil default");
    assert_eq!(
        default_keys,
        (
            "00000000-0000-0000-0000-000000000000".to_string(),
            "00000000-0000-0000-0000-000000000000".to_string(),
        )
    );
    let mismatch_update = sqlx::query(
        "UPDATE tasks SET tenant_id = $1::uuid, org_id = $2::uuid WHERE id = 'old-task'",
    )
    .bind(ORG_C)
    .bind(ORG_A)
    .execute(&released_pool)
    .await;
    assert!(
        mismatch_update.is_err(),
        "divergent child update was accepted"
    );
    let old_task_after_rejection: (String, String) =
        sqlx::query_as("SELECT tenant_id::text, org_id::text FROM tasks WHERE id = 'old-task'")
            .fetch_one(&released_pool)
            .await
            .expect("inspect rejected child update");
    assert_eq!(
        old_task_after_rejection,
        (ORG_B.to_string(), ORG_B.to_string())
    );

    sqlx::query(
        "INSERT INTO executor_gateways (cell_id, executor_id) VALUES ('cell', 'nullable-gw')",
    )
    .execute(&released_pool)
    .await
    .expect("insert unscoped gateway");
    let nullable_gateway: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT tenant_id, org_id FROM executor_gateways WHERE executor_id = 'nullable-gw'",
    )
    .fetch_one(&released_pool)
    .await
    .expect("read nullable dual gateway keys");
    assert_eq!(nullable_gateway, (None, None));
    sqlx::query("UPDATE executor_gateways SET org_id = $1 WHERE executor_id = 'nullable-gw'")
        .bind(ORG_A)
        .execute(&released_pool)
        .await
        .expect("current gateway update");
    sqlx::query("UPDATE executor_gateways SET tenant_id = $1 WHERE executor_id = 'nullable-gw'")
        .bind(ORG_B)
        .execute(&released_pool)
        .await
        .expect("legacy gateway update");
    let gateway_keys: (String, String) = sqlx::query_as(
        "SELECT tenant_id, org_id FROM executor_gateways WHERE executor_id = 'nullable-gw'",
    )
    .fetch_one(&released_pool)
    .await
    .expect("read synchronized gateway keys");
    assert_eq!(gateway_keys, (ORG_B.to_string(), ORG_B.to_string()));

    released_pool.close().await;
    log.record(
        "schema-only expansion preserved metadata and old restart while dual reads/writes stayed synchronized",
    );

    let upgraded = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect("current PostgreSQL open path must upgrade released database");
    assert_expanded_postgres_schema(upgraded.pool()).await;

    let rename_record: (String, bool, Vec<u8>) = sqlx::query_as(
        "SELECT description, success, checksum FROM _sqlx_migrations WHERE version = $1",
    )
    .bind(RENAME_VERSION)
    .fetch_one(upgraded.pool())
    .await
    .expect("full migration path records the satisfied rename");
    let rename = current_up_migration(&POSTGRES_MIGRATOR, RENAME_VERSION);
    assert_eq!(rename_record.0, rename.description);
    assert!(rename_record.1);
    assert_eq!(rename_record.2.as_slice(), rename.checksum.as_ref());
    let latest_applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(upgraded.pool())
        .await
        .expect("read latest applied PostgreSQL migration");
    let latest_expected = POSTGRES_MIGRATOR
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .map(|migration| migration.version)
        .max()
        .expect("current PostgreSQL migration manifest is non-empty");
    assert_eq!(latest_applied, latest_expected);

    let org_foreign_keys: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_constraint constraint_record \
         JOIN pg_class parent ON parent.oid = constraint_record.confrelid \
         JOIN pg_attribute child_key \
           ON child_key.attrelid = constraint_record.conrelid \
          AND child_key.attname = 'org_id' \
          AND child_key.attnum = ANY(constraint_record.conkey) \
         WHERE constraint_record.contype = 'f' AND parent.relname = 'orgs'",
    )
    .fetch_one(upgraded.pool())
    .await
    .expect("inspect expanded org foreign keys");
    assert!(
        org_foreign_keys > 0,
        "expanded schema has no org foreign keys"
    );

    let view_sql: String =
        sqlx::query_scalar("SELECT pg_get_viewdef('migration_session_scope'::regclass, true)")
            .fetch_one(upgraded.pool())
            .await
            .expect("read preserved PostgreSQL view");
    assert!(
        view_sql.contains("tenant_id"),
        "the schema-only expansion unexpectedly rewrote a legacy dependent view: {view_sql}"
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
    fresh.close().await;
    log.record(
        "fresh PostgreSQL stayed strict org-only while the upgraded legacy schema stayed dual",
    );

    upgraded.close().await;
    let reopened = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect("recorded dual PostgreSQL schema must reopen idempotently");
    assert_expanded_postgres_schema(reopened.pool()).await;
    reopened.close().await;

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
async fn postgres_additive_org_expansion_preserves_platform_first_without_product_metadata() {
    let mut log = TestLog::new("postgres-additive-org-expansion-platform-first");
    let postgres = EphemeralPostgres::start(&mut log);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.rollback_url)
        .await
        .expect("connect to mandatory platform-first PostgreSQL fixture");

    sqlx::query("CREATE TABLE tenants (id UUID PRIMARY KEY, name TEXT NOT NULL)")
        .execute(&pool)
        .await
        .expect("create platform-first isolation root");
    expand_postgres_org_schema(&pool)
        .await
        .expect("platform-first root without product columns must remain non-mutating");
    let platform_roots: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name IN ('tenants', 'orgs') \
         ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect platform-first roots");
    assert_eq!(platform_roots, vec!["tenants".to_string()]);

    pool.execute("DROP SCHEMA public CASCADE")
        .await
        .expect("drop platform-first fixture");
    pool.execute("CREATE SCHEMA public")
        .await
        .expect("recreate platform-first fixture schema");
    sqlx::query("CREATE TABLE tasks (tenant_id UUID)")
        .execute(&pool)
        .await
        .expect("create unauthenticated product-column fixture");
    let error = expand_postgres_org_schema(&pool)
        .await
        .expect_err("product compatibility column without metadata must reject");
    assert!(
        error.to_string().contains("without SQLx migration metadata"),
        "unexpected no-metadata rejection: {error}"
    );
    let tasks_columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'tasks' \
         ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect unauthenticated product-column rejection");
    assert_eq!(tasks_columns, vec!["tenant_id".to_string()]);
    pool.close().await;
    log.record(
        "platform-first root remained unchanged and unauthenticated product columns failed closed",
    );
}

#[tokio::test]
async fn postgres_additive_org_expansion_rejects_hostile_states_without_partial_mutation() {
    let mut log = TestLog::new("postgres-additive-org-expansion-hostile-states");
    let postgres = EphemeralPostgres::start(&mut log);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&postgres.rollback_url)
        .await
        .expect("connect to mandatory hostile-state PostgreSQL fixture");

    reset_to_released_postgres_schema(&pool).await;
    let authentic_checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = $1")
            .bind(PRE_RENAME_MAX_VERSION)
            .fetch_one(&pool)
            .await
            .expect("read authentic final legacy checksum");
    sqlx::query("UPDATE _sqlx_migrations SET checksum = decode('00', 'hex') WHERE version = $1")
        .bind(PRE_RENAME_MAX_VERSION)
        .execute(&pool)
        .await
        .expect("corrupt legacy checksum fixture");
    let checksum_error = expand_postgres_org_schema(&pool)
        .await
        .expect_err("hostile legacy checksum must reject expansion");
    assert!(
        checksum_error.to_string().contains("immutable manifest"),
        "unexpected checksum rejection: {checksum_error}"
    );
    let checksum_after: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = $1")
            .bind(PRE_RENAME_MAX_VERSION)
            .fetch_one(&pool)
            .await
            .expect("read rejected hostile checksum");
    assert_eq!(checksum_after, vec![0]);
    assert_ne!(checksum_after, authentic_checksum);
    let roots_after_checksum: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name IN ('tenants', 'orgs') \
         ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect checksum rejection roots");
    assert_eq!(roots_after_checksum, vec!["tenants".to_string()]);

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query("ALTER TABLE tenants ADD COLUMN hostile_root_shape TEXT")
        .execute(&pool)
        .await
        .expect("alter legacy root shape fixture");
    assert_legacy_catalog_rejected_without_mutation(&pool, "altered root shape").await;
    let hostile_root_column: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'tenants' \
           AND column_name = 'hostile_root_shape'",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect rejected root shape");
    assert_eq!(hostile_root_column, 1);

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query("ALTER TABLE vault_objects ALTER COLUMN tenant_id TYPE VARCHAR(200)")
        .execute(&pool)
        .await
        .expect("alter legacy tenant-key type fixture");
    assert_legacy_catalog_rejected_without_mutation(&pool, "altered tenant-key type").await;

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query("ALTER TABLE tasks ALTER COLUMN tenant_id SET DEFAULT gen_random_uuid()")
        .execute(&pool)
        .await
        .expect("alter legacy tenant-key default fixture");
    assert_legacy_catalog_rejected_without_mutation(&pool, "altered tenant-key default").await;

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query("DROP INDEX idx_tasks_tenant_status")
        .execute(&pool)
        .await
        .expect("drop legacy tenant-key index fixture");
    assert_legacy_catalog_rejected_without_mutation(&pool, "missing tenant-key index").await;

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query(
        "ALTER TABLE tasks DROP CONSTRAINT tasks_tenant_id_fkey, \
         ADD CONSTRAINT tasks_tenant_id_fkey FOREIGN KEY (tenant_id) \
         REFERENCES tenants(id) ON DELETE CASCADE",
    )
    .execute(&pool)
    .await
    .expect("alter legacy tenant-key foreign key fixture");
    assert_legacy_catalog_rejected_without_mutation(&pool, "altered tenant-key foreign key").await;

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query("ALTER TABLE tasks ADD COLUMN org_id UUID")
        .execute(&pool)
        .await
        .expect("create partial-column fixture");
    let columns_before_partial: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'tasks' \
         ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .expect("inventory partial-column fixture");
    let partial_column_error = expand_postgres_org_schema(&pool)
        .await
        .expect_err("partial dual-key schema must reject expansion");
    assert!(
        partial_column_error.to_string().contains("unexpected tenant/org columns"),
        "unexpected partial-column rejection: {partial_column_error}"
    );
    let columns_after_partial: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'tasks' \
         ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect rejected partial-column fixture");
    assert_eq!(columns_after_partial, columns_before_partial);
    let orgs_after_partial_column: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name = 'orgs'",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect partial-column rejection root");
    assert_eq!(orgs_after_partial_column, 0);

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query("CREATE TABLE orgs (LIKE tenants INCLUDING ALL)")
        .execute(&pool)
        .await
        .expect("create partial-root fixture");
    let partial_root_error = expand_postgres_org_schema(&pool)
        .await
        .expect_err("partial compatibility root must reject expansion");
    assert!(
        partial_root_error.to_string().contains("unexpected tenant/org columns"),
        "unexpected partial-root rejection: {partial_root_error}"
    );
    let roots_after_partial_root: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name IN ('tenants', 'orgs') \
         ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect partial-root rejection");
    assert_eq!(
        roots_after_partial_root,
        vec!["orgs".to_string(), "tenants".to_string()]
    );
    let child_org_columns: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = ANY($1::text[]) \
           AND column_name = 'org_id'",
    )
    .bind(POSTGRES_RENAMED_TABLES)
    .fetch_one(&pool)
    .await
    .expect("inspect partial-root child columns");
    assert_eq!(child_org_columns, 0);

    reset_to_released_postgres_schema(&pool).await;
    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1::uuid, 'Divergent', 'divergent')")
        .bind(ORG_A)
        .execute(&pool)
        .await
        .expect("seed divergent-root fixture");
    expand_postgres_org_schema(&pool)
        .await
        .expect("expand divergent-root fixture before corruption");
    sqlx::query("ALTER TABLE orgs DISABLE TRIGGER ah_org_sync_to_tenants")
        .execute(&pool)
        .await
        .expect("disable one root synchronization direction");
    sqlx::query("UPDATE orgs SET name = 'Hostile divergence' WHERE id = $1::uuid")
        .bind(ORG_A)
        .execute(&pool)
        .await
        .expect("create divergent root data");
    let divergent_error = expand_postgres_org_schema(&pool)
        .await
        .expect_err("divergent compatibility roots must reject expansion");
    assert!(
        divergent_error.to_string().contains("contain different rows"),
        "unexpected divergent-root rejection: {divergent_error}"
    );
    let divergent_names: (String, String) = sqlx::query_as(
        "SELECT tenants.name, orgs.name FROM tenants JOIN orgs USING (id) WHERE id = $1::uuid",
    )
    .bind(ORG_A)
    .fetch_one(&pool)
    .await
    .expect("inspect rejected divergent roots");
    assert_eq!(
        divergent_names,
        ("Divergent".to_string(), "Hostile divergence".to_string())
    );
    let rename_after_rejections: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(&pool)
            .await
            .expect("inspect rename metadata after hostile rejections");
    assert_eq!(rename_after_rejections, 0);

    reset_and_expand_postgres_schema(&pool).await;
    sqlx::query(
        "CREATE OR REPLACE FUNCTION ah_org_dual_key_fn() RETURNS trigger \
         LANGUAGE plpgsql SET search_path = pg_catalog AS $hostile$ \
         BEGIN RETURN NEW; END $hostile$",
    )
    .execute(&pool)
    .await
    .expect("replace compatibility function body fixture");
    assert_expanded_catalog_rejected_without_repair(&pool, "altered function body").await;

    reset_and_expand_postgres_schema(&pool).await;
    sqlx::query(
        "DO $role$ BEGIN \
           IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_ot8_hostile_owner') THEN \
             CREATE ROLE ah_ot8_hostile_owner; \
           END IF; \
         END $role$",
    )
    .execute(&pool)
    .await
    .expect("create hostile compatibility function owner fixture");
    sqlx::query("ALTER FUNCTION ah_org_dual_key_fn() OWNER TO ah_ot8_hostile_owner")
        .execute(&pool)
        .await
        .expect("alter compatibility function owner fixture");
    assert_expanded_catalog_rejected_without_repair(&pool, "altered function owner").await;

    reset_and_expand_postgres_schema(&pool).await;
    sqlx::query("GRANT EXECUTE ON FUNCTION ah_org_dual_key_fn() TO PUBLIC")
        .execute(&pool)
        .await
        .expect("grant hostile compatibility function ACL fixture");
    assert_expanded_catalog_rejected_without_repair(&pool, "public function execute ACL").await;

    reset_and_expand_postgres_schema(&pool).await;
    let task_trigger: String = sqlx::query_scalar(
        "SELECT t.tgname::text FROM pg_trigger t \
         JOIN pg_class c ON c.oid = t.tgrelid \
         WHERE c.relname = 'tasks' AND t.tgname LIKE 'ah_org_dual_%'",
    )
    .fetch_one(&pool)
    .await
    .expect("find task compatibility trigger");
    sqlx::query(&format!(
        "ALTER TABLE tasks DISABLE TRIGGER \"{task_trigger}\""
    ))
    .execute(&pool)
    .await
    .expect("disable compatibility trigger fixture");
    assert_expanded_catalog_rejected_without_repair(&pool, "disabled compatibility trigger").await;

    reset_and_expand_postgres_schema(&pool).await;
    let task_check: String = sqlx::query_scalar(
        "SELECT conname::text FROM pg_constraint k \
         JOIN pg_class c ON c.oid = k.conrelid \
         WHERE c.relname = 'tasks' AND k.conname LIKE 'ah_org_equal_%'",
    )
    .fetch_one(&pool)
    .await
    .expect("find task compatibility check");
    sqlx::query(&format!(
        "ALTER TABLE tasks DROP CONSTRAINT \"{task_check}\", \
         ADD CONSTRAINT \"{task_check}\" CHECK (TRUE)"
    ))
    .execute(&pool)
    .await
    .expect("alter compatibility check definition fixture");
    assert_expanded_catalog_rejected_without_repair(&pool, "altered compatibility check").await;

    reset_and_expand_postgres_schema(&pool).await;
    let task_index: String = sqlx::query_scalar(
        "SELECT index_class.relname::text FROM pg_index i \
         JOIN pg_class table_class ON table_class.oid = i.indrelid \
         JOIN pg_class index_class ON index_class.oid = i.indexrelid \
         WHERE table_class.relname = 'tasks' \
           AND index_class.relname LIKE 'ah_org_idx_%' \
           AND pg_get_indexdef(i.indexrelid) LIKE '%org_id, status%'",
    )
    .fetch_one(&pool)
    .await
    .expect("find cloned task compatibility index");
    sqlx::query(&format!("DROP INDEX \"{task_index}\""))
        .execute(&pool)
        .await
        .expect("drop compatibility index definition fixture");
    sqlx::query(&format!("CREATE INDEX \"{task_index}\" ON tasks(org_id)"))
        .execute(&pool)
        .await
        .expect("replace compatibility index definition fixture");
    assert_expanded_catalog_rejected_without_repair(&pool, "altered compatibility index").await;

    reset_and_expand_postgres_schema(&pool).await;
    let task_foreign_key: String = sqlx::query_scalar(
        "SELECT k.conname::text FROM pg_constraint k \
         JOIN pg_class c ON c.oid = k.conrelid \
         JOIN pg_class parent ON parent.oid = k.confrelid \
         WHERE c.relname = 'tasks' AND parent.relname = 'orgs' \
           AND k.conname LIKE 'ah_org_fk_%'",
    )
    .fetch_one(&pool)
    .await
    .expect("find cloned task compatibility foreign key");
    sqlx::query(&format!(
        "ALTER TABLE tasks DROP CONSTRAINT \"{task_foreign_key}\", \
         ADD CONSTRAINT \"{task_foreign_key}\" FOREIGN KEY (org_id) \
         REFERENCES orgs(id) ON DELETE CASCADE"
    ))
    .execute(&pool)
    .await
    .expect("alter compatibility foreign key definition fixture");
    assert_expanded_catalog_rejected_without_repair(&pool, "altered compatibility foreign key")
        .await;

    pool.close().await;
    log.record("metadata, root/column/default/index/FK, partial/divergent, and compatibility function/owner/ACL/trigger/check/index/FK hostile states all failed closed without repair");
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

fn test_session_record(id: &str, branch_id: &str) -> SessionRecord {
    SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: Some("implementer".to_string()),
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "running".to_string(),
        log_path: None,
        workspace_path: None,
        started_at: "2026-09-14T00:00:00Z".to_string(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        parent_session_ids: Some("[]".to_string()),
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: Some(branch_id.to_string()),
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
    }
}

async fn seed_current_org(database: &Database, org_id: &str, postgres: bool) {
    let query = if postgres {
        "INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)"
    } else {
        "INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)"
    };
    sqlx::query(query)
        .bind(org_id)
        .bind("AgentHarborFS migration org")
        .bind(format!("agentharborfs-migration-{}", &org_id[..8]))
        .execute(database.pool())
        .await
        .expect("seed current AgentHarborFS migration org");
}

async fn exercise_current_session_paths(
    database: &Database,
    org_id: &str,
    legacy_session_id: &str,
    session_prefix: &str,
) {
    let tenant = TenantContext::new(TenantId::new(org_id).expect("fixture org id must be a UUID"));
    let store = SessionStore::new(database.pool(), &tenant);

    let mut legacy = store
        .get(legacy_session_id)
        .await
        .expect("read upgraded legacy session")
        .expect("upgraded legacy session exists");
    assert_eq!(
        legacy.agentharborfs_branch_id.as_deref(),
        Some("legacy-branch"),
        "the forward rename lost the non-null branch id"
    );

    legacy.status = "completed".to_string();
    legacy.agentharborfs_branch_id = Some("updated-legacy-branch".to_string());
    store.update(&legacy).await.expect("update upgraded legacy session");
    let updated = store
        .get(legacy_session_id)
        .await
        .expect("read updated legacy session")
        .expect("updated legacy session exists");
    assert_eq!(updated.status, "completed");
    assert_eq!(
        updated.agentharborfs_branch_id.as_deref(),
        Some("updated-legacy-branch")
    );

    let inserted_id = format!("{session_prefix}-inserted");
    let inserted = test_session_record(&inserted_id, "inserted-branch");
    store.insert(&inserted).await.expect("insert current session");
    assert_eq!(
        store
            .get(&inserted_id)
            .await
            .expect("read inserted current session")
            .expect("inserted current session exists")
            .agentharborfs_branch_id
            .as_deref(),
        Some("inserted-branch")
    );

    let mut upserted = inserted;
    upserted.status = "stopped".to_string();
    upserted.agentharborfs_branch_id = Some("upserted-branch".to_string());
    store.insert(&upserted).await.expect("upsert current session");
    let upserted = store
        .get(&inserted_id)
        .await
        .expect("read upserted current session")
        .expect("upserted current session exists");
    assert_eq!(upserted.status, "stopped");
    assert_eq!(
        upserted.agentharborfs_branch_id.as_deref(),
        Some("upserted-branch")
    );
}

async fn assert_current_agentharborfs_sqlite_schema(pool: &AnyPool) {
    let columns = sqlite_columns(pool, "sessions").await;
    assert!(columns.iter().any(|column| column == "agentharborfs_branch_id"));
    assert!(!columns.iter().any(|column| column == "agentfs_branch_id"));

    let canonical_index: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name = 'idx_sessions_agentharborfs_branch_id'",
    )
    .fetch_one(pool)
    .await
    .expect("inspect canonical SQLite session branch index");
    let legacy_index: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name = 'idx_sessions_agentfs_branch_id'",
    )
    .fetch_one(pool)
    .await
    .expect("inspect legacy SQLite session branch index");
    assert_eq!((canonical_index, legacy_index), (1, 0));
}

async fn assert_current_agentharborfs_postgres_schema(pool: &AnyPool) {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'sessions' \
           AND column_name IN ('agentfs_branch_id', 'agentharborfs_branch_id') \
         ORDER BY column_name",
    )
    .fetch_all(pool)
    .await
    .expect("inspect PostgreSQL session branch columns");
    assert_eq!(columns, vec!["agentharborfs_branch_id".to_string()]);

    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes \
         WHERE schemaname = current_schema() \
           AND indexname IN ('idx_sessions_agentfs_branch_id', \
                             'idx_sessions_agentharborfs_branch_id') \
         ORDER BY indexname",
    )
    .fetch_all(pool)
    .await
    .expect("inspect PostgreSQL session branch indexes");
    assert_eq!(
        indexes,
        vec!["idx_sessions_agentharborfs_branch_id".to_string()]
    );
}

#[test]
fn test_pre_agentharborfs_rebrand_migrations_are_byte_immutable() {
    let mut log = TestLog::new("pre-agentharborfs-rebrand-migration-checksums");
    let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root");
    let manifest = include_str!("fixtures/pre_agentharborfs_rebrand_migration_checksums.sha384");
    assert_eq!(
        checksum_hex(&Sha384::digest(manifest.as_bytes())),
        PRE_AGENTHARBORFS_REBRAND_MIGRATION_MANIFEST_SHA384,
        "the immutable pre-AgentHarborFS migration manifest changed"
    );

    let mut checked = 0;
    let mut seen = HashSet::new();
    for line in manifest.lines().filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let (expected, relative_path) =
            line.split_once("  ").expect("migration manifest line must use two spaces");
        assert!(
            seen.insert(relative_path),
            "duplicate migration path: {relative_path}"
        );
        let path = repository_root.join(relative_path);
        let canonical_path = path
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonicalize {}: {error}", path.display()));
        assert!(
            canonical_path.starts_with(&repository_root),
            "migration path escapes the repository: {relative_path}"
        );
        let actual = checksum_hex(&Sha384::digest(
            std::fs::read(&canonical_path)
                .unwrap_or_else(|error| panic!("read {}: {error}", canonical_path.display())),
        ));
        log.record(format!("{actual}  {relative_path}"));
        assert_eq!(
            actual, expected,
            "already-issued migration changed: {relative_path}; add a forward migration instead"
        );
        checked += 1;
    }
    assert_eq!(
        checked, 12,
        "the immutable rebrand manifest must pin every touched up/down file"
    );
}

/// Every `.sql` file under `root`, repository-relative with `/` separators.
fn issued_migration_files_on_disk(repository_root: &Path, root: &str) -> BTreeSet<String> {
    fn walk(directory: &Path, relative: &str, out: &mut BTreeSet<String>) {
        let entries = std::fs::read_dir(directory)
            .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()));
        for entry in entries {
            let entry = entry
                .unwrap_or_else(|error| panic!("read entry of {}: {error}", directory.display()));
            let name = entry.file_name();
            let name = name.to_str().expect("migration file names are UTF-8");
            let relative = format!("{relative}/{name}");
            let file_type = entry.file_type().expect("migration entry type");
            if file_type.is_dir() {
                walk(&entry.path(), &relative, out);
            } else if name.ends_with(".sql") {
                out.insert(relative);
            }
        }
    }
    let mut files = BTreeSet::new();
    walk(&repository_root.join(root), root, &mut files);
    files
}

/// `(path, checksum)` pairs of a `<sha384>  <repository-relative path>` manifest.
fn path_manifest_entries(manifest: &str) -> Vec<(&str, &str)> {
    manifest
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (checksum, path) =
                line.split_once("  ").expect("path manifest line must use two spaces");
            (path, checksum)
        })
        .collect()
}

/// The complete immutability contract for issued migrations.
///
/// The two manifests above each pin the subset of files one incident touched,
/// which is precisely how commit 401c94800's comment rewrite of 48 issued files
/// went unnoticed for 33 of them and how b1c0098f74 could restore only the 15
/// the manifests happened to cover. This manifest pins every file under the
/// migration root, and the test closes the gap from both sides: every manifest
/// entry must match the tree byte for byte, and every `.sql` file in the tree
/// must have an entry, so a new migration is a forward-only append and any
/// other edit moves the manifest's pinned SHA-384. Where an entry is also in an
/// older manifest the two must agree, so this manifest can never quietly
/// re-bless bytes the release contracts reject.
#[test]
fn issued_migrations_are_byte_immutable_and_completely_pinned() {
    let mut log = TestLog::new("issued-migration-checksums");
    let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root");
    let manifest = include_str!("fixtures/issued_migration_checksums.sha384");
    assert_eq!(
        checksum_hex(&Sha384::digest(manifest.as_bytes())),
        ISSUED_MIGRATION_MANIFEST_SHA384,
        "fixtures/issued_migration_checksums.sha384 changed. A new migration is appended as one \
         line and this constant is updated to the manifest's new SHA-384; an already-issued \
         migration is never edited (SQLx validates its recorded checksum on every open), so any \
         other change must be an explicit, reviewed act"
    );

    let mut pinned: HashMap<&str, &str> = HashMap::new();
    let mut mismatched = Vec::new();
    let mut previous_path: Option<&str> = None;
    for (relative_path, expected) in path_manifest_entries(manifest) {
        assert!(
            pinned.insert(relative_path, expected).is_none(),
            "duplicate issued migration manifest entry: {relative_path}"
        );
        if let Some(previous) = previous_path {
            assert!(
                previous < relative_path,
                "issued migration manifest must be strictly path-sorted: {previous} before \
                 {relative_path}"
            );
        }
        previous_path = Some(relative_path);
        assert!(
            relative_path.starts_with(&format!("{ISSUED_MIGRATION_ROOT}/"))
                && relative_path.ends_with(".sql"),
            "issued migration manifest entry outside the migration root: {relative_path}"
        );
        let path = repository_root.join(relative_path);
        let canonical_path = path
            .canonicalize()
            .unwrap_or_else(|error| panic!("canonicalize {}: {error}", path.display()));
        assert!(
            canonical_path.starts_with(&repository_root),
            "issued migration path escapes repository root: {relative_path}"
        );
        let bytes = std::fs::read(&canonical_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", canonical_path.display()));
        let actual = checksum_hex(&Sha384::digest(&bytes));
        let status = if actual == expected { "ok" } else { "MISMATCH" };
        log.record(format!("{status} {actual}  {relative_path}"));
        if actual != expected {
            mismatched.push(relative_path);
        }
    }
    assert!(
        mismatched.is_empty(),
        "already-issued migration(s) changed on disk: {mismatched:?}. Restore the issued bytes \
         and ship the change as a forward migration; if databases already applied the changed \
         bytes, add a migration-compatibility/ rewrite manifest for them"
    );

    let on_disk = issued_migration_files_on_disk(&repository_root, ISSUED_MIGRATION_ROOT);
    let unpinned: Vec<&String> =
        on_disk.iter().filter(|path| !pinned.contains_key(path.as_str())).collect();
    assert!(
        unpinned.is_empty(),
        "migration file(s) without an issued migration manifest entry: {unpinned:?}. Append \
         `<sha384>  <path>` for each to fixtures/issued_migration_checksums.sha384 (keeping it \
         path-sorted) and update ISSUED_MIGRATION_MANIFEST_SHA384"
    );
    assert_eq!(
        on_disk.len(),
        pinned.len(),
        "issued migration manifest and migration root disagree on the file set"
    );

    let mut cross_checked = 0;
    for (name, older) in [
        (
            "pre_e7_migration_checksums.sha384",
            include_str!("fixtures/pre_e7_migration_checksums.sha384"),
        ),
        (
            "pre_agentharborfs_rebrand_migration_checksums.sha384",
            include_str!("fixtures/pre_agentharborfs_rebrand_migration_checksums.sha384"),
        ),
    ] {
        for (relative_path, expected) in path_manifest_entries(older) {
            let Some(complete) = pinned.get(relative_path) else {
                assert!(
                    !relative_path.starts_with(ISSUED_MIGRATION_ROOT),
                    "{name} pins {relative_path}, which the complete manifest lacks"
                );
                continue;
            };
            assert_eq!(
                *complete, expected,
                "issued migration manifest disagrees with {name} on {relative_path}; the older \
                 manifest is the release contract and wins"
            );
            cross_checked += 1;
        }
    }
    log.record(format!(
        "{} issued migration files matched the complete manifest; {cross_checked} entries also \
         agree with the older release-contract manifests",
        pinned.len()
    ));
}

/// The 401c94800 rewrite manifests are the population-(B) half of the fix: they
/// name the checksum a database recorded when it applied the rewritten bytes of
/// each touched migration. Three things must hold for them to be correct data:
/// the compiled-in copies are the pinned ones, every entry resolves to an up
/// migration that exists for that backend, and no entry equals the checksum of
/// the file now in the tree -- an equal entry means the file is *still* the
/// rewritten one, which is the incomplete-restore defect b1c0098f74 shipped.
#[test]
fn rewritten_401c94800_manifests_map_every_touched_migration_forward() {
    let mut log = TestLog::new("rewritten-401c94800-manifests");
    let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root");
    let mut touched = 0;
    for (backend, manifest, manifest_sha384, expected_count, migrator, directory) in [
        (
            "sqlite",
            REWRITTEN_401C94800_SQLITE_MANIFEST,
            REWRITTEN_401C94800_SQLITE_MANIFEST_SHA384,
            REWRITTEN_401C94800_SQLITE_MIGRATION_COUNT,
            &SQLITE_MIGRATOR,
            ISSUED_MIGRATION_ROOT.to_string(),
        ),
        (
            "postgres",
            REWRITTEN_401C94800_POSTGRES_MANIFEST,
            REWRITTEN_401C94800_POSTGRES_MANIFEST_SHA384,
            REWRITTEN_401C94800_POSTGRES_MIGRATION_COUNT,
            &POSTGRES_MIGRATOR,
            format!("{ISSUED_MIGRATION_ROOT}/postgres"),
        ),
    ] {
        let entries = compatibility_checksums(manifest, manifest_sha384, expected_count);
        let filenames: Vec<&str> = manifest
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| line.split_once("  ").expect("manifest format").1)
            .collect();
        let mut still_rewritten = Vec::new();
        for ((version, rewritten), filename) in entries.iter().zip(filenames) {
            let current = current_up_migration(migrator, *version);
            assert_eq!(
                filename,
                format!("{version}_{}.up.sql", current.description.replace(' ', "_")),
                "{backend} 401c94800 manifest entry does not name migration {version}"
            );
            let on_disk = std::fs::read(repository_root.join(&directory).join(filename))
                .unwrap_or_else(|error| panic!("read {directory}/{filename}: {error}"));
            assert_eq!(
                Sha384::digest(&on_disk).as_slice(),
                current.checksum.as_ref(),
                "the compiled-in {backend} migrator does not carry the on-disk bytes of {filename}"
            );
            let rewritten_hex = checksum_hex(rewritten);
            let current_hex = checksum_hex(current.checksum.as_ref());
            log.record(format!(
                "{backend} {filename}: rewritten {rewritten_hex} -> current {current_hex}"
            ));
            if rewritten.as_slice() == current.checksum.as_ref() {
                still_rewritten.push(filename);
            }
            touched += 1;
        }
        assert!(
            still_rewritten.is_empty(),
            "{backend} migration(s) still carry the 401c94800-rewritten bytes: {still_rewritten:?}; \
             restore the issued bytes (git show 401c94800^:<path>) instead of keeping a no-op \
             rewrite"
        );
    }
    assert_eq!(
        touched, 48,
        "401c94800 rewrote 48 up migrations across both backends"
    );

    for (label, fixture, expected, manifest, version) in [
        (
            "sqlite 20260608000001",
            REWRITTEN_401C94800_EXECUTOR_FEATURES_SQLITE,
            REWRITTEN_401C94800_EXECUTOR_FEATURES_SQLITE_SHA384,
            REWRITTEN_401C94800_SQLITE_MANIFEST,
            EXECUTOR_FEATURES_VERSION,
        ),
        (
            "postgres 20260709000001",
            REWRITTEN_401C94800_RESOURCE_INTENTS_POSTGRES,
            REWRITTEN_401C94800_RESOURCE_INTENTS_POSTGRES_SHA384,
            REWRITTEN_401C94800_POSTGRES_MANIFEST,
            RESOURCE_INTENTS_VERSION,
        ),
    ] {
        let actual = checksum_hex(&Sha384::digest(fixture.as_bytes()));
        assert_eq!(
            actual, expected,
            "the {label} 401c94800 fixture changed; it records history"
        );
        assert!(
            manifest.contains(&format!("{expected}  {version}_")),
            "the {label} fixture checksum is not the manifest entry for {version}"
        );
        assert!(
            fixture.contains("specs/") && !fixture.contains("specs/Public/"),
            "the {label} fixture must carry the rewritten `specs/` comment path"
        );
    }
    log.record("all 48 rewritten checksums map to a different current checksum");
}

#[tokio::test]
async fn test_pre_agentfs_sqlite_upgrade_preserves_branch_and_current_session_paths() {
    let mut log = TestLog::new("pre-agentfs-sqlite-branch-upgrade");
    let temp = tempfile::tempdir().expect("create pre-AgentFS SQLite tempdir");
    let path = temp.path().join("pre-agentfs.sqlite");
    let url = format!("sqlite:{}", path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse pre-AgentFS SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open pre-AgentFS SQLite fixture");
    migrator_through(&SQLITE_MIGRATOR, PRE_AGENTHARBORFS_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply real pre-rebrand SQLite migration history");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)")
        .bind(ORG_A)
        .bind("Pre-rebrand SQLite")
        .bind("pre-rebrand-sqlite")
        .execute(&pool)
        .await
        .expect("seed pre-rebrand SQLite org");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, agentfs_branch_id) \
         VALUES (?, ?, 'running', '2026-09-14T00:00:00Z', ?)",
    )
    .bind("sqlite-legacy-session")
    .bind(ORG_A)
    .bind("legacy-branch")
    .execute(&pool)
    .await
    .expect("seed non-null pre-rebrand SQLite session branch");
    let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('sessions')")
        .fetch_all(&pool)
        .await
        .expect("inspect pre-rebrand SQLite columns");
    assert!(columns.iter().any(|column| column == "agentfs_branch_id"));
    assert!(!columns.iter().any(|column| column == "agentharborfs_branch_id"));
    pool.close().await;
    log.record("built a real pre-rebrand SQLite history with a non-null legacy branch id");

    let first_open = Database::open(&url, &PoolConfig::default());
    let second_open = Database::open(&url, &PoolConfig::default());
    let (first, second) = tokio::join!(first_open, second_open);
    let first =
        first.expect("first current SQLite migrator must upgrade without a checksum mismatch");
    let second =
        second.expect("concurrent current SQLite migrator must observe the completed transaction");
    assert_current_agentharborfs_sqlite_schema(first.pool()).await;
    assert_current_agentharborfs_sqlite_schema(second.pool()).await;
    exercise_current_session_paths(&first, ORG_A, "sqlite-legacy-session", "sqlite-current").await;

    let applied: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ? AND success = 1",
    )
    .bind(AGENTHARBORFS_RENAME_VERSION)
    .fetch_one(first.pool())
    .await
    .expect("inspect SQLite AgentHarborFS rename metadata");
    assert_eq!(applied, 1);

    let fresh = Database::open_in_memory()
        .await
        .expect("fresh SQLite database must apply the complete current manifest");
    seed_current_org(&fresh, ORG_B, false).await;
    let fresh_record = test_session_record("sqlite-fresh-session", "fresh-branch");
    let fresh_store = SessionStore::new(
        fresh.pool(),
        &TenantContext::new(TenantId::new(ORG_B).expect("fixture org id must be a UUID")),
    );
    fresh_store
        .insert(&fresh_record)
        .await
        .expect("insert session into fresh SQLite database");
    assert_eq!(
        fresh_store
            .get(&fresh_record.id)
            .await
            .expect("read fresh SQLite session")
            .expect("fresh SQLite session exists")
            .agentharborfs_branch_id
            .as_deref(),
        Some("fresh-branch")
    );
    assert_current_agentharborfs_sqlite_schema(fresh.pool()).await;
    log.record("upgraded and fresh SQLite session paths retained canonical branch data");
}

#[tokio::test]
async fn test_pre_agentfs_postgres_upgrade_preserves_branch_and_current_session_paths() {
    let mut log = TestLog::new("pre-agentfs-postgres-branch-upgrade");
    let postgres = EphemeralPostgres::start(&mut log);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("connect to pre-AgentFS PostgreSQL fixture");
    migrator_through(&POSTGRES_MIGRATOR, PRE_AGENTHARBORFS_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply real pre-rebrand PostgreSQL migration history");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_A)
        .bind("Pre-rebrand PostgreSQL")
        .bind("pre-rebrand-postgres")
        .execute(&pool)
        .await
        .expect("seed pre-rebrand PostgreSQL org");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, agentfs_branch_id) \
         VALUES ($1, $2::uuid, 'running', '2026-09-14T00:00:00Z', $3)",
    )
    .bind("postgres-legacy-session")
    .bind(ORG_A)
    .bind("legacy-branch")
    .execute(&pool)
    .await
    .expect("seed non-null pre-rebrand PostgreSQL session branch");
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'sessions' \
           AND column_name IN ('agentfs_branch_id', 'agentharborfs_branch_id')",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect pre-rebrand PostgreSQL columns");
    assert_eq!(columns, vec!["agentfs_branch_id".to_string()]);
    pool.close().await;
    log.record("built a real pre-rebrand PostgreSQL history with a non-null legacy branch id");

    let upgraded = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect("current PostgreSQL migrator must upgrade without a checksum mismatch");
    assert_current_agentharborfs_postgres_schema(upgraded.pool()).await;
    exercise_current_session_paths(
        &upgraded,
        ORG_A,
        "postgres-legacy-session",
        "postgres-current",
    )
    .await;

    let applied: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1 AND success = TRUE",
    )
    .bind(AGENTHARBORFS_RENAME_VERSION)
    .fetch_one(upgraded.pool())
    .await
    .expect("inspect PostgreSQL AgentHarborFS rename metadata");
    assert_eq!(applied, 1);

    let idempotence_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("open PostgreSQL idempotence connection");
    let mut idempotence_connection = idempotence_pool
        .acquire()
        .await
        .expect("acquire PostgreSQL idempotence connection");
    idempotence_connection
        .execute(include_str!(
            "../migrations/postgres/20260914000001_rename_session_agentharborfs_branch.up.sql"
        ))
        .await
        .expect("canonical-only PostgreSQL migration rerun must be idempotent");
    drop(idempotence_connection);
    idempotence_pool.close().await;
    assert_current_agentharborfs_postgres_schema(upgraded.pool()).await;

    let fresh = Database::open_postgres(&postgres.fresh_url, &PostgresConfig::default())
        .await
        .expect("fresh PostgreSQL database must apply the complete current manifest");
    seed_current_org(&fresh, ORG_B, true).await;
    let fresh_record = test_session_record("postgres-fresh-session", "fresh-branch");
    let fresh_store = SessionStore::new(
        fresh.pool(),
        &TenantContext::new(TenantId::new(ORG_B).expect("fixture org id must be a UUID")),
    );
    fresh_store
        .insert(&fresh_record)
        .await
        .expect("insert session into fresh PostgreSQL database");
    assert_eq!(
        fresh_store
            .get(&fresh_record.id)
            .await
            .expect("read fresh PostgreSQL session")
            .expect("fresh PostgreSQL session exists")
            .agentharborfs_branch_id
            .as_deref(),
        Some("fresh-branch")
    );
    assert_current_agentharborfs_postgres_schema(fresh.pool()).await;

    let hostile = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.rollback_url)
        .await
        .expect("connect to ambiguous PostgreSQL fixture");
    migrator_through(&POSTGRES_MIGRATOR, PRE_AGENTHARBORFS_RENAME_MAX_VERSION)
        .run(&hostile)
        .await
        .expect("apply pre-rebrand PostgreSQL history to ambiguous fixture");
    sqlx::query("ALTER TABLE sessions ADD COLUMN agentharborfs_branch_id TEXT")
        .execute(&hostile)
        .await
        .expect("inject ambiguous canonical PostgreSQL column");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_C)
        .bind("Ambiguous PostgreSQL")
        .bind("ambiguous-postgres")
        .execute(&hostile)
        .await
        .expect("seed ambiguous PostgreSQL org");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, agentfs_branch_id, \
                               agentharborfs_branch_id) \
         VALUES ($1, $2::uuid, 'running', '2026-09-14T00:00:00Z', $3, $4)",
    )
    .bind("postgres-ambiguous-session")
    .bind(ORG_C)
    .bind("legacy-value")
    .bind("canonical-value")
    .execute(&hostile)
    .await
    .expect("seed conflicting PostgreSQL branch values");
    let mut hostile_connection =
        hostile.acquire().await.expect("acquire ambiguous PostgreSQL connection");
    let error = hostile_connection
        .execute(include_str!(
            "../migrations/postgres/20260914000001_rename_session_agentharborfs_branch.up.sql"
        ))
        .await
        .expect_err("ambiguous PostgreSQL branch columns must fail closed");
    assert!(
        error.to_string().contains("refusing an ambiguous migration"),
        "unexpected ambiguous PostgreSQL rejection: {error}"
    );
    drop(hostile_connection);
    let preserved: (String, String) = sqlx::query_as(
        "SELECT agentfs_branch_id, agentharborfs_branch_id FROM sessions WHERE id = $1",
    )
    .bind("postgres-ambiguous-session")
    .fetch_one(&hostile)
    .await
    .expect("inspect rejected ambiguous PostgreSQL session");
    assert_eq!(
        preserved,
        ("legacy-value".to_string(), "canonical-value".to_string()),
        "the failed migration changed ambiguous branch data"
    );
    log.record(
        "upgraded and fresh PostgreSQL session paths passed; idempotent rerun succeeded and ambiguous data failed closed",
    );
}

#[tokio::test]
async fn postgres_schema_only_agentharborfs_branch_supports_old_and_current_sessions() {
    let mut log = TestLog::new("postgres-schema-only-agentharborfs-branch");
    let postgres = EphemeralPostgres::start(&mut log);
    let old = PgPoolOptions::new()
        .max_connections(2)
        .connect(&postgres.url)
        .await
        .expect("connect real PostgreSQL branch compatibility fixture");
    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&old)
        .await
        .expect("install the authentic old SQLx migration manifest");
    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1::uuid, 'Old org', 'old-org')")
        .bind(ORG_A)
        .execute(&old)
        .await
        .expect("seed pre-rename tenant");
    sqlx::query(
        "INSERT INTO tasks (id, prompt, tenant_id) VALUES ('old-task', 'old prompt', $1::uuid)",
    )
    .bind(ORG_A)
    .execute(&old)
    .await
    .expect("seed old task for session");
    sqlx::query(
        "INSERT INTO sessions (id, task_id, status, started_at, tenant_id, agentfs_branch_id) \
         VALUES ('old-session', 'old-task', 'running', '2026-09-14T00:00:00Z', $1::uuid, 'old-branch')",
    )
    .bind(ORG_A)
    .execute(&old)
    .await
    .expect("seed non-null old branch identity");

    expand_postgres_org_schema(&old)
        .await
        .expect("schema-only compatibility must admit both session generations");
    let initial: (String, String) = sqlx::query_as(
        "SELECT agentfs_branch_id, agentharborfs_branch_id FROM sessions WHERE id = 'old-session'",
    )
    .fetch_one(&old)
    .await
    .expect("current server reads branch from old session");
    assert_eq!(initial, ("old-branch".into(), "old-branch".into()));
    sqlx::query("UPDATE sessions SET agentfs_branch_id = 'old-updated' WHERE id = 'old-session'")
        .execute(&old)
        .await
        .expect("old binary writes its branch column");
    let current_read: String =
        sqlx::query_scalar("SELECT agentharborfs_branch_id FROM sessions WHERE id = 'old-session'")
            .fetch_one(&old)
            .await
            .expect("current binary reads old branch update");
    assert_eq!(current_read, "old-updated");
    sqlx::query(
        "INSERT INTO tasks (id, prompt, org_id) VALUES ('current-task', 'current prompt', $1::uuid)",
    )
    .bind(ORG_A)
    .execute(&old)
    .await
    .expect("create a current-generation task while old binary can restart");
    sqlx::query(
        "INSERT INTO sessions (id, task_id, status, started_at, org_id, agentharborfs_branch_id) \
         VALUES ('current-session', 'current-task', 'running', '2026-09-14T00:00:01Z', \
                 $1::uuid, 'current-branch')",
    )
    .bind(ORG_A)
    .execute(&old)
    .await
    .expect("current session writer uses the canonical branch column");
    let old_read: String =
        sqlx::query_scalar("SELECT agentfs_branch_id FROM sessions WHERE id = 'current-session'")
            .fetch_one(&old)
            .await
            .expect("old binary reads current session branch");
    assert_eq!(old_read, "current-branch");
    sqlx::query(
        "UPDATE sessions SET agentharborfs_branch_id = 'current-updated' \
         WHERE id = 'current-session'",
    )
    .execute(&old)
    .await
    .expect("current binary updates its branch column");
    let old_after_update: String =
        sqlx::query_scalar("SELECT agentfs_branch_id FROM sessions WHERE id = 'current-session'")
            .fetch_one(&old)
            .await
            .expect("old binary reads current branch update");
    assert_eq!(old_after_update, "current-updated");
    install_default_drivers();
    let current_serving_pool = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("open current SessionStore without running full-current DDL");
    let current_context = TenantContext::new(TenantId::new(ORG_A).expect("fixture org UUID"));
    let prepared_sessions = SessionStore::new(&current_serving_pool, &current_context)
        .list()
        .await
        .expect("current session startup reads schema-only task/session rows");
    assert_eq!(prepared_sessions.len(), 2);
    assert!(prepared_sessions.iter().any(|session| {
        session.id == "old-session"
            && session.task_id.as_deref() == Some("old-task")
            && session.agentharborfs_branch_id.as_deref() == Some("old-updated")
    }));
    assert!(prepared_sessions.iter().any(|session| {
        session.id == "current-session"
            && session.task_id.as_deref() == Some("current-task")
            && session.agentharborfs_branch_id.as_deref() == Some("current-updated")
    }));
    let prepared_store = SessionStore::new(&current_serving_pool, &current_context);
    let mut written = test_session_record("store-written-session", "store-written-branch");
    written.task_id = Some("current-task".to_string());
    prepared_store
        .insert(&written)
        .await
        .expect("current product SessionStore writes into schema-only old-manifest state");
    let prepared_write: (String, String) = sqlx::query_as(
        "SELECT agentfs_branch_id, agentharborfs_branch_id FROM sessions \
         WHERE id = 'store-written-session'",
    )
    .fetch_one(&old)
    .await
    .expect("old binary sees the current product writer's branch identity");
    assert_eq!(
        prepared_write,
        ("store-written-branch".into(), "store-written-branch".into())
    );
    written.agentharborfs_branch_id = Some("store-updated-branch".to_string());
    prepared_store
        .update(&written)
        .await
        .expect("current product SessionStore updates schema-only branch identity");
    let prepared_update: (String, String) = sqlx::query_as(
        "SELECT agentfs_branch_id, agentharborfs_branch_id FROM sessions \
         WHERE id = 'store-written-session'",
    )
    .fetch_one(&old)
    .await
    .expect("old binary sees the current product writer's branch update");
    assert_eq!(
        prepared_update,
        ("store-updated-branch".into(), "store-updated-branch".into())
    );
    current_serving_pool.close().await;
    let conflicting = sqlx::query(
        "UPDATE sessions SET agentfs_branch_id = 'wrong-old', \
         agentharborfs_branch_id = 'wrong-current' WHERE id = 'current-session'",
    )
    .execute(&old)
    .await;
    assert!(
        conflicting.is_err(),
        "divergent branch identity must fail closed"
    );
    expand_postgres_org_schema(&old)
        .await
        .expect("schema-only rerun authenticates and preserves branch values");
    migrator_through(&POSTGRES_MIGRATOR, PRE_RENAME_MAX_VERSION)
        .run(&old)
        .await
        .expect("exact old SQLx manifest can restart after schema-only preparation");
    let new_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(AGENTHARBORFS_RENAME_VERSION)
            .fetch_one(&old)
            .await
            .expect("inspect branch rename migration metadata");
    assert_eq!(
        new_records, 0,
        "schema-only must not record a new SQLx version"
    );
    sqlx::query("ALTER TABLE sessions DISABLE TRIGGER ah_session_branch_compat")
        .execute(&old)
        .await
        .expect("inject hostile disabled synchronization trigger");
    assert!(
        expand_postgres_org_schema(&old).await.is_err(),
        "schema-only rerun must reject a disabled branch trigger"
    );
    let after_disabled: (String, String) = sqlx::query_as(
        "SELECT agentfs_branch_id, agentharborfs_branch_id FROM sessions \
         WHERE id = 'store-written-session'",
    )
    .fetch_one(&old)
    .await
    .expect("hostile-trigger rejection preserves branch data");
    assert_eq!(after_disabled, prepared_update);
    sqlx::query("ALTER TABLE sessions ENABLE TRIGGER ah_session_branch_compat")
        .execute(&old)
        .await
        .expect("restore exact trigger posture");
    sqlx::query("ALTER TABLE sessions DISABLE TRIGGER ah_session_branch_compat")
        .execute(&old)
        .await
        .expect("inject divergent stored branch identity");
    sqlx::query(
        "UPDATE sessions SET agentharborfs_branch_id = 'hostile-divergence' \
         WHERE id = 'store-written-session'",
    )
    .execute(&old)
    .await
    .expect("write divergent branch while trigger is disabled");
    sqlx::query("ALTER TABLE sessions ENABLE TRIGGER ah_session_branch_compat")
        .execute(&old)
        .await
        .expect("restore trigger without repairing divergent data");
    assert!(
        expand_postgres_org_schema(&old).await.is_err(),
        "schema-only rerun must reject divergent stored branch identities"
    );
    let divergent: (String, String) = sqlx::query_as(
        "SELECT agentfs_branch_id, agentharborfs_branch_id FROM sessions \
         WHERE id = 'store-written-session'",
    )
    .fetch_one(&old)
    .await
    .expect("failed expansion must not rewrite divergent branch ownership");
    assert_eq!(
        divergent,
        ("store-updated-branch".into(), "hostile-divergence".into())
    );
    assert!(
        migrate_postgres_to_current(&old).await.is_err(),
        "full-current preflight must reject divergent branches before mutation"
    );
    let after_full_current_refusal: (String, String) = sqlx::query_as(
        "SELECT agentfs_branch_id, agentharborfs_branch_id FROM sessions \
         WHERE id = 'store-written-session'",
    )
    .fetch_one(&old)
    .await
    .expect("failed full-current preflight preserves both branch columns");
    assert_eq!(after_full_current_refusal, divergent);
    let rename_after_refusal: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version IN ($1, $2)")
            .bind(RENAME_VERSION)
            .bind(AGENTHARBORFS_RENAME_VERSION)
            .fetch_one(&old)
            .await
            .expect("failed full-current preflight preserves migration metadata");
    assert_eq!(rename_after_refusal, 0);
    sqlx::query(
        "UPDATE sessions SET agentharborfs_branch_id = agentfs_branch_id \
         WHERE id = 'store-written-session'",
    )
    .execute(&old)
    .await
    .expect("restore exact branch identity through synchronized writer");
    expand_postgres_org_schema(&old)
        .await
        .expect("repaired schema-only state remains repeatable");
    old.close().await;

    let current = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect("full-current migration contracts authenticated branch projection");
    assert_current_agentharborfs_postgres_schema(current.pool()).await;
    let context = TenantContext::new(TenantId::new(ORG_A).expect("fixture org UUID"));
    let sessions = SessionStore::new(current.pool(), &context)
        .list()
        .await
        .expect("current session startup reads both migrated task sessions");
    assert_eq!(sessions.len(), 3);
    let branches: Vec<_> = sessions
        .iter()
        .map(|session| {
            (
                session.id.as_str(),
                session.agentharborfs_branch_id.as_deref(),
            )
        })
        .collect();
    assert!(branches.contains(&("old-session", Some("old-updated"))));
    assert!(branches.contains(&("current-session", Some("current-updated"))));
    assert!(branches.contains(&("store-written-session", Some("store-updated-branch"))));
    log.record("old/current task-session branch roundtrip, current SessionStore writes, hostile drift rejection, old restart, and full-current contraction passed");
}

/// Apply one migration's SQL and record it exactly as SQLx would.
///
/// SQLx refuses to run a migrator that does not contain every already-applied
/// version (`MigrateError::VersionMissing`), so a history that has to be built
/// around a *changed* migration file cannot be produced with `Migrator::run` —
/// the file's released bytes and its released checksum have to be recorded here
/// instead.
async fn apply_and_record_sqlite_migration(
    pool: &sqlx::SqlitePool,
    version: i64,
    description: &str,
    sql: &str,
    checksum: Vec<u8>,
) {
    let mut connection = pool
        .acquire()
        .await
        .unwrap_or_else(|error| panic!("acquire SQLite connection for {version}: {error}"));
    connection
        .execute(sql)
        .await
        .unwrap_or_else(|error| panic!("apply released SQLite migration {version}: {error}"));
    drop(connection);
    let recorded = sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (?, ?, 1, ?, 0)",
    )
    .bind(version)
    .bind(description)
    .bind(checksum)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("record released SQLite migration {version}: {error}"));
    assert_eq!(recorded.rows_affected(), 1);
}

/// PostgreSQL counterpart of [`apply_and_record_sqlite_migration`].
async fn apply_and_record_postgres_migration(
    pool: &sqlx::PgPool,
    version: i64,
    description: &str,
    sql: &str,
    checksum: Vec<u8>,
) {
    let mut connection = pool
        .acquire()
        .await
        .unwrap_or_else(|error| panic!("acquire PostgreSQL connection for {version}: {error}"));
    connection
        .execute(sql)
        .await
        .unwrap_or_else(|error| panic!("apply released PostgreSQL migration {version}: {error}"));
    drop(connection);
    let recorded = sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES ($1, $2, TRUE, $3, 0)",
    )
    .bind(version)
    .bind(description)
    .bind(checksum)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("record released PostgreSQL migration {version}: {error}"));
    assert_eq!(recorded.rows_affected(), 1);
}

/// Assert `version` is recorded successful and carries the checksum of the
/// migration file currently in the tree.
async fn assert_applied_with_current_checksum(
    pool: &AnyPool,
    migrator: &Migrator,
    version: i64,
    postgres: bool,
) {
    let query = if postgres {
        "SELECT description, CAST(CASE WHEN success THEN 1 ELSE 0 END AS BIGINT), checksum \
         FROM _sqlx_migrations WHERE version = $1"
    } else {
        "SELECT description, CAST(success AS INTEGER), checksum \
         FROM _sqlx_migrations WHERE version = ?"
    };
    let (description, success, checksum): (String, i64, Vec<u8>) = sqlx::query_as(query)
        .bind(version)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("read migration metadata for {version}: {error}"));
    let current = current_up_migration(migrator, version);
    assert_eq!(description, current.description);
    assert_eq!(success, 1, "migration {version} is not recorded successful");
    assert_eq!(
        checksum.as_slice(),
        current.checksum.as_ref(),
        "migration {version} does not carry the current file checksum"
    );
}

/// The conservative legacy projection for one session:
/// `(obligation_id, management_mode, desired_progress, branch_id, row_count)`.
async fn legacy_projection(
    pool: &AnyPool,
    session_id: &str,
    postgres: bool,
) -> (String, String, String, Option<String>, i64) {
    let (count_query, row_query) = if postgres {
        (
            "SELECT COUNT(*) FROM session_obligations WHERE session_id = $1",
            "SELECT obligation_id, management_mode, desired_progress, branch_id \
             FROM session_obligations WHERE session_id = $1",
        )
    } else {
        (
            "SELECT COUNT(*) FROM session_obligations WHERE session_id = ?",
            "SELECT obligation_id, management_mode, desired_progress, branch_id \
             FROM session_obligations WHERE session_id = ?",
        )
    };
    let count: i64 = sqlx::query_scalar(count_query)
        .bind(session_id)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("count obligations for {session_id}: {error}"));
    let (obligation_id, management_mode, desired_progress, branch_id): (
        String,
        String,
        String,
        Option<String>,
    ) = sqlx::query_as(row_query)
        .bind(session_id)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("read obligation for {session_id}: {error}"));
    (
        obligation_id,
        management_mode,
        desired_progress,
        branch_id,
        count,
    )
}

/// The released supervision-ledger bytes must stay pinned, and they must differ
/// from the file now in the tree — otherwise the checksum rewrite that keeps
/// in-order databases openable would be silently unnecessary or, worse, wrong.
#[test]
fn released_supervision_ledger_fixtures_pin_the_rewritten_checksums() {
    let mut log = TestLog::new("released-supervision-ledger-fixture-checksums");
    for (label, fixture, expected, migrator) in [
        (
            "sqlite",
            RELEASED_SUPERVISION_LEDGER_SQLITE,
            RELEASED_SUPERVISION_LEDGER_SQLITE_SHA384,
            &SQLITE_MIGRATOR,
        ),
        (
            "postgres",
            RELEASED_SUPERVISION_LEDGER_POSTGRES,
            RELEASED_SUPERVISION_LEDGER_POSTGRES_SHA384,
            &POSTGRES_MIGRATOR,
        ),
    ] {
        let actual = checksum_hex(&Sha384::digest(fixture.as_bytes()));
        log.record(format!("{actual}  released-{label}"));
        assert_eq!(
            actual, expected,
            "the released {label} supervision-ledger fixture changed; it records history"
        );
        let current = checksum_hex(
            current_up_migration(migrator, SUPERVISION_LEDGER_VERSION).checksum.as_ref(),
        );
        log.record(format!("{current}  current-{label}"));
        assert_ne!(
            actual, current,
            "the {label} supervision ledger no longer differs from its released bytes; \
             remove SESSION_SUPERVISION_LEDGER_REWRITE instead of keeping a no-op repair"
        );
        assert!(
            fixture.contains("agentfs_branch_id"),
            "the released {label} fixture must retain the pre-rebrand column it read"
        );
    }
    log.record("released supervision-ledger fixtures matched their pinned checksums");
}

/// Population (A): the history produced by every installation that upgraded
/// between 2026-09-14 and 2026-09-18. `20260914000001` renamed
/// `sessions.agentfs_branch_id`, and the back-dated `20260903000001` did not
/// exist yet, so it is still pending against a renamed schema. Before the fix
/// `Database::open` failed with `no such column: agentfs_branch_id`, which made
/// the local state database unopenable.
#[tokio::test]
async fn test_backdated_supervision_ledger_upgrades_renamed_sqlite_database() {
    let mut log = TestLog::new("backdated-supervision-ledger-renamed-sqlite");
    let temp = tempfile::tempdir().expect("create back-dated SQLite tempdir");
    let path = temp.path().join("renamed-without-ledger.sqlite");
    let url = format!("sqlite:{}", path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse back-dated SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open back-dated SQLite fixture");
    migrator_selecting(&SQLITE_MIGRATOR, |version| {
        version <= AGENTHARBORFS_RENAME_VERSION && version != SUPERVISION_LEDGER_VERSION
    })
    .run(&pool)
    .await
    .expect("apply the real released history that skipped the back-dated version");

    let branch_columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info('sessions') WHERE name LIKE '%branch_id'",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect back-dated SQLite session branch columns");
    assert_eq!(
        branch_columns,
        vec!["agentharborfs_branch_id".to_string()],
        "population (A) must already have the renamed branch column"
    );
    let pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ?")
            .bind(SUPERVISION_LEDGER_VERSION)
            .fetch_one(&pool)
            .await
            .expect("inspect back-dated SQLite ledger metadata");
    assert_eq!(
        pending, 0,
        "population (A) must not have applied the back-dated version"
    );
    let highest: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("inspect back-dated SQLite migration ceiling");
    assert_eq!(
        highest, AGENTHARBORFS_RENAME_VERSION,
        "population (A) must sit exactly at the rename"
    );

    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)")
        .bind(ORG_A)
        .bind("Back-dated SQLite")
        .bind("back-dated-sqlite")
        .execute(&pool)
        .await
        .expect("seed back-dated SQLite org");
    for (id, status, ended_at) in [
        ("sqlite-running-session", "running", None),
        (
            "sqlite-completed-session",
            "completed",
            Some("2026-09-16T01:00:00Z"),
        ),
    ] {
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at, ended_at, \
             agentharborfs_branch_id) VALUES (?, ?, ?, '2026-09-16T00:00:00Z', ?, ?)",
        )
        .bind(id)
        .bind(ORG_A)
        .bind(status)
        .bind(ended_at)
        .bind(format!("branch-{id}"))
        .execute(&pool)
        .await
        .unwrap_or_else(|error| panic!("seed back-dated SQLite session {id}: {error}"));
    }
    pool.close().await;
    log.record("built the released SQLite history that renamed the branch column and skipped 20260903000001");

    let upgraded = Database::open(&url, &PoolConfig::default())
        .await
        .expect("the back-dated supervision ledger must apply against a renamed SQLite schema");
    assert_current_agentharborfs_sqlite_schema(upgraded.pool()).await;
    assert_applied_with_current_checksum(
        upgraded.pool(),
        &SQLITE_MIGRATOR,
        SUPERVISION_LEDGER_VERSION,
        false,
    )
    .await;
    assert_applied_with_current_checksum(
        upgraded.pool(),
        &SQLITE_MIGRATOR,
        LEGACY_SESSION_BACKFILL_VERSION,
        false,
    )
    .await;

    let running = legacy_projection(upgraded.pool(), "sqlite-running-session", false).await;
    assert_eq!(
        running,
        (
            "legacy:sqlite-running-session".to_string(),
            "legacy_unmanaged".to_string(),
            "suspended".to_string(),
            Some("branch-sqlite-running-session".to_string()),
            1,
        )
    );
    let completed = legacy_projection(upgraded.pool(), "sqlite-completed-session", false).await;
    assert_eq!(
        completed,
        (
            "legacy:sqlite-completed-session".to_string(),
            "legacy_terminal".to_string(),
            "terminal".to_string(),
            Some("branch-sqlite-completed-session".to_string()),
            1,
        )
    );
    log.record("the relocated backfill classified both legacy SQLite sessions and preserved their branch identities");

    let reopened = Database::open(&url, &PoolConfig::default())
        .await
        .expect("reopening the repaired SQLite database must stay idempotent");
    let projections: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_obligations WHERE launch_surface_id = 'legacy_session_projection'",
    )
    .fetch_one(reopened.pool())
    .await
    .expect("count SQLite legacy projections after reopen");
    assert_eq!(projections, 2, "reopening must not duplicate projections");
    log.record("reopen was idempotent");
}

/// Population (B): a database created fresh from 2026-09-18 onward. It applied
/// the back-dated version *in* version order, so the released backfill ran
/// successfully against the pre-rename column and its released SHA-384 is
/// recorded. Relocating the backfill changed the file, so this history must keep
/// opening through the checksum rewrite rather than failing validation.
#[tokio::test]
async fn test_backdated_supervision_ledger_keeps_in_order_sqlite_databases_compatible() {
    let mut log = TestLog::new("backdated-supervision-ledger-in-order-sqlite");
    let temp = tempfile::tempdir().expect("create in-order SQLite tempdir");
    let path = temp.path().join("in-order-ledger.sqlite");
    let url = format!("sqlite:{}", path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse in-order SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open in-order SQLite fixture");
    migrator_selecting(&SQLITE_MIGRATOR, |version| {
        version < SUPERVISION_LEDGER_VERSION
    })
    .run(&pool)
    .await
    .expect("apply the released history below the back-dated version");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)")
        .bind(ORG_A)
        .bind("In-order SQLite")
        .bind("in-order-sqlite")
        .execute(&pool)
        .await
        .expect("seed in-order SQLite org");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, agentfs_branch_id) \
         VALUES (?, ?, 'running', '2026-09-18T00:00:00Z', ?)",
    )
    .bind("sqlite-preledger-session")
    .bind(ORG_A)
    .bind("preledger-branch")
    .execute(&pool)
    .await
    .expect("seed a session the released backfill must classify");

    apply_and_record_sqlite_migration(
        &pool,
        SUPERVISION_LEDGER_VERSION,
        &current_up_migration(&SQLITE_MIGRATOR, SUPERVISION_LEDGER_VERSION).description,
        RELEASED_SUPERVISION_LEDGER_SQLITE,
        decode_checksum_hex(RELEASED_SUPERVISION_LEDGER_SQLITE_SHA384),
    )
    .await;
    for version in [
        PRE_AGENTHARBORFS_RENAME_MAX_VERSION,
        AGENTHARBORFS_RENAME_VERSION,
    ] {
        let migration = current_up_migration(&SQLITE_MIGRATOR, version);
        apply_and_record_sqlite_migration(
            &pool,
            version,
            &migration.description,
            &migration.sql,
            migration.checksum.to_vec(),
        )
        .await;
    }

    let already_classified: (String, Option<String>) = sqlx::query_as(
        "SELECT obligation_id, branch_id FROM session_obligations WHERE session_id = ?",
    )
    .bind("sqlite-preledger-session")
    .fetch_one(&pool)
    .await
    .expect("the released SQLite backfill must have classified the pre-ledger session");
    assert_eq!(
        already_classified,
        (
            "legacy:sqlite-preledger-session".to_string(),
            Some("preledger-branch".to_string()),
        )
    );
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, agentharborfs_branch_id) \
         VALUES (?, ?, 'running', '2026-09-18T12:00:00Z', ?)",
    )
    .bind("sqlite-postledger-session")
    .bind(ORG_A)
    .bind("postledger-branch")
    .execute(&pool)
    .await
    .expect("seed a session only the relocated backfill can classify");
    pool.close().await;
    log.record("built the in-order SQLite history that recorded the released ledger checksum");

    let upgraded = Database::open(&url, &PoolConfig::default())
        .await
        .expect("an in-order SQLite database must keep opening after the ledger file changed");
    assert_current_agentharborfs_sqlite_schema(upgraded.pool()).await;
    assert_applied_with_current_checksum(
        upgraded.pool(),
        &SQLITE_MIGRATOR,
        SUPERVISION_LEDGER_VERSION,
        false,
    )
    .await;
    assert_applied_with_current_checksum(
        upgraded.pool(),
        &SQLITE_MIGRATOR,
        LEGACY_SESSION_BACKFILL_VERSION,
        false,
    )
    .await;

    let preserved = legacy_projection(upgraded.pool(), "sqlite-preledger-session", false).await;
    assert_eq!(
        preserved,
        (
            "legacy:sqlite-preledger-session".to_string(),
            "legacy_unmanaged".to_string(),
            "suspended".to_string(),
            Some("preledger-branch".to_string()),
            1,
        ),
        "the relocated backfill must not duplicate or rewrite an existing projection"
    );
    let added = legacy_projection(upgraded.pool(), "sqlite-postledger-session", false).await;
    assert_eq!(
        added,
        (
            "legacy:sqlite-postledger-session".to_string(),
            "legacy_unmanaged".to_string(),
            "suspended".to_string(),
            Some("postledger-branch".to_string()),
            1,
        ),
        "the relocated backfill must still classify sessions created after the ledger"
    );
    log.record("in-order SQLite database repaired its ledger checksum and backfilled only the missing projection");
}

/// PostgreSQL carries the identical back-dated defect — its
/// `20260903000001` backfill also read `agentfs_branch_id`, and
/// `session_branch_compatibility::contract_before_current` is a no-op for a
/// schema that only has the canonical column, so nothing shielded it. Both
/// populations are covered on one ephemeral server: `url` is population (A) and
/// `rollback_url` is population (B).
#[tokio::test]
async fn test_backdated_supervision_ledger_upgrades_renamed_and_in_order_postgres_databases() {
    let mut log = TestLog::new("backdated-supervision-ledger-postgres");
    let postgres = EphemeralPostgres::start(&mut log);

    let renamed = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("connect to back-dated PostgreSQL fixture");
    migrator_selecting(&POSTGRES_MIGRATOR, |version| {
        version <= AGENTHARBORFS_RENAME_VERSION && version != SUPERVISION_LEDGER_VERSION
    })
    .run(&renamed)
    .await
    .expect("apply the real released PostgreSQL history that skipped the back-dated version");
    let branch_columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'sessions' \
           AND column_name IN ('agentfs_branch_id', 'agentharborfs_branch_id')",
    )
    .fetch_all(&renamed)
    .await
    .expect("inspect back-dated PostgreSQL session branch columns");
    assert_eq!(branch_columns, vec!["agentharborfs_branch_id".to_string()]);
    let pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(SUPERVISION_LEDGER_VERSION)
            .fetch_one(&renamed)
            .await
            .expect("inspect back-dated PostgreSQL ledger metadata");
    assert_eq!(pending, 0);
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_A)
        .bind("Back-dated PostgreSQL")
        .bind("back-dated-postgres")
        .execute(&renamed)
        .await
        .expect("seed back-dated PostgreSQL org");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, ended_at, \
         agentharborfs_branch_id) \
         VALUES ($1, $2::uuid, 'completed', '2026-09-16T00:00:00Z', \
                 '2026-09-16T01:00:00Z', $3)",
    )
    .bind("postgres-completed-session")
    .bind(ORG_A)
    .bind("branch-postgres-completed-session")
    .execute(&renamed)
    .await
    .expect("seed back-dated PostgreSQL session");
    renamed.close().await;
    log.record("built the released PostgreSQL history that renamed the branch column and skipped 20260903000001");

    let upgraded = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect("the back-dated supervision ledger must apply against a renamed PostgreSQL schema");
    assert_current_agentharborfs_postgres_schema(upgraded.pool()).await;
    assert_applied_with_current_checksum(
        upgraded.pool(),
        &POSTGRES_MIGRATOR,
        SUPERVISION_LEDGER_VERSION,
        true,
    )
    .await;
    assert_applied_with_current_checksum(
        upgraded.pool(),
        &POSTGRES_MIGRATOR,
        LEGACY_SESSION_BACKFILL_VERSION,
        true,
    )
    .await;
    assert_eq!(
        legacy_projection(upgraded.pool(), "postgres-completed-session", true).await,
        (
            "legacy:postgres-completed-session".to_string(),
            "legacy_terminal".to_string(),
            "terminal".to_string(),
            Some("branch-postgres-completed-session".to_string()),
            1,
        )
    );
    log.record("population (A) PostgreSQL upgraded and classified its legacy session");

    let in_order = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.rollback_url)
        .await
        .expect("connect to in-order PostgreSQL fixture");
    migrator_selecting(&POSTGRES_MIGRATOR, |version| {
        version < SUPERVISION_LEDGER_VERSION
    })
    .run(&in_order)
    .await
    .expect("apply the released PostgreSQL history below the back-dated version");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_B)
        .bind("In-order PostgreSQL")
        .bind("in-order-postgres")
        .execute(&in_order)
        .await
        .expect("seed in-order PostgreSQL org");
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, agentfs_branch_id) \
         VALUES ($1, $2::uuid, 'running', '2026-09-18T00:00:00Z', $3)",
    )
    .bind("postgres-preledger-session")
    .bind(ORG_B)
    .bind("preledger-branch")
    .execute(&in_order)
    .await
    .expect("seed a PostgreSQL session the released backfill must classify");
    apply_and_record_postgres_migration(
        &in_order,
        SUPERVISION_LEDGER_VERSION,
        &current_up_migration(&POSTGRES_MIGRATOR, SUPERVISION_LEDGER_VERSION).description,
        RELEASED_SUPERVISION_LEDGER_POSTGRES,
        decode_checksum_hex(RELEASED_SUPERVISION_LEDGER_POSTGRES_SHA384),
    )
    .await;
    for version in [
        PRE_AGENTHARBORFS_RENAME_MAX_VERSION,
        AGENTHARBORFS_RENAME_VERSION,
    ] {
        let migration = current_up_migration(&POSTGRES_MIGRATOR, version);
        apply_and_record_postgres_migration(
            &in_order,
            version,
            &migration.description,
            &migration.sql,
            migration.checksum.to_vec(),
        )
        .await;
    }
    let already_classified: (String, Option<String>) = sqlx::query_as(
        "SELECT obligation_id, branch_id FROM session_obligations WHERE session_id = $1",
    )
    .bind("postgres-preledger-session")
    .fetch_one(&in_order)
    .await
    .expect("the released PostgreSQL backfill must have classified the pre-ledger session");
    assert_eq!(
        already_classified,
        (
            "legacy:postgres-preledger-session".to_string(),
            Some("preledger-branch".to_string()),
        )
    );
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, agentharborfs_branch_id) \
         VALUES ($1, $2::uuid, 'running', '2026-09-18T12:00:00Z', $3)",
    )
    .bind("postgres-postledger-session")
    .bind(ORG_B)
    .bind("postledger-branch")
    .execute(&in_order)
    .await
    .expect("seed a PostgreSQL session only the relocated backfill can classify");
    in_order.close().await;
    log.record("built the in-order PostgreSQL history that recorded the released ledger checksum");

    let repaired = Database::open_postgres(&postgres.rollback_url, &PostgresConfig::default())
        .await
        .expect("an in-order PostgreSQL database must keep opening after the ledger file changed");
    assert_current_agentharborfs_postgres_schema(repaired.pool()).await;
    assert_applied_with_current_checksum(
        repaired.pool(),
        &POSTGRES_MIGRATOR,
        SUPERVISION_LEDGER_VERSION,
        true,
    )
    .await;
    assert_applied_with_current_checksum(
        repaired.pool(),
        &POSTGRES_MIGRATOR,
        LEGACY_SESSION_BACKFILL_VERSION,
        true,
    )
    .await;
    assert_eq!(
        legacy_projection(repaired.pool(), "postgres-preledger-session", true).await,
        (
            "legacy:postgres-preledger-session".to_string(),
            "legacy_unmanaged".to_string(),
            "suspended".to_string(),
            Some("preledger-branch".to_string()),
            1,
        ),
        "the relocated PostgreSQL backfill must not duplicate an existing projection"
    );
    assert_eq!(
        legacy_projection(repaired.pool(), "postgres-postledger-session", true).await,
        (
            "legacy:postgres-postledger-session".to_string(),
            "legacy_unmanaged".to_string(),
            "suspended".to_string(),
            Some("postledger-branch".to_string()),
            1,
        ),
        "the relocated PostgreSQL backfill must still classify sessions created after the ledger"
    );
    log.record("population (B) PostgreSQL repaired its ledger checksum and backfilled only the missing projection");
}

/// Population (B) of the 401c94800 incident on SQLite: a database created while
/// the rewritten bytes were in the tree. The binary that created it ran a
/// migrator whose `20260608000001_add_executor_features` carried the rewritten
/// comment, so `_sqlx_migrations` holds the rewritten SHA-384. Restoring the
/// issued bytes makes that row mismatch, and without the manifest-driven repair
/// `Database::open` fails with `migration 20260608000001 was previously applied
/// but has been modified`, exactly as population (A) failed before the restore.
#[tokio::test]
async fn test_rewritten_401c94800_sqlite_database_reopens_with_issued_checksums() {
    let mut log = TestLog::new("rewritten-401c94800-sqlite-reopen");
    let temp = tempfile::tempdir().expect("create 401c94800 SQLite tempdir");
    let path = temp.path().join("rewritten-401c94800.sqlite");
    let url = format!("sqlite:{}", path.display());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .expect("parse 401c94800 SQLite URL")
                .create_if_missing(true),
        )
        .await
        .expect("open 401c94800 SQLite fixture");
    migrator_with_up_sql(
        &SQLITE_MIGRATOR,
        EXECUTOR_FEATURES_VERSION,
        REWRITTEN_401C94800_EXECUTOR_FEATURES_SQLITE,
    )
    .run(&pool)
    .await
    .expect("run the migrator a 401c94800-era binary ran");
    let recorded: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
            .bind(EXECUTOR_FEATURES_VERSION)
            .fetch_one(&pool)
            .await
            .expect("read the recorded 401c94800 checksum");
    assert_eq!(
        checksum_hex(&recorded),
        REWRITTEN_401C94800_EXECUTOR_FEATURES_SQLITE_SHA384,
        "the fixture history must record the rewritten checksum"
    );
    assert_ne!(
        recorded.as_slice(),
        current_up_migration(&SQLITE_MIGRATOR, EXECUTOR_FEATURES_VERSION)
            .checksum
            .as_ref(),
        "the restored file must differ from the rewritten bytes, otherwise nothing is tested"
    );
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)")
        .bind(ORG_A)
        .bind("Rewritten SQLite")
        .bind("rewritten-sqlite")
        .execute(&pool)
        .await
        .expect("seed 401c94800 SQLite org");
    pool.close().await;
    log.record("built a SQLite database that recorded the 401c94800-rewritten checksum");

    let reopened = Database::open(&url, &PoolConfig::default())
        .await
        .expect("a database that applied the rewritten bytes must reopen after the restore");
    assert_applied_with_current_checksum(
        reopened.pool(),
        &SQLITE_MIGRATOR,
        EXECUTOR_FEATURES_VERSION,
        false,
    )
    .await;
    let seeded_org: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE id = ?")
        .bind(ORG_A)
        .fetch_one(reopened.pool())
        .await
        .expect("look up the seeded org after the repaired reopen");
    assert_eq!(
        seeded_org, 1,
        "repairing migration metadata must not touch data"
    );
    let mismatched: Vec<i64> = {
        let rows: Vec<(i64, Vec<u8>)> =
            sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations")
                .fetch_all(reopened.pool())
                .await
                .expect("read every recorded checksum after the reopen");
        rows.into_iter()
            .filter(|(version, checksum)| {
                current_up_migration(&SQLITE_MIGRATOR, *version).checksum.as_ref()
                    != checksum.as_slice()
            })
            .map(|(version, _)| version)
            .collect()
    };
    assert!(
        mismatched.is_empty(),
        "every recorded checksum must now be the issued one: {mismatched:?}"
    );
    log.record("population (B) SQLite reopened and carries only issued checksums");
}

/// PostgreSQL counterpart of the population-(B) reopen, on the one version that
/// 401c94800 rewrote for PostgreSQL only (`20260709000001_add_resource_intents`),
/// so the per-backend manifest shape is what is exercised.
#[tokio::test]
async fn test_rewritten_401c94800_postgres_database_reopens_with_issued_checksums() {
    let mut log = TestLog::new("rewritten-401c94800-postgres-reopen");
    let postgres = EphemeralPostgres::start(&mut log);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&postgres.url)
        .await
        .expect("connect to 401c94800 PostgreSQL fixture");
    migrator_with_up_sql(
        &POSTGRES_MIGRATOR,
        RESOURCE_INTENTS_VERSION,
        REWRITTEN_401C94800_RESOURCE_INTENTS_POSTGRES,
    )
    .run(&pool)
    .await
    .expect("run the PostgreSQL migrator a 401c94800-era binary ran");
    let recorded: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = $1")
            .bind(RESOURCE_INTENTS_VERSION)
            .fetch_one(&pool)
            .await
            .expect("read the recorded 401c94800 PostgreSQL checksum");
    assert_eq!(
        checksum_hex(&recorded),
        REWRITTEN_401C94800_RESOURCE_INTENTS_POSTGRES_SHA384
    );
    assert_ne!(
        recorded.as_slice(),
        current_up_migration(&POSTGRES_MIGRATOR, RESOURCE_INTENTS_VERSION)
            .checksum
            .as_ref()
    );
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(ORG_A)
        .bind("Rewritten PostgreSQL")
        .bind("rewritten-postgres")
        .execute(&pool)
        .await
        .expect("seed 401c94800 PostgreSQL org");
    pool.close().await;
    log.record("built a PostgreSQL database that recorded the 401c94800-rewritten checksum");

    let reopened = Database::open_postgres(&postgres.url, &PostgresConfig::default())
        .await
        .expect("a PostgreSQL database that applied the rewritten bytes must reopen");
    assert_applied_with_current_checksum(
        reopened.pool(),
        &POSTGRES_MIGRATOR,
        RESOURCE_INTENTS_VERSION,
        true,
    )
    .await;
    let seeded_org: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE id = $1::uuid")
        .bind(ORG_A)
        .fetch_one(reopened.pool())
        .await
        .expect("look up the seeded org after the repaired PostgreSQL reopen");
    assert_eq!(
        seeded_org, 1,
        "repairing migration metadata must not touch data"
    );
    let rows: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations")
            .fetch_all(reopened.pool())
            .await
            .expect("read every recorded PostgreSQL checksum after the reopen");
    let mismatched: Vec<i64> = rows
        .into_iter()
        .filter(|(version, checksum)| {
            current_up_migration(&POSTGRES_MIGRATOR, *version).checksum.as_ref()
                != checksum.as_slice()
        })
        .map(|(version, _)| version)
        .collect();
    assert!(
        mismatched.is_empty(),
        "every recorded PostgreSQL checksum must now be the issued one: {mismatched:?}"
    );
    log.record("population (B) PostgreSQL reopened and carries only issued checksums");
}
