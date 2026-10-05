// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]
use std::fs::File;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_migrate::{
    MigrationConfig, MigrationError, MigrationPhase, PLATFORM_MIGRATION_APPLICATION_NAME,
    PRODUCT_MIGRATION_APPLICATION_NAME, PRODUCT_POLICY_APPLICATION_NAME, run_migration,
};
use ah_platform_api::schema::PgNames;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

/// Version of the product genesis migration (`crates/ah-local-db/migrations/postgres`).
const GENESIS_VERSION: i64 = 20260921000001;

/// Every PostgreSQL up-migration version the product embeds, ascending: the
/// genesis followed by each forward migration appended after it
/// (`docs/Database-Migrations.md`). A full-current run records exactly these.
fn embedded_postgres_versions() -> Vec<i64> {
    let versions: Vec<i64> = ah_local_db::migrations::POSTGRES_MIGRATOR
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .map(|migration| migration.version)
        .collect();
    assert_eq!(
        versions.first(),
        Some(&GENESIS_VERSION),
        "the genesis must be the first embedded PostgreSQL migration"
    );
    versions
}
const HOSTED_CURRENT_ADDITIVE_TABLES: &[&str] = &[
    "api_keys",
    "channel_messages",
    "channel_secrets",
    "channels",
    "chat_rbac_mappings",
    "chat_room_bindings",
    "chat_user_bindings",
    "config_files",
    "config_fragments",
    "recordings_index",
    "scheduled_task_run_extras",
    "scheduled_task_runs",
    "scheduled_tasks",
    "scheduled_tasks_wakeup_signals",
    "session_delivery_operations",
    "start_token_uses",
    "support_tickets",
    "tenant_data_keys",
];
const HOSTED_TEAM_SCOPE_TABLES: &[&str] = &[
    "drafts",
    "events",
    "feedback_requests",
    "fs_snapshots",
    "hosted_executor_assignments",
    "instance_leases",
    "issued_svids",
    "repos",
    "session_suggestions",
    "sessions",
    "starting_points",
    "task_launch_params",
    "tasks",
    "workspaces",
];
const HOSTED_TEAM_SCOPE_INDEXES: &[&str] = &[
    "idx_drafts_team",
    "idx_issued_svids_team",
    "idx_repos_team",
    "idx_sessions_team",
    "idx_starting_points_team",
    "idx_tasks_team",
    "idx_workspaces_team",
];

struct TestLog {
    path: std::path::PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = std::env::temp_dir().join("ah-migrate-test-logs");
        std::fs::create_dir_all(&directory).expect("create ah-migrate log directory");
        let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create ah-migrate test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write ah-migrate test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|value| value.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn uniq() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
    format!("{nanos}_{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn postgres_url() -> Option<String> {
    std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
}

fn required_postgres_url(log: &TestLog) -> String {
    postgres_url().unwrap_or_else(|| {
        panic!(
            "DATABASE_URL must name the real ephemeral PostgreSQL used by the canonical test \
             target; refusing a vacuous pass (test log: {})",
            log.path.display()
        )
    })
}

fn url_with_database(admin_url: &str, database: &str) -> String {
    let mut parsed = url::Url::parse(admin_url).expect("valid admin URL");
    parsed.set_path(&format!("/{database}"));
    parsed.to_string()
}

fn platform_names_in_product_schema(suffix: &str) -> PgNames {
    let mut names = PgNames::with_suffix(suffix);
    names.schema = "public".to_string();
    names
}

async fn admin_pool(url: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await
        .expect("connect admin PostgreSQL")
}

async fn create_database(admin_url: &str, database: &str) -> String {
    let admin = admin_pool(admin_url).await;
    sqlx::raw_sql(&format!("CREATE DATABASE {database}"))
        .execute(&admin)
        .await
        .expect("create test database");
    admin.close().await;
    url_with_database(admin_url, database)
}

async fn drop_database(admin_url: &str, database: &str) {
    let admin = admin_pool(admin_url).await;
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(database)
    .execute(&admin)
    .await
    .expect("terminate test database sessions");
    sqlx::raw_sql(&format!("DROP DATABASE IF EXISTS {database}"))
        .execute(&admin)
        .await
        .expect("drop test database");
    admin.close().await;
}

async fn drop_bridge_roles(admin_url: &str, names: &PgNames) {
    assert!(
        [
            &names.owner,
            &names.request,
            &names.worker,
            &names.maintenance
        ]
        .iter()
        .all(|name| name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')),
        "bridge test role names must be safe derived identifiers"
    );
    let admin = admin_pool(admin_url).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive delivery worker cleanup role");
    let executor_gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive executor gateway cleanup role");
    sqlx::raw_sql(&format!(
        "DROP ROLE IF EXISTS {delivery_worker}, {executor_gateway}"
    ))
    .execute(&admin)
    .await
    .expect("drop product delivery worker and executor gateway roles");
    sqlx::raw_sql(&format!(
        "DO $$
         DECLARE granted_role TEXT; membership_grantor TEXT;
         BEGIN
           FOR granted_role, membership_grantor IN
             SELECT granted.rolname, grantor.rolname
             FROM pg_auth_members membership
             JOIN pg_roles granted ON granted.oid = membership.roleid
             JOIN pg_roles member ON member.oid = membership.member
             JOIN pg_roles grantor ON grantor.oid = membership.grantor
             WHERE granted.rolname IN ('{}', '{}', '{}')
               AND member.rolname = '{}'
           LOOP
             EXECUTE pg_catalog.format(
               'REVOKE %I FROM %I GRANTED BY %I',
               granted_role, '{}', membership_grantor);
           END LOOP;
         END $$;
         DROP ROLE IF EXISTS {}, {}, {}, {};",
        names.crypto_executor,
        names.request,
        names.maintenance,
        names.owner,
        names.owner,
        names.owner,
        names.request,
        names.worker,
        names.maintenance,
    ))
    .execute(&admin)
    .await
    .expect("remove isolated bridge roles and shared crypto authority edge");
    admin.close().await;
}

/// Drop one test database, its bridge roles and any extra test roles on every
/// exit path. A panic between migration and teardown otherwise leaves the
/// fixture owner enrolled in the cluster-global crypto executor, and every
/// later migration in the same cluster then fails with `PlatformMigration`,
/// hiding the one real failure among many. The happy path calls
/// [`DatabaseFixtureGuard::release`]; `Drop` covers the panic path on a
/// dedicated thread and runtime (the test's runtime cannot be re-entered).
struct DatabaseFixtureGuard {
    admin_url: String,
    database: String,
    names: PgNames,
    extra_roles: Vec<String>,
    released: bool,
}

impl DatabaseFixtureGuard {
    async fn release(&mut self) {
        self.released = true;
        release_database_fixture(
            &self.admin_url,
            &self.database,
            &self.names,
            &self.extra_roles,
        )
        .await;
    }
}

impl Drop for DatabaseFixtureGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let (admin_url, database, names, extra_roles) = (
            self.admin_url.clone(),
            self.database.clone(),
            self.names.clone(),
            self.extra_roles.clone(),
        );
        // Best effort while already unwinding: a second panic here would
        // abort the process and destroy the original failure.
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build fixture cleanup runtime")
                .block_on(release_database_fixture(
                    &admin_url,
                    &database,
                    &names,
                    &extra_roles,
                ));
        })
        .join();
    }
}

async fn release_database_fixture(
    admin_url: &str,
    database: &str,
    names: &PgNames,
    extra_roles: &[String],
) {
    drop_database(admin_url, database).await;
    drop_bridge_roles(admin_url, names).await;
    let admin = admin_pool(admin_url).await;
    for role in extra_roles {
        sqlx::raw_sql(&format!("DROP ROLE IF EXISTS {role}"))
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("drop test role {role}: {error}"));
    }
    admin.close().await;
}

async fn assert_no_migrator_sessions(url: &str) {
    let observer = admin_pool(url).await;
    let sessions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_stat_activity \
         WHERE datname = current_database() \
           AND application_name = ANY($1::text[])",
    )
    .bind(vec![
        PRODUCT_MIGRATION_APPLICATION_NAME,
        PLATFORM_MIGRATION_APPLICATION_NAME,
        PRODUCT_POLICY_APPLICATION_NAME,
    ])
    .fetch_one(&observer)
    .await
    .expect("inspect PostgreSQL sessions");
    observer.close().await;
    assert_eq!(
        sessions, 0,
        "one-shot migration retained a PostgreSQL session"
    );
}

async fn assert_old_and_current_parity_keys_converge(pool: &PgPool) {
    let old_org = uuid::Uuid::new_v4().to_string();
    let current_org = uuid::Uuid::new_v4().to_string();
    let old_channel_id = format!("old-channel-{}", uniq());
    sqlx::query(
        "INSERT INTO channels \
         (id, tenant_id, channel_type, config_json, created_at, updated_at) \
         VALUES ($1, $2, 'telegram', '{}', 'old-created', 'old-updated')",
    )
    .bind(&old_channel_id)
    .bind(&old_org)
    .execute(pool)
    .await
    .expect("exact old tenant_id channel write");
    let old_channel_org: String =
        sqlx::query_scalar("SELECT org_id FROM channels WHERE tenant_id = $1")
            .bind(&old_org)
            .fetch_one(pool)
            .await
            .expect("current channel read after old write");
    assert_eq!(old_channel_org, old_org);

    sqlx::query(
        "INSERT INTO channel_secrets \
         (channel_id, org_id, nonce, ciphertext, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 'secret-created', 'secret-updated')",
    )
    .bind(&old_channel_id)
    .bind(&old_org)
    .bind(vec![1_u8, 2, 3])
    .bind(vec![4_u8, 5, 6])
    .execute(pool)
    .await
    .expect("current org_id channel-secret write");
    let secret_tenant: String =
        sqlx::query_scalar("SELECT tenant_id FROM channel_secrets WHERE channel_id = $1")
            .bind(&old_channel_id)
            .fetch_one(pool)
            .await
            .expect("old channel-secret read after current write");
    assert_eq!(secret_tenant, old_org);

    sqlx::query(
        "INSERT INTO tenant_data_keys \
         (tenant_id, wrapped_dek_nonce, wrapped_dek_ciphertext, created_at, updated_at) \
         VALUES ($1, $2, $3, 'dek-created', 'dek-updated')",
    )
    .bind(&old_org)
    .bind(vec![7_u8, 8, 9])
    .bind(vec![10_u8, 11, 12])
    .execute(pool)
    .await
    .expect("old tenant_id DEK write");
    let dek_org: String =
        sqlx::query_scalar("SELECT org_id FROM tenant_data_keys WHERE tenant_id = $1")
            .bind(&old_org)
            .fetch_one(pool)
            .await
            .expect("current DEK read after old write");
    assert_eq!(dek_org, old_org);

    let task_id = format!("current-scheduled-task-{}", uniq());
    sqlx::query(
        "INSERT INTO scheduled_tasks \
         (id, org_id, name, status, schedule_spec_json, target_spec_json, \
          concurrency_policy, misfire_policy_json, history_retention_json, \
          created_at, updated_at) \
         VALUES ($1, $2, $3, 'Enabled', '{}', '{}', 'Allow', '{}', '{}', \
                 'current-created', 'current-updated')",
    )
    .bind(&task_id)
    .bind(&current_org)
    .bind(format!("task-{}", uniq()))
    .execute(pool)
    .await
    .expect("current org_id scheduled-task write");
    let current_task_tenant: String =
        sqlx::query_scalar("SELECT tenant_id FROM scheduled_tasks WHERE id = $1")
            .bind(&task_id)
            .fetch_one(pool)
            .await
            .expect("exact old scheduled-task read after current write");
    assert_eq!(current_task_tenant, current_org);

    let run_id = format!("old-scheduled-run-{}", uniq());
    sqlx::query(
        "INSERT INTO scheduled_task_runs \
         (id, scheduled_task_id, tenant_id, fire_at, state, created_at) \
         VALUES ($1, $2, $3, 'old-fire', 'Pending', 'old-run-created')",
    )
    .bind(&run_id)
    .bind(&task_id)
    .bind(&current_org)
    .execute(pool)
    .await
    .expect("old tenant_id scheduled-run write");
    let run_org: String =
        sqlx::query_scalar("SELECT org_id FROM scheduled_task_runs WHERE id = $1")
            .bind(&run_id)
            .fetch_one(pool)
            .await
            .expect("current scheduled-run read after old write");
    assert_eq!(run_org, current_org);

    let extras_id = format!("current-run-extras-{}", uniq());
    sqlx::query(
        "INSERT INTO scheduled_task_run_extras \
         (id, run_id, org_id, labels_json, created_at) \
         VALUES ($1, $2, $3, '[]', 'current-extras-created')",
    )
    .bind(&extras_id)
    .bind(&run_id)
    .bind(&current_org)
    .execute(pool)
    .await
    .expect("current org_id run-extras write");
    let extras_tenant: String =
        sqlx::query_scalar("SELECT tenant_id FROM scheduled_task_run_extras WHERE id = $1")
            .bind(&extras_id)
            .fetch_one(pool)
            .await
            .expect("old run-extras read after current write");
    assert_eq!(extras_tenant, current_org);

    let wakeup_id: i64 = sqlx::query_scalar(
        "INSERT INTO scheduled_tasks_wakeup_signals \
         (tenant_id, scheduled_task_id, kind, created_at) \
         VALUES ($1, $2, 'patch', 'old-wakeup-created') RETURNING id",
    )
    .bind(&current_org)
    .bind(&task_id)
    .fetch_one(pool)
    .await
    .expect("old tenant_id wakeup write");
    let wakeup_org: String =
        sqlx::query_scalar("SELECT org_id FROM scheduled_tasks_wakeup_signals WHERE id = $1")
            .bind(wakeup_id)
            .fetch_one(pool)
            .await
            .expect("current wakeup read after old write");
    assert_eq!(wakeup_org, current_org);
}

async fn assert_hosted_current_additive_catalog(pool: &PgPool) {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = ANY($1) \
         ORDER BY table_name",
    )
    .bind(HOSTED_CURRENT_ADDITIVE_TABLES)
    .fetch_all(pool)
    .await
    .expect("inspect product-owned current-additive tables");
    assert_eq!(
        tables,
        HOSTED_CURRENT_ADDITIVE_TABLES
            .iter()
            .map(|table| (*table).to_string())
            .collect::<Vec<_>>(),
        "schema-only preparation omitted a product-owned current-serving table"
    );

    let team_columns: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = ANY($1) \
           AND column_name = 'team_id' ORDER BY table_name",
    )
    .bind(HOSTED_TEAM_SCOPE_TABLES)
    .fetch_all(pool)
    .await
    .expect("inspect current-serving team-scope columns");
    assert_eq!(
        team_columns,
        HOSTED_TEAM_SCOPE_TABLES
            .iter()
            .map(|table| (*table).to_string())
            .collect::<Vec<_>>(),
        "schema-only preparation omitted a product-owned team scope"
    );

    let team_indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes \
         WHERE schemaname = 'public' AND indexname = ANY($1) ORDER BY indexname",
    )
    .bind(HOSTED_TEAM_SCOPE_INDEXES)
    .fetch_all(pool)
    .await
    .expect("inspect product-owned team-scope indexes");
    assert_eq!(
        team_indexes,
        HOSTED_TEAM_SCOPE_INDEXES
            .iter()
            .map(|index| (*index).to_string())
            .collect::<Vec<_>>(),
        "schema-only preparation omitted a product-owned team index"
    );

    let lease_team_not_null: bool = sqlx::query_scalar(
        "SELECT is_nullable = 'NO' FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'instance_leases' \
           AND column_name = 'team_id'",
    )
    .fetch_one(pool)
    .await
    .expect("inspect instance lease team nullability");
    assert!(
        !lease_team_not_null,
        "schema-only preparation retained obsolete instance_leases.team_id NOT NULL"
    );
}

async fn assert_current_hosted_store_shapes(url: &str) {
    let db = Arc::new(
        ah_local_db::Database::connect_existing_postgres(url, &Default::default())
            .await
            .expect("connect current chat binding store"),
    );
    let store = ah_bot_manager::ChatBindingStore::new(Arc::clone(&db));
    let platform_user = format!("current-binding-user-{}", uniq());
    let org_id = format!("current-binding-org-{}", uniq());
    let created = store
        .upsert(
            "email",
            &platform_user,
            "current-binding-chat",
            &org_id,
            "current-binding-ah-user",
        )
        .await
        .expect("current ChatBindingStore insert/read");
    assert_eq!(created.org_id, org_id);
    assert_eq!(created.delivery_failed_at, None);

    store
        .mark_delivery_failed("email", &platform_user)
        .await
        .expect("current ChatBindingStore delivery-failure update");
    let updated = store
        .get_active("email", &platform_user)
        .await
        .expect("current ChatBindingStore read after update")
        .expect("current binding remains active");
    assert!(
        updated.delivery_failed_at.is_some(),
        "PostgreSQL parity omitted the current delivery_failed_at store column"
    );

    let (tenant_id, current_org_id): (String, String) =
        sqlx::query_as("SELECT tenant_id, org_id FROM chat_user_bindings WHERE id = $1")
            .bind(updated.id)
            .fetch_one(db.pool())
            .await
            .expect("inspect rolling chat-binding dual keys");
    assert_eq!(tenant_id, current_org_id);

    let room_store = ah_bot_manager::ChatRoomBindingStore::new(Arc::clone(&db));
    let room = room_store
        .upsert(
            "telegram",
            "current-room",
            &org_id,
            "current-workspace",
            "current-binding-ah-user",
        )
        .await
        .expect("current ChatRoomBindingStore insert/read");
    assert_eq!(room.org_id, org_id);

    let rbac_store = ah_bot_manager::ChatRbacStore::new(Arc::clone(&db));
    rbac_store
        .insert(ah_bot_manager::NewRbacMapping {
            org_id: org_id.clone(),
            workspace_id: Some("current-workspace".to_string()),
            channel_type: "telegram".to_string(),
            platform_role: "telegram:admin".to_string(),
            ah_workspace_role: "admin".to_string(),
        })
        .await
        .expect("current ChatRbacStore insert/read");
    let mappings = rbac_store
        .list_filtered(&org_id, Some("current-workspace"), Some("telegram"))
        .await
        .expect("current ChatRbacStore filtered read");
    assert_eq!(mappings.len(), 1);

    let seen = ah_bot_manager::DbJtiSeenSet::new(Arc::clone(&db));
    let jti = format!("current-jti-{}", uniq());
    assert!(
        ah_bot_manager::JtiSeenSet::mark_used(&seen, &jti)
            .expect("current DbJtiSeenSet first insert")
    );
    assert!(
        !ah_bot_manager::JtiSeenSet::mark_used(&seen, &jti)
            .expect("current DbJtiSeenSet replay read")
    );

    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(uuid::Uuid::new_v4().to_string())
            .expect("valid current store org UUID"),
    );
    let messages = ah_local_db::ChannelMessageStore::new(db.pool(), &tenant);
    let message_id = messages
        .insert(&ah_local_db::ChannelMessageRecord {
            id: 0,
            channel_type: "telegram".to_string(),
            conversation_id: "current-conversation".to_string(),
            external_message_id: Some("current-message".to_string()),
            timestamp: 1,
            direction: ah_local_db::ChannelMessageDirection::Inbound,
            sender: "current-sender".to_string(),
            content: "current-content".to_string(),
            session_id: None,
            created_at: String::new(),
        })
        .await
        .expect("current ChannelMessageStore insert");
    assert!(message_id > 0);
    assert!(
        messages
            .latest_for("telegram", "current-conversation")
            .await
            .expect("current ChannelMessageStore read")
            .is_some()
    );

    let recordings = ah_local_db::RecordingsIndexStore::new(db.pool());
    let recording_session = format!("current-recording-{}", uniq());
    recordings
        .ensure_row(&recording_session, "/current/events.ahr")
        .await
        .expect("current RecordingsIndexStore insert/read");
    recordings
        .bump_acknowledged_seq(&recording_session, 7)
        .await
        .expect("current RecordingsIndexStore high-water update");
    recordings
        .mark_finalized(&recording_session, 7, "current-finalized-at")
        .await
        .expect("current RecordingsIndexStore finalize update");
    let recording = recordings
        .get(&recording_session)
        .await
        .expect("current RecordingsIndexStore read")
        .expect("current recording row remains present");
    assert_eq!(recording.acknowledged_seq, 7);
    assert!(recording.finalized);

    db.pool().close().await;
}

/// The shape of a product database migrated by the retired pre-genesis chain:
/// SQLx's tracking table plus the product's first tables and a marker only a
/// preserved database could keep.
const LEGACY_PRODUCT_DATABASE_SQL: &str = r#"
CREATE TABLE _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on TIMESTAMPTZ NOT NULL DEFAULT now(),
    success BOOLEAN NOT NULL,
    checksum BYTEA NOT NULL,
    execution_time BIGINT NOT NULL
);
INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
VALUES (20260208000001, 'initial schema', TRUE, '\x00', 0),
       (20260919000001, 'backfill legacy session obligations', TRUE, '\x01', 0);
CREATE TABLE tasks (id TEXT PRIMARY KEY, prompt TEXT NOT NULL);
CREATE TABLE sessions (id TEXT PRIMARY KEY, task_id TEXT REFERENCES tasks(id), status TEXT NOT NULL);
CREATE TABLE legacy_only_marker (id INTEGER PRIMARY KEY);
"#;

async fn recorded_migration_versions(pool: &PgPool) -> Vec<i64> {
    sqlx::query_scalar("SELECT version FROM ah_schema_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .expect("inspect product migration metadata")
}

async fn table_exists(pool: &PgPool, table: &str) -> bool {
    sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(format!("public.{table}"))
        .fetch_one(pool)
        .await
        .expect("inspect table presence")
}

#[tokio::test]
async fn migrator_full_current_applies_genesis_and_prepares_platform() {
    let mut log = TestLog::new("migrator_full_current_applies_genesis_and_prepares_platform");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_current_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = PgNames::with_suffix(&uniq());

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("explicit full-current migration");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    assert_eq!(
        recorded_migration_versions(&inspect).await,
        embedded_postgres_versions(),
        "full-current must record exactly the genesis and every later embedded migration in \
         ah_schema_migrations"
    );
    assert!(
        !table_exists(&inspect, "_sqlx_migrations").await,
        "a genesis-created database must not carry the retired SQLx tracking table"
    );
    assert_hosted_current_additive_catalog(&inspect).await;
    assert_old_and_current_parity_keys_converge(&inspect).await;

    // Idempotent: a second run is a no-op on the product side and leaves the
    // history untouched.
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("repeated full-current migration");
    assert_eq!(
        recorded_migration_versions(&inspect).await,
        embedded_postgres_versions()
    );
    // The platform catalog lives in its own schema here, so the schema owner
    // holds no CREATE on the product schema. The permalink resolver is still
    // created as (and owned by) that owner, and the transient CREATE it needed
    // must not survive the migration.
    let resolver_layout: (bool, Vec<String>) = sqlx::query_as(
        "SELECT pg_catalog.has_schema_privilege($1, 'public', 'CREATE'), \
                ARRAY(SELECT pg_get_userbyid(routine.proowner)::text \
                      FROM pg_catalog.pg_proc routine \
                      WHERE routine.pronamespace = 'public'::regnamespace \
                        AND routine.proname = $2)",
    )
    .bind(&names.owner)
    .bind(ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION)
    .fetch_one(&inspect)
    .await
    .expect("inspect product-schema CREATE and resolver owner");
    assert_eq!(
        resolver_layout,
        (false, vec![names.owner.clone()]),
        "split-schema owner must own the resolver without keeping CREATE on public"
    );
    inspect.close().await;
    log.record("full-current applied genesis, prepared the platform, and was idempotent");
    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn migrator_full_current_recreates_a_legacy_pre_genesis_database() {
    let mut log = TestLog::new("migrator_full_current_recreates_a_legacy_pre_genesis_database");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_legacy_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    sqlx::raw_sql(LEGACY_PRODUCT_DATABASE_SQL)
        .execute(&pool)
        .await
        .expect("seed a database in the shape the retired chain left behind");
    pool.close().await;

    let names = platform_names_in_product_schema(&uniq());
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("a legacy database must be dropped, recreated from genesis and prepared");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    assert!(
        !table_exists(&inspect, "legacy_only_marker").await,
        "the legacy database must have been dropped, not migrated in place"
    );
    assert!(!table_exists(&inspect, "_sqlx_migrations").await);
    assert_eq!(
        recorded_migration_versions(&inspect).await,
        embedded_postgres_versions()
    );
    assert_hosted_current_additive_catalog(&inspect).await;
    assert_current_hosted_store_shapes(&url).await;
    inspect.close().await;
    log.record("legacy pre-genesis database was recreated and advanced to full current");
    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
}

#[tokio::test]
async fn migrator_failure_closes_privileged_pool_and_does_not_prepare_platform() {
    let mut log =
        TestLog::new("migrator_failure_closes_privileged_pool_and_does_not_prepare_platform");
    let admin_url = required_postgres_url(&log);
    let suffix = uniq();
    let database = format!("ahmigrate_failure_{suffix}");
    let restricted_role = format!("ahmigrate_restricted_{suffix}");
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    sqlx::raw_sql(LEGACY_PRODUCT_DATABASE_SQL)
        .execute(&pool)
        .await
        .expect("seed a legacy database owned by the cluster superuser");
    pool.close().await;
    // A migration role that may not drop the (superuser-owned) legacy database:
    // the product step must fail closed and nothing platform-side may run.
    let cluster_admin = admin_pool(&admin_url).await;
    sqlx::raw_sql(&format!(
        "CREATE ROLE {restricted_role} LOGIN PASSWORD 'restrictedpw' \
           NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS"
    ))
    .execute(&cluster_admin)
    .await
    .expect("create restricted migration role");
    cluster_admin.close().await;
    let mut restricted_url = url::Url::parse(&url).expect("valid database URL");
    restricted_url.set_username(&restricted_role).expect("set restricted role");
    restricted_url
        .set_password(Some("restrictedpw"))
        .expect("set restricted password");

    let names = PgNames::with_suffix(&uniq());
    let error = run_migration(MigrationConfig {
        migration_database_url: restricted_url.to_string(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect_err("a legacy database this role cannot recreate must fail closed");
    assert_eq!(
        error,
        MigrationError::ProductMigration {
            phase: "full-current"
        }
    );
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    assert!(
        table_exists(&inspect, "legacy_only_marker").await,
        "a refused recreation must leave the legacy database untouched"
    );
    let platform_tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = $1",
    )
    .bind(&names.schema)
    .fetch_one(&inspect)
    .await
    .expect("inspect absent platform catalog");
    assert_eq!(
        platform_tables, 0,
        "platform migration ran after product refusal"
    );
    inspect.close().await;
    log.record("unrecreatable legacy database failed closed and left no privileged session");
    drop_database(&admin_url, &database).await;
    let cluster_admin = admin_pool(&admin_url).await;
    sqlx::raw_sql(&format!("DROP ROLE IF EXISTS {restricted_role}"))
        .execute(&cluster_admin)
        .await
        .expect("drop restricted migration role");
    cluster_admin.close().await;
    drop_bridge_roles(&admin_url, &names).await;
}

/// Under the production migration principal (CREATEROLE, not superuser, and a
/// member of the application roles with SET but without INHERIT), the
/// permalink resolver must end with exactly one routine, owned by the schema
/// owner, whose ACL is exactly the owner's own EXECUTE and the request role's
/// EXECUTE, both granted by the owner. Nothing else may execute it: not
/// PUBLIC, the platform worker, the delivery worker, maintenance, or the
/// migration login itself. A PostgreSQL REVOKE/GRANT issued by a role that is
/// not the owner degrades to a WARNING and leaves PUBLIC's default EXECUTE in
/// place, which this pins.
async fn assert_restricted_share_grant_resolver_acl(
    pool: &PgPool,
    names: &PgNames,
    migration_role: &str,
    log: &mut TestLog,
) {
    let resolver = ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let routines: Vec<(String, String)> = sqlx::query_as(
        "SELECT routine.proname::text || '(' || oidvectortypes(routine.proargtypes) || ')', \
                pg_get_userbyid(routine.proowner)::text \
         FROM pg_catalog.pg_proc routine \
         WHERE routine.pronamespace = 'public'::regnamespace AND routine.proname = $1 \
         ORDER BY 1",
    )
    .bind(resolver)
    .fetch_all(pool)
    .await
    .expect("inspect restricted share-grant resolver routines");
    assert_eq!(
        routines,
        vec![(format!("{resolver}(text, text)"), names.owner.clone())],
        "restricted migration must leave exactly one owner-owned resolver"
    );
    let signature = format!("public.{resolver}(text, text)");
    let mut acl: Vec<String> = sqlx::query_scalar(
        "SELECT (CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                      ELSE pg_get_userbyid(privilege.grantee)::text END) \
                || ':' || privilege.privilege_type \
                || ':grantor=' || pg_get_userbyid(privilege.grantor)::text \
                || CASE WHEN privilege.is_grantable THEN ':grantable' ELSE '' END \
         FROM pg_catalog.pg_proc routine \
         CROSS JOIN LATERAL aclexplode(COALESCE( \
           routine.proacl, acldefault('f', routine.proowner))) privilege \
         WHERE routine.oid = $1::regprocedure",
    )
    .bind(&signature)
    .fetch_all(pool)
    .await
    .expect("inspect restricted share-grant resolver ACL");
    acl.sort();
    let mut expected_acl = vec![
        format!("{}:EXECUTE:grantor={}", names.owner, names.owner),
        format!("{}:EXECUTE:grantor={}", names.request, names.owner),
    ];
    expected_acl.sort();
    let mut executors = Vec::new();
    for role in [
        "public",
        names.owner.as_str(),
        names.request.as_str(),
        names.worker.as_str(),
        delivery_worker.as_str(),
        names.maintenance.as_str(),
        migration_role,
    ] {
        let can: bool = sqlx::query_scalar("SELECT has_function_privilege($1, $2, 'EXECUTE')")
            .bind(role)
            .bind(&signature)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|error| panic!("inspect EXECUTE of {signature} for {role}: {error}"));
        if can {
            executors.push(role.to_owned());
        }
    }
    let mut expected_executors = vec![names.owner.clone(), names.request.clone()];
    expected_executors.sort();
    executors.sort();
    log.record(format!(
        "restricted resolver acl={acl:?} executors={executors:?}"
    ));
    assert_eq!(
        (acl, executors),
        (expected_acl, expected_executors),
        "restricted migration must leave the resolver ACL exactly owner + request EXECUTE \
         (no PUBLIC, worker, delivery worker, maintenance or migration-login EXECUTE)"
    );
}

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, `login_requests` must still converge to
/// exactly the posture the superuser migration produces: forced RLS, the two
/// tenant policies, request SELECT/INSERT/UPDATE, maintenance SELECT, and only
/// the request role's USAGE/SELECT on `login_requests_id_seq`. A GRANT or
/// REVOKE the login cannot perform would degrade to a WARNING and leave the
/// platform's broader grants in place, which this pins. Every grant must be
/// issued by the relation owner, so none is attributable to another grantor.
async fn assert_restricted_login_requests_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let posture = signed_request_tenant_posture(pool, names, "login_requests").await;
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT relation.relname::text || ':' || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid IN ('public.login_requests'::regclass, \
                                'public.login_requests_id_seq'::regclass) \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted login_requests grantors");
    log.record(format!(
        "restricted login_requests posture={posture} foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (posture, foreign_grantors),
        (expected_login_requests_posture(names), Vec::<String>::new()),
        "restricted migration must leave login_requests at the exact converged posture"
    );
}

#[tokio::test]
async fn migrator_reconciles_delivery_role_as_restricted_createrole_principal() {
    let mut log =
        TestLog::new("migrator_reconciles_delivery_role_as_restricted_createrole_principal");
    let admin_url = required_postgres_url(&log);
    let suffix = uniq();
    let database = format!("ahmigrate_restricted_role_{suffix}");
    let migration_role = format!("ahmigrate_owner_{suffix}");
    let names = platform_names_in_product_schema(&suffix);
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");

    let cluster_admin = admin_pool(&admin_url).await;
    sqlx::raw_sql(&format!(
        "CREATE ROLE {migration_role} LOGIN PASSWORD 'migrationpw' \
           CREATEROLE NOSUPERUSER NOCREATEDB NOREPLICATION NOBYPASSRLS"
    ))
    .execute(&cluster_admin)
    .await
    .expect("create production-shaped migration principal");
    sqlx::raw_sql(&format!(
        "CREATE DATABASE {database} OWNER {migration_role}"
    ))
    .execute(&cluster_admin)
    .await
    .expect("create migration-owned database");
    cluster_admin.close().await;
    let drift_role = format!("delivery_drift_{suffix}");
    // A failing assertion must not leave this fixture's owner in the shared
    // crypto executor (every later migration in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone(), migration_role.clone()],
        released: false,
    };

    let url = url_with_database(&admin_url, &database);
    let bootstrap = admin_pool(&url).await;
    sqlx::raw_sql(&format!(
        "DO $bootstrap$ \
         BEGIN \
           IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{}') THEN \
             CREATE ROLE {} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
           END IF; \
         END $bootstrap$; \
         CREATE ROLE {} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
         CREATE ROLE {} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
         CREATE ROLE {} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
         CREATE ROLE {} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
         GRANT {} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {} TO {} WITH ADMIN FALSE, SET TRUE, INHERIT TRUE; \
         CREATE SCHEMA IF NOT EXISTS {}; \
         CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA {}; \
         REVOKE ALL ON SCHEMA {} FROM PUBLIC; \
         GRANT USAGE ON SCHEMA {} TO {}; \
         REVOKE ALL ON FUNCTION {}.hmac(BYTEA, BYTEA, TEXT) FROM PUBLIC; \
         GRANT EXECUTE ON FUNCTION {}.hmac(BYTEA, BYTEA, TEXT) TO {}",
        names.crypto_executor,
        names.crypto_executor,
        names.owner,
        names.request,
        names.worker,
        names.maintenance,
        names.owner,
        names.request,
        names.worker,
        names.maintenance,
        names.crypto_executor,
        names.owner,
        names.crypto_schema,
        names.crypto_schema,
        names.crypto_schema,
        names.crypto_schema,
        names.crypto_executor,
        names.crypto_schema,
        names.crypto_schema,
        names.crypto_executor,
    ))
    .execute(&bootstrap)
    .await
    .expect("bootstrap externally owned production role and crypto foundation");

    let mut restricted_url = url::Url::parse(&url).expect("parse migration database URL");
    restricted_url.set_username(&migration_role).expect("set migration principal");
    restricted_url
        .set_password(Some("migrationpw"))
        .expect("set migration password");
    let restricted_url = restricted_url.to_string();
    let config = || MigrationConfig {
        migration_database_url: restricted_url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(config())
        .await
        .expect("restricted CREATEROLE migration principal must converge the delivery role");
    log.record("restricted migration created and converged the safe delivery role");
    assert_restricted_share_grant_resolver_acl(&bootstrap, &names, &migration_role, &mut log).await;
    assert_restricted_login_requests_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_executor_policy_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_unserved_tenant_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_snapshot_and_image_gc_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_resource_intents_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_resource_branches_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_workspaces_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_executor_features_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_gateway_control_plane_posture(&bootstrap, &names, &mut log).await;
    // A hosted branch committed before `resource_branches.owner_org_id`
    // existed: NULL owner, its only intent owned by one organization. The
    // re-run below adopts it as the restricted, non-superuser owner, whom
    // FORCE ROW LEVEL SECURITY would otherwise bind (see the owner probe).
    let adopted_org = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) \
         VALUES ($1::uuid, 'restricted-adopt', $1, 'active')",
    )
    .bind(&adopted_org)
    .execute(&bootstrap)
    .await
    .expect("seed the adopting organization as the superuser");
    sqlx::query(
        "INSERT INTO resource_branches (id, created_at, last_seen) \
         VALUES ('restricted-legacy', 't', 't')",
    )
    .execute(&bootstrap)
    .await
    .expect("seed a pre-owner branch as the superuser");
    sqlx::query(
        "INSERT INTO resource_intents (id, branch_id, provider, resource_kind, planned_name, \
             idempotency_token, state, created_at, last_seen, owner_org_id) \
         VALUES ('restricted-legacy-intent', 'restricted-legacy', 'agentharborfs-branch', \
                 'branch', 'plan', 'restricted-token', 'running', 't', 't', $1::uuid)",
    )
    .bind(&adopted_org)
    .execute(&bootstrap)
    .await
    .expect("seed the pre-owner branch's owned intent as the superuser");

    // The migration login owns the forced relations but is no superuser, so
    // FORCE binds it too: its statements are subject to the tenant policy,
    // and the platform does not let the migration login execute the policy's
    // `current_org_id()`, so every read and write fails closed rather than
    // bypassing isolation. A durable-HA store opened as the relation owner on a converged
    // hosted database would therefore fail, which is why the HA fixtures run
    // as a superuser or on a genesis-only database.
    let owner_probe_org = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO shards (cell_id, shard_id, org_id, partition_id) \
         VALUES ('cell', 'owner-probe', $1, '0')",
    )
    .bind(&owner_probe_org)
    .execute(&bootstrap)
    .await
    .expect("seed a shard row as the superuser");
    let owner = admin_pool(&restricted_url).await;
    let owner_is_plain: (bool, bool) = sqlx::query_as(
        "SELECT role.rolsuper OR role.rolbypassrls, \
                pg_get_userbyid(relation.relowner) = current_user \
         FROM pg_catalog.pg_roles role, pg_catalog.pg_class relation \
         WHERE role.rolname = current_user AND relation.oid = 'public.shards'::regclass",
    )
    .fetch_one(&owner)
    .await
    .expect("inspect the owner probe identity");
    let owner_read = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM shards")
        .fetch_one(&owner)
        .await;
    let owner_insert = sqlx::query(
        "INSERT INTO shards (cell_id, shard_id, org_id, partition_id) \
         VALUES ('cell', 'owner-insert-probe', $1, '0')",
    )
    .bind(&owner_probe_org)
    .execute(&owner)
    .await
    .map(|done| done.rows_affected());
    owner.close().await;
    let owner_error = |result: Result<String, sqlx::Error>| match result {
        Ok(value) => format!("ok:{value}"),
        Err(error) => error
            .as_database_error()
            .map(|error| error.message().to_string())
            .unwrap_or_else(|| error.to_string()),
    };
    let owner_force = format!(
        "privileged={} owns={} read={} insert={}",
        owner_is_plain.0,
        owner_is_plain.1,
        owner_error(owner_read.map(|count| count.to_string())),
        owner_error(owner_insert.map(|rows| rows.to_string()))
    );
    log.record(format!("restricted owner under FORCE: {owner_force}"));
    assert_eq!(
        owner_force,
        "privileged=false owns=true read=permission denied for function current_org_id \
         insert=permission denied for function current_org_id",
        "FORCE must bind the non-superuser relation owner"
    );
    sqlx::query("DELETE FROM shards WHERE shard_id = 'owner-probe'")
        .execute(&bootstrap)
        .await
        .expect("remove the owner probe row");

    let creator_edge_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_auth_members membership \
         JOIN pg_roles granted ON granted.oid = membership.roleid \
         JOIN pg_roles member ON member.oid = membership.member \
         JOIN pg_roles grantor ON grantor.oid = membership.grantor \
         WHERE granted.rolname = $1 AND member.rolname = $2 \
           AND membership.admin_option \
           AND NOT membership.inherit_option AND NOT membership.set_option \
           AND grantor.rolsuper",
    )
    .bind(&delivery_worker)
    .bind(&migration_role)
    .fetch_one(&bootstrap)
    .await
    .expect("inspect PostgreSQL 16 implicit creator membership");
    assert_eq!(
        creator_edge_count, 1,
        "restricted creator must retain one exact inert administrator edge"
    );

    // The executor-gateway login converges the same way: an elevated
    // existing role fails closed without being partially reconciled, and a
    // repaired one resumes.
    sqlx::raw_sql(&format!("ALTER ROLE {gateway} BYPASSRLS"))
        .execute(&bootstrap)
        .await
        .expect("inject unsafe gateway-role posture");
    assert_eq!(
        run_migration(config()).await,
        Err(MigrationError::PlatformMigration),
        "an elevated existing executor gateway role must fail closed"
    );
    sqlx::raw_sql(&format!("ALTER ROLE {gateway} NOBYPASSRLS"))
        .execute(&bootstrap)
        .await
        .expect("repair the gateway role as administrator");

    sqlx::raw_sql(&format!(
        "CREATE ROLE {drift_role} NOLOGIN NOSUPERUSER NOBYPASSRLS \
           NOCREATEDB NOCREATEROLE NOREPLICATION; \
         ALTER ROLE {delivery_worker} BYPASSRLS"
    ))
    .execute(&bootstrap)
    .await
    .expect("inject unsafe delivery-role posture");
    let restricted = admin_pool(&restricted_url).await;
    sqlx::raw_sql(&format!(
        "GRANT {delivery_worker} TO {drift_role} \
           WITH ADMIN FALSE, SET TRUE, INHERIT TRUE; \
         GRANT {gateway} TO {drift_role} WITH ADMIN FALSE, SET TRUE, INHERIT TRUE"
    ))
    .execute(&restricted)
    .await
    .expect("inject creator-revocable delivery and gateway member drift");
    restricted.close().await;
    assert_eq!(
        run_migration(config()).await,
        Err(MigrationError::PlatformMigration),
        "an elevated existing delivery role must fail closed"
    );
    let hostile_posture: (bool, i64) = sqlx::query_as(
        "SELECT role.rolbypassrls, \
                (SELECT COUNT(*) FROM pg_auth_members membership \
                 JOIN pg_roles member ON member.oid = membership.member \
                 WHERE membership.roleid = role.oid AND member.rolname = $2) \
         FROM pg_roles role WHERE role.rolname = $1",
    )
    .bind(&delivery_worker)
    .bind(&drift_role)
    .fetch_one(&bootstrap)
    .await
    .expect("inspect rejected unsafe delivery role");
    assert_eq!(
        hostile_posture,
        (true, 1),
        "rejected unsafe posture must not be partially reconciled"
    );

    sqlx::raw_sql(&format!("ALTER ROLE {delivery_worker} NOBYPASSRLS"))
        .execute(&bootstrap)
        .await
        .expect("repair hostile privileged bit as administrator");
    run_migration(config())
        .await
        .expect("restricted migration must resume after external privilege repair");
    // A re-run replaces the resolver; its ACL must converge identically.
    assert_restricted_share_grant_resolver_acl(&bootstrap, &names, &migration_role, &mut log).await;
    assert_restricted_login_requests_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_executor_policy_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_unserved_tenant_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_snapshot_and_image_gc_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_resource_intents_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_resource_branches_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_workspaces_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_executor_features_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_gateway_control_plane_posture(&bootstrap, &names, &mut log).await;
    assert_restricted_instance_leases_posture(&bootstrap, &names, &mut log).await;
    let adopted: Option<String> = sqlx::query_scalar(
        "SELECT owner_org_id::text FROM resource_branches WHERE id = 'restricted-legacy'",
    )
    .fetch_one(&bootstrap)
    .await
    .expect("inspect the adopted branch owner");
    log.record(format!("restricted adoption owner={adopted:?}"));
    assert_eq!(
        adopted,
        Some(adopted_org.clone()),
        "the restricted migration owner must adopt the pre-owner branch for its intents' org"
    );
    let exact_posture: (bool, bool, i64, i64, i64) = sqlx::query_as(
        "SELECT role.rolcanlogin AND role.rolinherit \
                  AND NOT role.rolsuper AND NOT role.rolcreatedb \
                  AND NOT role.rolcreaterole AND NOT role.rolreplication \
                  AND NOT role.rolbypassrls, \
                migration.rolcreaterole AND NOT migration.rolsuper \
                  AND NOT migration.rolbypassrls AND NOT migration.rolreplication, \
                (SELECT COUNT(*) FROM pg_auth_members membership \
                 JOIN pg_roles parent ON parent.oid = membership.roleid \
                 WHERE membership.member = role.oid AND parent.rolname = $3 \
                   AND NOT membership.admin_option \
                   AND membership.inherit_option AND membership.set_option), \
                (SELECT COUNT(*) FROM pg_auth_members membership \
                 WHERE membership.member = role.oid OR membership.roleid = role.oid), \
                (SELECT COUNT(*) FROM pg_auth_members membership \
                 JOIN pg_roles member ON member.oid = membership.member \
                 JOIN pg_roles grantor ON grantor.oid = membership.grantor \
                 WHERE membership.roleid = role.oid AND member.rolname = $2 \
                   AND membership.admin_option \
                   AND NOT membership.inherit_option AND NOT membership.set_option \
                   AND grantor.rolsuper) \
         FROM pg_roles role CROSS JOIN pg_roles migration \
         WHERE role.rolname = $1 AND migration.rolname = $2",
    )
    .bind(&delivery_worker)
    .bind(&migration_role)
    .bind(&names.worker)
    .fetch_one(&bootstrap)
    .await
    .expect("inspect exact restricted migration result");
    assert_eq!(exact_posture, (true, true, 1, 2, 1));
    // The gateway login: no parent at all, NOINHERIT, every privileged bit
    // off, and only the one inert creator edge as a member (the injected
    // drift member is gone).
    let gateway_posture: (bool, i64, i64) = sqlx::query_as(
        "SELECT role.rolcanlogin AND NOT role.rolinherit \
                  AND NOT role.rolsuper AND NOT role.rolcreatedb \
                  AND NOT role.rolcreaterole AND NOT role.rolreplication \
                  AND NOT role.rolbypassrls, \
                (SELECT COUNT(*) FROM pg_auth_members membership \
                 WHERE membership.member = role.oid OR membership.roleid = role.oid), \
                (SELECT COUNT(*) FROM pg_auth_members membership \
                 JOIN pg_roles member ON member.oid = membership.member \
                 JOIN pg_roles grantor ON grantor.oid = membership.grantor \
                 WHERE membership.roleid = role.oid AND member.rolname = $2 \
                   AND membership.admin_option \
                   AND NOT membership.inherit_option AND NOT membership.set_option \
                   AND grantor.rolsuper) \
         FROM pg_roles role WHERE role.rolname = $1",
    )
    .bind(&gateway)
    .bind(&migration_role)
    .fetch_one(&bootstrap)
    .await
    .expect("inspect exact restricted gateway role");
    assert_eq!(gateway_posture, (true, 1, 1));
    bootstrap.close().await;

    fixture.release().await;
}

#[tokio::test]
async fn migrator_forces_tenant_isolation_on_durable_session_delivery_operations() {
    let mut log =
        TestLog::new("migrator_forces_tenant_isolation_on_durable_session_delivery_operations");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_delivery_rls_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("migrate durable delivery table with hosted policy convergence");
    assert_no_migrator_sessions(&url).await;

    let drift = admin_pool(&url).await;
    sqlx::raw_sql(
        "CREATE POLICY stale_permissive_delivery_policy \
         ON session_delivery_operations USING (true) WITH CHECK (true); \
         CREATE POLICY stale_permissive_audit_policy \
         ON audit_events USING (true) WITH CHECK (true)",
    )
    .execute(&drift)
    .await
    .expect("seed stale permissive product policy");
    drift.close().await;
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("re-converge complete durable delivery policy set");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let posture: (bool, bool, i64, i64) = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                (SELECT COUNT(*) FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname IN ('ah_tenant_isolation', \
                                          'ah_maintenance_read', \
                                          'ah_worker_cross_org')), \
                (SELECT COUNT(*) FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid) \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         WHERE namespace.nspname = 'public' \
           AND relation.relname = 'session_delivery_operations'",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect durable delivery RLS posture");
    let audit_posture: (bool, bool, i64, i64) = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                (SELECT COUNT(*) FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid \
                   AND policy.polname IN ('ah_tenant_isolation', \
                                          'ah_maintenance_read', \
                                          'ah_session_delivery_worker')), \
                (SELECT COUNT(*) FROM pg_catalog.pg_policy policy \
                 WHERE policy.polrelid = relation.oid) \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         WHERE namespace.nspname = 'public' AND relation.relname = 'audit_events'",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect durable approval-audit RLS posture");
    let worker_role_posture: (bool, bool, i64, bool) = sqlx::query_as(
        "SELECT delivery.rolcanlogin, \
                NOT delivery.rolsuper AND NOT delivery.rolbypassrls \
                  AND NOT delivery.rolcreatedb AND NOT delivery.rolcreaterole \
                  AND delivery.rolinherit AND NOT delivery.rolreplication, \
                (SELECT COUNT(*) FROM pg_catalog.pg_auth_members membership \
                 JOIN pg_catalog.pg_roles parent ON parent.oid = membership.roleid \
                 WHERE membership.member = delivery.oid AND parent.rolname = $2 \
                   AND NOT membership.admin_option \
                   AND membership.inherit_option AND membership.set_option), \
                (NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members membership \
                             WHERE membership.roleid = delivery.oid) \
                 OR ( \
                   (SELECT COUNT(*) FROM pg_catalog.pg_auth_members membership \
                    WHERE membership.roleid = delivery.oid) = 1 \
                   AND EXISTS ( \
                     SELECT 1 FROM pg_catalog.pg_auth_members membership \
                     JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
                     WHERE membership.roleid = delivery.oid \
                       AND membership.admin_option \
                       AND NOT membership.inherit_option \
                       AND NOT membership.set_option \
                       AND grantor.rolsuper))) \
         FROM pg_catalog.pg_roles delivery WHERE delivery.rolname = $1",
    )
    .bind(&delivery_worker)
    .bind(&names.worker)
    .fetch_one(&inspect)
    .await
    .expect("inspect delivery worker login and membership direction");

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, slug) in [(&org_a, "delivery-org-a"), (&org_b, "delivery-org-b")] {
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) \
             VALUES ($1::uuid, $2, $2, 'active')",
        )
        .bind(org_id)
        .bind(format!("{slug}-{}", uniq()))
        .execute(&inspect)
        .await
        .expect("seed durable-delivery organization");
    }
    for (session_id, org_id) in [
        ("session-a", &org_a),
        ("session-b", &org_b),
        ("session-cross-org", &org_b),
    ] {
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, org_id) \
             VALUES ($1, 'running', NOW(), $2::uuid)",
        )
        .bind(session_id)
        .bind(org_id)
        .execute(&inspect)
        .await
        .expect("seed durable-delivery session");
    }
    for (path, session_id, org_id) in [
        ("seed-audit-a", "session-a", &org_a),
        ("seed-audit-b", "session-b", &org_b),
    ] {
        sqlx::query(
            "INSERT INTO audit_events \
             (org_id, session_id, timestamp, event_type, path, operation, pid, allowed, details) \
             VALUES ($1::uuid, $2, 1, 'api_access', $3, 'seed', 0, TRUE, '{}'::jsonb)",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(path)
        .execute(&inspect)
        .await
        .expect("seed cross-org approval-audit records");
    }
    for (operation_id, session_id, org_id) in [
        ("delivery-a", "session-a", &org_a),
        ("delivery-b", "session-b", &org_b),
    ] {
        sqlx::query(
            "INSERT INTO session_delivery_operations (\
                 operation_id, session_id, org_id, delivery_sequence, source_kind, \
                 message, idempotency_key, events_json, completion_json, state, created_at, updated_at) \
             VALUES ($1, $2, $3, 1, 'direct', 'prompt', 'direct:prompt', '[]', \
                     '{\"kind\":\"direct\"}', 'pending', '0', '0')",
        )
        .bind(operation_id)
        .bind(session_id)
        .bind(org_id)
        .execute(&inspect)
        .await
        .expect("seed cross-org durable operations as migration principal");
    }

    let mut request = inspect.begin().await.expect("begin request-role RLS probe");
    let mac: Vec<u8> = sqlx::query_scalar(&format!("SELECT {}.context_mac($1)", names.sec_schema))
        .bind(&org_a)
        .fetch_one(&mut *request)
        .await
        .expect("derive signed org proof");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.request))
        .execute(&mut *request)
        .await
        .expect("assume request role");
    sqlx::query(&format!(
        "SELECT {}.set_org_context($1, $2)",
        names.sec_schema
    ))
    .bind(&org_a)
    .bind(mac)
    .execute(&mut *request)
    .await
    .expect("install signed request org context");
    let visible: Vec<String> =
        sqlx::query_scalar("SELECT operation_id FROM session_delivery_operations ORDER BY 1")
            .fetch_all(&mut *request)
            .await
            .expect("query durable operations through request role");
    let request_audit_visible: Vec<String> =
        sqlx::query_scalar("SELECT path FROM audit_events ORDER BY path")
            .fetch_all(&mut *request)
            .await
            .expect("query approval audit through signed request role");
    let request_audit_insert = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, session_id, timestamp, event_type, path, operation, pid, allowed, details) \
         VALUES ($1::uuid, 'session-a', 2, 'api_access', \
                 'request-audit-a', 'suggest:approve', 0, TRUE, '{}'::jsonb)",
    )
    .bind(&org_a)
    .execute(&mut *request)
    .await;
    let cross_org_insert = sqlx::query(
        "INSERT INTO session_delivery_operations (\
             operation_id, session_id, org_id, delivery_sequence, source_kind, \
             message, idempotency_key, events_json, completion_json, state, created_at, updated_at) \
         VALUES ('delivery-cross-org', 'session-b', $1, 2, 'direct', \
                 'prompt', 'direct:prompt', '[]', '{\"kind\":\"direct\"}', 'pending', '0', '0')",
    )
    .bind(&org_b)
    .execute(&mut *request)
    .await;
    request.rollback().await.expect("rollback durable-operation RLS probe");

    let mut request = inspect.begin().await.expect("begin request-role cross-org audit probe");
    let mac: Vec<u8> = sqlx::query_scalar(&format!("SELECT {}.context_mac($1)", names.sec_schema))
        .bind(&org_a)
        .fetch_one(&mut *request)
        .await
        .expect("derive signed org proof for cross-org audit probe");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.request))
        .execute(&mut *request)
        .await
        .expect("assume request role for cross-org audit probe");
    sqlx::query(&format!(
        "SELECT {}.set_org_context($1, $2)",
        names.sec_schema
    ))
    .bind(&org_a)
    .bind(mac)
    .execute(&mut *request)
    .await
    .expect("set signed request context for cross-org audit probe");
    let request_cross_org_audit_insert = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, session_id, timestamp, event_type, path, operation, pid, allowed, details) \
         VALUES ($1::uuid, 'session-b', 2, 'api_access', \
                 'request-audit-b', 'suggest:approve', 0, TRUE, '{}'::jsonb)",
    )
    .bind(&org_b)
    .execute(&mut *request)
    .await;
    assert_eq!(posture, (true, true, 3, 3));
    assert_eq!(audit_posture, (true, true, 3, 3));
    assert_eq!(
        worker_role_posture,
        (true, true, 1, true),
        "the direct delivery login must inherit exactly the platform worker and have at most one inert bootstrap-superuser-granted creator member"
    );
    assert_eq!(visible, vec!["delivery-a".to_string()]);
    assert_eq!(request_audit_visible, vec!["seed-audit-a".to_string()]);
    assert!(
        request_audit_insert.is_ok(),
        "signed request role could not append its tenant audit: {request_audit_insert:?}"
    );
    assert!(
        request_cross_org_audit_insert.is_err(),
        "signed request role appended another tenant's audit"
    );
    assert!(
        cross_org_insert.is_err(),
        "request role wrote a durable operation for another org"
    );
    request.rollback().await.expect("rollback cross-org audit RLS probe");

    let mut worker = inspect.begin().await.expect("begin worker-role RLS probe");
    sqlx::query(&format!("SET LOCAL ROLE {delivery_worker}"))
        .execute(&mut *worker)
        .await
        .expect("assume worker role");
    let worker_visible: Vec<String> =
        sqlx::query_scalar("SELECT operation_id FROM session_delivery_operations ORDER BY 1")
            .fetch_all(&mut *worker)
            .await
            .expect("query durable operations through worker role");
    sqlx::query(
        "UPDATE session_delivery_operations SET last_error = 'worker-probe' \
         WHERE operation_id = 'delivery-b'",
    )
    .execute(&mut *worker)
    .await
    .expect("worker updates a durable operation");
    worker.rollback().await.expect("rollback worker RLS probe");

    let mut worker_insert = inspect.begin().await.expect("begin worker insert-denial probe");
    sqlx::query(&format!("SET LOCAL ROLE {delivery_worker}"))
        .execute(&mut *worker_insert)
        .await
        .expect("assume worker role for insert-denial probe");
    let worker_insert_result = sqlx::query(
        "INSERT INTO session_delivery_operations (\
             operation_id, session_id, org_id, delivery_sequence, source_kind, \
             message, idempotency_key, events_json, completion_json, state, created_at, updated_at) \
         VALUES ('delivery-worker', 'session-cross-org', $1, 1, 'direct', \
                 'prompt', 'direct:prompt', '[]', '{\"kind\":\"direct\"}', 'pending', '0', '0')",
    )
    .bind(&org_b)
    .execute(&mut *worker_insert)
    .await;
    worker_insert.rollback().await.expect("rollback worker insert-denial probe");

    let mut worker_delete = inspect.begin().await.expect("begin worker delete-denial probe");
    sqlx::query(&format!("SET LOCAL ROLE {delivery_worker}"))
        .execute(&mut *worker_delete)
        .await
        .expect("assume worker role for delete-denial probe");
    let worker_delete_result =
        sqlx::query("DELETE FROM session_delivery_operations WHERE operation_id = 'delivery-b'")
            .execute(&mut *worker_delete)
            .await;
    worker_delete.rollback().await.expect("rollback worker delete-denial probe");

    let mut worker_audit_insert =
        inspect.begin().await.expect("begin worker approval-audit insert probe");
    sqlx::query(&format!("SET LOCAL ROLE {delivery_worker}"))
        .execute(&mut *worker_audit_insert)
        .await
        .expect("assume worker role for approval-audit insert probe");
    let worker_audit_insert_result = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, session_id, timestamp, event_type, path, operation, pid, allowed, details) \
         VALUES ($1::uuid, 'session-b', 1, 'api_access', \
                 'suggest:approve:test', 'suggest:approve', 0, TRUE, '{}'::jsonb)",
    )
    .bind(&org_b)
    .execute(&mut *worker_audit_insert)
    .await;
    worker_audit_insert
        .rollback()
        .await
        .expect("rollback worker approval-audit insert probe");

    let mut worker_audit_read =
        inspect.begin().await.expect("begin worker approval-audit read-denial probe");
    sqlx::query(&format!("SET LOCAL ROLE {delivery_worker}"))
        .execute(&mut *worker_audit_read)
        .await
        .expect("assume worker role for approval-audit read-denial probe");
    let worker_audit_read_result =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_events")
            .fetch_one(&mut *worker_audit_read)
            .await;
    worker_audit_read
        .rollback()
        .await
        .expect("rollback worker approval-audit read-denial probe");

    let mut platform_worker_audit_insert = inspect
        .begin()
        .await
        .expect("begin platform worker approval-audit denial probe");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.worker))
        .execute(&mut *platform_worker_audit_insert)
        .await
        .expect("assume platform worker role for approval-audit denial probe");
    let platform_worker_audit_insert_result = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, session_id, timestamp, event_type, path, operation, pid, allowed, details) \
         VALUES ($1::uuid, 'session-b', 1, 'api_access', \
                 'suggest:approve:test', 'suggest:approve', 0, TRUE, '{}'::jsonb)",
    )
    .bind(&org_b)
    .execute(&mut *platform_worker_audit_insert)
    .await;
    platform_worker_audit_insert
        .rollback()
        .await
        .expect("rollback platform worker approval-audit denial probe");

    let mut maintenance = inspect.begin().await.expect("begin maintenance-role RLS probe");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.maintenance))
        .execute(&mut *maintenance)
        .await
        .expect("assume maintenance role");
    let maintenance_without_context: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_delivery_operations")
            .fetch_one(&mut *maintenance)
            .await
            .expect("maintenance policy defaults closed");
    let maintenance_audits_without_context: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events")
            .fetch_one(&mut *maintenance)
            .await
            .expect("maintenance approval-audit policy defaults closed");
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let maintenance_visible: Vec<String> =
        sqlx::query_scalar("SELECT operation_id FROM session_delivery_operations ORDER BY 1")
            .fetch_all(&mut *maintenance)
            .await
            .expect("query cross-org durable operations through maintenance role");
    let maintenance_audits: Vec<String> =
        sqlx::query_scalar("SELECT path FROM audit_events ORDER BY path")
            .fetch_all(&mut *maintenance)
            .await
            .expect("query cross-org audits through gated maintenance role");
    let maintenance_insert = sqlx::query(
        "INSERT INTO session_delivery_operations (\
             operation_id, session_id, org_id, delivery_sequence, source_kind, \
             message, idempotency_key, events_json, completion_json, state, created_at, updated_at) \
         VALUES ('delivery-maintenance', 'session-cross-org', $1, 1, 'direct', \
                 'prompt', 'direct:prompt', '[]', '{\"kind\":\"direct\"}', 'pending', '0', '0')",
    )
    .bind(&org_b)
    .execute(&mut *maintenance)
    .await;
    maintenance.rollback().await.expect("rollback maintenance RLS probe");

    let mut maintenance_audit_write = inspect
        .begin()
        .await
        .expect("begin maintenance approval-audit write-denial probe");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.maintenance))
        .execute(&mut *maintenance_audit_write)
        .await
        .expect("assume maintenance role for approval-audit write-denial probe");
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance_audit_write)
        .await
        .expect("enable audited maintenance context for write-denial probe");
    let maintenance_audit_insert = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, session_id, timestamp, event_type, path, operation, pid, allowed, details) \
         VALUES ($1::uuid, 'session-b', 2, 'api_access', \
                 'maintenance-audit-b', 'suggest:approve', 0, TRUE, '{}'::jsonb)",
    )
    .bind(&org_b)
    .execute(&mut *maintenance_audit_write)
    .await;
    maintenance_audit_write
        .rollback()
        .await
        .expect("rollback maintenance approval-audit write-denial probe");

    log.record(format!(
        "posture={posture:?}\naudit_posture={audit_posture:?}\n\
         worker_role_posture={worker_role_posture:?}\n\
         org_a={org_a}\norg_b={org_b}\nvisible={visible:?}\n\
         request_audit_visible={request_audit_visible:?}\n\
         request_audit_insert={request_audit_insert:?}\n\
         request_cross_org_audit_insert={request_cross_org_audit_insert:?}\n\
         cross_org_insert={cross_org_insert:?}\nworker_visible={worker_visible:?}\n\
         worker_insert_result={worker_insert_result:?}\n\
         worker_delete_result={worker_delete_result:?}\n\
         worker_audit_insert_result={worker_audit_insert_result:?}\n\
         worker_audit_read_result={worker_audit_read_result:?}\n\
         platform_worker_audit_insert_result={platform_worker_audit_insert_result:?}\n\
         maintenance_without_context={maintenance_without_context}\n\
         maintenance_audits_without_context={maintenance_audits_without_context}\n\
         maintenance_visible={maintenance_visible:?}\n\
         maintenance_audits={maintenance_audits:?}\n\
         maintenance_insert={maintenance_insert:?}\n\
         maintenance_audit_insert={maintenance_audit_insert:?}"
    ));
    assert_eq!(
        worker_visible,
        vec!["delivery-a".to_string(), "delivery-b".to_string()]
    );
    assert!(
        worker_insert_result.is_err(),
        "background worker must not be able to invent journal operations"
    );
    assert!(
        worker_delete_result.is_err(),
        "background worker must not be able to erase journal evidence"
    );
    assert!(
        worker_audit_insert_result.is_ok(),
        "direct delivery worker must append approval audit: {worker_audit_insert_result:?}"
    );
    assert!(
        worker_audit_read_result.is_err(),
        "direct delivery worker audit authority must remain write-only"
    );
    assert!(
        platform_worker_audit_insert_result.is_err(),
        "platform worker must not inherit product approval-audit authority"
    );
    assert_eq!(maintenance_without_context, 0);
    assert_eq!(maintenance_audits_without_context, 0);
    assert_eq!(
        maintenance_visible,
        vec!["delivery-a".to_string(), "delivery-b".to_string()]
    );
    assert_eq!(
        maintenance_audits,
        vec!["seed-audit-a".to_string(), "seed-audit-b".to_string()]
    );
    assert!(
        maintenance_insert.is_err(),
        "maintenance role must remain SELECT-only even with audited context"
    );
    assert!(
        maintenance_audit_insert.is_err(),
        "maintenance role must not append approval audit even with audited context"
    );
    inspect.close().await;

    log.record("durable delivery operations enforce signed tenant isolation");
    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
}

/// The four session-supervision ledger relations, with the key column each
/// probe reads back and a minimal row shape accepted by the genesis schema.
/// `$1` binds the row key and `$2` the owning organization.
const SESSION_SUPERVISION_LEDGER_TABLES: &[(&str, &str, &str)] = &[
    (
        "executor_session_assignments",
        "assignment_id",
        "INSERT INTO executor_session_assignments (assignment_id, org_id, session_id, \
             executor_id, profile_generation, execution_epoch, assignment_state, \
             resource_intent_ids_json, assignment_json, created_at, updated_at) \
         VALUES ($1, $2::uuid, $1, 'executor', 0, 0, 'intended', '[]', '{}', '0', '0')",
    ),
    (
        "session_continuation_operations",
        "operation_id",
        "INSERT INTO session_continuation_operations (operation_id, org_id, source_session_id, \
             source_execution_epoch, operation_kind, operation_state, initiator_json, \
             target_profile_generation, target_profile_json, operation_json, \
             root_idempotency_key, created_at, updated_at) \
         VALUES ($1, $2::uuid, $1, 0, 'profile_transition', 'preflight', '{}', 0, '{}', '{}', \
                 $1, '0', '0')",
    ),
    (
        "session_obligations",
        "obligation_id",
        "INSERT INTO session_obligations (obligation_id, org_id, session_id, launch_surface_id, \
             management_mode, desired_progress, observed_execution, admitted_at, updated_at) \
         VALUES ($1, $2::uuid, $1, 'test:ledger-rls', 'legacy_unmanaged', 'suspended', \
                 'absent', '0', '0')",
    ),
    (
        "session_recovery_attempts",
        "recovery_attempt_id",
        "INSERT INTO session_recovery_attempts (recovery_attempt_id, org_id, session_id, \
             execution_epoch, attempt_number, cause, state, effect_idempotency_key, \
             created_at, updated_at) \
         VALUES ($1, $2::uuid, $1, 0, 1, 'agent_crash', 'planned', $1, '0', '0')",
    ),
];

/// Begin a transaction that acts exactly like a signed hosted request: the
/// restricted request role with a verified organization context.
async fn signed_request_transaction(
    pool: &PgPool,
    names: &PgNames,
    org_id: &str,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut transaction = pool.begin().await.expect("begin signed request probe");
    let mac: Vec<u8> = sqlx::query_scalar(&format!("SELECT {}.context_mac($1)", names.sec_schema))
        .bind(org_id)
        .fetch_one(&mut *transaction)
        .await
        .expect("derive signed org proof");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.request))
        .execute(&mut *transaction)
        .await
        .expect("assume request role");
    sqlx::query(&format!(
        "SELECT {}.set_org_context($1, $2)",
        names.sec_schema
    ))
    .bind(org_id)
    .bind(mac)
    .execute(&mut *transaction)
    .await
    .expect("install signed request org context");
    transaction
}

/// Begin a transaction as one NOLOGIN/LOGIN serving role without org context.
async fn role_transaction(pool: &PgPool, role: &str) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut transaction = pool.begin().await.expect("begin role probe");
    sqlx::query(&format!("SET LOCAL ROLE {role}"))
        .execute(&mut *transaction)
        .await
        .expect("assume serving role");
    transaction
}

#[tokio::test]
async fn migrator_forces_tenant_isolation_on_session_supervision_ledgers() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_session_supervision_ledgers");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_ledger_rls_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_ledger_drift_{}", uniq());

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("migrate session-supervision ledgers with hosted policy convergence");
    assert_no_migrator_sessions(&url).await;

    // Seed the drift an older rollout or a manual repair could leave behind:
    // RLS switched off, a stale permissive policy that would OR around tenant
    // isolation, and direct grants to PUBLIC, an unknown role, the platform
    // worker and excess request authority.
    let drift = admin_pool(&url).await;
    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&drift)
        .await
        .expect("create stale ledger grantee");
    for (table, _, _) in SESSION_SUPERVISION_LEDGER_TABLES {
        sqlx::raw_sql(&format!(
            "ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY; \
             ALTER TABLE {table} DISABLE ROW LEVEL SECURITY; \
             CREATE POLICY stale_permissive_ledger_policy ON {table} \
               USING (true) WITH CHECK (true); \
             GRANT ALL ON TABLE {table} TO {drift_role}; \
             GRANT SELECT ON TABLE {table} TO PUBLIC; \
             GRANT SELECT, INSERT ON TABLE {table} TO {worker}; \
             GRANT DELETE, TRUNCATE ON TABLE {table} TO {request}",
            worker = names.worker,
            request = names.request,
        ))
        .execute(&drift)
        .await
        .unwrap_or_else(|error| panic!("seed ledger drift on {table}: {error}"));
    }
    drift.close().await;
    // Keep the result: when a ledger is missing from the pre-platform pass,
    // the platform's exact worker-authority audit refuses the drift, and the
    // posture comparison below names the relation that was not converged.
    let reconverged = run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await;
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let mut posture = Vec::new();
    for (table, _, _) in SESSION_SUPERVISION_LEDGER_TABLES {
        let (enabled, forced, tenant_policy_exact): (bool, bool, bool) = sqlx::query_as(
            "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                    EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                      WHERE policy.polrelid = relation.oid \
                        AND policy.polname = 'ah_tenant_isolation' \
                        AND policy.polcmd = '*' AND policy.polpermissive \
                        AND policy.polroles = '{0}'::oid[] \
                        AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                            = format('org_id::text=%s.current_org_id', $2::text) \
                        AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), \
                                      ' ()', '') \
                            = format('org_id::text=%s.current_org_id', $2::text)) \
             FROM pg_catalog.pg_class relation \
             JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
             WHERE namespace.nspname = 'public' AND relation.relname = $1",
        )
        .bind(table)
        .bind(&names.sec_schema)
        .fetch_one(&inspect)
        .await
        .unwrap_or_else(|error| panic!("inspect ledger RLS posture of {table}: {error}"));
        let mut policies: Vec<String> = sqlx::query_scalar(
            "SELECT policy.polname::text FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = format('public.%I', $1::text)::regclass",
        )
        .bind(table)
        .fetch_all(&inspect)
        .await
        .unwrap_or_else(|error| panic!("inspect ledger policies of {table}: {error}"));
        policies.sort();
        let mut acl: Vec<String> = sqlx::query_scalar(
            "SELECT (CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                          ELSE pg_get_userbyid(privilege.grantee)::text END) \
                    || ':' || privilege.privilege_type \
                    || CASE WHEN privilege.is_grantable THEN ':grantable' ELSE '' END \
             FROM pg_catalog.pg_class relation \
             CROSS JOIN LATERAL aclexplode(COALESCE( \
               relation.relacl, acldefault('r', relation.relowner))) privilege \
             WHERE relation.oid = format('public.%I', $1::text)::regclass \
               AND privilege.grantee <> relation.relowner",
        )
        .bind(table)
        .fetch_all(&inspect)
        .await
        .unwrap_or_else(|error| panic!("inspect ledger ACL of {table}: {error}"));
        acl.sort();
        posture.push(format!(
            "{table}: enabled={enabled} forced={forced} policies={policies:?} \
             tenant_policy_exact={tenant_policy_exact} acl={acl:?}"
        ));
    }
    let mut expected_acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
        format!("{}:UPDATE", names.request),
    ];
    expected_acl.sort();
    let expected_policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    let expected_posture = SESSION_SUPERVISION_LEDGER_TABLES
        .iter()
        .map(|(table, _, _)| {
            format!(
                "{table}: enabled=true forced=true policies={expected_policies:?} \
                 tenant_policy_exact=true acl={expected_acl:?}"
            )
        })
        .collect::<Vec<_>>();
    log.record(format!("reconverged={reconverged:?} posture={posture:#?}"));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, slug) in [(&org_a, "ledger-org-a"), (&org_b, "ledger-org-b")] {
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES ($1::uuid, $2, $2, 'active')",
        )
        .bind(org_id)
        .bind(format!("{slug}-{}", uniq()))
        .execute(&inspect)
        .await
        .expect("seed ledger organization");
    }
    for (table, _, insert) in SESSION_SUPERVISION_LEDGER_TABLES {
        for (key, org_id) in [("ledger-a", &org_a), ("ledger-b", &org_b)] {
            sqlx::query(insert)
                .bind(key)
                .bind(org_id)
                .execute(&inspect)
                .await
                .unwrap_or_else(|error| panic!("seed {key} into {table}: {error}"));
        }
    }

    let mut observed = Vec::new();
    for (table, key_column, insert) in SESSION_SUPERVISION_LEDGER_TABLES {
        let select = format!("SELECT {key_column} FROM {table} ORDER BY 1");

        let mut request = signed_request_transaction(&inspect, &names, &org_a).await;
        let request_visible: Vec<String> = sqlx::query_scalar(&select)
            .fetch_all(&mut *request)
            .await
            .unwrap_or_else(|error| panic!("signed request read of {table}: {error}"));
        let own_insert = sqlx::query(insert)
            .bind("ledger-a-request")
            .bind(&org_a)
            .execute(&mut *request)
            .await
            .map(|_| ());
        request.rollback().await.expect("rollback signed request read probe");

        let mut request = signed_request_transaction(&inspect, &names, &org_a).await;
        let cross_org_insert = sqlx::query(insert)
            .bind("ledger-b-request")
            .bind(&org_b)
            .execute(&mut *request)
            .await
            .map(|_| ());
        request.rollback().await.expect("rollback cross-org insert probe");

        let mut request = signed_request_transaction(&inspect, &names, &org_a).await;
        let cross_org_update = sqlx::query(&format!(
            "UPDATE {table} SET updated_at = 'request-probe' WHERE org_id = $1::uuid"
        ))
        .bind(&org_b)
        .execute(&mut *request)
        .await
        .map(|done| done.rows_affected());
        request.rollback().await.expect("rollback cross-org update probe");

        let mut request = signed_request_transaction(&inspect, &names, &org_a).await;
        let request_delete = sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&mut *request)
            .await
            .map(|done| done.rows_affected());
        request.rollback().await.expect("rollback request delete probe");

        let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
        let maintenance_without_context: Vec<String> = sqlx::query_scalar(&select)
            .fetch_all(&mut *maintenance)
            .await
            .unwrap_or_else(|error| panic!("closed maintenance read of {table}: {error}"));
        sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
            .execute(&mut *maintenance)
            .await
            .expect("enable audited maintenance context");
        let maintenance_visible: Vec<String> = sqlx::query_scalar(&select)
            .fetch_all(&mut *maintenance)
            .await
            .unwrap_or_else(|error| panic!("gated maintenance read of {table}: {error}"));
        let maintenance_insert = sqlx::query(insert)
            .bind("ledger-maintenance")
            .bind(&org_b)
            .execute(&mut *maintenance)
            .await
            .map(|_| ());
        maintenance.rollback().await.expect("rollback maintenance probe");

        let mut platform_worker = role_transaction(&inspect, &names.worker).await;
        let platform_worker_read =
            sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *platform_worker).await;
        platform_worker.rollback().await.expect("rollback platform worker probe");

        let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
        let delivery_worker_read =
            sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *direct_worker).await;
        direct_worker.rollback().await.expect("rollback delivery worker probe");

        observed.push(format!(
            "{table}: request_visible={request_visible:?} own_insert_ok={} \
             cross_org_insert_denied={} cross_org_update={cross_org_update:?} \
             request_delete_denied={} maintenance_without_context={maintenance_without_context:?} \
             maintenance_visible={maintenance_visible:?} maintenance_insert_denied={} \
             platform_worker_denied={} delivery_worker_denied={}",
            own_insert.is_ok(),
            cross_org_insert.is_err(),
            request_delete.is_err(),
            maintenance_insert.is_err(),
            platform_worker_read.is_err(),
            delivery_worker_read.is_err(),
        ));
        log.record(format!(
            "{table}: own_insert={own_insert:?} cross_org_insert={cross_org_insert:?} \
             request_delete={request_delete:?} maintenance_insert={maintenance_insert:?} \
             platform_worker_read={platform_worker_read:?} \
             delivery_worker_read={delivery_worker_read:?}"
        ));
    }
    let expected_observed = SESSION_SUPERVISION_LEDGER_TABLES
        .iter()
        .map(|(table, _, _)| {
            format!(
                "{table}: request_visible=[\"ledger-a\"] own_insert_ok=true \
                 cross_org_insert_denied=true cross_org_update=Ok(0) \
                 request_delete_denied=true maintenance_without_context=[] \
                 maintenance_visible=[\"ledger-a\", \"ledger-b\"] maintenance_insert_denied=true \
                 platform_worker_denied=true delivery_worker_denied=true"
            )
        })
        .collect::<Vec<_>>();
    log.record(format!("observed={observed:#?}"));
    inspect.close().await;

    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
    let cluster_admin = admin_pool(&admin_url).await;
    sqlx::raw_sql(&format!("DROP ROLE {drift_role}"))
        .execute(&cluster_admin)
        .await
        .expect("drop stale ledger grantee");
    cluster_admin.close().await;

    assert_eq!(
        posture, expected_posture,
        "every session-supervision ledger must converge to forced tenant RLS with exactly \
         the tenant and gated maintenance policies and the exact direct ACL"
    );
    reconverged.expect("re-converge session-supervision ledger policy and ACL drift");
    assert_eq!(
        observed, expected_observed,
        "session-supervision ledgers must deny cross-tenant access at the database"
    );
}

/// Test-only password for the platform request role, so probes connect AS the
/// real request login instead of a superuser `SET ROLE` surrogate.
const REQUEST_LOGIN_PASSWORD: &str = "ahmigrate_request_login_pw";

/// Connect as the actual request login: the platform's NOLOGIN request role is
/// given LOGIN and a password, as hosted credential preparation does. The pool
/// proves it is that exact non-superuser, non-BYPASSRLS principal.
async fn request_login_pool(admin: &PgPool, url: &str, names: &PgNames) -> PgPool {
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} LOGIN PASSWORD '{REQUEST_LOGIN_PASSWORD}'",
        names.request
    ))
    .execute(admin)
    .await
    .expect("give the request role a test login");
    let mut login_url = url::Url::parse(url).expect("valid database URL");
    login_url.set_username(&names.request).expect("set request login user");
    login_url
        .set_password(Some(REQUEST_LOGIN_PASSWORD))
        .expect("set request login password");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(login_url.as_str())
        .await
        .expect("connect as the request login");
    let (session_user, current_user, privileged): (String, String, bool) = sqlx::query_as(
        "SELECT session_user::text, current_user::text, role.rolsuper OR role.rolbypassrls \
         FROM pg_catalog.pg_roles role WHERE role.rolname = session_user",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect request login identity");
    assert_eq!(
        (session_user.as_str(), current_user.as_str(), privileged),
        (names.request.as_str(), names.request.as_str(), false),
        "probes must run as the restricted request login itself"
    );
    pool
}

/// Begin a transaction on the request login with the platform's signed org
/// context installed, exactly as `Database::begin_tenant_tx` does in hosted
/// serving. The proof is derived on the admin pool, which can call the
/// owner-only MAC function; the request login only presents it.
async fn signed_login_transaction(
    request: &PgPool,
    admin: &PgPool,
    names: &PgNames,
    org_id: &str,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mac: Vec<u8> = sqlx::query_scalar(&format!("SELECT {}.context_mac($1)", names.sec_schema))
        .bind(org_id)
        .fetch_one(admin)
        .await
        .expect("derive signed org proof");
    let mut transaction = request.begin().await.expect("begin signed request login probe");
    sqlx::query(&format!(
        "SELECT {}.set_org_context($1, $2)",
        names.sec_schema
    ))
    .bind(org_id)
    .bind(mac)
    .execute(&mut *transaction)
    .await
    .expect("install signed org context on the request login");
    transaction
}

/// Classify one probe result so expectations name the enforcing layer: a
/// missing grant (`permission-denied`), a policy WITH CHECK rejection
/// (`rls-denied`), or success with its value.
fn probe_outcome<T: std::fmt::Debug>(result: Result<T, sqlx::Error>) -> String {
    match result {
        Ok(value) => format!("ok:{value:?}"),
        Err(error) => {
            let message = error.to_string();
            if message.contains("permission denied") {
                "permission-denied".to_string()
            } else if message.contains("row-level security") {
                "rls-denied".to_string()
            } else {
                format!("error:{message}")
            }
        }
    }
}

/// Every table privilege PostgreSQL can grant on a relation.
const TABLE_PRIVILEGES: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "TRUNCATE",
    "REFERENCES",
    "TRIGGER",
];

/// One relation's direct ACL (owner excluded) as sorted
/// `grantee:privilege[:grantable]` strings, PUBLIC spelled out.
async fn relation_acl(pool: &PgPool, relation: &str) -> Vec<String> {
    let mut acl: Vec<String> = sqlx::query_scalar(
        "SELECT (CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                      ELSE pg_get_userbyid(privilege.grantee)::text END) \
                || ':' || privilege.privilege_type \
                || CASE WHEN privilege.is_grantable THEN ':grantable' ELSE '' END \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(COALESCE(relation.relacl, acldefault( \
           CASE WHEN relation.relkind = 'S' THEN 's' ELSE 'r' END::\"char\", \
           relation.relowner))) privilege \
         WHERE relation.oid = $1::text::regclass AND privilege.grantee <> relation.relowner",
    )
    .bind(relation)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect ACL of {relation}: {error}"));
    acl.sort();
    acl
}

/// Effective table privileges `role` holds on `relation` (direct, inherited or
/// through PUBLIC), plus whether it holds any column-level privilege.
async fn effective_table_privileges(pool: &PgPool, role: &str, relation: &str) -> String {
    let privileges: Vec<String> = sqlx::query_scalar(
        "SELECT privilege FROM unnest($3::text[]) WITH ORDINALITY AS listed(privilege, position) \
         WHERE has_table_privilege($1, $2::text::regclass, privilege) ORDER BY position",
    )
    .bind(role)
    .bind(relation)
    .bind(TABLE_PRIVILEGES)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect {role} privileges on {relation}: {error}"));
    let column_access: bool = sqlx::query_scalar(
        "SELECT has_any_column_privilege($1, $2::text::regclass, \
                                         'SELECT, INSERT, UPDATE, REFERENCES')",
    )
    .bind(role)
    .bind(relation)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect {role} column access on {relation}: {error}"));
    format!("{privileges:?} column_access={column_access}")
}

/// `start_token_uses` posture: RLS flags, policy names, exact direct ACL and
/// the request login's effective authority.
async fn start_token_uses_posture(pool: &PgPool, names: &PgNames) -> String {
    let (enabled, forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
         WHERE oid = 'public.start_token_uses'::regclass",
    )
    .fetch_one(pool)
    .await
    .expect("inspect start_token_uses RLS flags");
    let policies: Vec<String> = sqlx::query_scalar(
        "SELECT polname::text FROM pg_catalog.pg_policy \
         WHERE polrelid = 'public.start_token_uses'::regclass ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect start_token_uses policies");
    format!(
        "enabled={enabled} forced={forced} policies={policies:?} acl={:?} request={}",
        relation_acl(pool, "public.start_token_uses").await,
        effective_table_privileges(pool, &names.request, "public.start_token_uses").await,
    )
}

/// `start_token_uses` is the platform worker-direct JTI anti-replay relation:
/// deliberately outside org RLS and used only by `DbJtiSeenSet` on the
/// background worker login. Product convergence must strip every request-role
/// privilege (a request DELETE would re-enable start-token replay) and repair
/// a re-grant, while leaving the worker's exact direct grant, maintenance's
/// platform SELECT and the RLS-off state exactly as the platform set them.
#[tokio::test]
async fn migrator_revokes_request_role_from_start_token_uses() {
    let mut log = TestLog::new("migrator_revokes_request_role_from_start_token_uses");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_start_token_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request grant reaches the
    // product relation, so only product convergence can take it away.
    let names = platform_names_in_product_schema(&uniq());
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration())
        .await
        .expect("migrate start_token_uses with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = start_token_uses_posture(&inspect, &names).await;

    // Drift an older rollout or a manual grant could leave behind: full
    // request authority and PUBLIC read/delete the request login inherits.
    sqlx::raw_sql(&format!(
        "GRANT ALL ON TABLE start_token_uses TO {}; \
         GRANT SELECT, DELETE ON TABLE start_token_uses TO PUBLIC",
        names.request
    ))
    .execute(&inspect)
    .await
    .expect("seed start_token_uses request drift");
    let drifted = start_token_uses_posture(&inspect, &names).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = start_token_uses_posture(&inspect, &names).await;
    log.record(format!(
        "migrated={migrated}\ndrifted={drifted}\nreconverged={reconverged:?}\nrepaired={repaired}"
    ));

    let org_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO orgs (id, name, slug, status) VALUES ($1::uuid, $2, $2, 'active')")
        .bind(&org_id)
        .bind(format!("start-token-org-{}", uniq()))
        .execute(&inspect)
        .await
        .expect("seed start-token organization");
    sqlx::query("INSERT INTO start_token_uses (jti, consumed_at) VALUES ('seeded-jti', '0')")
        .execute(&inspect)
        .await
        .expect("seed consumed start-token JTI");

    let request = request_login_pool(&inspect, &url, &names).await;
    let statements = [
        ("select", "SELECT jti FROM start_token_uses"),
        (
            "insert",
            "INSERT INTO start_token_uses (jti, consumed_at) VALUES ('request-jti', '0')",
        ),
        (
            "update",
            "UPDATE start_token_uses SET consumed_at = '1' WHERE jti = 'seeded-jti'",
        ),
        (
            "delete",
            "DELETE FROM start_token_uses WHERE jti = 'seeded-jti'",
        ),
    ];
    let mut observed = Vec::new();
    for (operation, statement) in statements {
        let mut signed = signed_login_transaction(&request, &inspect, &names, &org_id).await;
        let signed_result = sqlx::query(statement)
            .execute(&mut *signed)
            .await
            .map(|done| done.rows_affected());
        signed.rollback().await.expect("rollback signed start-token probe");
        let mut unsigned = request.begin().await.expect("begin unsigned start-token probe");
        let unsigned_result = sqlx::query(statement)
            .execute(&mut *unsigned)
            .await
            .map(|done| done.rows_affected());
        unsigned.rollback().await.expect("rollback unsigned start-token probe");
        observed.push(format!(
            "request {operation}: signed={} unsigned={}",
            probe_outcome(signed_result),
            probe_outcome(unsigned_result)
        ));
    }
    // The only consumer keeps working: the worker's anti-replay insert and
    // its replay read are the exact statements `DbJtiSeenSet` issues.
    let mut worker = role_transaction(&inspect, &names.worker).await;
    let worker_insert = sqlx::query(
        "INSERT INTO start_token_uses (jti, consumed_at) VALUES ('worker-jti', '0') \
         ON CONFLICT(jti) DO NOTHING",
    )
    .execute(&mut *worker)
    .await
    .map(|done| done.rows_affected());
    let worker_replay = sqlx::query(
        "INSERT INTO start_token_uses (jti, consumed_at) VALUES ('seeded-jti', '0') \
         ON CONFLICT(jti) DO NOTHING",
    )
    .execute(&mut *worker)
    .await
    .map(|done| done.rows_affected());
    worker.rollback().await.expect("rollback worker start-token probe");
    observed.push(format!(
        "worker insert={} replay={}",
        probe_outcome(worker_insert),
        probe_outcome(worker_replay)
    ));
    let seeded_survives: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM start_token_uses WHERE jti = 'seeded-jti')",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect seeded JTI after probes");
    observed.push(format!("seeded jti survives={seeded_survives}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;

    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;

    let mut expected_acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:DELETE", names.worker),
        format!("{}:INSERT", names.worker),
        format!("{}:SELECT", names.worker),
        format!("{}:UPDATE", names.worker),
    ];
    expected_acl.sort();
    let expected_posture = format!(
        "enabled=false forced=false policies=[] acl={expected_acl:?} request=[] column_access=false"
    );
    assert_eq!(
        migrated, expected_posture,
        "full-current must leave start_token_uses worker-direct, RLS-off and with no request \
         authority"
    );
    assert_ne!(
        drifted, expected_posture,
        "the seeded drift must actually widen request authority"
    );
    reconverged.expect("re-converge start_token_uses request drift");
    assert_eq!(
        repaired, expected_posture,
        "re-running full-current must strip drifted request and PUBLIC authority again"
    );
    let denied = "signed=permission-denied unsigned=permission-denied";
    assert_eq!(
        observed,
        vec![
            format!("request select: {denied}"),
            format!("request insert: {denied}"),
            format!("request update: {denied}"),
            format!("request delete: {denied}"),
            "worker insert=ok:1 replay=ok:0".to_string(),
            "seeded jti survives=true".to_string(),
        ],
        "the request login must have no authority on start_token_uses while the worker's \
         anti-replay path keeps working"
    );
}

/// Posture of one signed-request tenant relation: RLS flags, policy names,
/// whether `ah_tenant_isolation` is the exact signed-org predicate (with the
/// `::text` cast a UUID `org_id` needs, bare for a TEXT one), the exact
/// direct ACL, the request login's effective authority, and the direct ACL of
/// every sequence the relation owns.
async fn signed_request_tenant_posture(pool: &PgPool, names: &PgNames, table: &str) -> String {
    signed_request_tenant_posture_keyed(pool, names, table, "org_id").await
}

/// [`signed_request_tenant_posture`] for a relation whose organization column
/// is `tenant_column` (`owner_org_id` on `resource_intents`).
async fn signed_request_tenant_posture_keyed(
    pool: &PgPool,
    names: &PgNames,
    table: &str,
    tenant_column: &str,
) -> String {
    let relation = format!("public.{table}");
    let (enabled, forced, tenant_policy_exact): (bool, bool, bool) = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                  WHERE policy.polrelid = relation.oid \
                    AND policy.polname = 'ah_tenant_isolation' \
                    AND policy.polcmd = '*' AND policy.polpermissive \
                    AND policy.polroles = '{0}'::oid[] \
                    AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                        IN (format('%s::text=%s.current_org_id', $3::text, $2::text), \
                            format('%s=%s.current_org_id', $3::text, $2::text)) \
                    AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), \
                                  ' ()', '') \
                        IN (format('%s::text=%s.current_org_id', $3::text, $2::text), \
                            format('%s=%s.current_org_id', $3::text, $2::text))) \
         FROM pg_catalog.pg_class relation WHERE relation.oid = $1::text::regclass",
    )
    .bind(&relation)
    .bind(&names.sec_schema)
    .bind(tenant_column)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect RLS posture of {table}: {error}"));
    let policies: Vec<String> = sqlx::query_scalar(
        "SELECT polname::text FROM pg_catalog.pg_policy \
         WHERE polrelid = $1::text::regclass ORDER BY 1",
    )
    .bind(&relation)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect policies of {table}: {error}"));
    let sequences: Vec<String> = sqlx::query_scalar(
        "SELECT sequence.oid::regclass::text \
         FROM pg_catalog.pg_depend dependency \
         JOIN pg_catalog.pg_class sequence ON sequence.oid = dependency.objid \
         WHERE dependency.classid = 'pg_catalog.pg_class'::regclass \
           AND dependency.refclassid = 'pg_catalog.pg_class'::regclass \
           AND dependency.refobjid = $1::text::regclass \
           AND dependency.deptype IN ('a', 'i') AND sequence.relkind = 'S' \
         ORDER BY 1",
    )
    .bind(&relation)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect owned sequences of {table}: {error}"));
    let mut sequence_acls = Vec::new();
    for sequence in sequences {
        let acl = relation_acl(pool, &sequence).await;
        sequence_acls.push(format!("{sequence}={acl:?}"));
    }
    format!(
        "{table}: enabled={enabled} forced={forced} policies={policies:?} \
         tenant_policy_exact={tenant_policy_exact} acl={:?} request={} sequences={sequence_acls:?}",
        relation_acl(pool, &relation).await,
        effective_table_privileges(pool, &names.request, &relation).await,
    )
}

/// `drafts` and the legacy per-session `events` log are product genesis tenant
/// tables outside the pinned platform registry. Their hosted accessors already
/// run inside the signed tenant transaction, so ah-migrate converges both to
/// the forced tenant floor: `drafts` with request CRUD, `events` read-only for
/// the request login (nothing writes it) and with no authority on its id
/// sequence. The probes run through the actual request login and prove the
/// database, not the store's own WHERE clause, isolates organizations.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_drafts_and_events() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_drafts_and_events");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_signed_tenant_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD and sequence
    // grants reach both relations, so only product convergence narrows them.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_signed_tenant_drift_{}", uniq());
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration())
        .await
        .expect("migrate drafts and events with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let mut migrated = Vec::new();
    for table in ["drafts", "events"] {
        migrated.push(signed_request_tenant_posture(&inspect, &names, table).await);
    }

    // Seed the drift an older rollout or a manual repair could leave behind:
    // RLS off, a stale permissive policy, and direct grants to PUBLIC, an
    // unknown role, the platform worker and excess request authority, plus
    // sequence authority the platform's schema-wide pass hands out.
    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    for table in ["drafts", "events"] {
        sqlx::raw_sql(&format!(
            "ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY; \
             ALTER TABLE {table} DISABLE ROW LEVEL SECURITY; \
             CREATE POLICY stale_permissive_policy ON {table} USING (true) WITH CHECK (true); \
             GRANT ALL ON TABLE {table} TO {drift_role}; \
             GRANT SELECT ON TABLE {table} TO PUBLIC; \
             GRANT SELECT, INSERT ON TABLE {table} TO {worker}; \
             GRANT ALL ON TABLE {table} TO {request}",
            worker = names.worker,
            request = names.request,
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
    }
    sqlx::raw_sql(&format!(
        "GRANT ALL ON SEQUENCE events_id_seq TO {drift_role}, PUBLIC, {worker}, {request}",
        worker = names.worker,
        request = names.request,
    ))
    .execute(&inspect)
    .await
    .expect("seed events sequence drift");
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let mut repaired = Vec::new();
    for table in ["drafts", "events"] {
        repaired.push(signed_request_tenant_posture(&inspect, &names, table).await);
    }
    log.record(format!(
        "migrated={migrated:#?}\nreconverged={reconverged:?}\nrepaired={repaired:#?}"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, key) in [(&org_a, "a"), (&org_b, "b")] {
        sqlx::raw_sql(&format!(
            "INSERT INTO orgs (id, name, slug, status) \
               VALUES ('{org_id}', 'signed-tenant-{key}', 'signed-tenant-{key}-{suffix}', 'active'); \
             INSERT INTO sessions (id, status, started_at, org_id) \
               VALUES ('session-{key}', 'running', '0', '{org_id}'); \
             INSERT INTO drafts (id, description, repository, models, org_id) \
               VALUES ('draft-{key}', 'seeded', '', '{{}}', '{org_id}'); \
             INSERT INTO events (session_id, type, org_id) \
               VALUES ('session-{key}', 'event-{key}', '{org_id}')",
            suffix = uniq(),
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed organization {key} rows: {error}"));
    }

    // Every probe runs in its own transaction on the real request login, as
    // org B (signed), as org A (signed), or with no org context at all, and is
    // rolled back so later probes see the seeded rows.
    let request = request_login_pool(&inspect, &url, &names).await;
    let draft_insert = "INSERT INTO drafts (id, description, repository, models, org_id) \
                        VALUES ($1, 'probe', '', '{}', $2::uuid)";
    let mut observed = Vec::new();
    {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let visible = sqlx::query_scalar::<_, String>("SELECT id FROM drafts ORDER BY id")
            .fetch_all(&mut *signed_b)
            .await;
        signed_b.rollback().await.expect("rollback signed draft read");
        observed.push(format!("drafts signed-b select={}", probe_outcome(visible)));
    }
    let signed_b_draft_writes = [
        (
            "update org-a row",
            "UPDATE drafts SET description = 'probe' WHERE id = 'draft-a'",
            None,
        ),
        (
            "delete org-a row",
            "DELETE FROM drafts WHERE id = 'draft-a'",
            None,
        ),
        (
            "insert for org-a",
            draft_insert,
            Some(("draft-forged-a", &org_a)),
        ),
        (
            "move own row to org-a",
            "UPDATE drafts SET org_id = $2::uuid WHERE id = $1",
            Some(("draft-b", &org_a)),
        ),
        ("insert own", draft_insert, Some(("draft-own-b", &org_b))),
        (
            "update own",
            "UPDATE drafts SET description = 'probe' WHERE id = 'draft-b'",
            None,
        ),
        (
            "delete own",
            "DELETE FROM drafts WHERE id = 'draft-b'",
            None,
        ),
    ];
    for (label, statement, binds) in signed_b_draft_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let mut query = sqlx::query(statement);
        if let Some((id, org_id)) = binds {
            query = query.bind(id).bind(org_id);
        }
        let result = query.execute(&mut *signed_b).await.map(|done| done.rows_affected());
        signed_b.rollback().await.expect("rollback signed draft write probe");
        observed.push(format!("drafts signed-b {label}={}", probe_outcome(result)));
    }
    let unsigned_draft_probes = [
        ("select", "SELECT count(*) FROM drafts", None),
        ("update", "UPDATE drafts SET description = 'probe'", None),
        ("delete", "DELETE FROM drafts", None),
        (
            "insert for org-a",
            draft_insert,
            Some(("draft-forged-u", &org_a)),
        ),
    ];
    for (label, statement, binds) in unsigned_draft_probes {
        let mut unsigned = request.begin().await.expect("begin unsigned draft probe");
        let result = if label == "select" {
            sqlx::query_scalar::<_, i64>(statement)
                .fetch_one(&mut *unsigned)
                .await
                .map(|count| count as u64)
        } else {
            let mut query = sqlx::query(statement);
            if let Some((id, org_id)) = binds {
                query = query.bind(id).bind(org_id);
            }
            query.execute(&mut *unsigned).await.map(|done| done.rows_affected())
        };
        unsigned.rollback().await.expect("rollback unsigned draft probe");
        observed.push(format!("drafts unsigned {label}={}", probe_outcome(result)));
    }

    let event_probes = [
        (
            "signed-b select",
            Some(&org_b),
            "SELECT type FROM events ORDER BY type",
        ),
        (
            "signed-a select",
            Some(&org_a),
            "SELECT type FROM events ORDER BY type",
        ),
        (
            "unsigned select",
            None,
            "SELECT type FROM events ORDER BY type",
        ),
    ];
    for (label, org_id, statement) in event_probes {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned event probe"),
        };
        let result = sqlx::query_scalar::<_, String>(statement).fetch_all(&mut *transaction).await;
        transaction.rollback().await.expect("rollback event read probe");
        observed.push(format!("events {label}={}", probe_outcome(result)));
    }
    let event_writes = [
        (
            "update org-a row",
            "UPDATE events SET type = 'probe' WHERE session_id = 'session-a'".to_string(),
        ),
        (
            "delete org-a row",
            "DELETE FROM events WHERE session_id = 'session-a'".to_string(),
        ),
        (
            "insert for org-a",
            format!(
                "INSERT INTO events (session_id, type, org_id) \
                 VALUES ('session-a', 'forged', '{org_a}')"
            ),
        ),
        (
            "insert own",
            format!(
                "INSERT INTO events (session_id, type, org_id) \
                 VALUES ('session-b', 'forged', '{org_b}')"
            ),
        ),
        ("nextval", "SELECT nextval('events_id_seq')".to_string()),
    ];
    for (label, statement) in event_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let result = sqlx::query(&statement)
            .execute(&mut *signed_b)
            .await
            .map(|done| done.rows_affected());
        signed_b.rollback().await.expect("rollback signed event write probe");
        observed.push(format!("events signed-b {label}={}", probe_outcome(result)));
    }

    // Forced RLS on `events` must not break the session FK cascade: a signed
    // org-A deletion of its own session still removes that session's events.
    {
        let mut signed_a = signed_login_transaction(&request, &inspect, &names, &org_a).await;
        let deleted = sqlx::query("DELETE FROM sessions WHERE id = 'session-a'")
            .execute(&mut *signed_a)
            .await
            .map(|done| done.rows_affected());
        let remaining = sqlx::query_scalar::<_, String>("SELECT type FROM events ORDER BY type")
            .fetch_all(&mut *signed_a)
            .await;
        signed_a.rollback().await.expect("rollback session cascade probe");
        observed.push(format!(
            "session-a signed-a delete={} then events={}",
            probe_outcome(deleted),
            probe_outcome(remaining)
        ));
    }

    for table in ["drafts", "events"] {
        let column = if table == "drafts" { "id" } else { "type" };
        let select = format!("SELECT {column} FROM {table} ORDER BY 1");
        let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
        let closed = sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *maintenance).await;
        sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
            .execute(&mut *maintenance)
            .await
            .expect("enable audited maintenance context");
        let gated = sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *maintenance).await;
        let write = sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&mut *maintenance)
            .await
            .map(|done| done.rows_affected());
        maintenance.rollback().await.expect("rollback maintenance probe");
        let mut platform_worker = role_transaction(&inspect, &names.worker).await;
        let worker_read =
            sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *platform_worker).await;
        platform_worker.rollback().await.expect("rollback platform worker probe");
        let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
        let delivery_read =
            sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *direct_worker).await;
        direct_worker.rollback().await.expect("rollback delivery worker probe");
        observed.push(format!(
            "{table} maintenance closed={} gated={} delete={} worker={} delivery_worker={}",
            probe_outcome(closed),
            probe_outcome(gated),
            probe_outcome(write),
            probe_outcome(worker_read),
            probe_outcome(delivery_read),
        ));
    }
    let intact: (String, i64, i64) = sqlx::query_as(
        "SELECT (SELECT description FROM drafts WHERE id = 'draft-a'), \
                (SELECT count(*) FROM drafts), (SELECT count(*) FROM events)",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect seeded rows after probes");
    observed.push(format!("seeded rows after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;

    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
    let cluster_admin = admin_pool(&admin_url).await;
    sqlx::raw_sql(&format!("DROP ROLE {drift_role}"))
        .execute(&cluster_admin)
        .await
        .expect("drop stale grantee");
    cluster_admin.close().await;

    let maintenance_select = format!("{}:SELECT", names.maintenance);
    let mut drafts_acl = vec![
        maintenance_select.clone(),
        format!("{}:DELETE", names.request),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
        format!("{}:UPDATE", names.request),
    ];
    drafts_acl.sort();
    let mut events_acl = vec![maintenance_select, format!("{}:SELECT", names.request)];
    events_acl.sort();
    let policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    let expected_posture = vec![
        format!(
            "drafts: enabled=true forced=true policies={policies:?} tenant_policy_exact=true \
             acl={drafts_acl:?} request=[\"SELECT\", \"INSERT\", \"UPDATE\", \"DELETE\"] \
             column_access=true sequences=[]"
        ),
        format!(
            "events: enabled=true forced=true policies={policies:?} tenant_policy_exact=true \
             acl={events_acl:?} request=[\"SELECT\"] column_access=true \
             sequences=[\"events_id_seq=[]\"]"
        ),
    ];
    assert_eq!(
        migrated, expected_posture,
        "full-current must force tenant RLS on drafts and events with the exact policies, \
         direct ACL and sequence ACL"
    );
    reconverged.expect("re-converge drafts and events policy and ACL drift");
    assert_eq!(
        repaired, expected_posture,
        "re-running full-current must repair drafts/events RLS, policy, ACL and sequence drift"
    );
    let expected_observed = vec![
        "drafts signed-b select=ok:[\"draft-b\"]",
        "drafts signed-b update org-a row=ok:0",
        "drafts signed-b delete org-a row=ok:0",
        "drafts signed-b insert for org-a=rls-denied",
        "drafts signed-b move own row to org-a=rls-denied",
        "drafts signed-b insert own=ok:1",
        "drafts signed-b update own=ok:1",
        "drafts signed-b delete own=ok:1",
        "drafts unsigned select=ok:0",
        "drafts unsigned update=ok:0",
        "drafts unsigned delete=ok:0",
        "drafts unsigned insert for org-a=rls-denied",
        "events signed-b select=ok:[\"event-b\"]",
        "events signed-a select=ok:[\"event-a\"]",
        "events unsigned select=ok:[]",
        "events signed-b update org-a row=permission-denied",
        "events signed-b delete org-a row=permission-denied",
        "events signed-b insert for org-a=permission-denied",
        "events signed-b insert own=permission-denied",
        "events signed-b nextval=permission-denied",
        "session-a signed-a delete=ok:1 then events=ok:[]",
        "drafts maintenance closed=ok:[] gated=ok:[\"draft-a\", \"draft-b\"] \
         delete=permission-denied worker=permission-denied delivery_worker=permission-denied",
        "events maintenance closed=ok:[] gated=ok:[\"event-a\", \"event-b\"] \
         delete=permission-denied worker=permission-denied delivery_worker=permission-denied",
        "seeded rows after probes=(\"seeded\", 2, 2)",
    ];
    assert_eq!(
        observed, expected_observed,
        "drafts and events must deny cross-tenant and unsigned access at the database, for the \
         real request login"
    );
}

/// Exact converged posture of `login_requests` as
/// [`signed_request_tenant_posture`] renders it: forced RLS with exactly the
/// two tenant policies, request SELECT/INSERT/UPDATE (no DELETE), maintenance
/// SELECT, and only the request role's USAGE/SELECT on the id sequence.
fn expected_login_requests_posture(names: &PgNames) -> String {
    let mut acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
        format!("{}:UPDATE", names.request),
    ];
    acl.sort();
    let mut sequence_acl = vec![
        format!("{}:SELECT", names.request),
        format!("{}:USAGE", names.request),
    ];
    sequence_acl.sort();
    let policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    format!(
        "login_requests: enabled=true forced=true policies={policies:?} \
         tenant_policy_exact=true acl={acl:?} request=[\"SELECT\", \"INSERT\", \"UPDATE\"] \
         column_access=true sequences=[{:?}]",
        format!("login_requests_id_seq={sequence_acl:?}")
    )
}

/// `login_requests` (Interactive-Login-Requests) is a product genesis tenant
/// table outside the pinned platform registry. `LoginRequestStore` runs every
/// operation in the owning org's signed tenant transaction, so ah-migrate
/// converges it to the forced tenant floor with request SELECT/INSERT/UPDATE
/// (nothing deletes a login request) and keeps only the request role's
/// USAGE/SELECT on `login_requests_id_seq`, which its inserts draw from. The
/// probes run through the actual request login and prove the database, not
/// the store's own WHERE clause, isolates organizations.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_login_requests() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_login_requests");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_login_requests_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD and sequence
    // grants reach the table, so only product convergence narrows them.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_login_requests_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration())
        .await
        .expect("migrate login_requests with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = signed_request_tenant_posture(&inspect, &names, "login_requests").await;

    // Seed the drift an older rollout or a manual repair could leave behind:
    // RLS off, a stale permissive policy, and direct grants to PUBLIC, an
    // unknown role, the platform worker and excess request authority, on the
    // table and on its id sequence.
    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    sqlx::raw_sql(&format!(
        "ALTER TABLE login_requests NO FORCE ROW LEVEL SECURITY; \
         ALTER TABLE login_requests DISABLE ROW LEVEL SECURITY; \
         CREATE POLICY stale_permissive_policy ON login_requests \
           USING (true) WITH CHECK (true); \
         GRANT ALL ON TABLE login_requests TO {drift_role}; \
         GRANT SELECT ON TABLE login_requests TO PUBLIC; \
         GRANT SELECT, INSERT ON TABLE login_requests TO {worker}; \
         GRANT ALL ON TABLE login_requests TO {request}; \
         GRANT ALL ON SEQUENCE login_requests_id_seq TO {drift_role}, PUBLIC, {worker}; \
         GRANT ALL ON SEQUENCE login_requests_id_seq TO {request} WITH GRANT OPTION",
        worker = names.worker,
        request = names.request,
    ))
    .execute(&inspect)
    .await
    .expect("seed login_requests drift");
    let drifted = signed_request_tenant_posture(&inspect, &names, "login_requests").await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = signed_request_tenant_posture(&inspect, &names, "login_requests").await;
    log.record(format!(
        "migrated={migrated}\ndrifted={drifted}\nreconverged={reconverged:?}\nrepaired={repaired}"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, key) in [(&org_a, "a"), (&org_b, "b")] {
        sqlx::raw_sql(&format!(
            "INSERT INTO orgs (id, name, slug, status) \
               VALUES ('{org_id}', 'login-org-{key}', 'login-org-{key}-{suffix}', 'active'); \
             INSERT INTO login_requests (org_id, provider, profile_path) \
               VALUES ('{org_id}', 'provider-{key}', '/managed/profiles/{key}')",
            suffix = uniq(),
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed organization {key} rows: {error}"));
    }

    // Every probe runs in its own transaction on the real request login, as
    // org B (signed) or with no org context at all, and is rolled back so
    // later probes see the seeded rows.
    let request = request_login_pool(&inspect, &url, &names).await;
    let insert = "INSERT INTO login_requests (org_id, provider, profile_path) \
                  VALUES ($1, 'probe', '/managed/profiles/probe')";
    let mut observed = Vec::new();
    for (label, org_id) in [("signed-b", Some(&org_b)), ("unsigned", None)] {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned login probe"),
        };
        let visible =
            sqlx::query_scalar::<_, String>("SELECT provider FROM login_requests ORDER BY 1")
                .fetch_all(&mut *transaction)
                .await;
        transaction.rollback().await.expect("rollback login read probe");
        observed.push(format!(
            "login_requests {label} select={}",
            probe_outcome(visible)
        ));
    }
    let signed_b_writes = [
        (
            "update org-a row",
            "UPDATE login_requests SET status = 'completed' WHERE provider = 'provider-a'",
            None,
        ),
        (
            "delete org-a row",
            "DELETE FROM login_requests WHERE provider = 'provider-a'",
            None,
        ),
        ("insert for org-a", insert, Some(&org_a)),
        (
            "move own row to org-a",
            "UPDATE login_requests SET org_id = $1 WHERE provider = 'provider-b'",
            Some(&org_a),
        ),
        ("insert own", insert, Some(&org_b)),
        (
            "update own",
            "UPDATE login_requests SET status = 'completed' WHERE provider = 'provider-b'",
            None,
        ),
        (
            "delete own",
            "DELETE FROM login_requests WHERE provider = 'provider-b'",
            None,
        ),
        ("nextval", "SELECT nextval('login_requests_id_seq')", None),
    ];
    for (label, statement, bind) in signed_b_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let mut query = sqlx::query(statement);
        if let Some(org_id) = bind {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *signed_b).await.map(|done| done.rows_affected());
        signed_b.rollback().await.expect("rollback signed login write probe");
        observed.push(format!(
            "login_requests signed-b {label}={}",
            probe_outcome(result)
        ));
    }
    let unsigned_writes = [
        (
            "update",
            "UPDATE login_requests SET status = 'completed'",
            None,
        ),
        ("delete", "DELETE FROM login_requests", None),
        ("insert for org-a", insert, Some(&org_a)),
    ];
    for (label, statement, bind) in unsigned_writes {
        let mut unsigned = request.begin().await.expect("begin unsigned login write probe");
        let mut query = sqlx::query(statement);
        if let Some(org_id) = bind {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *unsigned).await.map(|done| done.rows_affected());
        unsigned.rollback().await.expect("rollback unsigned login write probe");
        observed.push(format!(
            "login_requests unsigned {label}={}",
            probe_outcome(result)
        ));
    }

    let select = "SELECT provider FROM login_requests ORDER BY 1";
    let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
    let closed = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let gated = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    let write = sqlx::query("UPDATE login_requests SET status = 'expired'")
        .execute(&mut *maintenance)
        .await
        .map(|done| done.rows_affected());
    maintenance.rollback().await.expect("rollback maintenance probe");
    let mut platform_worker = role_transaction(&inspect, &names.worker).await;
    let worker_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *platform_worker).await;
    platform_worker.rollback().await.expect("rollback platform worker probe");
    let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
    let delivery_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *direct_worker).await;
    direct_worker.rollback().await.expect("rollback delivery worker probe");
    observed.push(format!(
        "login_requests maintenance closed={} gated={} update={} worker={} delivery_worker={}",
        probe_outcome(closed),
        probe_outcome(gated),
        probe_outcome(write),
        probe_outcome(worker_read),
        probe_outcome(delivery_read),
    ));
    let intact: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM login_requests), \
                (SELECT count(*) FROM login_requests WHERE status = 'pending')",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect seeded rows after probes");
    observed.push(format!("seeded rows after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected_posture = expected_login_requests_posture(&names);
    assert_eq!(
        migrated, expected_posture,
        "full-current must force tenant RLS on login_requests with the exact policies, direct \
         ACL and sequence ACL"
    );
    assert_ne!(
        drifted, expected_posture,
        "the seeded drift must actually change the login_requests posture"
    );
    reconverged.expect("re-converge login_requests policy, ACL and sequence drift");
    assert_eq!(
        repaired, expected_posture,
        "re-running full-current must repair login_requests RLS, policy, ACL and sequence drift"
    );
    let expected_observed = vec![
        "login_requests signed-b select=ok:[\"provider-b\"]",
        "login_requests unsigned select=ok:[]",
        "login_requests signed-b update org-a row=ok:0",
        "login_requests signed-b delete org-a row=permission-denied",
        "login_requests signed-b insert for org-a=rls-denied",
        "login_requests signed-b move own row to org-a=rls-denied",
        "login_requests signed-b insert own=ok:1",
        "login_requests signed-b update own=ok:1",
        "login_requests signed-b delete own=permission-denied",
        "login_requests signed-b nextval=ok:1",
        "login_requests unsigned update=ok:0",
        "login_requests unsigned delete=permission-denied",
        "login_requests unsigned insert for org-a=rls-denied",
        "login_requests maintenance closed=ok:[] gated=ok:[\"provider-a\", \"provider-b\"] \
         update=permission-denied worker=permission-denied delivery_worker=permission-denied",
        "seeded rows after probes=(2, 2)",
    ];
    assert_eq!(
        observed, expected_observed,
        "login_requests must deny cross-tenant and unsigned access at the database, for the \
         real request login"
    );
}

/// Exact converged posture of `cloud_image_intents`, `fs_snapshots` and
/// `image_gc_reconciliation_runs` as [`signed_request_tenant_posture`]
/// renders it: forced RLS with exactly the two tenant policies and
/// maintenance SELECT. The request role only reads the two image-GC tables
/// (their only writers are the local daemon's SQLite stores) and reads and
/// inserts timeline snapshot rows (nothing hosted updates or deletes one). Its
/// inserts draw from `fs_snapshots_id_seq`, where it holds USAGE only.
fn expected_snapshot_and_image_gc_postures(names: &PgNames) -> Vec<String> {
    let maintenance_select = format!("{}:SELECT", names.maintenance);
    let mut read_only_acl = vec![
        maintenance_select.clone(),
        format!("{}:SELECT", names.request),
    ];
    read_only_acl.sort();
    let mut snapshot_acl = vec![
        maintenance_select,
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
    ];
    snapshot_acl.sort();
    let policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    vec![
        format!(
            "cloud_image_intents: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={read_only_acl:?} request=[\"SELECT\"] \
             column_access=true sequences=[]"
        ),
        format!(
            "fs_snapshots: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={snapshot_acl:?} request=[\"SELECT\", \"INSERT\"] \
             column_access=true sequences=[{:?}]",
            format!("fs_snapshots_id_seq=[\"{}:USAGE\"]", names.request)
        ),
        format!(
            "image_gc_reconciliation_runs: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={read_only_acl:?} request=[\"SELECT\"] \
             column_access=true sequences=[]"
        ),
    ]
}

/// The relations [`expected_snapshot_and_image_gc_postures`] describes, in
/// the same order.
const SNAPSHOT_AND_IMAGE_GC_TABLES: [&str; 3] = [
    "cloud_image_intents",
    "fs_snapshots",
    "image_gc_reconciliation_runs",
];

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, the timeline snapshot and image-GC
/// tables must converge to exactly the posture the superuser migration
/// produces, with every grant (including the `fs_snapshots_id_seq`
/// grant-back) issued by the relation owner.
async fn assert_restricted_snapshot_and_image_gc_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let mut postures = Vec::new();
    for table in SNAPSHOT_AND_IMAGE_GC_TABLES {
        postures.push(signed_request_tenant_posture(pool, names, table).await);
    }
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT relation.relname::text || ':' || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid IN ('public.cloud_image_intents'::regclass, \
                                'public.fs_snapshots'::regclass, \
                                'public.fs_snapshots_id_seq'::regclass, \
                                'public.image_gc_reconciliation_runs'::regclass) \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted snapshot and image-GC grantors");
    log.record(format!(
        "restricted snapshot/image-GC postures={postures:#?} foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (postures, foreign_grantors),
        (
            expected_snapshot_and_image_gc_postures(names),
            Vec::<String>::new()
        ),
        "restricted migration must leave cloud_image_intents, fs_snapshots and \
         image_gc_reconciliation_runs at the exact converged posture"
    );
}

/// `fs_snapshots` (the REST session timeline's snapshot metadata),
/// `cloud_image_intents` and `image_gc_reconciliation_runs` (the starting-point
/// image-GC status) are product genesis tenant tables outside the pinned
/// platform registry. Their hosted accessors now run in the owning org's
/// signed tenant transaction, so ah-migrate converges all three to the forced
/// tenant floor: the request role reads and inserts timeline snapshot rows
/// (drawing ids from `fs_snapshots_id_seq` with USAGE only) and only reads
/// the two image-GC tables, which only the local daemon writes. Seeded drift
/// (RLS off or unforced, a stale permissive policy, stale table, column and
/// sequence grantees, excess request and worker grants) is repaired exactly
/// by re-running the migration. The probes run through the actual request
/// login and prove the database, not the stores' WHERE clauses, isolates
/// organizations.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_fs_snapshots_and_image_gc_tables() {
    let mut log =
        TestLog::new("migrator_forces_tenant_isolation_on_fs_snapshots_and_image_gc_tables");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_snapshot_gc_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD and sequence
    // grants reach all three, so only product convergence narrows them.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_snapshot_gc_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };
    let postures = |pool: PgPool| {
        let names = names.clone();
        async move {
            let mut postures = Vec::new();
            for table in SNAPSHOT_AND_IMAGE_GC_TABLES {
                postures.push(signed_request_tenant_posture(&pool, &names, table).await);
            }
            postures
        }
    };

    run_migration(migration())
        .await
        .expect("migrate the snapshot and image-GC tables with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = postures(inspect.clone()).await;

    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    sqlx::raw_sql(&format!(
        "ALTER TABLE fs_snapshots NO FORCE ROW LEVEL SECURITY; \
         CREATE POLICY stale_permissive_policy ON fs_snapshots USING (true) WITH CHECK (true); \
         GRANT ALL ON TABLE fs_snapshots TO {drift_role}; \
         GRANT UPDATE, DELETE ON TABLE fs_snapshots TO {request}; \
         GRANT UPDATE (metadata) ON TABLE fs_snapshots TO {drift_role}; \
         GRANT ALL ON SEQUENCE fs_snapshots_id_seq TO {drift_role}, PUBLIC, {worker}; \
         GRANT ALL ON SEQUENCE fs_snapshots_id_seq TO {request} WITH GRANT OPTION; \
         ALTER TABLE cloud_image_intents DISABLE ROW LEVEL SECURITY; \
         GRANT SELECT ON TABLE cloud_image_intents TO PUBLIC; \
         GRANT INSERT, UPDATE, DELETE ON TABLE cloud_image_intents TO {request}; \
         GRANT SELECT, INSERT ON TABLE cloud_image_intents TO {worker}; \
         ALTER TABLE image_gc_reconciliation_runs NO FORCE ROW LEVEL SECURITY; \
         ALTER TABLE image_gc_reconciliation_runs DISABLE ROW LEVEL SECURITY; \
         DROP POLICY ah_tenant_isolation ON image_gc_reconciliation_runs; \
         GRANT ALL ON TABLE image_gc_reconciliation_runs TO {request}, {drift_role}; \
         REVOKE SELECT ON TABLE image_gc_reconciliation_runs FROM {maintenance}",
        worker = names.worker,
        request = names.request,
        maintenance = names.maintenance,
    ))
    .execute(&inspect)
    .await
    .expect("seed snapshot and image-GC drift");
    let drifted = postures(inspect.clone()).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = postures(inspect.clone()).await;
    let stale_column_grants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_catalog.pg_attribute \
         WHERE attrelid = 'public.fs_snapshots'::regclass AND attacl IS NOT NULL",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect fs_snapshots column ACLs");
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}\nstale_column_grants={stale_column_grants}"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, key) in [(&org_a, "a"), (&org_b, "b")] {
        sqlx::raw_sql(&format!(
            "INSERT INTO orgs (id, name, slug, status) \
               VALUES ('{org_id}', 'gc-org-{key}', 'gc-org-{key}-{suffix}', 'active'); \
             INSERT INTO sessions (id, status, started_at, org_id) \
               VALUES ('session-{key}', 'queued', '2026-09-24T09:00:00Z', '{org_id}'); \
             INSERT INTO fs_snapshots (org_id, session_id, provider) \
               VALUES ('{org_id}', 'session-{key}', 'snapshot-{key}'); \
             INSERT INTO cloud_image_intents (org_id, logical_artifact_id, intent_json, updated_at) \
               VALUES ('{org_id}', 'intent-{key}', '{{}}', '2026-09-24T10:00:00Z'); \
             INSERT INTO image_gc_reconciliation_runs \
               (org_id, run_id, source, status, started_at, finished_at) \
               VALUES ('{org_id}', 'run-{key}', 'daemon-startup', 'succeeded', \
                       '2026-09-24T10:00:00Z', '2026-09-24T10:00:01Z')",
            suffix = uniq(),
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed organization {key} rows: {error}"));
    }

    // Every probe runs in its own transaction on the real request login, as
    // org B (signed) or with no org context at all, and is rolled back.
    let request = request_login_pool(&inspect, &url, &names).await;
    let reads = [
        (
            "fs_snapshots",
            "SELECT provider FROM fs_snapshots ORDER BY 1",
        ),
        (
            "cloud_image_intents",
            "SELECT logical_artifact_id FROM cloud_image_intents ORDER BY 1",
        ),
        (
            "image_gc_reconciliation_runs",
            "SELECT run_id FROM image_gc_reconciliation_runs ORDER BY 1",
        ),
    ];
    let mut observed = Vec::new();
    for (label, org_id) in [("signed-b", Some(&org_b)), ("unsigned", None)] {
        for (table, select) in reads {
            let mut transaction = match org_id {
                Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
                None => request.begin().await.expect("begin unsigned read probe"),
            };
            let visible =
                sqlx::query_scalar::<_, String>(select).fetch_all(&mut *transaction).await;
            transaction.rollback().await.expect("rollback read probe");
            observed.push(format!("{table} {label} select={}", probe_outcome(visible)));
        }
    }
    let snapshot_insert = "INSERT INTO fs_snapshots (org_id, session_id, provider) \
                           VALUES ($1::uuid, 'session-b', 'probe')";
    let intent_insert = "INSERT INTO cloud_image_intents \
                           (org_id, logical_artifact_id, intent_json, updated_at) \
                         VALUES ($1::uuid, 'probe', '{}', 'now')";
    let run_insert = "INSERT INTO image_gc_reconciliation_runs \
                        (org_id, run_id, source, status, started_at, finished_at) \
                      VALUES ($1::uuid, 'probe', 'daemon-startup', 'failed', 'a', 'b')";
    let signed_b_writes = [
        ("fs_snapshots insert own", snapshot_insert, Some(&org_b)),
        (
            "fs_snapshots insert for org-a",
            snapshot_insert,
            Some(&org_a),
        ),
        (
            "fs_snapshots update own",
            "UPDATE fs_snapshots SET metadata = '{}' WHERE provider = 'snapshot-b'",
            None,
        ),
        (
            "fs_snapshots delete own",
            "DELETE FROM fs_snapshots WHERE provider = 'snapshot-b'",
            None,
        ),
        (
            "fs_snapshots nextval",
            "SELECT nextval('fs_snapshots_id_seq')",
            None,
        ),
        (
            "fs_snapshots setval",
            "SELECT setval('fs_snapshots_id_seq', 1)",
            None,
        ),
        (
            "cloud_image_intents insert own",
            intent_insert,
            Some(&org_b),
        ),
        (
            "cloud_image_intents update own",
            "UPDATE cloud_image_intents SET intent_json = '[]'",
            None,
        ),
        (
            "cloud_image_intents delete own",
            "DELETE FROM cloud_image_intents",
            None,
        ),
        (
            "image_gc_reconciliation_runs insert own",
            run_insert,
            Some(&org_b),
        ),
        (
            "image_gc_reconciliation_runs update own",
            "UPDATE image_gc_reconciliation_runs SET status = 'failed'",
            None,
        ),
        (
            "image_gc_reconciliation_runs delete own",
            "DELETE FROM image_gc_reconciliation_runs",
            None,
        ),
    ];
    for (label, statement, bind) in signed_b_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let mut query = sqlx::query(statement);
        if let Some(org_id) = bind {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *signed_b).await.map(|done| done.rows_affected());
        signed_b.rollback().await.expect("rollback signed write probe");
        observed.push(format!("{label} signed-b={}", probe_outcome(result)));
    }
    let mut unsigned = request.begin().await.expect("begin unsigned write probe");
    let unsigned_insert = sqlx::query(snapshot_insert)
        .bind(&org_a)
        .execute(&mut *unsigned)
        .await
        .map(|done| done.rows_affected());
    unsigned.rollback().await.expect("rollback unsigned write probe");
    observed.push(format!(
        "fs_snapshots insert for org-a unsigned={}",
        probe_outcome(unsigned_insert)
    ));

    for (table, select) in reads {
        let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
        let closed = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
        sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
            .execute(&mut *maintenance)
            .await
            .expect("enable audited maintenance context");
        let gated = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
        let write = sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&mut *maintenance)
            .await
            .map(|done| done.rows_affected());
        maintenance.rollback().await.expect("rollback maintenance probe");
        let mut platform_worker = role_transaction(&inspect, &names.worker).await;
        let worker_read =
            sqlx::query_scalar::<_, String>(select).fetch_all(&mut *platform_worker).await;
        platform_worker.rollback().await.expect("rollback platform worker probe");
        let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
        let delivery_read =
            sqlx::query_scalar::<_, String>(select).fetch_all(&mut *direct_worker).await;
        direct_worker.rollback().await.expect("rollback delivery worker probe");
        observed.push(format!(
            "{table} maintenance closed={} gated={} delete={} worker={} delivery_worker={}",
            probe_outcome(closed),
            probe_outcome(gated),
            probe_outcome(write),
            probe_outcome(worker_read),
            probe_outcome(delivery_read),
        ));
    }
    let intact: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM fs_snapshots), \
                (SELECT count(*) FROM cloud_image_intents), \
                (SELECT count(*) FROM image_gc_reconciliation_runs)",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect seeded rows after probes");
    observed.push(format!("seeded rows after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected_postures = expected_snapshot_and_image_gc_postures(&names);
    assert_eq!(
        migrated, expected_postures,
        "full-current must force tenant RLS on the snapshot and image-GC tables with the exact \
         policies, direct ACLs and sequence ACL"
    );
    for (drifted, expected) in drifted.iter().zip(&expected_postures) {
        assert_ne!(
            drifted, expected,
            "the seeded drift must actually change every table's posture"
        );
    }
    reconverged.expect("re-converge snapshot and image-GC policy, ACL and sequence drift");
    assert_eq!(
        (repaired, stale_column_grants),
        (expected_postures, 0),
        "re-running full-current must repair the snapshot and image-GC RLS, policy, table, \
         column and sequence drift"
    );
    let expected_observed = vec![
        "fs_snapshots signed-b select=ok:[\"snapshot-b\"]",
        "cloud_image_intents signed-b select=ok:[\"intent-b\"]",
        "image_gc_reconciliation_runs signed-b select=ok:[\"run-b\"]",
        "fs_snapshots unsigned select=ok:[]",
        "cloud_image_intents unsigned select=ok:[]",
        "image_gc_reconciliation_runs unsigned select=ok:[]",
        "fs_snapshots insert own signed-b=ok:1",
        "fs_snapshots insert for org-a signed-b=rls-denied",
        "fs_snapshots update own signed-b=permission-denied",
        "fs_snapshots delete own signed-b=permission-denied",
        "fs_snapshots nextval signed-b=ok:1",
        "fs_snapshots setval signed-b=permission-denied",
        "cloud_image_intents insert own signed-b=permission-denied",
        "cloud_image_intents update own signed-b=permission-denied",
        "cloud_image_intents delete own signed-b=permission-denied",
        "image_gc_reconciliation_runs insert own signed-b=permission-denied",
        "image_gc_reconciliation_runs update own signed-b=permission-denied",
        "image_gc_reconciliation_runs delete own signed-b=permission-denied",
        "fs_snapshots insert for org-a unsigned=rls-denied",
        "fs_snapshots maintenance closed=ok:[] gated=ok:[\"snapshot-a\", \"snapshot-b\"] \
         delete=permission-denied worker=permission-denied delivery_worker=permission-denied",
        "cloud_image_intents maintenance closed=ok:[] gated=ok:[\"intent-a\", \"intent-b\"] \
         delete=permission-denied worker=permission-denied delivery_worker=permission-denied",
        "image_gc_reconciliation_runs maintenance closed=ok:[] gated=ok:[\"run-a\", \"run-b\"] \
         delete=permission-denied worker=permission-denied delivery_worker=permission-denied",
        "seeded rows after probes=(2, 2, 2)",
    ];
    assert_eq!(
        observed, expected_observed,
        "the snapshot and image-GC tables must deny cross-tenant and unsigned access at the \
         database, for the real request login"
    );
}

/// Exact converged posture of `resource_intents` as
/// [`signed_request_tenant_posture_keyed`] renders it: forced RLS whose
/// `ah_tenant_isolation` predicate is keyed by the nullable `owner_org_id`
/// (so a NULL-owner row matches no signed org), the gated maintenance read,
/// and request SELECT, INSERT and UPDATE (the hosted branch ledger commits,
/// records and terminates intents; nothing hosted deletes one). The text id
/// has no sequence, and no worker principal holds anything: no hosted
/// reconciler or reaper consumes the table. The schema owner holds SELECT and
/// its SELECT-only `ah_owner_org_resource_ledger_clear` policy, for the
/// resource-ledger clearing function.
fn expected_resource_intents_posture(names: &PgNames) -> String {
    let mut acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
        format!("{}:UPDATE", names.request),
        format!("{}:SELECT", names.owner),
    ];
    acl.sort();
    let policies = [
        "ah_maintenance_read",
        "ah_owner_org_resource_ledger_clear",
        "ah_tenant_isolation",
    ];
    format!(
        "resource_intents: enabled=true forced=true policies={policies:?} \
         tenant_policy_exact=true acl={acl:?} request=[\"SELECT\", \"INSERT\", \"UPDATE\"] \
         column_access=true sequences=[]"
    )
}

/// Both `resource_intents` policies exactly, as `name|cmd|roles|using|check`.
async fn resource_intents_policies(pool: &PgPool) -> Vec<String> {
    owner_keyed_policies(pool, "resource_intents").await
}

/// Every policy on `public.<table>` exactly, as `name|cmd|roles|using|check`.
async fn owner_keyed_policies(pool: &PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT policy.polname::text || '|' || policy.polcmd::text || '|' || \
                COALESCE((SELECT string_agg(CASE WHEN role = 0 THEN 'PUBLIC' \
                                              ELSE pg_get_userbyid(role)::text END, ',') \
                          FROM unnest(policy.polroles) role), '') || '|' || \
                COALESCE(pg_get_expr(policy.polqual, policy.polrelid), '<null>') || '|' || \
                COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), '<null>') \
         FROM pg_catalog.pg_policy policy \
         WHERE policy.polrelid = format('public.%I', $1::text)::regclass ORDER BY 1",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect {table} policies: {error}"))
}

/// The two owner-keyed policies of `resource_intents` plus the schema owner's
/// SELECT-only policy for the resource-ledger clearing function: every intent
/// on one of the signed organization's own branches, whoever owns it.
fn expected_resource_intents_policies(names: &PgNames) -> Vec<String> {
    let mut policies = expected_owner_keyed_policies(names);
    policies.push(format!(
        "ah_owner_org_resource_ledger_clear|r|{owner}|(branch_id IN ( SELECT branch.id\n   \
         FROM resource_branches branch\n  WHERE ((branch.owner_org_id)::text = \
         {sec}.current_org_id())))|<null>",
        owner = names.owner,
        sec = names.sec_schema,
    ));
    policies.sort();
    policies
}

/// The two policies of a relation converged on the nullable `owner_org_id`
/// (`resource_intents`, `resource_branches`): the signed-org tenant policy
/// keyed by the owner column, so a NULL-owner row matches no organization,
/// and the gated maintenance read.
fn expected_owner_keyed_policies(names: &PgNames) -> Vec<String> {
    let owner_predicate = format!(
        "((owner_org_id)::text = {}.current_org_id())",
        names.sec_schema
    );
    vec![
        format!(
            "ah_maintenance_read|r|{}|(current_setting('ah.maintenance'::text, true) = \
             'on'::text)|<null>",
            names.maintenance
        ),
        format!("ah_tenant_isolation|*|PUBLIC|{owner_predicate}|{owner_predicate}"),
    ]
}

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, `resource_intents` must converge to
/// exactly the posture the superuser migration produces: the owner-keyed
/// policies, the exact ACL with every grant issued by the relation owner, and
/// no worker authority.
async fn assert_restricted_resource_intents_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let posture =
        signed_request_tenant_posture_keyed(pool, names, "resource_intents", "owner_org_id").await;
    let policies = resource_intents_policies(pool).await;
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_userbyid(privilege.grantee)::text || ':' || \
                pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid = 'public.resource_intents'::regclass \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted resource_intents grantors");
    log.record(format!(
        "restricted resource_intents posture={posture} policies={policies:#?} \
         foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (posture, policies, foreign_grantors),
        (
            expected_resource_intents_posture(names),
            expected_resource_intents_policies(names),
            Vec::<String>::new()
        ),
        "restricted migration must leave resource_intents at the exact converged posture"
    );
}

/// One relation's column-level ACL (owner excluded) as sorted
/// `grantee:column:privilege[:grantable]` strings, PUBLIC spelled out. Column
/// grants sit outside the relation ACL [`relation_acl`] renders.
async fn relation_column_acl(pool: &PgPool, relation: &str) -> Vec<String> {
    let mut acl: Vec<String> = sqlx::query_scalar(
        "SELECT (CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                      ELSE pg_get_userbyid(privilege.grantee)::text END) \
                || ':' || attribute.attname::text || ':' || privilege.privilege_type \
                || CASE WHEN privilege.is_grantable THEN ':grantable' ELSE '' END \
         FROM pg_catalog.pg_attribute attribute \
         JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
         CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
         WHERE attribute.attrelid = $1::text::regclass AND attribute.attnum > 0 \
           AND NOT attribute.attisdropped AND privilege.grantee <> relation.relowner",
    )
    .bind(relation)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect column ACL of {relation}: {error}"));
    acl.sort();
    acl
}

/// Exact converged posture of `resource_branches` (the resource-intent
/// ledger's ownership roots): forced RLS keyed by the nullable
/// `owner_org_id`, the gated maintenance read, and request SELECT and INSERT
/// at table level plus UPDATE of `last_seen` only (the hosted ledger creates a
/// branch, refreshes it, and row-locks it with a no-op `last_seen` update; it
/// never renames, re-owns or deletes one). The text id has no sequence and no
/// worker principal holds anything. The schema owner holds SELECT, DELETE and
/// UPDATE of `last_seen` only, for the resource-ledger clearing function
/// (organization deletion's one path that deletes a branch).
fn expected_resource_branches_posture(names: &PgNames) -> (String, Vec<String>) {
    let mut acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
        format!("{}:DELETE", names.owner),
        format!("{}:SELECT", names.owner),
    ];
    acl.sort();
    let policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    (
        format!(
            "resource_branches: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={acl:?} request=[\"SELECT\", \"INSERT\"] \
             column_access=true sequences=[]"
        ),
        {
            let mut columns = vec![
                format!("{}:last_seen:UPDATE", names.request),
                format!("{}:last_seen:UPDATE", names.owner),
            ];
            columns.sort();
            columns
        },
    )
}

/// `resource_branches` posture: the keyed relation posture, the column ACL
/// and both policies exactly.
async fn resource_branches_posture(
    pool: &PgPool,
    names: &PgNames,
) -> ((String, Vec<String>), Vec<String>) {
    (
        (
            signed_request_tenant_posture_keyed(pool, names, "resource_branches", "owner_org_id")
                .await,
            relation_column_acl(pool, "public.resource_branches").await,
        ),
        owner_keyed_policies(pool, "resource_branches").await,
    )
}

/// Under the production-shaped restricted CREATEROLE migration login,
/// `resource_branches` must converge to exactly the superuser posture, with
/// every table and column grant issued by the relation owner.
async fn assert_restricted_resource_branches_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let posture = resource_branches_posture(pool, names).await;
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_userbyid(privilege.grantee)::text || ':' || \
                pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid = 'public.resource_branches'::regclass \
           AND privilege.grantor <> relation.relowner \
         UNION ALL \
         SELECT pg_get_userbyid(privilege.grantee)::text || ':' || \
                pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_attribute attribute \
         JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
         CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
         WHERE attribute.attrelid = 'public.resource_branches'::regclass \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted resource_branches grantors");
    log.record(format!(
        "restricted resource_branches posture={posture:#?} foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (posture, foreign_grantors),
        (
            (
                expected_resource_branches_posture(names),
                expected_owner_keyed_policies(names)
            ),
            Vec::<String>::new()
        ),
        "restricted migration must leave resource_branches at the exact converged posture"
    );
}

/// `resource_intents` (the Task-Resource-Management write-ahead ledger) is a
/// product genesis tenant table outside the pinned platform registry whose
/// tenant column is the nullable `owner_org_id`: NULL marks a local daemon or
/// deployment-level intent. Its only hosted accessor, the REST branch ledger,
/// now runs in the owning org's signed tenant transaction and always writes
/// the owner, so ah-migrate converges the table to the forced tenant floor
/// keyed by `owner_org_id`: request SELECT, INSERT and UPDATE, maintenance's
/// gated SELECT, and no worker authority (no hosted reaper exists). Seeded
/// drift is repaired exactly by re-running the migration. The probes run
/// through the actual request login and prove the database isolates
/// organizations and hides NULL-owner rows from every request transaction.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_resource_intents() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_resource_intents");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_resource_intents_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD reaches the
    // table, so only product convergence narrows it.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_resource_intents_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };
    let posture = |pool: PgPool| {
        let names = names.clone();
        async move {
            (
                signed_request_tenant_posture_keyed(
                    &pool,
                    &names,
                    "resource_intents",
                    "owner_org_id",
                )
                .await,
                resource_intents_policies(&pool).await,
            )
        }
    };

    run_migration(migration())
        .await
        .expect("migrate resource_intents with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = posture(inspect.clone()).await;

    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    sqlx::raw_sql(&format!(
        "ALTER TABLE resource_intents NO FORCE ROW LEVEL SECURITY; \
         DROP POLICY ah_tenant_isolation ON resource_intents; \
         CREATE POLICY ah_tenant_isolation ON resource_intents \
           USING (owner_org_id IS NULL OR owner_org_id::text = {sec}.current_org_id()) \
           WITH CHECK (true); \
         CREATE POLICY ah_null_owner_reaper ON resource_intents TO {worker} \
           USING (owner_org_id IS NULL) WITH CHECK (owner_org_id IS NULL); \
         GRANT ALL ON TABLE resource_intents TO {drift_role}; \
         GRANT UPDATE (state) ON TABLE resource_intents TO {drift_role}; \
         GRANT SELECT ON TABLE resource_intents TO PUBLIC; \
         GRANT DELETE, TRUNCATE ON TABLE resource_intents TO {request}; \
         GRANT SELECT, UPDATE ON TABLE resource_intents TO {worker}; \
         REVOKE SELECT ON TABLE resource_intents FROM {maintenance}",
        sec = names.sec_schema,
        worker = names.worker,
        request = names.request,
        maintenance = names.maintenance,
    ))
    .execute(&inspect)
    .await
    .expect("seed resource_intents drift");
    let drifted = posture(inspect.clone()).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = posture(inspect.clone()).await;
    let stale_column_grants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_catalog.pg_attribute \
         WHERE attrelid = 'public.resource_intents'::regclass AND attacl IS NOT NULL",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect resource_intents column ACLs");
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}\nstale_column_grants={stale_column_grants}"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    sqlx::raw_sql(&format!(
        "INSERT INTO orgs (id, name, slug, status) VALUES \
           ('{org_a}', 'ri-org-a', 'ri-org-a-{suffix}', 'active'), \
           ('{org_b}', 'ri-org-b', 'ri-org-b-{suffix}', 'active'); \
         INSERT INTO resource_branches (id, created_at, last_seen) VALUES \
           ('branch-a', 't', 't'), ('branch-b', 't', 't'), ('branch-local', 't', 't'); \
         INSERT INTO resource_intents (id, branch_id, provider, resource_kind, planned_name, \
             idempotency_token, state, created_at, last_seen, owner_org_id) VALUES \
           ('intent-a', 'branch-a', 'agentharborfs-branch', 'branch', 'plan-a', 'token-a', \
            'running', 't', 't', '{org_a}'), \
           ('intent-b', 'branch-b', 'agentharborfs-branch', 'branch', 'plan-b', 'token-b', \
            'running', 't', 't', '{org_b}'), \
           ('intent-local', 'branch-local', 'zfs', 'clone', 'plan-local', 'token-local', \
            'running', 't', 't', NULL)",
        suffix = uniq(),
    ))
    .execute(&inspect)
    .await
    .expect("seed two organizations' intents and a NULL-owner intent");

    // Every probe runs in its own transaction on the real request login, as
    // org B (signed) or with no org context at all, and is rolled back.
    let request = request_login_pool(&inspect, &url, &names).await;
    let select = "SELECT id FROM resource_intents ORDER BY 1";
    let mut observed = Vec::new();
    for (label, org_id) in [("signed-b", Some(&org_b)), ("unsigned", None)] {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned read probe"),
        };
        let visible = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *transaction).await;
        transaction.rollback().await.expect("rollback read probe");
        observed.push(format!("{label} select={}", probe_outcome(visible)));
    }
    let insert = "INSERT INTO resource_intents (id, branch_id, provider, resource_kind, \
                    planned_name, idempotency_token, created_at, last_seen, owner_org_id) \
                  VALUES ('probe', 'branch-b', 'agentharborfs-branch', 'branch', 'probe', \
                          'token-probe', 't', 't', $1::uuid)";
    let insert_null = "INSERT INTO resource_intents (id, branch_id, provider, resource_kind, \
                         planned_name, idempotency_token, created_at, last_seen) \
                       VALUES ('probe', 'branch-b', 'agentharborfs-branch', 'branch', 'probe', \
                               'token-probe', 't', 't')";
    let signed_b_writes = [
        ("insert own", insert, Some(&org_b)),
        ("insert for org-a", insert, Some(&org_a)),
        ("insert NULL owner", insert_null, None),
        (
            "update own",
            "UPDATE resource_intents SET state = 'terminating' WHERE id = 'intent-b'",
            None,
        ),
        (
            "update org-a",
            "UPDATE resource_intents SET state = 'terminating' WHERE id = 'intent-a'",
            None,
        ),
        (
            "update NULL owner",
            "UPDATE resource_intents SET state = 'terminating' WHERE id = 'intent-local'",
            None,
        ),
        (
            "reassign own to org-a",
            "UPDATE resource_intents SET owner_org_id = $1::uuid WHERE id = 'intent-b'",
            Some(&org_a),
        ),
        (
            "reassign own to NULL",
            "UPDATE resource_intents SET owner_org_id = NULL WHERE id = 'intent-b'",
            None,
        ),
        (
            "delete own",
            "DELETE FROM resource_intents WHERE id = 'intent-b'",
            None,
        ),
    ];
    for (label, statement, bind) in signed_b_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let mut query = sqlx::query(statement);
        if let Some(org_id) = bind {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *signed_b).await.map(|done| done.rows_affected());
        signed_b.rollback().await.expect("rollback signed write probe");
        observed.push(format!("{label} signed-b={}", probe_outcome(result)));
    }
    for (label, statement, bind) in [
        ("insert NULL owner", insert_null, None),
        ("insert for org-b", insert, Some(&org_b)),
        (
            "update all",
            "UPDATE resource_intents SET state = 'terminating'",
            None,
        ),
    ] {
        let mut unsigned = request.begin().await.expect("begin unsigned write probe");
        let mut query = sqlx::query(statement);
        if let Some(org_id) = bind {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *unsigned).await.map(|done| done.rows_affected());
        unsigned.rollback().await.expect("rollback unsigned write probe");
        observed.push(format!("{label} unsigned={}", probe_outcome(result)));
    }

    let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
    let closed = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let gated = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    let write = sqlx::query("DELETE FROM resource_intents")
        .execute(&mut *maintenance)
        .await
        .map(|done| done.rows_affected());
    maintenance.rollback().await.expect("rollback maintenance probe");
    let mut platform_worker = role_transaction(&inspect, &names.worker).await;
    let worker_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *platform_worker).await;
    platform_worker.rollback().await.expect("rollback platform worker probe");
    let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
    let delivery_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *direct_worker).await;
    direct_worker.rollback().await.expect("rollback delivery worker probe");
    observed.push(format!(
        "maintenance closed={} gated={} delete={} worker={} delivery_worker={}",
        probe_outcome(closed),
        probe_outcome(gated),
        probe_outcome(write),
        probe_outcome(worker_read),
        probe_outcome(delivery_read),
    ));
    let intact: Vec<String> = sqlx::query_scalar(
        "SELECT id || ':' || state || ':' || COALESCE(owner_org_id::text, 'NULL') \
         FROM resource_intents ORDER BY id",
    )
    .fetch_all(&inspect)
    .await
    .expect("inspect seeded rows after probes");
    observed.push(format!("seeded rows after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected = (
        expected_resource_intents_posture(&names),
        expected_resource_intents_policies(&names),
    );
    assert_eq!(
        migrated, expected,
        "full-current must force owner-keyed tenant RLS on resource_intents with the exact \
         policies and direct ACL"
    );
    assert_ne!(
        drifted.0, expected.0,
        "the seeded drift must change the posture"
    );
    assert_ne!(
        drifted.1, expected.1,
        "the seeded drift must change the policies"
    );
    reconverged.expect("re-converge resource_intents policy and ACL drift");
    assert_eq!(
        (repaired, stale_column_grants),
        (expected, 0),
        "re-running full-current must repair the resource_intents RLS, policy, table and \
         column drift"
    );
    let expected_observed = vec![
        "signed-b select=ok:[\"intent-b\"]".to_string(),
        "unsigned select=ok:[]".to_string(),
        "insert own signed-b=ok:1".to_string(),
        "insert for org-a signed-b=rls-denied".to_string(),
        "insert NULL owner signed-b=rls-denied".to_string(),
        "update own signed-b=ok:1".to_string(),
        "update org-a signed-b=ok:0".to_string(),
        "update NULL owner signed-b=ok:0".to_string(),
        "reassign own to org-a signed-b=rls-denied".to_string(),
        "reassign own to NULL signed-b=rls-denied".to_string(),
        "delete own signed-b=permission-denied".to_string(),
        "insert NULL owner unsigned=rls-denied".to_string(),
        "insert for org-b unsigned=rls-denied".to_string(),
        "update all unsigned=ok:0".to_string(),
        "maintenance closed=ok:[] gated=ok:[\"intent-a\", \"intent-b\", \"intent-local\"] \
         delete=permission-denied worker=permission-denied delivery_worker=permission-denied"
            .to_string(),
        format!(
            "seeded rows after probes=[\"intent-a:running:{org_a}\", \
             \"intent-b:running:{org_b}\", \"intent-local:running:NULL\"]"
        ),
    ];
    assert_eq!(
        observed, expected_observed,
        "resource_intents must deny cross-tenant, NULL-owner and unsigned access at the \
         database, for the real request login"
    );
}

/// `resource_branches` (the resource-intent ledger's ownership roots) had no
/// tenant column and no row security while the request login held
/// SELECT/INSERT/UPDATE/DELETE on it: an unsigned request could list every
/// organization's branch ids, forge `last_seen`, rename a branch, and DELETE
/// another organization's branch, whose `ON DELETE CASCADE` then removed that
/// organization's `resource_intents` row as the table owner, around the
/// intents' own forced RLS. It now carries the nullable `owner_org_id` and
/// converges to the forced tenant floor keyed by it: request SELECT and
/// INSERT, UPDATE of `last_seen` only, no DELETE, maintenance's gated SELECT,
/// no worker authority. Seeded drift (table and column grants included) is
/// repaired exactly, and a pre-existing NULL-owner branch whose every intent
/// is owned by one organization is adopted by that organization on the
/// re-run. The probes run through the actual request login.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_resource_branches() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_resource_branches");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_resource_branches_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD reaches the
    // table, so only product convergence narrows it.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_resource_branches_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration())
        .await
        .expect("migrate resource_branches with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = resource_branches_posture(&inspect, &names).await;

    // Rows as the superuser (no row security): two organizations' branches
    // with their intents, a local NULL-owner branch, and three NULL-owner
    // branches as a hosted database written before the owner column holds
    // them: one whose intents all belong to org A, one shared by org A and a
    // NULL-owner intent, and one with no intent at all.
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    sqlx::raw_sql(&format!(
        "INSERT INTO orgs (id, name, slug, status) VALUES \
           ('{org_a}', 'rb-org-a', 'rb-org-a-{suffix}', 'active'), \
           ('{org_b}', 'rb-org-b', 'rb-org-b-{suffix}', 'active'); \
         INSERT INTO resource_branches (id, created_at, last_seen, owner_org_id) VALUES \
           ('branch-a', 't', 't', '{org_a}'), ('branch-b', 't', 't', '{org_b}'), \
           ('branch-local', 't', 't', NULL), ('legacy-a', 't', 't', NULL), \
           ('legacy-mixed', 't', 't', NULL), ('legacy-empty', 't', 't', NULL); \
         INSERT INTO resource_intents (id, branch_id, provider, resource_kind, planned_name, \
             idempotency_token, state, created_at, last_seen, owner_org_id) VALUES \
           ('intent-a', 'branch-a', 'agentharborfs-branch', 'branch', 'plan-a', 'token-a', \
            'running', 't', 't', '{org_a}'), \
           ('intent-b', 'branch-b', 'agentharborfs-branch', 'branch', 'plan-b', 'token-b', \
            'running', 't', 't', '{org_b}'), \
           ('intent-local', 'branch-local', 'zfs', 'clone', 'plan-local', 'token-local', \
            'running', 't', 't', NULL), \
           ('legacy-a-1', 'legacy-a', 'agentharborfs-branch', 'branch', 'plan-la1', \
            'token-la1', 'running', 't', 't', '{org_a}'), \
           ('legacy-a-2', 'legacy-a', 'agentharborfs-branch', 'branch', 'plan-la2', \
            'token-la2', 'terminated', 't', 't', '{org_a}'), \
           ('legacy-mixed-a', 'legacy-mixed', 'agentharborfs-branch', 'branch', 'plan-lma', \
            'token-lma', 'running', 't', 't', '{org_a}'), \
           ('legacy-mixed-null', 'legacy-mixed', 'zfs', 'clone', 'plan-lmn', 'token-lmn', \
            'running', 't', 't', NULL)",
        suffix = uniq(),
    ))
    .execute(&inspect)
    .await
    .expect("seed two organizations' branches, a local branch and pre-owner branches");

    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    sqlx::raw_sql(&format!(
        "ALTER TABLE resource_branches NO FORCE ROW LEVEL SECURITY; \
         DROP POLICY IF EXISTS ah_tenant_isolation ON resource_branches; \
         CREATE POLICY ah_tenant_isolation ON resource_branches \
           USING (owner_org_id IS NULL OR owner_org_id::text = {sec}.current_org_id()) \
           WITH CHECK (true); \
         CREATE POLICY ah_null_owner_reaper ON resource_branches TO {worker} \
           USING (owner_org_id IS NULL) WITH CHECK (owner_org_id IS NULL); \
         GRANT ALL ON TABLE resource_branches TO {drift_role}; \
         GRANT UPDATE (id) ON TABLE resource_branches TO {drift_role}; \
         GRANT SELECT ON TABLE resource_branches TO PUBLIC; \
         GRANT UPDATE (owner_org_id) ON TABLE resource_branches TO {request}; \
         GRANT UPDATE (last_seen) ON TABLE resource_branches TO {request} WITH GRANT OPTION; \
         GRANT DELETE, TRUNCATE ON TABLE resource_branches TO {request}; \
         GRANT SELECT, UPDATE ON TABLE resource_branches TO {worker}; \
         REVOKE SELECT ON TABLE resource_branches FROM {maintenance}",
        sec = names.sec_schema,
        worker = names.worker,
        request = names.request,
        maintenance = names.maintenance,
    ))
    .execute(&inspect)
    .await
    .expect("seed resource_branches drift");
    let drifted = resource_branches_posture(&inspect, &names).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = resource_branches_posture(&inspect, &names).await;
    let intents_repaired = (
        signed_request_tenant_posture_keyed(&inspect, &names, "resource_intents", "owner_org_id")
            .await,
        resource_intents_policies(&inspect).await,
    );
    let owners: Vec<String> = sqlx::query_scalar(
        "SELECT id || ':' || COALESCE(owner_org_id::text, 'NULL') \
         FROM resource_branches ORDER BY id",
    )
    .fetch_all(&inspect)
    .await
    .expect("inspect branch owners after the re-run");
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}\nintents_repaired={intents_repaired:#?}\nowners={owners:#?}"
    ));

    // Every probe runs in its own transaction on the real request login, as
    // org A or org B (signed) or with no org context at all, and is rolled
    // back.
    let request = request_login_pool(&inspect, &url, &names).await;
    let select = "SELECT id FROM resource_branches ORDER BY 1";
    let mut observed = Vec::new();
    for (label, org_id) in [
        ("signed-a", Some(&org_a)),
        ("signed-b", Some(&org_b)),
        ("unsigned", None),
    ] {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned read probe"),
        };
        let visible = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *transaction).await;
        transaction.rollback().await.expect("rollback read probe");
        observed.push(format!("{label} select={}", probe_outcome(visible)));
    }
    // `TenantResourceIntentStore::ensure_branch` and the session-supervision
    // resource-plan insert, exactly as they reach PostgreSQL.
    let ensure_branch = "INSERT INTO resource_branches (id, created_at, last_seen, owner_org_id) \
                         VALUES ($1, 'u', 'u', CAST($2 AS UUID)) \
                         ON CONFLICT (id) DO UPDATE SET last_seen = excluded.last_seen \
                         WHERE resource_branches.owner_org_id = excluded.owner_org_id";
    let plan_insert = "INSERT INTO resource_branches (id, created_at, last_seen, owner_org_id) \
                       VALUES ($1, 'u', 'u', CAST($2 AS UUID)) ON CONFLICT (id) DO NOTHING";
    let insert_null = "INSERT INTO resource_branches (id, created_at, last_seen) \
                       VALUES ('probe', 't', 't')";
    let signed_b_writes: [(&str, &str, Vec<&str>); 17] = [
        ("insert own", ensure_branch, vec!["probe", org_b.as_str()]),
        (
            "insert for org-a",
            ensure_branch,
            vec!["probe", org_a.as_str()],
        ),
        ("insert NULL owner", insert_null, vec![]),
        (
            "ensure own",
            ensure_branch,
            vec!["branch-b", org_b.as_str()],
        ),
        (
            "ensure org-a id",
            ensure_branch,
            vec!["branch-a", org_b.as_str()],
        ),
        (
            "ensure NULL-owner id",
            ensure_branch,
            vec!["branch-local", org_b.as_str()],
        ),
        (
            "plan insert org-a id",
            plan_insert,
            vec!["branch-a", org_b.as_str()],
        ),
        (
            "touch own",
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = 'branch-b'",
            vec![],
        ),
        (
            "touch org-a",
            "UPDATE resource_branches SET last_seen = 'forged' WHERE id = 'branch-a'",
            vec![],
        ),
        (
            "touch NULL owner",
            "UPDATE resource_branches SET last_seen = 'forged' WHERE id = 'branch-local'",
            vec![],
        ),
        (
            "rename own",
            "UPDATE resource_branches SET id = 'renamed' WHERE id = 'branch-b'",
            vec![],
        ),
        (
            "reassign own to org-a",
            "UPDATE resource_branches SET owner_org_id = CAST($1 AS UUID) \
             WHERE id = 'branch-b'",
            vec![org_a.as_str()],
        ),
        (
            "rewrite own created_at",
            "UPDATE resource_branches SET created_at = 'x' WHERE id = 'branch-b'",
            vec![],
        ),
        (
            "delete own",
            "DELETE FROM resource_branches WHERE id = 'branch-b'",
            vec![],
        ),
        (
            "delete org-a",
            "DELETE FROM resource_branches WHERE id = 'branch-a'",
            vec![],
        ),
        ("truncate", "TRUNCATE resource_branches CASCADE", vec![]),
        (
            "lock via own intent",
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = \
             (SELECT branch_id FROM resource_intents WHERE id = 'intent-b')",
            vec![],
        ),
    ];
    for (label, statement, binds) in signed_b_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let mut query = sqlx::query(statement);
        for bind in binds {
            query = query.bind(bind);
        }
        let result = query.execute(&mut *signed_b).await.map(|done| done.rows_affected());
        signed_b.rollback().await.expect("rollback signed write probe");
        observed.push(format!("{label} signed-b={}", probe_outcome(result)));
    }
    for (label, statement) in [
        ("insert NULL owner", insert_null),
        (
            "update all",
            "UPDATE resource_branches SET last_seen = 'forged'",
        ),
        ("delete all", "DELETE FROM resource_branches"),
    ] {
        let mut unsigned = request.begin().await.expect("begin unsigned write probe");
        let result = sqlx::query(statement)
            .execute(&mut *unsigned)
            .await
            .map(|done| done.rows_affected());
        unsigned.rollback().await.expect("rollback unsigned write probe");
        observed.push(format!("{label} unsigned={}", probe_outcome(result)));
    }
    // The cascade attack, committed exactly as the request login would send
    // it: deleting org A's branch would cascade to org A's intent as the
    // table owner, around the intents' own row security.
    let cascade_unsigned = sqlx::query("DELETE FROM resource_branches WHERE id = 'branch-a'")
        .execute(&request)
        .await
        .map(|done| done.rows_affected());
    let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
    let cascade_signed_b = sqlx::query("DELETE FROM resource_branches WHERE id = 'branch-a'")
        .execute(&mut *signed_b)
        .await
        .map(|done| done.rows_affected());
    if cascade_signed_b.is_ok() {
        signed_b.commit().await.expect("commit signed-b cascade probe");
    } else {
        signed_b.rollback().await.expect("rollback signed-b cascade probe");
    }
    observed.push(format!(
        "cascade attack unsigned={} signed-b={}",
        probe_outcome(cascade_unsigned),
        probe_outcome(cascade_signed_b)
    ));

    let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
    let closed = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let gated = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    let write = sqlx::query("DELETE FROM resource_branches")
        .execute(&mut *maintenance)
        .await
        .map(|done| done.rows_affected());
    maintenance.rollback().await.expect("rollback maintenance probe");
    let mut platform_worker = role_transaction(&inspect, &names.worker).await;
    let worker_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *platform_worker).await;
    platform_worker.rollback().await.expect("rollback platform worker probe");
    let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
    let delivery_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *direct_worker).await;
    direct_worker.rollback().await.expect("rollback delivery worker probe");
    observed.push(format!(
        "maintenance closed={} gated={} delete={} worker={} delivery_worker={}",
        probe_outcome(closed),
        probe_outcome(gated),
        probe_outcome(write),
        probe_outcome(worker_read),
        probe_outcome(delivery_read),
    ));
    let intact_branches: Vec<String> = sqlx::query_scalar(
        "SELECT id || ':' || last_seen || ':' || COALESCE(owner_org_id::text, 'NULL') \
         FROM resource_branches ORDER BY id",
    )
    .fetch_all(&inspect)
    .await
    .expect("inspect seeded branches after probes");
    let intact_intents: Vec<String> =
        sqlx::query_scalar("SELECT id FROM resource_intents ORDER BY id")
            .fetch_all(&inspect)
            .await
            .expect("inspect seeded intents after probes");
    observed.push(format!("branches after probes={intact_branches:?}"));
    observed.push(format!("intents after probes={intact_intents:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected = (
        expected_resource_branches_posture(&names),
        expected_owner_keyed_policies(&names),
    );
    assert_eq!(
        migrated, expected,
        "full-current must force owner-keyed tenant RLS on resource_branches with the exact \
         policies, direct ACL and column ACL"
    );
    assert_ne!(
        drifted.0, expected.0,
        "the seeded drift must change the posture"
    );
    assert_ne!(
        drifted.1, expected.1,
        "the seeded drift must change the policies"
    );
    reconverged.expect("re-converge resource_branches policy and ACL drift");
    assert_eq!(
        repaired, expected,
        "re-running full-current must repair the resource_branches RLS, policy, table and \
         column drift"
    );
    assert_eq!(
        intents_repaired,
        (
            expected_resource_intents_posture(&names),
            expected_resource_intents_policies(&names)
        ),
        "the ownership backfill must leave resource_intents at its exact converged posture"
    );
    assert_eq!(
        owners,
        vec![
            format!("branch-a:{org_a}"),
            format!("branch-b:{org_b}"),
            "branch-local:NULL".to_string(),
            format!("legacy-a:{org_a}"),
            "legacy-empty:NULL".to_string(),
            "legacy-mixed:NULL".to_string(),
        ],
        "a NULL-owner branch is adopted only by the one organization owning every intent on it"
    );
    let expected_observed = vec![
        "signed-a select=ok:[\"branch-a\", \"legacy-a\"]".to_string(),
        "signed-b select=ok:[\"branch-b\"]".to_string(),
        "unsigned select=ok:[]".to_string(),
        "insert own signed-b=ok:1".to_string(),
        "insert for org-a signed-b=rls-denied".to_string(),
        "insert NULL owner signed-b=rls-denied".to_string(),
        "ensure own signed-b=ok:1".to_string(),
        "ensure org-a id signed-b=ok:0".to_string(),
        "ensure NULL-owner id signed-b=ok:0".to_string(),
        "plan insert org-a id signed-b=ok:0".to_string(),
        "touch own signed-b=ok:1".to_string(),
        "touch org-a signed-b=ok:0".to_string(),
        "touch NULL owner signed-b=ok:0".to_string(),
        "rename own signed-b=permission-denied".to_string(),
        "reassign own to org-a signed-b=permission-denied".to_string(),
        "rewrite own created_at signed-b=permission-denied".to_string(),
        "delete own signed-b=permission-denied".to_string(),
        "delete org-a signed-b=permission-denied".to_string(),
        "truncate signed-b=permission-denied".to_string(),
        "lock via own intent signed-b=ok:1".to_string(),
        "insert NULL owner unsigned=rls-denied".to_string(),
        "update all unsigned=ok:0".to_string(),
        "delete all unsigned=permission-denied".to_string(),
        "cascade attack unsigned=permission-denied signed-b=permission-denied".to_string(),
        "maintenance closed=ok:[] gated=ok:[\"branch-a\", \"branch-b\", \"branch-local\", \
         \"legacy-a\", \"legacy-empty\", \"legacy-mixed\"] delete=permission-denied \
         worker=permission-denied delivery_worker=permission-denied"
            .to_string(),
        format!(
            "branches after probes=[\"branch-a:t:{org_a}\", \"branch-b:t:{org_b}\", \
             \"branch-local:t:NULL\", \"legacy-a:t:{org_a}\", \"legacy-empty:t:NULL\", \
             \"legacy-mixed:t:NULL\"]"
        ),
        "intents after probes=[\"intent-a\", \"intent-b\", \"intent-local\", \"legacy-a-1\", \
         \"legacy-a-2\", \"legacy-mixed-a\", \"legacy-mixed-null\"]"
            .to_string(),
    ];
    assert_eq!(
        observed, expected_observed,
        "resource_branches must deny cross-tenant, NULL-owner and unsigned access, and every \
         delete (the cascade into another organization's intents), at the database, for the \
         real request login"
    );
}

/// Exact converged posture of `workspaces` (the Org-Team named groupings):
/// forced RLS keyed by `org_id` with exactly the tenant and gated maintenance
/// policies, request SELECT at table level plus UPDATE of `team_id` only (the
/// platform team-management list reads the org's rows and the move writes
/// only `team_id`; nothing hosted inserts, renames, re-homes or deletes one),
/// maintenance SELECT, no worker authority, and no non-owner grantee at all
/// on `workspaces_id_seq`.
fn expected_workspaces_posture(names: &PgNames) -> (String, Vec<String>, Vec<String>) {
    let mut acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:SELECT", names.request),
    ];
    acl.sort();
    let policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    let org_predicate = format!("((org_id)::text = {}.current_org_id())", names.sec_schema);
    (
        format!(
            "workspaces: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={acl:?} request=[\"SELECT\"] \
             column_access=true sequences=[\"workspaces_id_seq=[]\"]"
        ),
        vec![format!("{}:team_id:UPDATE", names.request)],
        vec![
            format!(
                "ah_maintenance_read|r|{}|(current_setting('ah.maintenance'::text, true) = \
                 'on'::text)|<null>",
                names.maintenance
            ),
            format!("ah_tenant_isolation|*|PUBLIC|{org_predicate}|{org_predicate}"),
        ],
    )
}

/// `workspaces` posture: the relation posture (RLS flags, policy names, exact
/// direct ACL, the request role's effective privileges and the id sequence's
/// ACL), the exact column ACL, and every policy exactly.
async fn workspaces_posture(pool: &PgPool, names: &PgNames) -> (String, Vec<String>, Vec<String>) {
    (
        signed_request_tenant_posture(pool, names, "workspaces").await,
        relation_column_acl(pool, "public.workspaces").await,
        owner_keyed_policies(pool, "workspaces").await,
    )
}

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, `workspaces` must converge to exactly
/// the superuser posture, with every table and column grant issued by the
/// relation owner and no foreign grantor left on its id sequence.
async fn assert_restricted_workspaces_posture(pool: &PgPool, names: &PgNames, log: &mut TestLog) {
    let posture = workspaces_posture(pool, names).await;
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT relation.relname::text || ':' || pg_get_userbyid(privilege.grantee)::text \
                || ':' || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid IN ('public.workspaces'::regclass, \
                                'public.workspaces_id_seq'::regclass) \
           AND privilege.grantor <> relation.relowner \
         UNION ALL \
         SELECT 'workspaces.' || attribute.attname::text || ':' \
                || pg_get_userbyid(privilege.grantee)::text || ':' \
                || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_attribute attribute \
         JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
         CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
         WHERE attribute.attrelid = 'public.workspaces'::regclass \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted workspaces grantors");
    log.record(format!(
        "restricted workspaces posture={posture:#?} foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (posture, foreign_grantors),
        (expected_workspaces_posture(names), Vec::<String>::new()),
        "restricted migration must leave workspaces at the exact converged posture"
    );
}

/// `workspaces` (the Org-Team named groupings) is a product genesis tenant
/// table outside the pinned platform registry. Its only hosted accessors, the
/// platform team-management workspace list and move, now run in the owning
/// org's signed transaction, so ah-migrate converges it to the forced tenant
/// floor: request SELECT and UPDATE of `team_id` only, maintenance's gated
/// SELECT, no worker authority, and nothing on `workspaces_id_seq`. Seeded
/// drift (RLS unforced, a stale permissive policy, stale table, column and
/// sequence grantees, excess request and worker grants, maintenance's SELECT
/// taken away) is repaired exactly by re-running the migration. The probes run
/// the handlers' own statements and raw statements through the actual request
/// login and prove the database, not the handlers' WHERE clause, isolates
/// organizations.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_workspaces() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_workspaces");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_workspaces_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD and sequence
    // grants reach the table, so only product convergence narrows them.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_workspaces_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration()).await.expect("migrate workspaces with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = workspaces_posture(&inspect, &names).await;

    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    sqlx::raw_sql(&format!(
        "ALTER TABLE workspaces NO FORCE ROW LEVEL SECURITY; \
         CREATE POLICY stale_permissive_policy ON workspaces USING (true) WITH CHECK (true); \
         GRANT ALL ON TABLE workspaces TO {drift_role}; \
         GRANT UPDATE (team_id) ON TABLE workspaces TO {drift_role}; \
         GRANT INSERT, DELETE ON TABLE workspaces TO {request}; \
         GRANT UPDATE (name, org_id) ON TABLE workspaces TO {request}; \
         GRANT UPDATE (team_id) ON TABLE workspaces TO {request} WITH GRANT OPTION; \
         GRANT SELECT, UPDATE ON TABLE workspaces TO {worker}; \
         GRANT ALL ON SEQUENCE workspaces_id_seq TO {drift_role}, PUBLIC, {worker}; \
         GRANT ALL ON SEQUENCE workspaces_id_seq TO {request} WITH GRANT OPTION; \
         REVOKE SELECT ON TABLE workspaces FROM {maintenance}",
        worker = names.worker,
        request = names.request,
        maintenance = names.maintenance,
    ))
    .execute(&inspect)
    .await
    .expect("seed workspaces drift");
    let drifted = workspaces_posture(&inspect, &names).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = workspaces_posture(&inspect, &names).await;
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}"
    ));

    // Rows as the superuser (no row security): one workspace per organization.
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    sqlx::raw_sql(&format!(
        "INSERT INTO orgs (id, name, slug, status) VALUES \
           ('{org_a}', 'ws-org-a', 'ws-org-a-{suffix}', 'active'), \
           ('{org_b}', 'ws-org-b', 'ws-org-b-{suffix}', 'active'); \
         INSERT INTO workspaces (name, org_id) VALUES ('ws-a', '{org_a}'), ('ws-b', '{org_b}')",
        suffix = uniq(),
    ))
    .execute(&inspect)
    .await
    .expect("seed two organizations' workspaces");
    let ids: Vec<String> =
        sqlx::query_scalar("SELECT CAST(id AS TEXT) FROM workspaces ORDER BY name")
            .fetch_all(&inspect)
            .await
            .expect("read seeded workspace ids");
    let (ws_a, ws_b) = (ids[0].clone(), ids[1].clone());

    // Every probe runs in its own transaction on the real request login, as
    // org A or org B (signed) or with no org context at all, and is rolled
    // back. The list and move statements are the platform handlers' own.
    let request = request_login_pool(&inspect, &url, &names).await;
    let unfiltered = "SELECT name FROM workspaces ORDER BY 1";
    let handler_list = "SELECT CAST(id AS TEXT) AS id, name AS name, \
                        CAST(team_id AS TEXT) AS team_id \
                        FROM workspaces WHERE CAST(org_id AS TEXT) = $1 ORDER BY name ASC";
    let handler_move = "UPDATE workspaces SET team_id = $1 \
                        WHERE CAST(org_id AS TEXT) = $2 AND CAST(id AS TEXT) = $3";
    let mut observed = Vec::new();
    for (label, org_id) in [
        ("signed-a", Some(&org_a)),
        ("signed-b", Some(&org_b)),
        ("unsigned", None),
    ] {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned read probe"),
        };
        let visible =
            sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *transaction).await;
        let listed_a = sqlx::query_scalar::<_, String>(handler_list)
            .bind(&org_a)
            .fetch_all(&mut *transaction)
            .await;
        transaction.rollback().await.expect("rollback read probe");
        observed.push(format!(
            "{label} select={} handler list org-a={}",
            probe_outcome(visible),
            probe_outcome(listed_a)
        ));
    }
    let signed_b_writes: [(&str, &str, Vec<&str>); 9] = [
        (
            "handler move own",
            handler_move,
            vec!["team-b", org_b.as_str(), ws_b.as_str()],
        ),
        (
            "handler move org-a",
            handler_move,
            vec!["team-b", org_a.as_str(), ws_a.as_str()],
        ),
        (
            "move org-a unfiltered",
            "UPDATE workspaces SET team_id = 'team-b' WHERE name = 'ws-a'",
            vec![],
        ),
        (
            "rename own",
            "UPDATE workspaces SET name = 'renamed' WHERE name = 'ws-b'",
            vec![],
        ),
        (
            "re-home own to org-a",
            "UPDATE workspaces SET org_id = CAST($1 AS UUID) WHERE name = 'ws-b'",
            vec![org_a.as_str()],
        ),
        (
            "insert own",
            "INSERT INTO workspaces (name, org_id) VALUES ('probe', CAST($1 AS UUID))",
            vec![org_b.as_str()],
        ),
        (
            "delete own",
            "DELETE FROM workspaces WHERE name = 'ws-b'",
            vec![],
        ),
        ("truncate", "TRUNCATE workspaces", vec![]),
        ("nextval", "SELECT nextval('workspaces_id_seq')", vec![]),
    ];
    for (label, statement, binds) in signed_b_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let mut query = sqlx::query(statement);
        for bind in binds {
            query = query.bind(bind);
        }
        let result = query.execute(&mut *signed_b).await.map(|done| done.rows_affected());
        signed_b.rollback().await.expect("rollback signed write probe");
        observed.push(format!("{label} signed-b={}", probe_outcome(result)));
    }
    for (label, statement) in [
        ("move all", "UPDATE workspaces SET team_id = 'forged'"),
        ("delete all", "DELETE FROM workspaces"),
    ] {
        let mut unsigned = request.begin().await.expect("begin unsigned write probe");
        let result = sqlx::query(statement)
            .execute(&mut *unsigned)
            .await
            .map(|done| done.rows_affected());
        unsigned.rollback().await.expect("rollback unsigned write probe");
        observed.push(format!("{label} unsigned={}", probe_outcome(result)));
    }

    let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
    let closed = sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let gated = sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *maintenance).await;
    let write = sqlx::query("UPDATE workspaces SET team_id = 'maintenance'")
        .execute(&mut *maintenance)
        .await
        .map(|done| done.rows_affected());
    maintenance.rollback().await.expect("rollback maintenance probe");
    let mut platform_worker = role_transaction(&inspect, &names.worker).await;
    let worker_read = sqlx::query_scalar::<_, String>(unfiltered)
        .fetch_all(&mut *platform_worker)
        .await;
    platform_worker.rollback().await.expect("rollback platform worker probe");
    let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
    let delivery_read =
        sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *direct_worker).await;
    direct_worker.rollback().await.expect("rollback delivery worker probe");
    observed.push(format!(
        "maintenance closed={} gated={} update={} worker={} delivery_worker={}",
        probe_outcome(closed),
        probe_outcome(gated),
        probe_outcome(write),
        probe_outcome(worker_read),
        probe_outcome(delivery_read),
    ));
    let intact: Vec<String> = sqlx::query_scalar(
        "SELECT name || ':' || org_id::text || ':' || COALESCE(team_id, 'NULL') \
         FROM workspaces ORDER BY name",
    )
    .fetch_all(&inspect)
    .await
    .expect("inspect seeded workspaces after probes");
    observed.push(format!("workspaces after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected = expected_workspaces_posture(&names);
    assert_eq!(
        migrated, expected,
        "full-current must force tenant RLS on workspaces with the exact policies, direct \
         ACL, column ACL and sequence ACL"
    );
    assert_ne!(
        drifted.0, expected.0,
        "the seeded drift must change the posture"
    );
    assert_ne!(
        drifted.1, expected.1,
        "the seeded drift must change the column ACL"
    );
    assert_ne!(
        drifted.2, expected.2,
        "the seeded drift must change the policies"
    );
    reconverged.expect("re-converge workspaces policy, ACL and sequence drift");
    assert_eq!(
        repaired, expected,
        "re-running full-current must repair the workspaces RLS, policy, table, column and \
         sequence drift"
    );
    let expected_observed = vec![
        format!("signed-a select=ok:[\"ws-a\"] handler list org-a=ok:[\"{ws_a}\"]"),
        "signed-b select=ok:[\"ws-b\"] handler list org-a=ok:[]".to_string(),
        "unsigned select=ok:[] handler list org-a=ok:[]".to_string(),
        "handler move own signed-b=ok:1".to_string(),
        "handler move org-a signed-b=ok:0".to_string(),
        "move org-a unfiltered signed-b=ok:0".to_string(),
        "rename own signed-b=permission-denied".to_string(),
        "re-home own to org-a signed-b=permission-denied".to_string(),
        "insert own signed-b=permission-denied".to_string(),
        "delete own signed-b=permission-denied".to_string(),
        "truncate signed-b=permission-denied".to_string(),
        "nextval signed-b=permission-denied".to_string(),
        "move all unsigned=ok:0".to_string(),
        "delete all unsigned=permission-denied".to_string(),
        "maintenance closed=ok:[] gated=ok:[\"ws-a\", \"ws-b\"] update=permission-denied \
         worker=permission-denied delivery_worker=permission-denied"
            .to_string(),
        format!("workspaces after probes=[\"ws-a:{org_a}:NULL\", \"ws-b:{org_b}:NULL\"]"),
    ];
    assert_eq!(
        observed, expected_observed,
        "workspaces must deny cross-tenant and unsigned access, and every write except its \
         own org's team move, at the database, for the real request login"
    );
}

/// Exact converged posture of `executor_features` (the executor capability
/// inventory): the relation posture as [`signed_request_tenant_posture`]
/// renders it and every policy exactly. Forced RLS keyed by `org_id` with the
/// two tenant-floor policies plus the gateway's cross-org write policy scoped
/// to the delivery worker login; request SELECT only; the delivery worker
/// SELECT, INSERT and DELETE; maintenance SELECT; no platform worker
/// authority. The table owns no sequence. The only column grant is the
/// gateway's UPDATE of the health columns (a heartbeat's health diff).
fn expected_executor_features_posture(names: &PgNames, gateway: &str) -> (String, Vec<String>) {
    let mut acl = vec![
        format!("{gateway}:DELETE"),
        format!("{gateway}:INSERT"),
        format!("{gateway}:SELECT"),
        format!("{}:SELECT", names.maintenance),
        format!("{}:SELECT", names.request),
    ];
    acl.sort();
    let policies = [
        ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY,
        "ah_maintenance_read",
        "ah_tenant_isolation",
    ];
    let org_predicate = format!("((org_id)::text = {}.current_org_id())", names.sec_schema);
    let columns: Vec<String> = ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS
        .iter()
        .map(|column| format!("{gateway}:{column}:UPDATE"))
        .collect();
    (
        format!(
            "executor_features: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={acl:?} request=[\"SELECT\"] column_access=true \
             sequences=[] columns={columns:?}"
        ),
        vec![
            format!(
                "{}|*|{gateway}|true|true",
                ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY
            ),
            format!(
                "ah_maintenance_read|r|{}|(current_setting('ah.maintenance'::text, true) = \
                 'on'::text)|<null>",
                names.maintenance
            ),
            format!("ah_tenant_isolation|*|PUBLIC|{org_predicate}|{org_predicate}"),
        ],
    )
}

/// `executor_features` posture: the relation posture and every policy.
async fn executor_features_posture(pool: &PgPool, names: &PgNames) -> (String, Vec<String>) {
    (
        format!(
            "{} columns={:?}",
            signed_request_tenant_posture(pool, names, "executor_features").await,
            relation_column_acl(pool, "public.executor_features").await
        ),
        owner_keyed_policies(pool, "executor_features").await,
    )
}

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, `executor_features` must converge to
/// exactly the superuser posture, with every grant issued by the relation
/// owner.
async fn assert_restricted_executor_features_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let posture = executor_features_posture(pool, names).await;
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_userbyid(privilege.grantee)::text || ':' \
                || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid = 'public.executor_features'::regclass \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted executor_features grantors");
    log.record(format!(
        "restricted executor_features posture={posture:#?} foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (posture, foreign_grantors),
        (
            expected_executor_features_posture(names, &gateway),
            Vec::<String>::new()
        ),
        "restricted migration must leave executor_features at the exact converged posture"
    );
}

/// `executor_features` (Executor-Enrollment.md §6.8 "Feature-set storage") is
/// created on the hosted backend by `20260926000002_executor_features_org`,
/// every row stamped with the org of its executor's issued SVID. ah-migrate
/// converges it to the forced tenant floor: request SELECT only (hosted
/// placement reads it in the signed org transaction), SELECT/INSERT/DELETE
/// through one cross-org policy for the dedicated executor-gateway login,
/// maintenance's gated SELECT, nothing for the platform or delivery worker.
/// Seeded drift
/// (RLS unforced, a stale permissive policy, the gateway policy dropped, stale
/// and excess grants, maintenance's SELECT taken away) is repaired exactly by
/// re-running the migration. The probes run through the actual request login
/// and prove the database isolates organizations and refuses every request
/// write, while the gateway policy's holder replaces any org's inventory and cannot
/// write a row without an organization.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_executor_features() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_executor_features");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_executor_features_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD grants reach
    // the table, so only product convergence narrows them.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let drift_role = format!("ahmigrate_features_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration())
        .await
        .expect("migrate executor_features with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = executor_features_posture(&inspect, &names).await;

    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    sqlx::raw_sql(&format!(
        "ALTER TABLE executor_features NO FORCE ROW LEVEL SECURITY; \
         CREATE POLICY stale_permissive_policy ON executor_features \
           USING (true) WITH CHECK (true); \
         DROP POLICY {gateway_policy} ON executor_features; \
         GRANT ALL ON TABLE executor_features TO {drift_role}; \
         GRANT INSERT, UPDATE, DELETE ON TABLE executor_features TO {request}; \
         GRANT UPDATE (health) ON TABLE executor_features TO {request}; \
         GRANT SELECT ON TABLE executor_features TO {worker}; \
         GRANT UPDATE ON TABLE executor_features TO {gateway}; \
         GRANT UPDATE (attributes, org_id) ON TABLE executor_features TO {gateway}; \
         REVOKE UPDATE (health) ON TABLE executor_features FROM {gateway}; \
         GRANT SELECT, INSERT, DELETE ON TABLE executor_features TO {delivery_worker}; \
         REVOKE SELECT ON TABLE executor_features FROM {maintenance}",
        gateway_policy = ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY,
        worker = names.worker,
        request = names.request,
        maintenance = names.maintenance,
    ))
    .execute(&inspect)
    .await
    .expect("seed executor_features drift");
    let drifted = executor_features_posture(&inspect, &names).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = executor_features_posture(&inspect, &names).await;
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    sqlx::raw_sql(&format!(
        "INSERT INTO orgs (id, name, slug, status) VALUES \
           ('{org_a}', 'features-org-a', 'features-org-a-{suffix}', 'active'), \
           ('{org_b}', 'features-org-b', 'features-org-b-{suffix}', 'active')",
        suffix = uniq(),
    ))
    .execute(&inspect)
    .await
    .expect("seed two organizations");

    // The gateway policy's holder writes both orgs' inventory (committed), exactly
    // as the executor gateway does on `Hello`, and cannot write an
    // inventory row without an organization.
    let insert = "INSERT INTO executor_features (executor_id, feature_name, feature_version, \
                    attributes, scope, health, updated_at, org_id) \
                  VALUES ($1, 'os.linux', '1.0.0', '\\x7b7d'::bytea, 'system_wide', \
                    'available', 'now', CAST($2 AS UUID))";
    let mut gateway_tx = role_transaction(&inspect, &gateway).await;
    for (executor, org) in [("exec-a", &org_a), ("exec-b", &org_b)] {
        sqlx::query(insert)
            .bind(executor)
            .bind(org.as_str())
            .execute(&mut *gateway_tx)
            .await
            .unwrap_or_else(|error| panic!("gateway writes {executor}: {error}"));
    }
    gateway_tx.commit().await.expect("commit the gateway's inventory");

    let request = request_login_pool(&inspect, &url, &names).await;
    let unfiltered = "SELECT executor_id FROM executor_features ORDER BY 1";
    let mut observed = Vec::new();
    for (label, org_id) in [
        ("signed-a", Some(&org_a)),
        ("signed-b", Some(&org_b)),
        ("unsigned", None),
    ] {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned read probe"),
        };
        let visible =
            sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *transaction).await;
        transaction.rollback().await.expect("rollback read probe");
        observed.push(format!("{label} select={}", probe_outcome(visible)));
    }
    let signed_a_writes: [(&str, &str, Vec<&str>); 5] = [
        ("insert own", insert, vec!["exec-a2", org_a.as_str()]),
        ("insert org-b", insert, vec!["exec-b2", org_b.as_str()]),
        (
            "mark own unavailable",
            "UPDATE executor_features SET health = 'unavailable'",
            vec![],
        ),
        ("erase own", "DELETE FROM executor_features", vec![]),
        ("truncate", "TRUNCATE executor_features", vec![]),
    ];
    for (label, statement, binds) in signed_a_writes {
        let mut signed_a = signed_login_transaction(&request, &inspect, &names, &org_a).await;
        let mut query = sqlx::query(statement);
        for bind in binds {
            query = query.bind(bind);
        }
        let result = query.execute(&mut *signed_a).await.map(|done| done.rows_affected());
        signed_a.rollback().await.expect("rollback signed write probe");
        observed.push(format!("{label} signed-a={}", probe_outcome(result)));
    }

    let mut gateway_tx = role_transaction(&inspect, &gateway).await;
    let gateway_read =
        sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *gateway_tx).await;
    let gateway_clear = sqlx::query("DELETE FROM executor_features WHERE executor_id = 'exec-b'")
        .execute(&mut *gateway_tx)
        .await
        .map(|done| done.rows_affected());
    gateway_tx.rollback().await.expect("rollback gateway probe");
    let mut gateway_tx = role_transaction(&inspect, &gateway).await;
    let gateway_update = sqlx::query(
        "UPDATE executor_features SET health = 'degraded', health_detail = 'probe', \
           updated_at = 'now' WHERE executor_id = 'exec-a'",
    )
    .execute(&mut *gateway_tx)
    .await
    .map(|done| done.rows_affected());
    gateway_tx.rollback().await.expect("rollback gateway update probe");
    let mut gateway_tx = role_transaction(&inspect, &gateway).await;
    let gateway_restamp = sqlx::query("UPDATE executor_features SET org_id = org_id")
        .execute(&mut *gateway_tx)
        .await
        .map(|done| done.rows_affected());
    gateway_tx.rollback().await.expect("rollback gateway re-stamp probe");
    let mut gateway_tx = role_transaction(&inspect, &gateway).await;
    let gateway_attributes =
        sqlx::query("UPDATE executor_features SET attributes = '\\x7b7d'::bytea")
            .execute(&mut *gateway_tx)
            .await
            .map(|done| done.rows_affected());
    gateway_tx.rollback().await.expect("rollback gateway attributes probe");
    let mut gateway_tx = role_transaction(&inspect, &gateway).await;
    let orgless = sqlx::query(
        "INSERT INTO executor_features (executor_id, feature_name, feature_version, \
           attributes, scope, health, updated_at) \
         VALUES ('exec-none', 'os.linux', '1.0.0', '\\x7b7d'::bytea, 'system_wide', \
           'available', 'now')",
    )
    .execute(&mut *gateway_tx)
    .await
    .map(|done| done.rows_affected());
    gateway_tx.rollback().await.expect("rollback gateway org-less probe");
    let orgless = match orgless {
        Err(error) if error.to_string().contains("null value in column \"org_id\"") => {
            "not-null-violation".to_string()
        }
        other => probe_outcome(other),
    };
    observed.push(format!(
        "gateway select={} clear exec-b={} update health={} re-stamp org={} \
         update attributes={} org-less insert={orgless}",
        probe_outcome(gateway_read),
        probe_outcome(gateway_clear),
        probe_outcome(gateway_update),
        probe_outcome(gateway_restamp),
        probe_outcome(gateway_attributes),
    ));

    let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
    let closed = sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let gated = sqlx::query_scalar::<_, String>(unfiltered).fetch_all(&mut *maintenance).await;
    let write = sqlx::query("DELETE FROM executor_features")
        .execute(&mut *maintenance)
        .await
        .map(|done| done.rows_affected());
    maintenance.rollback().await.expect("rollback maintenance probe");
    let mut platform_worker = role_transaction(&inspect, &names.worker).await;
    let worker_read = sqlx::query_scalar::<_, String>(unfiltered)
        .fetch_all(&mut *platform_worker)
        .await;
    platform_worker.rollback().await.expect("rollback platform worker probe");
    let mut delivery = role_transaction(&inspect, &delivery_worker).await;
    let delivery_write = sqlx::query("DELETE FROM executor_features WHERE executor_id = 'exec-b'")
        .execute(&mut *delivery)
        .await
        .map(|done| done.rows_affected());
    delivery.rollback().await.expect("rollback delivery worker probe");
    observed.push(format!(
        "maintenance closed={} gated={} delete={} platform worker={} delivery worker={}",
        probe_outcome(closed),
        probe_outcome(gated),
        probe_outcome(write),
        probe_outcome(worker_read),
        probe_outcome(delivery_write),
    ));
    let intact: Vec<String> = sqlx::query_scalar(
        "SELECT executor_id || ':' || org_id::text || ':' || health \
         FROM executor_features ORDER BY executor_id",
    )
    .fetch_all(&inspect)
    .await
    .expect("inspect the inventory after probes");
    observed.push(format!("inventory after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected = expected_executor_features_posture(&names, &gateway);
    assert_eq!(
        migrated, expected,
        "full-current must force tenant RLS on executor_features with the exact policies and \
         direct ACL"
    );
    assert_ne!(
        drifted.0, expected.0,
        "the seeded drift must change the posture"
    );
    assert_ne!(
        drifted.1, expected.1,
        "the seeded drift must change the policies"
    );
    reconverged.expect("re-converge executor_features policy and ACL drift");
    assert_eq!(
        repaired, expected,
        "re-running full-current must repair the executor_features RLS, policy and grant drift"
    );
    let expected_observed = vec![
        "signed-a select=ok:[\"exec-a\"]".to_string(),
        "signed-b select=ok:[\"exec-b\"]".to_string(),
        "unsigned select=ok:[]".to_string(),
        "insert own signed-a=permission-denied".to_string(),
        "insert org-b signed-a=permission-denied".to_string(),
        "mark own unavailable signed-a=permission-denied".to_string(),
        "erase own signed-a=permission-denied".to_string(),
        "truncate signed-a=permission-denied".to_string(),
        "gateway select=ok:[\"exec-a\", \"exec-b\"] clear exec-b=ok:1 update health=ok:1 \
         re-stamp org=permission-denied update attributes=permission-denied \
         org-less insert=not-null-violation"
            .to_string(),
        "maintenance closed=ok:[] gated=ok:[\"exec-a\", \"exec-b\"] delete=permission-denied \
         platform worker=permission-denied delivery worker=permission-denied"
            .to_string(),
        format!(
            "inventory after probes=[\"exec-a:{org_a}:available\", \
             \"exec-b:{org_b}:available\"]"
        ),
    ];
    assert_eq!(
        observed, expected_observed,
        "executor_features must isolate organizations and refuse every request write at the \
         database, while the gateway identity writes any org's inventory"
    );
}

/// The hosted executor-gateway control plane as the catalog shows it: the
/// gateway role's attributes and memberships; for `server_nodes`,
/// `executor_gateways` and `issued_svids` the RLS flags, every policy, the
/// direct and column ACLs and the effective privileges of every serving
/// principal; the gateway's slice of `commands`; and the presence resolver's
/// hardening.
async fn gateway_control_plane_posture(pool: &PgPool, names: &PgNames) -> Vec<String> {
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let mut posture = Vec::new();
    let role: String = sqlx::query_scalar(
        "SELECT 'login=' || role.rolcanlogin || ' inherit=' || role.rolinherit \
                || ' super=' || role.rolsuper || ' bypassrls=' || role.rolbypassrls \
                || ' createdb=' || role.rolcreatedb || ' createrole=' || role.rolcreaterole \
                || ' replication=' || role.rolreplication \
                || ' parents=' || (SELECT COUNT(*) FROM pg_auth_members membership \
                                   WHERE membership.member = role.oid) \
                || ' non_creator_members=' || (SELECT COUNT(*) FROM pg_auth_members membership \
                     JOIN pg_roles grantor ON grantor.oid = membership.grantor \
                     WHERE membership.roleid = role.oid \
                       AND NOT (membership.admin_option AND NOT membership.inherit_option \
                                AND NOT membership.set_option AND grantor.rolsuper)) \
         FROM pg_roles role WHERE role.rolname = $1",
    )
    .bind(&gateway)
    .fetch_one(pool)
    .await
    .expect("inspect gateway role");
    posture.push(format!("role {role}"));
    for table in ["server_nodes", "executor_gateways", "issued_svids"] {
        let relation = format!("public.{table}");
        let (enabled, forced): (bool, bool) = sqlx::query_as(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
             WHERE oid = $1::text::regclass",
        )
        .bind(&relation)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect RLS of {table}: {error}"));
        posture.push(format!(
            "{table}: enabled={enabled} forced={forced} policies={:?} acl={:?} columns={:?}",
            owner_keyed_policies(pool, table).await,
            relation_acl(pool, &relation).await,
            relation_column_acl(pool, &relation).await,
        ));
        for role in [
            names.request.as_str(),
            names.maintenance.as_str(),
            names.worker.as_str(),
            delivery_worker.as_str(),
            gateway.as_str(),
        ] {
            let role_label = if role == gateway {
                "gateway"
            } else if role == delivery_worker {
                "delivery"
            } else if role == names.worker {
                "worker"
            } else if role == names.maintenance {
                "maintenance"
            } else {
                "request"
            };
            posture.push(format!(
                "{table} {role_label}={}",
                effective_table_privileges(pool, role, &relation).await
            ));
        }
    }
    let command_policies: Vec<String> = owner_keyed_policies(pool, "commands")
        .await
        .into_iter()
        .filter(|policy| policy.contains(gateway.as_str()))
        .collect();
    let command_acl: Vec<String> = relation_acl(pool, "public.commands")
        .await
        .into_iter()
        .filter(|entry| entry.starts_with(&format!("{gateway}:")))
        .collect();
    let command_columns: Vec<String> = relation_column_acl(pool, "public.commands")
        .await
        .into_iter()
        .filter(|entry| entry.starts_with(&format!("{gateway}:")))
        .collect();
    posture.push(format!(
        "commands gateway policies={command_policies:?} acl={command_acl:?} \
         columns={command_columns:?} effective={}",
        effective_table_privileges(pool, &gateway, "public.commands").await
    ));
    let definer: Vec<String> = sqlx::query_scalar(
        "SELECT 'secdef=' || routine.prosecdef || ' owner=' || pg_get_userbyid(routine.proowner) \
                || ' config=' || COALESCE(routine.proconfig::text, '<null>') \
                || ' volatility=' || routine.provolatile::text \
                || ' args=' || pg_get_function_arguments(routine.oid) \
                || ' result=' || pg_get_function_result(routine.oid) \
                || ' acl=' || COALESCE((SELECT string_agg( \
                     CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                          ELSE pg_get_userbyid(privilege.grantee)::text END \
                     || ':' || privilege.privilege_type || ':' || privilege.is_grantable \
                     || ':' || pg_get_userbyid(privilege.grantor), ',' ORDER BY 1) \
                   FROM aclexplode(COALESCE(routine.proacl, \
                     acldefault('f', routine.proowner))) privilege \
                   WHERE privilege.grantee <> routine.proowner), '') \
         FROM pg_catalog.pg_proc routine \
         WHERE routine.pronamespace = 'public'::regnamespace AND routine.proname = $1",
    )
    .bind(ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION)
    .fetch_all(pool)
    .await
    .expect("inspect presence resolver");
    posture.push(format!("presence resolver={definer:?}"));
    posture
}

fn expected_gateway_control_plane_posture(names: &PgNames) -> Vec<String> {
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let tenant_predicate = format!("(tenant = {}.current_org_id())", names.sec_schema);
    let mut gateway_writes = vec![
        format!("{gateway}:INSERT"),
        format!("{gateway}:SELECT"),
        format!("{gateway}:UPDATE"),
    ];
    let mut gateways_acl = gateway_writes.clone();
    gateways_acl.push(format!("{}:SELECT", names.owner));
    gateways_acl.push(format!("{}:SELECT", names.maintenance));
    gateways_acl.sort();
    let lease_predicate = format!("(org_id = {}.current_org_id())", names.sec_schema);
    gateway_writes.sort();
    let mut svid_acl = vec![
        format!("{gateway}:SELECT"),
        format!("{}:SELECT", names.maintenance),
        format!("{}:SELECT", names.owner),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
    ];
    svid_acl.sort();
    let none = "[] column_access=false";
    let mut update_columns: Vec<String> = ah_local_db::HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS
        .iter()
        .map(|column| format!("{gateway}:{column}:UPDATE"))
        .collect();
    update_columns.sort();
    vec![
        "role login=true inherit=false super=false bypassrls=false createdb=false \
         createrole=false replication=false parents=0 non_creator_members=0"
            .to_string(),
        format!(
            "server_nodes: enabled=false forced=false policies=[] acl={gateway_writes:?} \
             columns=[]"
        ),
        format!("server_nodes request={none}"),
        format!("server_nodes maintenance={none}"),
        format!("server_nodes worker={none}"),
        format!("server_nodes delivery={none}"),
        "server_nodes gateway=[\"SELECT\", \"INSERT\", \"UPDATE\"] column_access=true".to_string(),
        format!(
            "executor_gateways: enabled=true forced=true policies={:?} acl={gateways_acl:?} \
             columns=[]",
            vec![
                format!(
                    "{}|*|{gateway}|true|true",
                    ah_local_db::HOSTED_EXECUTOR_GATEWAY_POLICY
                ),
                format!(
                    "ah_maintenance_read|r|{}|(current_setting('ah.maintenance'::text, true) \
                     = 'on'::text)|<null>",
                    names.maintenance
                ),
                format!(
                    "{}|r|{}|true|<null>",
                    ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY,
                    names.owner
                ),
                format!("ah_tenant_isolation|*|PUBLIC|{lease_predicate}|{lease_predicate}"),
            ]
        ),
        format!("executor_gateways request={none}"),
        "executor_gateways maintenance=[\"SELECT\"] column_access=true".to_string(),
        format!("executor_gateways worker={none}"),
        format!("executor_gateways delivery={none}"),
        "executor_gateways gateway=[\"SELECT\", \"INSERT\", \"UPDATE\"] column_access=true"
            .to_string(),
        format!(
            "issued_svids: enabled=true forced=true policies={:?} acl={svid_acl:?} \
             columns={:?}",
            vec![
                format!(
                    "{}|r|{gateway}|true|<null>",
                    ah_local_db::HOSTED_ISSUED_SVIDS_GATEWAY_POLICY
                ),
                format!(
                    "ah_maintenance_read|r|{}|(current_setting('ah.maintenance'::text, true) \
                     = 'on'::text)|<null>",
                    names.maintenance
                ),
                format!("ah_tenant_isolation|*|PUBLIC|{tenant_predicate}|{tenant_predicate}"),
            ],
            vec![format!("{}:revoked_at:UPDATE", names.request)],
        ),
        "issued_svids request=[\"SELECT\", \"INSERT\"] column_access=true".to_string(),
        "issued_svids maintenance=[\"SELECT\"] column_access=true".to_string(),
        format!("issued_svids worker={none}"),
        format!("issued_svids delivery={none}"),
        "issued_svids gateway=[\"SELECT\"] column_access=true".to_string(),
        format!(
            "commands gateway policies={:?} acl={:?} columns={update_columns:?} \
             effective=[\"SELECT\", \"DELETE\"] column_access=true",
            vec![format!(
                "{}|*|{gateway}|true|true",
                ah_local_db::HOSTED_COMMANDS_GATEWAY_POLICY
            )],
            vec![format!("{gateway}:DELETE"), format!("{gateway}:SELECT")],
        ),
        format!(
            "presence resolver=[\"secdef=true owner={owner} config={{\\\"search_path=pg_catalog, \
             public\\\"}} volatility=s args= result={result} acl={request}:EXECUTE:false:{owner}\"]",
            owner = names.owner,
            request = names.request,
            result = ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_RESULT,
        ),
    ]
}

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, the executor-gateway control plane must
/// converge to exactly the superuser posture: every relation grant issued by
/// the relation owner, and the presence resolver's EXECUTE granted by its
/// owner (it is created after `SET LOCAL ROLE` to the schema owner, so no
/// REVOKE/GRANT degraded to a WARNING and PUBLIC holds nothing).
async fn assert_restricted_gateway_control_plane_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let posture = gateway_control_plane_posture(pool, names).await;
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT relation.relname::text || ':' \
                || pg_get_userbyid(privilege.grantee)::text || ':' \
                || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid IN ('public.server_nodes'::regclass, \
                                'public.executor_gateways'::regclass, \
                                'public.issued_svids'::regclass, \
                                'public.commands'::regclass) \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted gateway control-plane grantors");
    log.record(format!(
        "restricted gateway control plane posture={posture:#?} \
         foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (posture, foreign_grantors),
        (
            expected_gateway_control_plane_posture(names),
            Vec::<String>::new()
        ),
        "restricted migration must leave the gateway control plane at the exact converged posture"
    );
}

/// Batch 11: the hosted executor-gateway control plane
/// (Durable-Execution-State-and-HA.md §4, axis 2) converges onto the
/// dedicated executor-gateway login, and `issued_svids` onto forced tenant
/// row-level security keyed on `tenant`.
///
/// `full-current` produces the exact posture of
/// [`expected_gateway_control_plane_posture`]; seeded drift (a widened
/// gateway role, request grants on the control plane, unforced RLS and a stale
/// permissive policy on `executor_gateways`, the gateway's `issued_svids` and
/// `commands` policies dropped, request DELETE and column UPDATE on
/// `issued_svids`, a gateway INSERT and payload UPDATE on `commands`, PUBLIC
/// EXECUTE on the presence resolver) is repaired exactly by re-running it.
///
/// The probes run through the actual request login (signed as org A, org B,
/// and unsigned) and through the gateway, both workers and maintenance, and
/// prove the database itself: org A reads only its own SVIDs and gateway rows
/// (the latter only through the presence resolver, even with the maintenance
/// setting forged), cannot forge, re-home or delete org B's SVIDs, and has no
/// privilege on `executor_gateways` or `server_nodes`; the gateway looks up any
/// org's SVID by serial but writes none, registers its node, claims a
/// connection and a command, and can neither enqueue nor retarget a command;
/// neither worker nor maintenance can reach the gateway's relations beyond
/// maintenance's gated SVID read.
#[tokio::test]
async fn migrator_converges_the_executor_gateway_control_plane() {
    let mut log = TestLog::new("migrator_converges_the_executor_gateway_control_plane");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_gateway_plane_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: Vec::new(),
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration()).await.expect("migrate the gateway control plane");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = gateway_control_plane_posture(&inspect, &names).await;

    sqlx::raw_sql(&format!(
        "ALTER ROLE {gateway} INHERIT; \
         GRANT {worker} TO {gateway}; \
         GRANT SELECT, INSERT ON TABLE server_nodes TO {request}; \
         ALTER TABLE executor_gateways NO FORCE ROW LEVEL SECURITY; \
         CREATE POLICY stale_permissive_policy ON executor_gateways USING (true); \
         DROP POLICY ah_tenant_isolation ON executor_gateways; \
         REVOKE SELECT ON TABLE executor_gateways FROM {maintenance}; \
         GRANT SELECT, UPDATE ON TABLE executor_gateways TO {request}; \
         DROP POLICY {svid_policy} ON issued_svids; \
         GRANT DELETE ON TABLE issued_svids TO {request}; \
         GRANT UPDATE (tenant) ON TABLE issued_svids TO {request}; \
         DROP POLICY {commands_policy} ON commands; \
         GRANT INSERT ON TABLE commands TO {gateway}; \
         GRANT UPDATE (payload) ON TABLE commands TO {gateway}; \
         GRANT EXECUTE ON FUNCTION {presence}() TO PUBLIC",
        worker = names.worker,
        request = names.request,
        maintenance = names.maintenance,
        svid_policy = ah_local_db::HOSTED_ISSUED_SVIDS_GATEWAY_POLICY,
        commands_policy = ah_local_db::HOSTED_COMMANDS_GATEWAY_POLICY,
        presence = ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION,
    ))
    .execute(&inspect)
    .await
    .expect("seed gateway control-plane drift");
    let drifted = gateway_control_plane_posture(&inspect, &names).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = gateway_control_plane_posture(&inspect, &names).await;
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    sqlx::raw_sql(&format!(
        "INSERT INTO orgs (id, name, slug, status) VALUES \
           ('{org_a}', 'gateway-org-a', 'gateway-org-a-{suffix}', 'active'), \
           ('{org_b}', 'gateway-org-b', 'gateway-org-b-{suffix}', 'active'); \
         INSERT INTO server_nodes VALUES ('gw-1', 'v', 'e', 't', 't'); \
         INSERT INTO issued_svids (serial_hex, tenant, vm_id, spiffe_id, issued_at, expires_at) \
           VALUES ('a1', '{org_a}', 'exec-a', 'spiffe://t/ah/executor/exec-a', 1, 4102444800), \
                  ('b1', '{org_b}', 'exec-b', 'spiffe://t/ah/executor/exec-b', 1, 4102444800); \
         INSERT INTO executor_gateways (cell_id, executor_id, owner_node, epoch, \
             lease_deadline, svid_serial, org_id) \
           VALUES ('c', 'exec-a', 'gw-1', 1, '2100-01-01T00:00:00.000Z', 'a1', '{org_a}'), \
                  ('c', 'exec-b', 'gw-1', 1, '2100-01-01T00:00:00.000Z', 'b1', '{org_b}'); \
         INSERT INTO commands (command_id, executor_id, cell_id, shard_id, org_id, \
             shard_epoch, verb, idempotent, state, created_at) \
           VALUES ('cmd-b', 'exec-b', 'c', 's', '{org_b}', 1, 'v', 0, 'queued', 't')",
        suffix = uniq(),
    ))
    .execute(&inspect)
    .await
    .expect("seed two organizations' executors");

    let request = request_login_pool(&inspect, &url, &names).await;
    let presence = format!(
        "SELECT executor_id FROM {}() ORDER BY 1",
        ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION
    );
    let svids = "SELECT serial_hex FROM issued_svids ORDER BY 1";
    let insert_svid = "INSERT INTO issued_svids (serial_hex, tenant, vm_id, spiffe_id, \
                         issued_at, expires_at) VALUES ($1, $2, 'exec-new', 'spiffe://t/x', 1, 2)";
    let mut observed = Vec::new();
    for (label, org_id) in [
        ("signed-a", Some(&org_a)),
        ("signed-b", Some(&org_b)),
        ("unsigned", None),
    ] {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned probe"),
        };
        let visible_svids =
            sqlx::query_scalar::<_, String>(svids).fetch_all(&mut *transaction).await;
        let visible_gateways =
            sqlx::query_scalar::<_, String>(&presence).fetch_all(&mut *transaction).await;
        transaction.rollback().await.expect("rollback read probe");
        observed.push(format!(
            "{label} svids={} presence={}",
            probe_outcome(visible_svids),
            probe_outcome(visible_gateways)
        ));
    }
    // A forged maintenance setting widens nothing: the resolver's own
    // organization predicate is the boundary.
    let mut forged = signed_login_transaction(&request, &inspect, &names, &org_a).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *forged)
        .await
        .expect("forge the maintenance setting");
    let forged_presence = sqlx::query_scalar::<_, String>(&presence).fetch_all(&mut *forged).await;
    forged.rollback().await.expect("rollback forged probe");
    observed.push(format!(
        "signed-a forged-maintenance presence={}",
        probe_outcome(forged_presence)
    ));
    let signed_a_writes: [(&str, &str, Vec<&str>); 10] = [
        ("issue own", insert_svid, vec!["a-new", org_a.as_str()]),
        (
            "issue for org-b",
            insert_svid,
            vec!["b-new", org_b.as_str()],
        ),
        (
            "re-home org-b svid",
            "UPDATE issued_svids SET tenant = $1 WHERE serial_hex = 'b1'",
            vec![org_a.as_str()],
        ),
        (
            "revoke org-b svid",
            "UPDATE issued_svids SET revoked_at = 1 WHERE serial_hex = 'b1'",
            vec![],
        ),
        (
            "revoke own svid",
            "UPDATE issued_svids SET revoked_at = 1 WHERE serial_hex = 'a1'",
            vec![],
        ),
        ("delete svids", "DELETE FROM issued_svids", vec![]),
        ("read gateways", "SELECT 1 FROM executor_gateways", vec![]),
        (
            "hijack org-b gateway",
            "UPDATE executor_gateways SET svid_serial = 'a1' WHERE executor_id = 'exec-b'",
            vec![],
        ),
        (
            "forge gateway",
            "INSERT INTO executor_gateways (cell_id, executor_id, epoch, svid_serial) \
             VALUES ('c', 'exec-x', 0, 'a1')",
            vec![],
        ),
        ("read nodes", "SELECT 1 FROM server_nodes", vec![]),
    ];
    for (label, statement, binds) in signed_a_writes {
        let mut signed_a = signed_login_transaction(&request, &inspect, &names, &org_a).await;
        let mut query = sqlx::query(statement);
        for bind in binds {
            query = query.bind(bind);
        }
        let result = query.execute(&mut *signed_a).await.map(|done| done.rows_affected());
        signed_a.rollback().await.expect("rollback signed write probe");
        observed.push(format!("{label} signed-a={}", probe_outcome(result)));
    }

    let gateway_statements: [(&str, &str); 10] = [
        (
            "lookup org-b serial",
            "SELECT count(*) FROM issued_svids WHERE serial_hex = 'b1'",
        ),
        (
            "issue svid",
            "INSERT INTO issued_svids (serial_hex, tenant, vm_id, spiffe_id, \
             issued_at, expires_at) VALUES ('g', 'x', 'y', 'z', 1, 2)",
        ),
        ("revoke svid", "UPDATE issued_svids SET revoked_at = 1"),
        (
            "register node",
            "INSERT INTO server_nodes VALUES ('gw-2', 'v', 'e', 't', 't') \
             ON CONFLICT (node_id) DO UPDATE SET heartbeat_at = excluded.heartbeat_at",
        ),
        (
            "claim connection",
            "UPDATE executor_gateways SET owner_node = 'gw-1', epoch = epoch + 1 \
             WHERE executor_id = 'exec-b'",
        ),
        (
            "claim command",
            "UPDATE commands SET state = 'claimed', claim_owner = 'gw-1', \
             attempt_count = attempt_count + 1 \
             WHERE command_id = (SELECT command_id FROM commands WHERE state = 'queued' \
                                 FOR UPDATE SKIP LOCKED LIMIT 1)",
        ),
        (
            "retarget command",
            "UPDATE commands SET executor_id = 'exec-a' WHERE command_id = 'cmd-b'",
        ),
        (
            "enqueue command",
            "INSERT INTO commands (command_id, executor_id, cell_id, shard_id, org_id, \
             shard_epoch, verb, idempotent, state, created_at) \
             VALUES ('cmd-x', 'exec-a', 'c', 's', 'x', 1, 'v', 0, 'queued', 't')",
        ),
        (
            "purge commands",
            "DELETE FROM commands WHERE completed_at IS NOT NULL",
        ),
        (
            "presence resolver",
            "SELECT 1 FROM executor_gateway_presence()",
        ),
    ];
    for (label, statement) in gateway_statements {
        let mut transaction = role_transaction(&inspect, &gateway).await;
        let result = sqlx::query(statement)
            .execute(&mut *transaction)
            .await
            .map(|done| done.rows_affected());
        transaction.rollback().await.expect("rollback gateway probe");
        observed.push(format!("gateway {label}={}", probe_outcome(result)));
    }

    for (label, role) in [
        ("delivery", delivery_worker.as_str()),
        ("worker", names.worker.as_str()),
        ("maintenance", names.maintenance.as_str()),
    ] {
        let mut outcomes = Vec::new();
        for statement in [
            "SELECT 1 FROM server_nodes",
            "SELECT 1 FROM executor_gateways",
            "SELECT serial_hex FROM issued_svids ORDER BY 1",
        ] {
            let mut transaction = role_transaction(&inspect, role).await;
            let result =
                sqlx::query_scalar::<_, String>(statement).fetch_all(&mut *transaction).await;
            transaction.rollback().await.expect("rollback principal probe");
            outcomes.push(probe_outcome(result.map(|rows| rows.len())));
        }
        observed.push(format!("{label} nodes/gateways/svids={outcomes:?}"));
    }
    let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let gated = sqlx::query_scalar::<_, String>(svids).fetch_all(&mut *maintenance).await;
    maintenance.rollback().await.expect("rollback maintenance probe");
    observed.push(format!("maintenance gated svids={}", probe_outcome(gated)));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected = expected_gateway_control_plane_posture(&names);
    assert_eq!(
        migrated, expected,
        "full-current must converge the gateway control plane"
    );
    assert_ne!(
        drifted, expected,
        "the seeded drift must change the posture"
    );
    reconverged.expect("re-converge the gateway control plane");
    assert_eq!(
        repaired, expected,
        "re-running full-current must repair every seeded drift"
    );
    let expected_observed: Vec<String> = vec![
        "signed-a svids=ok:[\"a1\"] presence=ok:[\"exec-a\"]".to_string(),
        "signed-b svids=ok:[\"b1\"] presence=ok:[\"exec-b\"]".to_string(),
        "unsigned svids=ok:[] presence=ok:[]".to_string(),
        "signed-a forged-maintenance presence=ok:[\"exec-a\"]".to_string(),
        "issue own signed-a=ok:1".to_string(),
        "issue for org-b signed-a=rls-denied".to_string(),
        "re-home org-b svid signed-a=permission-denied".to_string(),
        "revoke org-b svid signed-a=ok:0".to_string(),
        "revoke own svid signed-a=ok:1".to_string(),
        "delete svids signed-a=permission-denied".to_string(),
        "read gateways signed-a=permission-denied".to_string(),
        "hijack org-b gateway signed-a=permission-denied".to_string(),
        "forge gateway signed-a=permission-denied".to_string(),
        "read nodes signed-a=permission-denied".to_string(),
        "gateway lookup org-b serial=ok:1".to_string(),
        "gateway issue svid=permission-denied".to_string(),
        "gateway revoke svid=permission-denied".to_string(),
        "gateway register node=ok:1".to_string(),
        "gateway claim connection=ok:1".to_string(),
        "gateway claim command=ok:1".to_string(),
        "gateway retarget command=permission-denied".to_string(),
        "gateway enqueue command=permission-denied".to_string(),
        "gateway purge commands=ok:0".to_string(),
        "gateway presence resolver=permission-denied".to_string(),
        "delivery nodes/gateways/svids=[\"permission-denied\", \"permission-denied\", \
         \"permission-denied\"]"
            .to_string(),
        "worker nodes/gateways/svids=[\"permission-denied\", \"permission-denied\", \
         \"permission-denied\"]"
            .to_string(),
        "maintenance nodes/gateways/svids=[\"permission-denied\", \"ok:0\", \"ok:0\"]".to_string(),
        "maintenance gated svids=ok:[\"a1\", \"b1\"]".to_string(),
    ];
    assert_eq!(
        observed, expected_observed,
        "the database must isolate organizations on issued_svids and executor_gateways and \
         confine the gateway login to its control plane"
    );
}

/// Exact converged posture of `org_executor_policies` and
/// `policy_decision_log` as [`signed_request_tenant_posture`] renders it:
/// forced RLS with exactly the two tenant policies and maintenance SELECT; the
/// request role only reads the executor policy (no hosted path writes it) and
/// only reads and appends the decision chain (never UPDATE or DELETE). Neither
/// relation owns a sequence.
fn expected_executor_policy_postures(names: &PgNames) -> Vec<String> {
    let maintenance_select = format!("{}:SELECT", names.maintenance);
    let mut policy_acl = vec![
        maintenance_select.clone(),
        format!("{}:SELECT", names.request),
    ];
    policy_acl.sort();
    let mut log_acl = vec![
        maintenance_select,
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
    ];
    log_acl.sort();
    let policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    vec![
        format!(
            "org_executor_policies: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={policy_acl:?} request=[\"SELECT\"] \
             column_access=true sequences=[]"
        ),
        format!(
            "policy_decision_log: enabled=true forced=true policies={policies:?} \
             tenant_policy_exact=true acl={log_acl:?} request=[\"SELECT\", \"INSERT\"] \
             column_access=true sequences=[]"
        ),
    ]
}

/// The user triggers on `policy_decision_log`, as `name enabled definition`.
/// Convergence must leave the genesis append-only trigger exactly in place.
async fn policy_decision_log_triggers(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT tgname::text || ' ' || tgenabled::text || ' ' || pg_get_triggerdef(oid) \
         FROM pg_catalog.pg_trigger \
         WHERE tgrelid = 'public.policy_decision_log'::regclass AND NOT tgisinternal \
         ORDER BY tgname",
    )
    .fetch_all(pool)
    .await
    .expect("inspect policy_decision_log triggers")
}

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, `org_executor_policies` and
/// `policy_decision_log` must converge to exactly the posture the superuser
/// migration produces, with every grant issued by the relation owner. A
/// REVOKE the login cannot perform would degrade to a WARNING and leave the
/// platform's request UPDATE/DELETE in place, which this pins.
async fn assert_restricted_executor_policy_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let mut postures = Vec::new();
    for table in ["org_executor_policies", "policy_decision_log"] {
        postures.push(signed_request_tenant_posture(pool, names, table).await);
    }
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT relation.relname::text || ':' || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.oid IN ('public.org_executor_policies'::regclass, \
                                'public.policy_decision_log'::regclass) \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted executor policy grantors");
    let triggers = policy_decision_log_triggers(pool).await;
    log.record(format!(
        "restricted executor policy postures={postures:#?} foreign_grantors={foreign_grantors:?} \
         triggers={triggers:?}"
    ));
    assert_eq!(
        (postures, foreign_grantors, triggers.len()),
        (
            expected_executor_policy_postures(names),
            Vec::<String>::new(),
            1
        ),
        "restricted migration must leave org_executor_policies and policy_decision_log at the \
         exact converged posture, with the append-only trigger in place"
    );
}

/// `org_executor_policies` and `policy_decision_log` (Executor-Enrollment.md
/// §2.4.5, §3.4.1) are product genesis tenant tables outside the pinned
/// platform registry. Their stores run every operation in the owning org's
/// signed tenant transaction, so ah-migrate converges both to the forced
/// tenant floor: the request role only reads the executor policy (no hosted
/// path writes it) and only reads and appends the decision chain (the spec's
/// INSERT-only grants beside the append-only trigger). The probes run through
/// the actual request login and prove the database, not the stores' WHERE
/// clauses, isolates organizations, and that no request, not even for its own
/// org, can rewrite or delete a recorded decision.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_executor_policy_and_decision_log() {
    let mut log =
        TestLog::new("migrator_forces_tenant_isolation_on_executor_policy_and_decision_log");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_executor_policy_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD reaches both
    // relations, so only product convergence narrows it.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_executor_policy_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };
    let tables = ["org_executor_policies", "policy_decision_log"];

    run_migration(migration())
        .await
        .expect("migrate org_executor_policies and policy_decision_log with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let mut migrated = Vec::new();
    for table in tables {
        migrated.push(signed_request_tenant_posture(&inspect, &names, table).await);
    }
    let migrated_triggers = policy_decision_log_triggers(&inspect).await;

    // Seed the drift an older rollout or a manual repair could leave behind:
    // RLS off, a stale permissive policy, and direct grants to PUBLIC, an
    // unknown role, the platform worker and excess request authority.
    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    for table in tables {
        sqlx::raw_sql(&format!(
            "ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY; \
             ALTER TABLE {table} DISABLE ROW LEVEL SECURITY; \
             CREATE POLICY stale_permissive_policy ON {table} USING (true) WITH CHECK (true); \
             GRANT ALL ON TABLE {table} TO {drift_role}; \
             GRANT SELECT ON TABLE {table} TO PUBLIC; \
             GRANT SELECT, INSERT ON TABLE {table} TO {worker}; \
             GRANT ALL ON TABLE {table} TO {request} WITH GRANT OPTION",
            worker = names.worker,
            request = names.request,
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
    }
    let mut drifted = Vec::new();
    for table in tables {
        drifted.push(signed_request_tenant_posture(&inspect, &names, table).await);
    }
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let mut repaired = Vec::new();
    for table in tables {
        repaired.push(signed_request_tenant_posture(&inspect, &names, table).await);
    }
    let repaired_triggers = policy_decision_log_triggers(&inspect).await;
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}\ntriggers={migrated_triggers:?} -> {repaired_triggers:?}"
    ));

    // Org A has revoked self-enrollment at epoch 5; org B allows it at epoch 2.
    // Each org has one recorded decision.
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, key, allowed, epoch) in [(&org_a, "a", 0, 5), (&org_b, "b", 1, 2)] {
        sqlx::raw_sql(&format!(
            "INSERT INTO orgs (id, name, slug, status) \
               VALUES ('{org_id}', 'executor-policy-{key}', 'executor-policy-{key}-{suffix}', \
                       'active'); \
             INSERT INTO org_executor_policies \
               (org_id, self_enroll_allowed, policy_name, policy_version, access_epoch) \
               VALUES ('{org_id}', {allowed}, 'policy-{key}', 'v{epoch}', {epoch}); \
             INSERT INTO policy_decision_log \
               (org_id, seq, decision_id, request_id, actor_id_hash, executor_id, verb, \
                decision, reason_code, policy_version, access_epoch, trace_id, decided_at, \
                prev_hash, event_hash) \
               VALUES ('{org_id}', 1, 'decision-{key}', 'request-{key}', 'actor-{key}', NULL, \
                       'executor.self_enroll', 'allow', 'reason-{key}', 'v{epoch}', {epoch}, \
                       'trace-{key}', 100, decode(repeat('00', 32), 'hex'), \
                       decode(repeat('{key}{key}', 32), 'hex'))",
            suffix = uniq(),
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed organization {key} rows: {error}"));
    }

    // Every probe runs in its own transaction on the real request login, as
    // org B (signed) or with no org context at all, and is rolled back so
    // later probes see the seeded rows. `$1`, when bound, is an org id.
    let request = request_login_pool(&inspect, &url, &names).await;
    let mut observed = Vec::new();
    let reads = [
        (
            "org_executor_policies",
            "SELECT policy_name || ':' || self_enroll_allowed || ':' || access_epoch \
             FROM org_executor_policies ORDER BY 1",
        ),
        (
            "policy_decision_log",
            "SELECT reason_code FROM policy_decision_log ORDER BY 1",
        ),
    ];
    for (table, select) in reads {
        for (label, org_id) in [("signed-b", Some(&org_b)), ("unsigned", None)] {
            let mut transaction = match org_id {
                Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
                None => request.begin().await.expect("begin unsigned read probe"),
            };
            let visible =
                sqlx::query_scalar::<_, String>(select).fetch_all(&mut *transaction).await;
            transaction.rollback().await.expect("rollback read probe");
            observed.push(format!("{table} {label} select={}", probe_outcome(visible)));
        }
    }

    let policy_insert = "INSERT INTO org_executor_policies (org_id, self_enroll_allowed) \
                         VALUES ($1, 1)";
    let decision_insert = "INSERT INTO policy_decision_log \
         (org_id, seq, decision_id, request_id, actor_id_hash, verb, decision, reason_code, \
          policy_version, access_epoch, trace_id, decided_at, prev_hash, event_hash) \
         VALUES ($1, 2, gen_random_uuid()::text, 'probe', 'actor-probe', \
                 'executor.self_enroll', 'allow', 'probe', 'v0', 0, 'probe', 200, \
                 decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex'))";
    let signed_b_writes: [(&str, &str, Option<&String>); 18] = [
        (
            "org_executor_policies update org-a row",
            "UPDATE org_executor_policies SET self_enroll_allowed = 1 \
             WHERE policy_name = 'policy-a'",
            None,
        ),
        (
            "org_executor_policies insert for org-a",
            policy_insert,
            Some(&org_a),
        ),
        (
            "org_executor_policies delete org-a row",
            "DELETE FROM org_executor_policies WHERE policy_name = 'policy-a'",
            None,
        ),
        (
            "org_executor_policies update own",
            "UPDATE org_executor_policies SET access_epoch = 0 WHERE policy_name = 'policy-b'",
            None,
        ),
        (
            "org_executor_policies insert own",
            policy_insert,
            Some(&org_b),
        ),
        (
            "org_executor_policies delete own",
            "DELETE FROM org_executor_policies WHERE policy_name = 'policy-b'",
            None,
        ),
        (
            "policy_decision_log update org-a row",
            "UPDATE policy_decision_log SET decision = 'deny' WHERE reason_code = 'reason-a'",
            None,
        ),
        (
            "policy_decision_log delete org-a row",
            "DELETE FROM policy_decision_log WHERE reason_code = 'reason-a'",
            None,
        ),
        (
            "policy_decision_log insert for org-a",
            decision_insert,
            Some(&org_a),
        ),
        (
            "policy_decision_log count org-a allows",
            "SELECT count(*) FROM policy_decision_log WHERE org_id = $1 AND decision = 'allow'",
            Some(&org_a),
        ),
        (
            "policy_decision_log move own row to org-a",
            "UPDATE policy_decision_log SET org_id = $1 WHERE reason_code = 'reason-b'",
            Some(&org_a),
        ),
        (
            "policy_decision_log insert own",
            decision_insert,
            Some(&org_b),
        ),
        (
            "policy_decision_log update own",
            "UPDATE policy_decision_log SET decision = 'deny' WHERE reason_code = 'reason-b'",
            None,
        ),
        (
            "policy_decision_log delete own",
            "DELETE FROM policy_decision_log WHERE reason_code = 'reason-b'",
            None,
        ),
        (
            "policy_decision_log truncate",
            "TRUNCATE policy_decision_log",
            None,
        ),
        (
            "policy_decision_log lock own head for update",
            "SELECT seq FROM policy_decision_log ORDER BY seq DESC LIMIT 1 FOR UPDATE",
            None,
        ),
        (
            "policy_decision_log append advisory lock",
            "SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))",
            Some(&org_b),
        ),
        (
            "org_executor_policies lock own row for update",
            "SELECT org_id FROM org_executor_policies FOR UPDATE",
            None,
        ),
    ];
    for (label, statement, bind) in signed_b_writes {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let result = if label.contains(" count ") {
            let mut query = sqlx::query_scalar::<_, i64>(statement);
            if let Some(org_id) = bind {
                query = query.bind(org_id);
            }
            query.fetch_one(&mut *signed_b).await.map(|count| count as u64)
        } else {
            let mut query = sqlx::query(statement);
            if let Some(org_id) = bind {
                query = query.bind(org_id);
            }
            query.execute(&mut *signed_b).await.map(|done| done.rows_affected())
        };
        signed_b.rollback().await.expect("rollback signed write probe");
        observed.push(format!("signed-b {label}={}", probe_outcome(result)));
    }
    let unsigned_writes = [
        (
            "org_executor_policies update",
            "UPDATE org_executor_policies SET self_enroll_allowed = 1",
            None,
        ),
        (
            "org_executor_policies insert for org-a",
            policy_insert,
            Some(&org_a),
        ),
        (
            "policy_decision_log update",
            "UPDATE policy_decision_log SET decision = 'deny'",
            None,
        ),
        (
            "policy_decision_log delete",
            "DELETE FROM policy_decision_log",
            None,
        ),
        (
            "policy_decision_log insert for org-a",
            decision_insert,
            Some(&org_a),
        ),
    ];
    for (label, statement, bind) in unsigned_writes {
        let mut unsigned = request.begin().await.expect("begin unsigned write probe");
        let mut query = sqlx::query(statement);
        if let Some(org_id) = bind {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *unsigned).await.map(|done| done.rows_affected());
        unsigned.rollback().await.expect("rollback unsigned write probe");
        observed.push(format!("unsigned {label}={}", probe_outcome(result)));
    }

    for (table, select) in reads {
        let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
        let closed = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
        sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
            .execute(&mut *maintenance)
            .await
            .expect("enable audited maintenance context");
        let gated = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
        let write = sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&mut *maintenance)
            .await
            .map(|done| done.rows_affected());
        maintenance.rollback().await.expect("rollback maintenance probe");
        let mut platform_worker = role_transaction(&inspect, &names.worker).await;
        let worker_read =
            sqlx::query_scalar::<_, String>(select).fetch_all(&mut *platform_worker).await;
        platform_worker.rollback().await.expect("rollback platform worker probe");
        let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
        let delivery_read =
            sqlx::query_scalar::<_, String>(select).fetch_all(&mut *direct_worker).await;
        direct_worker.rollback().await.expect("rollback delivery worker probe");
        observed.push(format!(
            "{table} maintenance closed={} gated={} delete={} worker={} delivery_worker={}",
            probe_outcome(closed),
            probe_outcome(gated),
            probe_outcome(write),
            probe_outcome(worker_read),
            probe_outcome(delivery_read),
        ));
    }

    // The append-only trigger still refuses the owner, who bypasses both RLS
    // and the privilege floor.
    let owner_update = sqlx::query("UPDATE policy_decision_log SET decision = 'deny'")
        .execute(&inspect)
        .await
        .map(|done| done.rows_affected());
    let owner_delete = sqlx::query("DELETE FROM policy_decision_log")
        .execute(&inspect)
        .await
        .map(|done| done.rows_affected());
    observed.push(format!(
        "policy_decision_log owner update={} delete={}",
        probe_outcome(owner_update),
        probe_outcome(owner_delete)
    ));
    let intact: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM org_executor_policies), \
                (SELECT count(*) FROM org_executor_policies \
                  WHERE policy_name = 'policy-a' AND self_enroll_allowed = 0 \
                    AND access_epoch = 5), \
                (SELECT count(*) FROM policy_decision_log)",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect seeded rows after probes");
    observed.push(format!("seeded rows after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected_posture = expected_executor_policy_postures(&names);
    assert_eq!(
        migrated, expected_posture,
        "full-current must force tenant RLS on org_executor_policies and policy_decision_log \
         with the exact policies and direct ACL"
    );
    assert_ne!(
        drifted, expected_posture,
        "the seeded drift must actually change the posture"
    );
    reconverged.expect("re-converge executor policy and decision log RLS, policy and ACL drift");
    assert_eq!(
        repaired, expected_posture,
        "re-running full-current must repair executor policy and decision log RLS, policy and \
         ACL drift"
    );
    assert_eq!(
        migrated_triggers.len(),
        1,
        "the genesis append-only trigger must exist after full-current: {migrated_triggers:?}"
    );
    assert!(
        migrated_triggers[0].starts_with("policy_decision_log_no_mutation O ")
            && migrated_triggers[0].contains("BEFORE DELETE OR UPDATE ON")
            && migrated_triggers[0].contains("FOR EACH ROW EXECUTE FUNCTION")
            && migrated_triggers[0].contains("policy_decision_log_append_only()"),
        "the append-only trigger must stay enabled, row-level, BEFORE UPDATE OR DELETE: \
         {migrated_triggers:?}"
    );
    assert_eq!(
        repaired_triggers, migrated_triggers,
        "re-convergence must not touch the append-only trigger"
    );
    let append_only = "error:error returned from database: policy_decision_log is append-only";
    let expected_observed = vec![
        "org_executor_policies signed-b select=ok:[\"policy-b:1:2\"]".to_string(),
        "org_executor_policies unsigned select=ok:[]".to_string(),
        "policy_decision_log signed-b select=ok:[\"reason-b\"]".to_string(),
        "policy_decision_log unsigned select=ok:[]".to_string(),
        "signed-b org_executor_policies update org-a row=permission-denied".to_string(),
        "signed-b org_executor_policies insert for org-a=permission-denied".to_string(),
        "signed-b org_executor_policies delete org-a row=permission-denied".to_string(),
        "signed-b org_executor_policies update own=permission-denied".to_string(),
        "signed-b org_executor_policies insert own=permission-denied".to_string(),
        "signed-b org_executor_policies delete own=permission-denied".to_string(),
        "signed-b policy_decision_log update org-a row=permission-denied".to_string(),
        "signed-b policy_decision_log delete org-a row=permission-denied".to_string(),
        "signed-b policy_decision_log insert for org-a=rls-denied".to_string(),
        "signed-b policy_decision_log count org-a allows=ok:0".to_string(),
        "signed-b policy_decision_log move own row to org-a=permission-denied".to_string(),
        "signed-b policy_decision_log insert own=ok:1".to_string(),
        "signed-b policy_decision_log update own=permission-denied".to_string(),
        "signed-b policy_decision_log delete own=permission-denied".to_string(),
        "signed-b policy_decision_log truncate=permission-denied".to_string(),
        "signed-b policy_decision_log lock own head for update=permission-denied".to_string(),
        "signed-b policy_decision_log append advisory lock=ok:1".to_string(),
        "signed-b org_executor_policies lock own row for update=permission-denied".to_string(),
        "unsigned org_executor_policies update=permission-denied".to_string(),
        "unsigned org_executor_policies insert for org-a=permission-denied".to_string(),
        "unsigned policy_decision_log update=permission-denied".to_string(),
        "unsigned policy_decision_log delete=permission-denied".to_string(),
        "unsigned policy_decision_log insert for org-a=rls-denied".to_string(),
        "org_executor_policies maintenance closed=ok:[] \
         gated=ok:[\"policy-a:0:5\", \"policy-b:1:2\"] delete=permission-denied \
         worker=permission-denied delivery_worker=permission-denied"
            .to_string(),
        "policy_decision_log maintenance closed=ok:[] gated=ok:[\"reason-a\", \"reason-b\"] \
         delete=permission-denied worker=permission-denied delivery_worker=permission-denied"
            .to_string(),
        format!("policy_decision_log owner update={append_only} delete={append_only}"),
        "seeded rows after probes=(2, 1, 2)".to_string(),
    ];
    assert_eq!(
        observed, expected_observed,
        "org_executor_policies and policy_decision_log must deny cross-tenant, unsigned and \
         rewriting access at the database, for the real request login"
    );
}

/// One unserved tenant table under test: its name, the text expression that
/// labels a seeded row, and an INSERT taking an org id as `$1` (UUID
/// `org_id` columns cast it, TEXT ones take it as is).
struct UnservedTenantTable {
    name: &'static str,
    label: &'static str,
    label_prefix: &'static str,
    insert: &'static str,
}

impl UnservedTenantTable {
    /// Name each visible row by its organization (`org-a`, `org-b`), sorted,
    /// so expectations do not depend on the random org ids.
    fn visible_orgs(&self, labels: Vec<String>, org_a: &str, org_b: &str) -> Vec<String> {
        let mut orgs: Vec<String> = labels
            .into_iter()
            .map(|label| {
                if label == format!("{}{org_a}", self.label_prefix) {
                    "org-a".to_string()
                } else if label == format!("{}{org_b}", self.label_prefix) {
                    "org-b".to_string()
                } else {
                    format!("unexpected:{label}")
                }
            })
            .collect();
        orgs.sort();
        orgs
    }
}

/// The tenant tables no hosted path touches (`UNSERVED_TENANT_TABLES` in
/// `crates/ah-migrate/src/lib.rs`): the base-local `agents` and `runtimes`
/// (UUID `org_id`, serial `id`) and the durable-HA control plane (TEXT
/// `org_id`, no sequence).
const UNSERVED_TENANT_TABLES: &[UnservedTenantTable] = &[
    UnservedTenantTable {
        name: "agents",
        label: "name",
        label_prefix: "agent-",
        insert: "INSERT INTO agents (org_id, name, version) \
                 VALUES ($1::uuid, 'agent-' || $1, 'v1')",
    },
    UnservedTenantTable {
        name: "runtimes",
        label: "devcontainer_path",
        label_prefix: "runtime-",
        insert: "INSERT INTO runtimes (org_id, type, devcontainer_path) \
                 VALUES ($1::uuid, 'local', 'runtime-' || $1)",
    },
    UnservedTenantTable {
        name: "operations",
        label: "operation_id",
        label_prefix: "op-",
        insert: "INSERT INTO operations (operation_id, cell_id, shard_id, org_id, shard_epoch, \
                   op_type, provider_idempotency_key, state, created_at, updated_at) \
                 VALUES ('op-' || $1, 'cell', 'shard-' || $1, $1, 0, 'create', \
                         'key-' || $1, 'queued', '0', '0')",
    },
    UnservedTenantTable {
        name: "shards",
        label: "shard_id",
        label_prefix: "shard-",
        insert: "INSERT INTO shards (cell_id, shard_id, org_id, partition_id) \
                 VALUES ('cell', 'shard-' || $1, $1, '0')",
    },
    UnservedTenantTable {
        name: "org_cell_routes",
        label: "home_cell_id",
        label_prefix: "route-",
        insert: "INSERT INTO org_cell_routes (org_id, home_cell_id, created_at, updated_at) \
                 VALUES ($1, 'route-' || $1, '0', '0')",
    },
    UnservedTenantTable {
        name: "org_cell_route_cache",
        label: "home_cell_id",
        label_prefix: "cache-",
        insert: "INSERT INTO org_cell_route_cache (org_id, home_cell_id, routing_epoch, \
                   cached_at) \
                 VALUES ($1, 'cache-' || $1, 0, '0')",
    },
    UnservedTenantTable {
        name: "org_cell_route_history",
        label: "home_cell_id",
        label_prefix: "history-",
        insert: "INSERT INTO org_cell_route_history (org_id, routing_epoch, home_cell_id, kind, \
                   recorded_at) \
                 VALUES ($1, 0, 'history-' || $1, 'register', '0')",
    },
];

/// The [`UNSERVED_TENANT_TABLES`] whose `id` comes from an owned sequence.
const UNSERVED_TENANT_ID_SEQUENCE_TABLES: &[&str] = &["agents", "runtimes"];

/// Posture of one unserved tenant table: the common signed-request posture
/// (RLS flags, policies, direct ACL, request effective authority, owned
/// sequence ACLs), every non-owner column-level grant, and the effective
/// authority of both worker principals and maintenance.
async fn unserved_tenant_posture(
    pool: &PgPool,
    names: &PgNames,
    delivery_worker: &str,
    table: &str,
) -> String {
    let relation = format!("public.{table}");
    let column_acl: Vec<String> = sqlx::query_scalar(
        "SELECT attribute.attname::text || ':' \
                || (CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                         ELSE pg_get_userbyid(privilege.grantee)::text END) \
                || ':' || privilege.privilege_type \
         FROM pg_catalog.pg_attribute attribute \
         JOIN pg_catalog.pg_class relation ON relation.oid = attribute.attrelid \
         CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
         WHERE attribute.attrelid = $1::text::regclass \
           AND privilege.grantee <> relation.relowner \
         ORDER BY 1",
    )
    .bind(&relation)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect column ACL of {table}: {error}"));
    format!(
        "{} column_acl={column_acl:?} worker={} delivery_worker={} maintenance={}",
        signed_request_tenant_posture(pool, names, table).await,
        effective_table_privileges(pool, &names.worker, &relation).await,
        effective_table_privileges(pool, delivery_worker, &relation).await,
        effective_table_privileges(pool, &names.maintenance, &relation).await,
    )
}

/// The exact converged posture of every unserved tenant table: ENABLE+FORCE
/// RLS with exactly the tenant and gated maintenance policies, maintenance's
/// SELECT as the only non-owner grant, no request, worker or column
/// authority, and no non-owner grantee on an owned id sequence.
fn expected_unserved_tenant_postures(names: &PgNames) -> Vec<String> {
    let policies = ["ah_maintenance_read", "ah_tenant_isolation"];
    let acl = vec![format!("{}:SELECT", names.maintenance)];
    UNSERVED_TENANT_TABLES
        .iter()
        .map(|table| {
            let sequences: Vec<String> = if UNSERVED_TENANT_ID_SEQUENCE_TABLES.contains(&table.name)
            {
                vec![format!("{}_id_seq=[]", table.name)]
            } else {
                Vec::new()
            };
            format!(
                "{}: enabled=true forced=true policies={policies:?} tenant_policy_exact=true \
                 acl={acl:?} request=[] column_access=false sequences={sequences:?} \
                 column_acl=[] worker=[] column_access=false \
                 delivery_worker=[] column_access=false \
                 maintenance=[\"SELECT\"] column_access=true",
                table.name
            )
        })
        .collect()
}

/// Under the production-shaped restricted CREATEROLE migration login, which
/// owns the product relations itself, every unserved tenant table must
/// converge to exactly the posture the superuser migration produces, with
/// every remaining grant issued by the relation owner and no foreign grantor
/// on the owned id sequences. A REVOKE the login could not perform would
/// degrade to a WARNING and leave the platform's request CRUD in place, which
/// this pins.
async fn assert_restricted_unserved_tenant_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let mut postures = Vec::new();
    for table in UNSERVED_TENANT_TABLES {
        postures.push(unserved_tenant_posture(pool, names, &delivery_worker, table.name).await);
    }
    let foreign_grantors: Vec<String> = sqlx::query_scalar(
        "SELECT relation.relname::text || ':' || pg_get_userbyid(privilege.grantor)::text \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL aclexplode(relation.relacl) privilege \
         WHERE relation.relnamespace = 'public'::regnamespace \
           AND relation.relname = ANY($1::text[]) \
           AND privilege.grantor <> relation.relowner \
         ORDER BY 1",
    )
    .bind(
        UNSERVED_TENANT_TABLES
            .iter()
            .map(|table| table.name.to_string())
            .chain(UNSERVED_TENANT_ID_SEQUENCE_TABLES.iter().map(|table| format!("{table}_id_seq")))
            .collect::<Vec<_>>(),
    )
    .fetch_all(pool)
    .await
    .expect("inspect restricted unserved tenant grantors");
    log.record(format!(
        "restricted unserved tenant postures={postures:#?} foreign_grantors={foreign_grantors:?}"
    ));
    assert_eq!(
        (postures, foreign_grantors),
        (
            expected_unserved_tenant_postures(names),
            Vec::<String>::new()
        ),
        "restricted migration must leave agents, runtimes and the durable-HA control-plane \
         tables at the exact converged posture"
    );
}

/// Begin a probe transaction on the actual request login: signed for
/// `org_id`, or with no organization context at all.
async fn unserved_probe_transaction(
    request: &PgPool,
    admin: &PgPool,
    names: &PgNames,
    org_id: Option<&str>,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    match org_id {
        Some(org_id) => signed_login_transaction(request, admin, names, org_id).await,
        None => request.begin().await.expect("begin unsigned request login probe"),
    }
}

/// `agents`, `runtimes` (base-local) and `operations`, `shards`,
/// `org_cell_routes`, `org_cell_route_cache`, `org_cell_route_history`
/// (durable-HA control plane) are product genesis tenant tables outside the
/// pinned platform registry that no hosted serving path touches. ah-migrate
/// converges each to the forced tenant floor with no serving authority at
/// all: the request login, the platform worker and the delivery worker are
/// refused by the privilege floor (signed or not), the owned id sequences
/// grant nothing, and maintenance reads only inside its gated context.
/// Seeded drift (RLS off, a stale permissive policy, stale table, column and
/// sequence grantees, excess request and worker grants, the maintenance grant
/// taken away) is repaired exactly by re-running the migration. A transient,
/// rolled-back request grant then proves the tenant policy is a real floor on
/// both the UUID and TEXT `org_id` columns: a signed request sees and writes
/// only its own organization, an unsigned one sees nothing.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_unserved_tenant_tables() {
    let mut log = TestLog::new("migrator_forces_tenant_isolation_on_unserved_tenant_tables");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_unserved_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD reaches every
    // one of these relations, so only product convergence narrows it.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_unserved_drift_{}", uniq());
    let drift_column_role = format!("ahmigrate_unserved_column_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone(), drift_column_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration())
        .await
        .expect("migrate the unserved tenant tables with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let mut migrated = Vec::new();
    for table in UNSERVED_TENANT_TABLES {
        migrated
            .push(unserved_tenant_posture(&inspect, &names, &delivery_worker, table.name).await);
    }

    // Seed the drift an older rollout or a manual repair could leave behind.
    // `drift_column_role` holds only a column privilege, so it appears in no
    // relation ACL entry.
    sqlx::raw_sql(&format!(
        "CREATE ROLE {drift_role} NOLOGIN; CREATE ROLE {drift_column_role} NOLOGIN"
    ))
    .execute(&inspect)
    .await
    .expect("create stale grantees");
    for table in UNSERVED_TENANT_TABLES {
        sqlx::raw_sql(&format!(
            "ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY; \
             ALTER TABLE {table} DISABLE ROW LEVEL SECURITY; \
             CREATE POLICY stale_permissive_policy ON {table} USING (true) WITH CHECK (true); \
             GRANT ALL ON TABLE {table} TO {drift_role}; \
             GRANT SELECT (org_id) ON TABLE {table} TO {drift_column_role}; \
             GRANT SELECT ON TABLE {table} TO PUBLIC; \
             GRANT SELECT, INSERT ON TABLE {table} TO {worker}; \
             GRANT SELECT, UPDATE ON TABLE {table} TO {delivery_worker}; \
             GRANT ALL ON TABLE {table} TO {request} WITH GRANT OPTION; \
             GRANT UPDATE (org_id) ON TABLE {table} TO {request}; \
             REVOKE SELECT ON TABLE {table} FROM {maintenance}",
            table = table.name,
            worker = names.worker,
            request = names.request,
            maintenance = names.maintenance,
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed drift on {}: {error}", table.name));
    }
    for table in UNSERVED_TENANT_ID_SEQUENCE_TABLES {
        sqlx::raw_sql(&format!(
            "GRANT ALL ON SEQUENCE {table}_id_seq TO {request} WITH GRANT OPTION; \
             GRANT USAGE ON SEQUENCE {table}_id_seq TO PUBLIC; \
             GRANT ALL ON SEQUENCE {table}_id_seq TO {drift_role}",
            request = names.request,
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed sequence drift on {table}: {error}"));
    }
    let mut drifted = Vec::new();
    for table in UNSERVED_TENANT_TABLES {
        drifted.push(unserved_tenant_posture(&inspect, &names, &delivery_worker, table.name).await);
    }
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let mut repaired = Vec::new();
    for table in UNSERVED_TENANT_TABLES {
        repaired
            .push(unserved_tenant_posture(&inspect, &names, &delivery_worker, table.name).await);
    }
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}"
    ));

    // One row per organization in every table. `agents` and `runtimes`
    // reference `orgs`.
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (org_id, key) in [(&org_a, "a"), (&org_b, "b")] {
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES ($1::uuid, $2, $2, 'active')",
        )
        .bind(org_id)
        .bind(format!("unserved-{key}-{}", uniq()))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed organization {key}: {error}"));
    }
    for table in UNSERVED_TENANT_TABLES {
        for org_id in [&org_a, &org_b] {
            sqlx::query(table.insert)
                .bind(org_id)
                .execute(&inspect)
                .await
                .unwrap_or_else(|error| panic!("seed {} row: {error}", table.name));
        }
    }
    // Every probe runs in its own transaction on the real request login, as
    // org B (signed) or with no org context at all, and is rolled back.
    let request = request_login_pool(&inspect, &url, &names).await;
    let mut observed = Vec::new();
    for table in UNSERVED_TENANT_TABLES {
        let select = format!("SELECT {} FROM {} ORDER BY 1", table.label, table.name);
        let update = format!("UPDATE {0} SET {1} = {1}", table.name, table.label);
        let delete = format!("DELETE FROM {}", table.name);
        let lock = format!("SELECT {} FROM {} FOR UPDATE", table.label, table.name);
        let mut outcomes = Vec::new();
        for (label, org_id) in [("signed-b", Some(org_b.as_str())), ("unsigned", None)] {
            let mut transaction =
                unserved_probe_transaction(&request, &inspect, &names, org_id).await;
            let read = sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *transaction).await;
            transaction.rollback().await.expect("rollback read probe");
            let mut transaction =
                unserved_probe_transaction(&request, &inspect, &names, org_id).await;
            let insert = sqlx::query(table.insert)
                .bind(org_id.unwrap_or(org_a.as_str()))
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected());
            transaction.rollback().await.expect("rollback insert probe");
            let mut transaction =
                unserved_probe_transaction(&request, &inspect, &names, org_id).await;
            let updated = sqlx::query(&update)
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected());
            transaction.rollback().await.expect("rollback update probe");
            let mut transaction =
                unserved_probe_transaction(&request, &inspect, &names, org_id).await;
            let deleted = sqlx::query(&delete)
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected());
            transaction.rollback().await.expect("rollback delete probe");
            let mut transaction =
                unserved_probe_transaction(&request, &inspect, &names, org_id).await;
            let locked = sqlx::query_scalar::<_, String>(&lock).fetch_all(&mut *transaction).await;
            transaction.rollback().await.expect("rollback lock probe");
            outcomes.push(format!(
                "{label} select={} insert={} update={} delete={} lock={}",
                probe_outcome(read),
                probe_outcome(insert),
                probe_outcome(updated),
                probe_outcome(deleted),
                probe_outcome(locked),
            ));
        }
        observed.push(format!("{} request {}", table.name, outcomes.join(" ")));
    }
    for table in UNSERVED_TENANT_ID_SEQUENCE_TABLES {
        let mut signed_b = signed_login_transaction(&request, &inspect, &names, &org_b).await;
        let next = sqlx::query_scalar::<_, i64>(&format!("SELECT nextval('{table}_id_seq')"))
            .fetch_one(&mut *signed_b)
            .await;
        signed_b.rollback().await.expect("rollback sequence probe");
        observed.push(format!(
            "{table}_id_seq request nextval={}",
            probe_outcome(next)
        ));
    }

    // Maintenance reads only inside its gated context and never writes; the
    // platform worker and the delivery worker have no authority at all.
    for table in UNSERVED_TENANT_TABLES {
        let select = format!("SELECT {} FROM {} ORDER BY 1", table.label, table.name);
        let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
        let closed = sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *maintenance).await;
        sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
            .execute(&mut *maintenance)
            .await
            .expect("enable audited maintenance context");
        let gated = sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *maintenance).await;
        let write = sqlx::query(&format!("DELETE FROM {}", table.name))
            .execute(&mut *maintenance)
            .await
            .map(|done| done.rows_affected());
        maintenance.rollback().await.expect("rollback maintenance probe");
        let mut platform_worker = role_transaction(&inspect, &names.worker).await;
        let worker_read =
            sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *platform_worker).await;
        platform_worker.rollback().await.expect("rollback platform worker probe");
        let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
        let delivery_read =
            sqlx::query_scalar::<_, String>(&select).fetch_all(&mut *direct_worker).await;
        direct_worker.rollback().await.expect("rollback delivery worker probe");
        let gated = gated.map(|labels| table.visible_orgs(labels, &org_a, &org_b));
        observed.push(format!(
            "{} maintenance closed={} gated={} delete={} worker={} delivery_worker={}",
            table.name,
            probe_outcome(closed),
            probe_outcome(gated),
            probe_outcome(write),
            probe_outcome(worker_read),
            probe_outcome(delivery_read),
        ));
    }

    // The tenant policy is a real floor on both column types: grant the request
    // role CRUD inside a rolled-back admin transaction, then act as the
    // request role signed for org B or unsigned.
    for table in UNSERVED_TENANT_TABLES {
        let select = format!("SELECT {} FROM {} ORDER BY 1", table.label, table.name);
        let update = format!("UPDATE {0} SET {1} = {1}", table.name, table.label);
        let delete = format!("DELETE FROM {}", table.name);
        let mut outcomes = Vec::new();
        for (label, statement) in [
            ("signed-b select", select.as_str()),
            ("signed-b insert for org-a", table.insert),
            ("signed-b update", update.as_str()),
            ("signed-b delete", delete.as_str()),
            ("unsigned select", select.as_str()),
            ("unsigned insert for org-a", table.insert),
        ] {
            let mut transaction = inspect.begin().await.expect("begin floor probe");
            sqlx::query(&format!(
                "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {} TO {}",
                table.name, names.request
            ))
            .execute(&mut *transaction)
            .await
            .expect("grant transient request CRUD");
            if table.name == "agents" || table.name == "runtimes" {
                sqlx::query(&format!(
                    "GRANT USAGE ON SEQUENCE {}_id_seq TO {}",
                    table.name, names.request
                ))
                .execute(&mut *transaction)
                .await
                .expect("grant transient request sequence usage");
            }
            if label.starts_with("signed-b") {
                let mac: Vec<u8> =
                    sqlx::query_scalar(&format!("SELECT {}.context_mac($1)", names.sec_schema))
                        .bind(&org_b)
                        .fetch_one(&mut *transaction)
                        .await
                        .expect("derive signed org proof");
                sqlx::query(&format!("SET LOCAL ROLE {}", names.request))
                    .execute(&mut *transaction)
                    .await
                    .expect("assume request role");
                sqlx::query(&format!(
                    "SELECT {}.set_org_context($1, $2)",
                    names.sec_schema
                ))
                .bind(&org_b)
                .bind(mac)
                .execute(&mut *transaction)
                .await
                .expect("install signed org context");
            } else {
                sqlx::query(&format!("SET LOCAL ROLE {}", names.request))
                    .execute(&mut *transaction)
                    .await
                    .expect("assume request role");
            }
            let outcome = if label.ends_with("select") {
                probe_outcome(
                    sqlx::query_scalar::<_, String>(statement)
                        .fetch_all(&mut *transaction)
                        .await
                        .map(|labels| table.visible_orgs(labels, &org_a, &org_b)),
                )
            } else if label.ends_with("for org-a") {
                probe_outcome(
                    sqlx::query(statement)
                        .bind(&org_a)
                        .execute(&mut *transaction)
                        .await
                        .map(|done| done.rows_affected()),
                )
            } else {
                probe_outcome(
                    sqlx::query(statement)
                        .execute(&mut *transaction)
                        .await
                        .map(|done| done.rows_affected()),
                )
            };
            transaction.rollback().await.expect("rollback floor probe");
            outcomes.push(format!("{label}={outcome}"));
        }
        observed.push(format!("{} floor {}", table.name, outcomes.join(" ")));
    }

    let mut intact = Vec::new();
    for table in UNSERVED_TENANT_TABLES {
        let rows: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {}", table.name))
            .fetch_one(&inspect)
            .await
            .unwrap_or_else(|error| panic!("count {} rows: {error}", table.name));
        intact.push(format!("{}={rows}", table.name));
    }
    observed.push(format!("seeded rows after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let expected_posture = expected_unserved_tenant_postures(&names);
    assert_eq!(
        migrated, expected_posture,
        "full-current must force tenant RLS on every unserved tenant table with the exact \
         policies, direct ACL and no serving authority"
    );
    for (drifted, expected) in drifted.iter().zip(&expected_posture) {
        assert_ne!(
            drifted, expected,
            "the seeded drift must actually change every posture"
        );
    }
    reconverged.expect("re-converge unserved tenant table RLS, policy and ACL drift");
    assert_eq!(
        repaired, expected_posture,
        "re-running full-current must repair unserved tenant table RLS, policy, table, column \
         and sequence ACL drift"
    );
    let denied = "select=permission-denied insert=permission-denied update=permission-denied \
                  delete=permission-denied lock=permission-denied";
    let mut expected_observed = Vec::new();
    for table in UNSERVED_TENANT_TABLES {
        expected_observed.push(format!(
            "{} request signed-b {denied} unsigned {denied}",
            table.name
        ));
    }
    for table in UNSERVED_TENANT_ID_SEQUENCE_TABLES {
        expected_observed.push(format!("{table}_id_seq request nextval=permission-denied"));
    }
    for table in UNSERVED_TENANT_TABLES {
        expected_observed.push(format!(
            "{} maintenance closed=ok:[] gated=ok:[\"org-a\", \"org-b\"] \
             delete=permission-denied worker=permission-denied \
             delivery_worker=permission-denied",
            table.name
        ));
    }
    for table in UNSERVED_TENANT_TABLES {
        expected_observed.push(format!(
            "{} floor signed-b select=ok:[\"org-b\"] signed-b insert for org-a=rls-denied \
             signed-b update=ok:1 signed-b delete=ok:1 unsigned select=ok:[] \
             unsigned insert for org-a=rls-denied",
            table.name
        ));
    }
    expected_observed.push(format!(
        "seeded rows after probes={:?}",
        UNSERVED_TENANT_TABLES
            .iter()
            .map(|table| format!("{}=2", table.name))
            .collect::<Vec<_>>()
    ));
    assert_eq!(
        observed, expected_observed,
        "the unserved tenant tables must refuse every serving principal at the database, \
         keep maintenance gated and read-only, and isolate organizations under the tenant floor"
    );
}

/// One resolver routine: regprocedure signature, SECURITY DEFINER, owner,
/// pinned configuration, volatility, result shape, body equals the reviewed one.
type ResolverRoutineRow = (String, bool, String, String, String, String, bool);

/// One seeded share grant: id, session, org, token, mode, expires_at,
/// revoked_at, max_drivers, approval_policy.
type SeededShareGrant<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<&'a str>,
);

/// Posture of the hosted permalink resolver: every routine carrying its name
/// in `public` (signature, SECURITY DEFINER, owner, pinned configuration,
/// volatility, result shape, whether the body is exactly the reviewed one),
/// its direct ACL with PUBLIC spelled out (owner excluded), and which serving
/// principals can effectively EXECUTE it.
async fn share_grant_resolver_posture(pool: &PgPool, names: &PgNames) -> String {
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let routines: Vec<ResolverRoutineRow> = sqlx::query_as(
        "SELECT routine.oid::regprocedure::text, routine.prosecdef, \
                pg_get_userbyid(routine.proowner)::text, \
                COALESCE(array_to_string(routine.proconfig, ';'), '<null>'), \
                routine.provolatile::text, pg_get_function_result(routine.oid), \
                regexp_replace(btrim(routine.prosrc), '\\s+', ' ', 'g') \
                  = regexp_replace(btrim($2::text), '\\s+', ' ', 'g') \
         FROM pg_catalog.pg_proc routine \
         WHERE routine.pronamespace = 'public'::regnamespace AND routine.proname = $1 \
         ORDER BY 1",
    )
    .bind(ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION)
    .bind(ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_BODY)
    .fetch_all(pool)
    .await
    .expect("inspect share-grant resolver routines");
    let mut described = Vec::new();
    for (signature, definer, owner, config, volatility, result, body_exact) in routines {
        let mut acl: Vec<String> = sqlx::query_scalar(
            "SELECT (CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                          ELSE pg_get_userbyid(privilege.grantee)::text END) \
                    || ':' || privilege.privilege_type \
                    || CASE WHEN privilege.is_grantable THEN ':grantable' ELSE '' END \
             FROM pg_catalog.pg_proc routine \
             CROSS JOIN LATERAL aclexplode(COALESCE( \
               routine.proacl, acldefault('f', routine.proowner))) privilege \
             WHERE routine.oid = $1::text::regprocedure \
               AND privilege.grantee <> routine.proowner",
        )
        .bind(&signature)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("inspect ACL of {signature}: {error}"));
        acl.sort();
        let mut executors = Vec::new();
        for role in [
            names.request.as_str(),
            names.worker.as_str(),
            delivery_worker.as_str(),
            names.maintenance.as_str(),
        ] {
            let can: bool = sqlx::query_scalar(
                "SELECT has_function_privilege($1, $2::text::regprocedure, \
                                    'EXECUTE')",
            )
            .bind(role)
            .bind(&signature)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|error| panic!("inspect EXECUTE of {signature}: {error}"));
            executors.push(format!("{role}={can}"));
        }
        described.push(format!(
            "{signature} definer={definer} owner={owner} config={config} \
             volatility={volatility} result={result} body_exact={body_exact} acl={acl:?} \
             execute={executors:?}"
        ));
    }
    format!("{described:#?}")
}

/// One resolver probe: label, signing org (none = unsigned), session id, token.
type ResolverProbe<'a> = (
    &'a str,
    Option<&'a String>,
    Option<&'a str>,
    Option<&'a str>,
);

/// The permalink resolver's scoped descriptor columns.
type ResolvedGrantRow = (
    String,
    String,
    String,
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

/// `share_grants` holds live permalink capability tokens. The owner's
/// mint/list/revoke run in the signed tenant transaction, so ah-migrate
/// converges the table to the forced tenant floor with request
/// SELECT/INSERT/UPDATE (revocation is an UPDATE; nothing deletes a grant).
/// Resolution crosses orgs by design, so it reads only through the SECURITY
/// DEFINER resolver, keyed by BOTH session id and token, returning only a live
/// grant's scoped descriptor. Probes run through the actual request login.
#[tokio::test]
async fn migrator_forces_tenant_isolation_on_share_grants_with_definer_resolver() {
    let mut log =
        TestLog::new("migrator_forces_tenant_isolation_on_share_grants_with_definer_resolver");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_share_grants_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform's schema-wide request CRUD reaches the
    // table, so only product convergence narrows it.
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let drift_role = format!("ahmigrate_share_grants_drift_{}", uniq());
    // A failing probe must not leave this fixture's owner in the shared
    // crypto executor (every later test in the cluster would then fail).
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let resolver = ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION;
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration()).await.expect("migrate share_grants with convergence");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let migrated = (
        signed_request_tenant_posture(&inspect, &names, "share_grants").await,
        share_grant_resolver_posture(&inspect, &names).await,
    );

    // Seed the drift an older rollout or a manual repair could leave behind:
    // RLS off, a stale permissive policy, the resolver policy and owner grant
    // gone, direct grants to PUBLIC, an unknown role, the platform worker and
    // excess request authority; a non-definer resolver with an unpinned search
    // path executable by PUBLIC, a stale grantee and the worker; and a
    // token-only definer overload that would enable lookup without a session.
    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    sqlx::raw_sql(&format!(
        "ALTER TABLE share_grants NO FORCE ROW LEVEL SECURITY; \
         ALTER TABLE share_grants DISABLE ROW LEVEL SECURITY; \
         CREATE POLICY stale_permissive_policy ON share_grants USING (true) WITH CHECK (true); \
         DROP POLICY {resolver_policy} ON share_grants; \
         REVOKE ALL ON TABLE share_grants FROM {owner}; \
         GRANT ALL ON TABLE share_grants TO {drift_role}; \
         GRANT SELECT ON TABLE share_grants TO PUBLIC; \
         GRANT SELECT, INSERT ON TABLE share_grants TO {worker}; \
         GRANT ALL ON TABLE share_grants TO {request}; \
         ALTER FUNCTION {resolver}(text, text) SECURITY INVOKER; \
         ALTER FUNCTION {resolver}(text, text) SET search_path = public; \
         GRANT EXECUTE ON FUNCTION {resolver}(text, text) TO PUBLIC, {drift_role}, {worker}; \
         CREATE FUNCTION {resolver}(p_token text) RETURNS SETOF share_grants \
           LANGUAGE sql STABLE SECURITY DEFINER \
           AS $$ SELECT * FROM share_grants WHERE token = p_token $$",
        resolver_policy = ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_POLICY,
        owner = names.owner,
        worker = names.worker,
        request = names.request,
    ))
    .execute(&inspect)
    .await
    .expect("seed share_grants and resolver drift");
    let drifted = share_grant_resolver_posture(&inspect, &names).await;
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let repaired = (
        signed_request_tenant_posture(&inspect, &names, "share_grants").await,
        share_grant_resolver_posture(&inspect, &names).await,
    );
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let far_future: i64 = 4_102_444_800;
    let seeded: [SeededShareGrant<'_>; 5] = [
        (
            "grant-a-live",
            "session-a",
            &org_a,
            "token-a-live",
            "drive",
            None,
            None,
            Some(3),
            Some("always_human"),
        ),
        (
            "grant-a-future",
            "session-a",
            &org_a,
            "token-a-future",
            "view",
            Some(far_future),
            None,
            None,
            None,
        ),
        (
            "grant-a-revoked",
            "session-a",
            &org_a,
            "token-a-revoked",
            "view",
            None,
            Some(100),
            None,
            None,
        ),
        (
            "grant-a-expired",
            "session-a",
            &org_a,
            "token-a-expired",
            "view",
            Some(100),
            None,
            None,
            None,
        ),
        (
            "grant-b-live",
            "session-b",
            &org_b,
            "token-b-live",
            "suggest",
            None,
            None,
            None,
            None,
        ),
    ];
    for (id, session, org_id, token, mode, expires_at, revoked_at, max_drivers, policy) in seeded {
        sqlx::query(
            "INSERT INTO share_grants (id, session_id, org_id, created_by, mode, scope, token, \
                                       expires_at, revoked_at, max_drivers, approval_policy, \
                                       created_at) \
             VALUES ($1, $2, $3, 'owner', $4, 'org_members', $5, $6, $7, $8, $9, 1)",
        )
        .bind(id)
        .bind(session)
        .bind(org_id)
        .bind(mode)
        .bind(token)
        .bind(expires_at)
        .bind(revoked_at)
        .bind(max_drivers)
        .bind(policy)
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed share grant {id}: {error}"));
    }

    // Every probe runs in its own transaction on the real request login, as
    // org B (signed), as org A (signed), or with no org context at all, and is
    // rolled back so later probes see the seeded rows.
    let request = request_login_pool(&inspect, &url, &names).await;
    let grant_insert = "INSERT INTO share_grants (id, session_id, org_id, mode, scope, token, \
                                                  created_at) \
                        VALUES ($1, 'session-probe', $2, 'view', 'org_members', $1, 1)";
    let mut observed = Vec::new();
    for (label, org_id) in [("signed-b", Some(&org_b)), ("unsigned", None)] {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned share grant probe"),
        };
        let visible = sqlx::query_scalar::<_, String>("SELECT token FROM share_grants ORDER BY 1")
            .fetch_all(&mut *transaction)
            .await;
        transaction.rollback().await.expect("rollback share grant read probe");
        observed.push(format!(
            "share_grants {label} select={}",
            probe_outcome(visible)
        ));
    }
    let write_probes = [
        (
            "signed-b",
            "un-revoke org-a row",
            "UPDATE share_grants SET revoked_at = NULL WHERE id = 'grant-a-revoked'",
            None,
        ),
        (
            "signed-b",
            "extend org-a expiry",
            "UPDATE share_grants SET expires_at = NULL WHERE id = 'grant-a-expired'",
            None,
        ),
        (
            "signed-b",
            "delete org-a row",
            "DELETE FROM share_grants WHERE id = 'grant-a-live'",
            None,
        ),
        (
            "signed-b",
            "insert for org-a",
            grant_insert,
            Some(("grant-forged-a", &org_a)),
        ),
        (
            "signed-b",
            "move own row to org-a",
            "UPDATE share_grants SET org_id = $2 WHERE id = $1",
            Some(("grant-b-live", &org_a)),
        ),
        (
            "signed-b",
            "insert own",
            grant_insert,
            Some(("grant-own-b", &org_b)),
        ),
        (
            "signed-b",
            "revoke own",
            "UPDATE share_grants SET revoked_at = 5 WHERE id = 'grant-b-live'",
            None,
        ),
        (
            "signed-b",
            "delete own",
            "DELETE FROM share_grants WHERE id = 'grant-b-live'",
            None,
        ),
        (
            "unsigned",
            "update",
            "UPDATE share_grants SET revoked_at = NULL",
            None,
        ),
        ("unsigned", "delete", "DELETE FROM share_grants", None),
        (
            "unsigned",
            "insert for org-a",
            grant_insert,
            Some(("grant-forged-u", &org_a)),
        ),
    ];
    for (who, label, statement, binds) in write_probes {
        let mut transaction = if who == "signed-b" {
            signed_login_transaction(&request, &inspect, &names, &org_b).await
        } else {
            request.begin().await.expect("begin unsigned share grant write probe")
        };
        let mut query = sqlx::query(statement);
        if let Some((id, org_id)) = binds {
            query = query.bind(id).bind(org_id);
        }
        let result = query.execute(&mut *transaction).await.map(|done| done.rows_affected());
        transaction.rollback().await.expect("rollback share grant write probe");
        observed.push(format!(
            "share_grants {who} {label}={}",
            probe_outcome(result)
        ));
    }

    // The resolver: org A's grant is reachable from no org context and from
    // another org, but only with its own (session, token) pair and only while
    // it is live. NULL, empty and LIKE-pattern keys match nothing.
    let resolve = format!(
        "SELECT grant_id, org_id, mode, scope, expires_at, max_drivers, approval_policy \
         FROM {resolver}($1, $2) ORDER BY 1"
    );
    let resolver_probes: [ResolverProbe<'_>; 13] = [
        (
            "unsigned live",
            None,
            Some("session-a"),
            Some("token-a-live"),
        ),
        (
            "signed-b live",
            Some(&org_b),
            Some("session-a"),
            Some("token-a-live"),
        ),
        (
            "signed-a live",
            Some(&org_a),
            Some("session-a"),
            Some("token-a-live"),
        ),
        (
            "unsigned future expiry",
            None,
            Some("session-a"),
            Some("token-a-future"),
        ),
        (
            "unsigned wrong session",
            None,
            Some("session-b"),
            Some("token-a-live"),
        ),
        (
            "unsigned other org's token",
            None,
            Some("session-a"),
            Some("token-b-live"),
        ),
        (
            "unsigned wrong token",
            None,
            Some("session-a"),
            Some("token-a-live-x"),
        ),
        (
            "unsigned revoked",
            None,
            Some("session-a"),
            Some("token-a-revoked"),
        ),
        (
            "unsigned expired",
            None,
            Some("session-a"),
            Some("token-a-expired"),
        ),
        ("unsigned null token", None, Some("session-a"), None),
        ("unsigned null session", None, None, Some("token-a-live")),
        (
            "unsigned wildcard token",
            None,
            Some("session-a"),
            Some("%"),
        ),
        ("unsigned empty keys", None, Some(""), Some("")),
    ];
    for (label, org_id, session_id, token) in resolver_probes {
        let mut transaction = match org_id {
            Some(org_id) => signed_login_transaction(&request, &inspect, &names, org_id).await,
            None => request.begin().await.expect("begin unsigned resolver probe"),
        };
        let rows = sqlx::query_as::<_, ResolvedGrantRow>(&resolve)
            .bind(session_id)
            .bind(token)
            .fetch_all(&mut *transaction)
            .await;
        transaction.rollback().await.expect("rollback resolver probe");
        observed.push(format!("resolver {label}={}", probe_outcome(rows)));
    }
    // There is no token-only (or any other) form to call.
    {
        let mut unsigned = request.begin().await.expect("begin token-only resolver probe");
        let token_only = sqlx::query_scalar::<_, i64>(&format!(
            "SELECT count(*) FROM {resolver}('token-a-live')"
        ))
        .fetch_one(&mut *unsigned)
        .await;
        unsigned.rollback().await.expect("rollback token-only resolver probe");
        let outcome = match token_only {
            Err(error) if error.to_string().contains("does not exist") => {
                "no-such-function".to_string()
            }
            other => probe_outcome(other),
        };
        observed.push(format!("resolver unsigned token-only={outcome}"));
    }
    // No other serving principal may call the resolver.
    for (label, role) in [
        ("worker", names.worker.as_str()),
        ("delivery_worker", delivery_worker.as_str()),
        ("maintenance", names.maintenance.as_str()),
    ] {
        let mut transaction = role_transaction(&inspect, role).await;
        let rows = sqlx::query_as::<_, ResolvedGrantRow>(&resolve)
            .bind("session-a")
            .bind("token-a-live")
            .fetch_all(&mut *transaction)
            .await;
        transaction.rollback().await.expect("rollback resolver role probe");
        observed.push(format!("resolver {label}={}", probe_outcome(rows)));
    }

    let select = "SELECT id FROM share_grants ORDER BY 1";
    let mut maintenance = role_transaction(&inspect, &names.maintenance).await;
    let closed = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enable audited maintenance context");
    let gated = sqlx::query_scalar::<_, String>(select).fetch_all(&mut *maintenance).await;
    let write = sqlx::query("UPDATE share_grants SET revoked_at = NULL")
        .execute(&mut *maintenance)
        .await
        .map(|done| done.rows_affected());
    maintenance.rollback().await.expect("rollback maintenance probe");
    let mut platform_worker = role_transaction(&inspect, &names.worker).await;
    let worker_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *platform_worker).await;
    platform_worker.rollback().await.expect("rollback platform worker probe");
    let mut direct_worker = role_transaction(&inspect, &delivery_worker).await;
    let delivery_read =
        sqlx::query_scalar::<_, String>(select).fetch_all(&mut *direct_worker).await;
    direct_worker.rollback().await.expect("rollback delivery worker probe");
    observed.push(format!(
        "share_grants maintenance closed={} gated={} update={} worker={} delivery_worker={}",
        probe_outcome(closed),
        probe_outcome(gated),
        probe_outcome(write),
        probe_outcome(worker_read),
        probe_outcome(delivery_read),
    ));
    let intact: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM share_grants), \
                (SELECT count(*) FROM share_grants WHERE revoked_at IS NOT NULL), \
                (SELECT count(*) FROM share_grants WHERE expires_at = 100)",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect seeded rows after probes");
    observed.push(format!("seeded rows after probes={intact:?}"));
    log.record(format!("observed={observed:#?}"));
    request.close().await;
    inspect.close().await;
    fixture.release().await;

    let mut table_acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:SELECT", names.owner),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
        format!("{}:UPDATE", names.request),
    ];
    table_acl.sort();
    let policies = [
        "ah_maintenance_read",
        ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_POLICY,
        "ah_tenant_isolation",
    ];
    let expected_table = format!(
        "share_grants: enabled=true forced=true policies={policies:?} tenant_policy_exact=true \
         acl={table_acl:?} request=[\"SELECT\", \"INSERT\", \"UPDATE\"] column_access=true \
         sequences=[]"
    );
    let expected_resolver = format!(
        "{:#?}",
        vec![format!(
            "{resolver}(text,text) definer=true owner={owner} config=search_path=pg_catalog, \
             public volatility=s result={result} body_exact=true acl={acl:?} execute={execute:?}",
            owner = names.owner,
            result = ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_RESULT,
            acl = vec![format!("{}:EXECUTE", names.request)],
            execute = vec![
                format!("{}=true", names.request),
                format!("{}=false", names.worker),
                format!("{delivery_worker}=false"),
                format!("{}=false", names.maintenance),
            ],
        )]
    );
    let expected_posture = (expected_table, expected_resolver);
    assert_eq!(
        migrated, expected_posture,
        "full-current must force tenant RLS on share_grants with the exact policies and direct \
         ACL, and create exactly one hardened SECURITY DEFINER resolver"
    );
    assert!(
        drifted.contains("definer=false") && drifted.contains("PUBLIC:EXECUTE"),
        "the seeded resolver drift must be visible before re-convergence: {drifted}"
    );
    reconverged.expect("re-converge share_grants and resolver drift");
    assert_eq!(
        repaired, expected_posture,
        "re-running full-current must repair share_grants RLS, policy and ACL drift and rebuild \
         the resolver (definer, search path, ACL, stray overloads)"
    );
    let a_live = format!(
        "ok:[(\"grant-a-live\", \"{org_a}\", \"drive\", \"org_members\", None, Some(3), \
         Some(\"always_human\"))]"
    );
    let a_future = format!(
        "ok:[(\"grant-a-future\", \"{org_a}\", \"view\", \"org_members\", Some({far_future}), \
         None, None)]"
    );
    let expected_observed = vec![
        "share_grants signed-b select=ok:[\"token-b-live\"]".to_string(),
        "share_grants unsigned select=ok:[]".to_string(),
        "share_grants signed-b un-revoke org-a row=ok:0".to_string(),
        "share_grants signed-b extend org-a expiry=ok:0".to_string(),
        "share_grants signed-b delete org-a row=permission-denied".to_string(),
        "share_grants signed-b insert for org-a=rls-denied".to_string(),
        "share_grants signed-b move own row to org-a=rls-denied".to_string(),
        "share_grants signed-b insert own=ok:1".to_string(),
        "share_grants signed-b revoke own=ok:1".to_string(),
        "share_grants signed-b delete own=permission-denied".to_string(),
        "share_grants unsigned update=ok:0".to_string(),
        "share_grants unsigned delete=permission-denied".to_string(),
        "share_grants unsigned insert for org-a=rls-denied".to_string(),
        format!("resolver unsigned live={a_live}"),
        format!("resolver signed-b live={a_live}"),
        format!("resolver signed-a live={a_live}"),
        format!("resolver unsigned future expiry={a_future}"),
        "resolver unsigned wrong session=ok:[]".to_string(),
        "resolver unsigned other org's token=ok:[]".to_string(),
        "resolver unsigned wrong token=ok:[]".to_string(),
        "resolver unsigned revoked=ok:[]".to_string(),
        "resolver unsigned expired=ok:[]".to_string(),
        "resolver unsigned null token=ok:[]".to_string(),
        "resolver unsigned null session=ok:[]".to_string(),
        "resolver unsigned wildcard token=ok:[]".to_string(),
        "resolver unsigned empty keys=ok:[]".to_string(),
        "resolver unsigned token-only=no-such-function".to_string(),
        "resolver worker=permission-denied".to_string(),
        "resolver delivery_worker=permission-denied".to_string(),
        "resolver maintenance=permission-denied".to_string(),
        "share_grants maintenance closed=ok:[] gated=ok:[\"grant-a-expired\", \
         \"grant-a-future\", \"grant-a-live\", \"grant-a-revoked\", \"grant-b-live\"] \
         update=permission-denied worker=permission-denied delivery_worker=permission-denied"
            .to_string(),
        "seeded rows after probes=(5, 1, 1)".to_string(),
    ];
    assert_eq!(
        observed, expected_observed,
        "share_grants must deny cross-tenant and unsigned access at the database, and the \
         resolver must return only a live grant for its exact (session, token) pair, for the \
         real request login"
    );
}

/// Column names that make a relation tenant-scoped for the hosted forced-RLS
/// rule in `specs/State-Persistence.md` ("Hosted forced-RLS /
/// security-scoped-tables coverage"). `tenant` is included because
/// `issued_svids` names its tenant column that way.
const TENANT_SCOPE_COLUMNS: &[&str] = &["org_id", "owner_org_id", "tenant_id", "tenant"];

/// `instance_leases` posture: the platform registry's forced tenant floor, the
/// request login's narrowed grant (no DELETE), and no authority at all for the
/// worker, the delivery worker or the executor gateway.
async fn instance_leases_posture(pool: &PgPool, names: &PgNames) -> String {
    let relation = "public.instance_leases";
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    format!(
        "{} worker={} delivery_worker={} gateway={} maintenance={}",
        signed_request_tenant_posture(pool, names, "instance_leases").await,
        effective_table_privileges(pool, &names.worker, relation).await,
        effective_table_privileges(pool, &delivery_worker, relation).await,
        effective_table_privileges(pool, &gateway, relation).await,
        effective_table_privileges(pool, &names.maintenance, relation).await,
    )
}

/// The exact converged `instance_leases` posture (Hosted-Tenant-Isolation
/// registry, class P): ENABLE+FORCE RLS with exactly the tenant and the gated
/// maintenance policies, the request login holding SELECT, INSERT and UPDATE
/// only, maintenance SELECT, and nothing for any other serving principal.
fn expected_instance_leases_posture(names: &PgNames) -> String {
    let acl = vec![
        format!("{}:SELECT", names.maintenance),
        format!("{}:INSERT", names.request),
        format!("{}:SELECT", names.request),
        format!("{}:UPDATE", names.request),
    ];
    format!(
        "instance_leases: enabled=true forced=true \
         policies=[\"ah_maintenance_read\", \"ah_tenant_isolation\"] tenant_policy_exact=true \
         acl={acl:?} request=[\"SELECT\", \"INSERT\", \"UPDATE\"] column_access=true \
         sequences=[] worker=[] column_access=false delivery_worker=[] column_access=false \
         gateway=[] column_access=false maintenance=[\"SELECT\"] column_access=true"
    )
}

/// Under the production-shaped restricted CREATEROLE migration login the
/// platform registry must leave `instance_leases` at exactly the posture a
/// superuser migration produces: a REVOKE the login could not perform would
/// degrade to a WARNING and leave the request login's DELETE in place.
async fn assert_restricted_instance_leases_posture(
    pool: &PgPool,
    names: &PgNames,
    log: &mut TestLog,
) {
    let posture = instance_leases_posture(pool, names).await;
    log.record(format!("restricted instance_leases posture={posture}"));
    assert_eq!(
        posture,
        expected_instance_leases_posture(names),
        "restricted migration must leave instance_leases at the exact converged posture"
    );
}

/// Run one probe statement as the request login, signed for `org_id` or with no
/// organization context, in its own transaction that is always rolled back.
/// `count` probes report the scalar they return, the others the rows affected.
async fn lease_probe(
    request: &PgPool,
    admin: &PgPool,
    names: &PgNames,
    org_id: Option<&str>,
    sql: &str,
) -> String {
    let mut transaction = match org_id {
        Some(org_id) => signed_login_transaction(request, admin, names, org_id).await,
        None => request.begin().await.expect("begin unsigned request login probe"),
    };
    let outcome = if sql.trim_start().starts_with("SELECT") {
        probe_outcome(sqlx::query_scalar::<_, i64>(sql).fetch_one(&mut *transaction).await)
    } else {
        probe_outcome(
            sqlx::query(sql)
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected()),
        )
    };
    let _ = transaction.rollback().await;
    outcome
}

/// One lease as the migration owner sees it, bypassing nothing but row
/// security: `org_id:state:desired`.
async fn lease_row(admin: &PgPool, lease_id: &str) -> String {
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT org_id, state, desired FROM public.instance_leases WHERE lease_id = $1",
    )
    .bind(lease_id)
    .fetch_optional(admin)
    .await
    .expect("read lease as the migration owner");
    match row {
        Some((org, state, desired)) => format!("{org}:{state}:{desired}"),
        None => "missing".to_string(),
    }
}

/// Hosted-Tenant-Isolation M3 / Durable-Execution-State-and-HA M9.
/// `instance_leases` is forced-RLS on `org_id` in the production catalog
/// (`full-current`, product and platform sharing `public`), and through the
/// real request login:
///
/// - the platform orchestrator's real code path drives its own organization's
///   host lease through acquire (provision), renew (last-seen), stop/start,
///   expire (a failed create's `creating` lease) and release (confirmed
///   terminate);
/// - a transaction signed for org B can neither read, retarget, forge nor
///   delete org A's lease, and the orchestrator and store acting for org B get
///   `NotFound` / a tenant-context refusal, never success;
/// - an unsigned transaction — the pre-Batch-10 orchestrator path — sees none
///   and writes none;
/// - no worker, delivery-worker or gateway authority exists, and maintenance
///   reads only inside its gated context and cannot write.
#[tokio::test]
async fn instance_leases_forced_rls_through_the_request_login() {
    use ah_local_db::instance_leases::{IntendParams, LeaseError, LeaseKind, LeaseStore};
    use ah_platform_api::executor_orchestrator::{
        HostTermination, InProcessBackend, Orchestrator, OrchestratorError,
    };

    let mut log = TestLog::new("instance_leases_forced_rls_through_the_request_login");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_leases_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: Vec::new(),
        released: false,
    };
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("full-current migration converges instance_leases");
    assert_no_migrator_sessions(&url).await;
    let admin = admin_pool(&url).await;

    let posture = instance_leases_posture(&admin, &names).await;
    log.record(format!("instance_leases posture={posture}"));
    assert_eq!(posture, expected_instance_leases_posture(&names));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let exec_a = uuid::Uuid::new_v4().to_string();
    let exec_b = uuid::Uuid::new_v4().to_string();
    let exec_a_failed = uuid::Uuid::new_v4().to_string();
    for (org, slug) in [(&org_a, "lease-org-a"), (&org_b, "lease-org-b")] {
        sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $2)")
            .bind(org)
            .bind(format!("{slug}-{}", uniq()))
            .execute(&admin)
            .await
            .expect("seed organization");
    }
    for (executor, org) in [
        (&exec_a, &org_a),
        (&exec_b, &org_b),
        (&exec_a_failed, &org_a),
    ] {
        sqlx::query(
            "INSERT INTO managed_executors \
             (id, org_id, machine_class, os, cpu_arch, region, status, per_second_rate_micros) \
             VALUES ($1, $2::uuid, 'standard', 'linux', 'x86_64', 'us-east', 'provisioning', 100)",
        )
        .bind(executor)
        .bind(org)
        .execute(&admin)
        .await
        .expect("seed managed executor row");
    }

    // The real orchestrator runs on the restricted request login itself.
    let request = request_login_pool(&admin, &url, &names).await;
    let mut login_url = url::Url::parse(&url).expect("valid database URL");
    login_url.set_username(&names.request).expect("set request login user");
    login_url
        .set_password(Some(REQUEST_LOGIN_PASSWORD))
        .expect("set request login password");
    let request_store =
        ah_local_db::Database::connect_existing_postgres(login_url.as_str(), &Default::default())
            .await
            .expect("connect the request login as the orchestrator's pool");
    let pool = request_store.pool();
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let backend = Arc::new(InProcessBackend::new());
    let orchestrator = Orchestrator::new(backend.clone());
    let class = ah_platform_api::executor_catalog::get_machine_class("standard")
        .expect("standard machine class");
    let provision = |executor: String, org: String| {
        let orchestrator = orchestrator.clone();
        let signer = signer.clone();
        async move {
            orchestrator
                .provision_host(
                    pool,
                    &signer,
                    class,
                    &executor,
                    &org,
                    "linux",
                    class.default_cpu_arch(),
                    "us-east",
                    "registry/ubuntu:24.04",
                    None,
                )
                .await
        }
    };

    // ACQUIRE: each organization provisions its own host through the real path.
    provision(exec_a.clone(), org_a.clone())
        .await
        .expect("org A provisions its host");
    provision(exec_b.clone(), org_b.clone())
        .await
        .expect("org B provisions its host");
    let lease_a = Orchestrator::host_lease_id(&exec_a);
    let lease_b = Orchestrator::host_lease_id(&exec_b);
    assert_eq!(
        lease_row(&admin, &lease_a).await,
        format!("{org_a}:running:running")
    );
    assert_eq!(
        lease_row(&admin, &lease_b).await,
        format!("{org_b}:running:running")
    );

    // Through the request login, signed for org B.
    let b = Some(org_b.as_str());
    let probes = [
        (
            b,
            format!("SELECT COUNT(*) FROM instance_leases WHERE lease_id = '{lease_a}'"),
        ),
        (b, "SELECT COUNT(*) FROM instance_leases".to_string()),
        (
            b,
            format!(
                "UPDATE instance_leases SET desired = 'terminated' WHERE lease_id = '{lease_a}'"
            ),
        ),
        (
            b,
            format!("UPDATE instance_leases SET org_id = '{org_b}' WHERE lease_id = '{lease_a}'"),
        ),
        (
            b,
            format!("UPDATE instance_leases SET org_id = '{org_a}' WHERE lease_id = '{lease_b}'"),
        ),
        (
            b,
            format!(
                "INSERT INTO instance_leases (lease_id, org_id, orchestrator, lease_kind, state, \
                 desired, created_at, updated_at) VALUES ('forged', '{org_a}', 'x', \
                 'managed_executor_host', 'running', 'running', 't', 't')"
            ),
        ),
        (
            b,
            format!("DELETE FROM instance_leases WHERE lease_id = '{lease_a}'"),
        ),
        (
            b,
            format!("DELETE FROM instance_leases WHERE lease_id = '{lease_b}'"),
        ),
        (None, "SELECT COUNT(*) FROM instance_leases".to_string()),
        (
            None,
            format!(
                "UPDATE instance_leases SET desired = 'terminated' WHERE lease_id = '{lease_a}'"
            ),
        ),
        (
            None,
            format!(
                "INSERT INTO instance_leases (lease_id, org_id, orchestrator, lease_kind, state, \
                 desired, created_at, updated_at) VALUES ('forged', '{org_a}', 'x', \
                 'managed_executor_host', 'running', 'running', 't', 't')"
            ),
        ),
    ];
    let mut outcomes = Vec::new();
    for (org, sql) in &probes {
        outcomes.push(lease_probe(&request, &admin, &names, *org, sql).await);
    }
    log.record(format!("request-login probes={outcomes:#?}"));
    assert_eq!(
        outcomes,
        vec![
            "ok:0",              // org B cannot read org A's lease
            "ok:1",              // org B sees exactly its own lease
            "ok:0",              // cannot retarget org A's lease
            "ok:0",              // cannot take org A's lease over
            "rls-denied",        // cannot move its own lease into org A
            "rls-denied",        // cannot forge a lease for org A
            "permission-denied", // cannot delete org A's lease
            "permission-denied", // cannot delete even its own lease
            "ok:0",              // unsigned sees nothing
            "ok:0",              // unsigned retargets nothing
            "rls-denied",        // unsigned forges nothing
        ],
        "org B and unsigned request transactions must be confined by instance_leases RLS"
    );

    // The real store and orchestrator acting for org B: NotFound or a
    // tenant-context refusal, never success, and org A's lease untouched.
    let store_b = LeaseStore::for_org(pool, &signer, &org_b);
    assert!(store_b.get(&lease_a).await.expect("org B read").is_none());
    assert!(matches!(
        store_b.mark_desired_terminated(&lease_a).await,
        Err(LeaseError::NotFound(_))
    ));
    let adopt = store_b
        .intend(&IntendParams {
            lease_id: lease_a.clone(),
            org_id: org_b.clone(),
            team_id: None,
            orchestrator: "adopt".to_string(),
            lease_kind: LeaseKind::ManagedExecutorHost,
            session_id: None,
            session_group_id: None,
            shard_id: None,
            region: None,
            attributes: None,
        })
        .await;
    assert!(
        matches!(adopt, Err(LeaseError::TenantContext(_))),
        "org B must not adopt org A's lease id: {adopt:?}"
    );
    for refused in [
        orchestrator.terminate_host(pool, &signer, &org_b, &exec_a).await.map(|_| ()),
        orchestrator.stop_host(pool, &signer, &org_b, &exec_a).await,
        orchestrator.start_host(pool, &signer, &org_b, &exec_a).await,
    ] {
        assert!(
            matches!(
                refused,
                Err(OrchestratorError::Lease(LeaseError::NotFound(_)))
            ),
            "org B's orchestrator call on org A's host must be NotFound: {refused:?}"
        );
    }
    // The pre-Batch-10 path — an unscoped store on the request pool — sees and
    // retargets nothing.
    let unscoped = LeaseStore::new(pool);
    assert!(unscoped.get(&lease_a).await.expect("unscoped read").is_none());
    assert_eq!(unscoped.count(&lease_a).await.expect("unscoped count"), 0);
    assert!(matches!(
        unscoped.mark_desired_terminated(&lease_a).await,
        Err(LeaseError::NotFound(_))
    ));
    assert_eq!(
        lease_row(&admin, &lease_a).await,
        format!("{org_a}:running:running")
    );

    // Org A's own lifecycle through the real code path.
    let store_a = LeaseStore::for_org(pool, &signer, &org_a);
    store_a.set_last_seen(&lease_a).await.expect("RENEW: org A renews its lease");
    orchestrator
        .stop_host(pool, &signer, &org_a, &exec_a)
        .await
        .expect("org A stops its host");
    assert_eq!(
        lease_row(&admin, &lease_a).await,
        format!("{org_a}:stopped:stopped")
    );
    orchestrator
        .start_host(pool, &signer, &org_a, &exec_a)
        .await
        .expect("org A restarts it");
    assert_eq!(
        lease_row(&admin, &lease_a).await,
        format!("{org_a}:running:running")
    );
    // EXPIRE: a create that failed leaves a `creating` lease; past its TTL the
    // organization expires it.
    backend.fail_next_provision("simulated substrate create failure");
    provision(exec_a_failed.clone(), org_a.clone())
        .await
        .expect_err("the injected create failure surfaces");
    let lease_failed = Orchestrator::host_lease_id(&exec_a_failed);
    assert_eq!(
        lease_row(&admin, &lease_failed).await,
        format!("{org_a}:creating:running")
    );
    store_a
        .set_created_at_for_test(&lease_failed, -3600)
        .await
        .expect("age the intent");
    store_a
        .mark_failed(&lease_failed)
        .await
        .expect("EXPIRE: org A fails its stale intent");
    assert_eq!(
        lease_row(&admin, &lease_failed).await,
        format!("{org_a}:failed:running")
    );
    // RELEASE: confirmed termination.
    let released = orchestrator
        .terminate_host(pool, &signer, &org_a, &exec_a)
        .await
        .expect("RELEASE: org A terminates its host");
    assert_eq!(released, HostTermination::Terminated);
    assert_eq!(
        lease_row(&admin, &lease_a).await,
        format!("{org_a}:terminated:terminated")
    );
    assert_eq!(
        lease_row(&admin, &lease_b).await,
        format!("{org_b}:running:running")
    );

    // No other serving principal holds authority; maintenance reads only gated.
    let mut principals = Vec::new();
    for role in [
        &names.worker,
        &delivery_worker,
        &gateway,
        &names.maintenance,
    ] {
        let mut transaction = role_transaction(&admin, role).await;
        let read = probe_outcome(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM instance_leases")
                .fetch_one(&mut *transaction)
                .await,
        );
        let _ = transaction.rollback().await;
        principals.push(format!("{role}:{read}"));
    }
    let mut transaction = role_transaction(&admin, &names.maintenance).await;
    sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
        .execute(&mut *transaction)
        .await
        .expect("enter the gated maintenance context");
    let gated = probe_outcome(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM instance_leases")
            .fetch_one(&mut *transaction)
            .await,
    );
    let gated_write = probe_outcome(
        sqlx::query("UPDATE instance_leases SET desired = 'terminated'")
            .execute(&mut *transaction)
            .await
            .map(|done| done.rows_affected()),
    );
    let _ = transaction.rollback().await;
    principals.push(format!("maintenance-gated:{gated}:{gated_write}"));
    log.record(format!("principals={principals:?}"));
    assert_eq!(
        principals,
        vec![
            format!("{}:permission-denied", names.worker),
            format!("{delivery_worker}:permission-denied"),
            format!("{gateway}:permission-denied"),
            format!("{}:ok:0", names.maintenance),
            "maintenance-gated:ok:3:permission-denied".to_string(),
        ]
    );

    request_store.pool().close().await;
    request.close().await;
    admin.close().await;
    fixture.release().await;
}

/// The vault-sync relations, split by owner kind (Batch 9,
/// Platform-Login-and-Credential-Sync "Hosted vault storage").
const VAULT_PERSONAL_RELATIONS: [&str; 3] = [
    "user_vault_devices",
    "user_vault_objects",
    "user_vault_team_members",
];
const VAULT_ORG_RELATIONS: [&str; 3] = ["vault_devices", "vault_objects", "vault_team_members"];

/// One vault relation's complete posture: RLS flags, every policy with its
/// kind, roles and both expressions, the direct and column ACLs, and every
/// principal's effective privileges.
async fn vault_relation_posture(pool: &PgPool, names: &PgNames, table: &str) -> Vec<String> {
    let relation = format!("public.{table}");
    let (enabled, forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
         WHERE oid = $1::text::regclass",
    )
    .bind(&relation)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect RLS flags of {table}: {error}"));
    let mut policies: Vec<String> = sqlx::query_scalar(
        "SELECT policy.polname::text || '|' || policy.polcmd::text || '|' || \
                CASE WHEN policy.polpermissive THEN 'permissive' ELSE 'restrictive' END \
                || '|' || COALESCE((SELECT string_agg(CASE WHEN role = 0 THEN 'PUBLIC' \
                                              ELSE pg_get_userbyid(role)::text END, ',') \
                          FROM unnest(policy.polroles) role), '') || '|' || \
                COALESCE(pg_get_expr(policy.polqual, policy.polrelid), '<null>') || '|' || \
                COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), '<null>') \
         FROM pg_catalog.pg_policy policy \
         WHERE policy.polrelid = $1::text::regclass ORDER BY 1",
    )
    .bind(&relation)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| panic!("inspect {table} policies: {error}"));
    policies.sort();
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let mut posture = vec![format!("{table}: enabled={enabled} forced={forced}")];
    posture.extend(policies.into_iter().map(|policy| format!("policy {policy}")));
    posture.push(format!("acl {:?}", relation_acl(pool, &relation).await));
    posture.push(format!(
        "columns {:?}",
        relation_column_acl(pool, &relation).await
    ));
    for role in [
        &names.request,
        &names.maintenance,
        &names.worker,
        &delivery_worker,
        &gateway,
    ] {
        posture.push(format!(
            "{role} {}",
            effective_table_privileges(pool, role, &relation).await
        ));
    }
    posture
}

/// The posture ah-migrate converges for one vault relation, written out
/// literally rather than derived from the shared list it is checking.
fn expected_vault_relation_posture(names: &PgNames, table: &str) -> Vec<String> {
    let sec = &names.sec_schema;
    let (request, maintenance) = (&names.request, &names.maintenance);
    let owner = format!("(user_id = {sec}.current_user_id())");
    let tenant = format!("(org_id = {sec}.current_org_id())");
    let maintenance_policy = format!(
        "policy ah_maintenance_read|r|permissive|{maintenance}|(current_setting('ah.maintenance'::text, \
         true) = 'on'::text)|<null>"
    );
    let (mut policies, update_columns): (Vec<String>, &[&str]) = match table {
        "user_vault_devices" => (
            vec![format!(
                "policy ah_user_isolation|*|permissive|PUBLIC|{owner}|{owner}"
            )],
            &[],
        ),
        "user_vault_objects" => (
            vec![format!(
                "policy ah_user_isolation|*|permissive|PUBLIC|{owner}|{owner}"
            )],
            &["ciphertext", "updated_at", "version"],
        ),
        "user_vault_team_members" => (
            vec![format!(
                "policy ah_user_isolation|*|permissive|PUBLIC|{owner}|{owner}"
            )],
            &[
                "ed25519_public",
                "is_refresher",
                "updated_at",
                "x25519_public",
            ],
        ),
        "vault_devices" => (
            vec![
                format!("policy ah_tenant_isolation|*|permissive|PUBLIC|{tenant}|{tenant}"),
                format!("policy ah_vault_owner|*|restrictive|{request}|{owner}|{owner}"),
            ],
            &[],
        ),
        "vault_objects" => (
            vec![
                format!("policy ah_tenant_isolation|*|permissive|PUBLIC|{tenant}|{tenant}"),
                format!("policy ah_vault_owner|*|restrictive|{request}|{owner}|{owner}"),
            ],
            &["ciphertext", "updated_at", "version"],
        ),
        "vault_team_members" => (
            vec![
                format!("policy ah_tenant_isolation|*|permissive|PUBLIC|{tenant}|{tenant}"),
                format!("policy ah_vault_owner_insert|a|restrictive|{request}|<null>|{owner}"),
                format!("policy ah_vault_owner_update|w|restrictive|{request}|{owner}|{owner}"),
            ],
            &[
                "ed25519_public",
                "is_refresher",
                "updated_at",
                "x25519_public",
            ],
        ),
        other => panic!("not a vault relation: {other}"),
    };
    policies.push(maintenance_policy);
    policies.sort();
    let mut acl = vec![
        format!("{request}:INSERT"),
        format!("{request}:SELECT"),
        format!("{maintenance}:SELECT"),
    ];
    acl.sort();
    let columns: Vec<String> = update_columns
        .iter()
        .map(|column| format!("{request}:{column}:UPDATE"))
        .collect();
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive hosted delivery worker role");
    let gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive hosted executor gateway role");
    let mut posture = vec![format!("{table}: enabled=true forced=true")];
    posture.extend(policies);
    posture.push(format!("acl {acl:?}"));
    posture.push(format!("columns {columns:?}"));
    posture.push(format!(
        "{request} [\"SELECT\", \"INSERT\"] column_access=true"
    ));
    posture.push(format!("{maintenance} [\"SELECT\"] column_access=true"));
    posture.push(format!("{} [] column_access=false", names.worker));
    posture.push(format!("{delivery_worker} [] column_access=false"));
    posture.push(format!("{gateway} [] column_access=false"));
    posture
}

/// Begin a transaction on the request login signed for `org_id` and/or
/// `user_id`, exactly as `ah-vault-sync` signs its requests through the
/// platform signer. The proofs are derived on the admin pool, which can call
/// the owner-only MAC functions; the request login only presents them.
async fn signed_vault_transaction(
    request: &PgPool,
    admin: &PgPool,
    names: &PgNames,
    org_id: Option<&str>,
    user_id: Option<&str>,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let sec = &names.sec_schema;
    let mut transaction = request.begin().await.expect("begin vault request probe");
    if let Some(org_id) = org_id {
        let mac: Vec<u8> = sqlx::query_scalar(&format!("SELECT {sec}.context_mac($1)"))
            .bind(org_id)
            .fetch_one(admin)
            .await
            .expect("derive signed org proof");
        sqlx::query(&format!("SELECT {sec}.set_org_context($1, $2)"))
            .bind(org_id)
            .bind(mac)
            .execute(&mut *transaction)
            .await
            .expect("install signed org context on the request login");
    }
    if let Some(user_id) = user_id {
        let mac: Vec<u8> =
            sqlx::query_scalar(&format!("SELECT {sec}.scoped_context_mac('user', $1)"))
                .bind(user_id)
                .fetch_one(admin)
                .await
                .expect("derive signed user proof");
        sqlx::query(&format!("SELECT {sec}.set_scoped_context('user', $1, $2)"))
            .bind(user_id)
            .bind(mac)
            .execute(&mut *transaction)
            .await
            .expect("install signed user context on the request login");
    }
    transaction
}

/// Run one statement in its own rolled-back probe transaction and classify
/// the outcome (rows read or affected, or the enforcing layer's refusal).
async fn vault_probe(
    request: &PgPool,
    admin: &PgPool,
    names: &PgNames,
    org_id: Option<&str>,
    user_id: Option<&str>,
    statement: &str,
) -> String {
    let mut transaction = signed_vault_transaction(request, admin, names, org_id, user_id).await;
    let outcome = if statement.trim_start().starts_with("SELECT") {
        probe_outcome(sqlx::query_scalar::<_, String>(statement).fetch_all(&mut *transaction).await)
    } else {
        probe_outcome(
            sqlx::query(statement)
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected()),
        )
    };
    transaction.rollback().await.expect("roll the vault probe back");
    outcome
}

/// Batch 9 (Hosted-Tenant-Isolation M2): the vault storage is split by owner
/// kind and every relation is under forced row-level security, through the
/// real request login.
///
/// * The convergence is exact and repairs drift: the personal `user_vault_*`
///   relations take the forced user floor (`ah_user_isolation`), the
///   organization `vault_*` relations the forced tenant floor plus the request
///   role's RESTRICTIVE owner policies; the request role holds SELECT, INSERT
///   and the listed column UPDATEs only (no DELETE, no TRUNCATE), maintenance
///   its gated SELECT, and no worker principal anything.
/// * Cross-organization: a request signed for org B reads, forges, rewrites
///   and deletes none of org A's devices, objects or directory entries.
/// * Cross-user: a request signed for user Y reads, forges, rewrites and
///   deletes none of user X's personal rows, and inside their shared
///   organization none of X's devices or objects nor X's directory entries
///   (which Y still reads: the directory is organization-wide).
/// * Unsigned, or signed for an organization without a user, a request sees no
///   personal row and no organization device or object.
#[tokio::test]
async fn migrator_forces_split_vault_isolation_through_the_request_login() {
    let mut log = TestLog::new("migrator_forces_split_vault_isolation_through_the_request_login");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_vault_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let drift_role = format!("ahmigrate_vault_drift_{}", uniq());
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };

    run_migration(migration()).await.expect("migrate the split vault relations");
    assert_no_migrator_sessions(&url).await;
    let inspect = admin_pool(&url).await;
    let all_relations: Vec<&str> = VAULT_PERSONAL_RELATIONS
        .iter()
        .chain(VAULT_ORG_RELATIONS.iter())
        .copied()
        .collect();
    let mut migrated = Vec::new();
    let mut expected = Vec::new();
    for table in &all_relations {
        migrated.push(vault_relation_posture(&inspect, &names, table).await);
        expected.push(expected_vault_relation_posture(&names, table));
    }

    // Drift on every relation: row security unforced, a stale permissive
    // policy, the owner policies dropped, a request DELETE and TRUNCATE, a
    // widened column UPDATE, a worker and a PUBLIC grant, a stale grantee.
    sqlx::raw_sql(&format!("CREATE ROLE {drift_role} NOLOGIN"))
        .execute(&inspect)
        .await
        .expect("create stale grantee");
    for table in &all_relations {
        sqlx::raw_sql(&format!(
            "ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY; \
             CREATE POLICY stale_permissive_policy ON {table} USING (true) WITH CHECK (true); \
             GRANT DELETE, TRUNCATE ON TABLE {table} TO {request}; \
             GRANT UPDATE (user_id) ON TABLE {table} TO {request}; \
             GRANT SELECT ON TABLE {table} TO {worker}, PUBLIC; \
             GRANT ALL ON TABLE {table} TO {drift_role}",
            request = names.request,
            worker = names.worker,
        ))
        .execute(&inspect)
        .await
        .unwrap_or_else(|error| panic!("seed {table} drift: {error}"));
    }
    sqlx::raw_sql(
        "DROP POLICY ah_vault_owner ON vault_objects; \
         DROP POLICY ah_vault_owner_insert ON vault_team_members",
    )
    .execute(&inspect)
    .await
    .expect("drop owner policies");
    let mut drifted = Vec::new();
    for table in &all_relations {
        drifted.push(vault_relation_posture(&inspect, &names, table).await);
    }
    let reconverged = run_migration(migration()).await;
    assert_no_migrator_sessions(&url).await;
    let mut repaired = Vec::new();
    for table in &all_relations {
        repaired.push(vault_relation_posture(&inspect, &names, table).await);
    }
    log.record(format!(
        "migrated={migrated:#?}\ndrifted={drifted:#?}\nreconverged={reconverged:?}\n\
         repaired={repaired:#?}"
    ));

    // Rows as the superuser: org A holds X's and Y's rows, org B Z's; X and Y
    // each have a personal vault.
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let (x, y, z) = ("vault-user-x", "vault-user-y", "vault-user-z");
    sqlx::raw_sql(&format!(
        "INSERT INTO users (id, email) VALUES ('{x}', 'x@vault.test'), ('{y}', 'y@vault.test'), \
           ('{z}', 'z@vault.test'); \
         INSERT INTO vault_devices (id, org_id, user_id, device_id, device_name, x25519_public, \
             ed25519_public, wrapped_umk, identity_x25519_public, identity_ed25519_public, \
             created_at, updated_at) VALUES \
           ('dev-ax', '{org_a}', '{x}', 'laptop', 'L', 'k', 'k', 'umk-ax', 'i', 'i', 't', 't'), \
           ('dev-bz', '{org_b}', '{z}', 'phone', 'P', 'k', 'k', 'umk-bz', 'i', 'i', 't', 't'); \
         INSERT INTO vault_objects (id, org_id, user_id, object_id, version, ciphertext, \
             created_at, updated_at) VALUES \
           ('obj-ax', '{org_a}', '{x}', 'cred', 1, 'c-ax', 't', 't'), \
           ('obj-ay', '{org_a}', '{y}', 'cred', 1, 'c-ay', 't', 't'), \
           ('obj-bz', '{org_b}', '{z}', 'cred', 1, 'c-bz', 't', 't'); \
         INSERT INTO vault_team_members (id, org_id, user_id, team_id, member_id, x25519_public, \
             ed25519_public, is_refresher, created_at, updated_at) VALUES \
           ('dir-ax', '{org_a}', '{x}', 'eng', 'x', 'k', 'k', 1, 't', 't'), \
           ('dir-bz', '{org_b}', '{z}', 'eng', 'z', 'k', 'k', 1, 't', 't'); \
         INSERT INTO user_vault_devices (id, user_id, device_id, device_name, x25519_public, \
             ed25519_public, wrapped_umk, identity_x25519_public, identity_ed25519_public, \
             created_at, updated_at) VALUES \
           ('pdev-x', '{x}', 'laptop', 'L', 'k', 'k', 'umk-px', 'i', 'i', 't', 't'); \
         INSERT INTO user_vault_objects (id, user_id, object_id, version, ciphertext, \
             created_at, updated_at) VALUES \
           ('pobj-x', '{x}', 'cred', 1, 'c-px', 't', 't'), \
           ('pobj-y', '{y}', 'cred', 1, 'c-py', 't', 't'); \
         INSERT INTO user_vault_team_members (id, user_id, team_id, member_id, x25519_public, \
             ed25519_public, is_refresher, created_at, updated_at) VALUES \
           ('pdir-x', '{x}', 'eng', 'x', 'k', 'k', 1, 't', 't')"
    ))
    .execute(&inspect)
    .await
    .expect("seed vault rows");

    let request = request_login_pool(&inspect, &url, &names).await;
    let a = Some(org_a.as_str());
    let b = Some(org_b.as_str());
    let probes: Vec<(&str, Option<&str>, Option<&str>, String)> = vec![
        // Unsigned: nothing in any relation.
        (
            "unsigned personal objects",
            None,
            None,
            "SELECT id FROM user_vault_objects ORDER BY 1".to_string(),
        ),
        (
            "unsigned org objects",
            None,
            None,
            "SELECT id FROM vault_objects ORDER BY 1".to_string(),
        ),
        (
            "unsigned directory",
            None,
            None,
            "SELECT id FROM vault_team_members ORDER BY 1".to_string(),
        ),
        (
            "unsigned devices",
            None,
            None,
            "SELECT id FROM vault_devices ORDER BY 1".to_string(),
        ),
        // Org A without a user: the directory only.
        (
            "org A no user: objects",
            a,
            None,
            "SELECT id FROM vault_objects ORDER BY 1".to_string(),
        ),
        (
            "org A no user: directory",
            a,
            None,
            "SELECT id FROM vault_team_members ORDER BY 1".to_string(),
        ),
        (
            "org A no user: personal",
            a,
            None,
            "SELECT id FROM user_vault_objects ORDER BY 1".to_string(),
        ),
        // X in org A: own rows plus the org directory. The personal relations
        // key on the user alone, so X's own personal rows stay X's here too.
        (
            "A/X objects",
            a,
            Some(x),
            "SELECT id FROM vault_objects ORDER BY 1".to_string(),
        ),
        (
            "A/X devices",
            a,
            Some(x),
            "SELECT wrapped_umk FROM vault_devices ORDER BY 1".to_string(),
        ),
        (
            "A/X personal objects",
            a,
            Some(x),
            "SELECT id FROM user_vault_objects ORDER BY 1".to_string(),
        ),
        // Y in org A: Y's object, X's directory entry, none of X's devices.
        (
            "A/Y objects",
            a,
            Some(y),
            "SELECT id FROM vault_objects ORDER BY 1".to_string(),
        ),
        (
            "A/Y devices",
            a,
            Some(y),
            "SELECT id FROM vault_devices ORDER BY 1".to_string(),
        ),
        (
            "A/Y directory",
            a,
            Some(y),
            "SELECT id FROM vault_team_members ORDER BY 1".to_string(),
        ),
        (
            "A/Y rewrites X's object",
            a,
            Some(y),
            "UPDATE vault_objects SET ciphertext = 'forged', version = version WHERE id = 'obj-ax'"
                .to_string(),
        ),
        (
            "A/Y plants a device for X",
            a,
            Some(y),
            format!(
                "INSERT INTO vault_devices (id, org_id, user_id, device_id, device_name, x25519_public, \
               ed25519_public, wrapped_umk, identity_x25519_public, identity_ed25519_public, \
               created_at, updated_at) VALUES ('forged', '{org_a}', '{x}', 'evil', 'E', 'k', 'k', \
               'attacker-umk', 'i', 'i', 't', 't')"
            ),
        ),
        (
            "A/Y publishes as X",
            a,
            Some(y),
            format!(
                "INSERT INTO vault_team_members (id, org_id, user_id, team_id, member_id, \
               x25519_public, ed25519_public, is_refresher, created_at, updated_at) VALUES \
               ('forged', '{org_a}', '{x}', 'eng', 'y', 'k', 'k', 1, 't', 't')"
            ),
        ),
        (
            "A/Y moves X's refresher",
            a,
            Some(y),
            "UPDATE vault_team_members SET is_refresher = 0 WHERE id = 'dir-ax'".to_string(),
        ),
        (
            "A/Y deletes X's directory entry",
            a,
            Some(y),
            "DELETE FROM vault_team_members WHERE id = 'dir-ax'".to_string(),
        ),
        (
            "A/Y enrolls own device",
            a,
            Some(y),
            format!(
                "INSERT INTO vault_devices (id, org_id, user_id, device_id, device_name, x25519_public, \
               ed25519_public, wrapped_umk, identity_x25519_public, identity_ed25519_public, \
               created_at, updated_at) VALUES ('dev-ay', '{org_a}', '{y}', 'laptop', 'L', 'k', \
               'k', 'umk-ay', 'i', 'i', 't', 't')"
            ),
        ),
        (
            "A/Y re-owns own object",
            a,
            Some(y),
            format!("UPDATE vault_objects SET user_id = '{x}' WHERE id = 'obj-ay'"),
        ),
        // Z in org B: org A's rows are invisible and unwritable.
        (
            "B/Z objects",
            b,
            Some(z),
            "SELECT id FROM vault_objects ORDER BY 1".to_string(),
        ),
        (
            "B/Z directory",
            b,
            Some(z),
            "SELECT id FROM vault_team_members ORDER BY 1".to_string(),
        ),
        (
            "B/Z rewrites A's directory",
            b,
            Some(z),
            "UPDATE vault_team_members SET is_refresher = 0 WHERE id = 'dir-ax'".to_string(),
        ),
        (
            "B/Z plants an object in A",
            b,
            Some(z),
            format!(
                "INSERT INTO vault_objects (id, org_id, user_id, object_id, version, ciphertext, \
               created_at, updated_at) VALUES ('forged', '{org_a}', '{z}', 'evil', 1, 'e', 't', 't')"
            ),
        ),
        (
            "B/Z deletes A's objects",
            b,
            Some(z),
            format!("DELETE FROM vault_objects WHERE org_id = '{org_a}'"),
        ),
        (
            "B/Z truncates",
            b,
            Some(z),
            "TRUNCATE vault_objects".to_string(),
        ),
        // Personal: Y sees and changes only Y's own rows.
        (
            "Y personal objects",
            None,
            Some(y),
            "SELECT id FROM user_vault_objects ORDER BY 1".to_string(),
        ),
        (
            "Y personal devices",
            None,
            Some(y),
            "SELECT id FROM user_vault_devices ORDER BY 1".to_string(),
        ),
        (
            "Y personal directory",
            None,
            Some(y),
            "SELECT id FROM user_vault_team_members ORDER BY 1".to_string(),
        ),
        (
            "Y personal: org rows",
            None,
            Some(y),
            "SELECT id FROM vault_objects ORDER BY 1".to_string(),
        ),
        (
            "Y rewrites X's personal object",
            None,
            Some(y),
            "UPDATE user_vault_objects SET ciphertext = 'forged' WHERE id = 'pobj-x'".to_string(),
        ),
        (
            "Y plants a personal device for X",
            None,
            Some(y),
            format!(
                "INSERT INTO user_vault_devices (id, user_id, device_id, device_name, x25519_public, \
               ed25519_public, wrapped_umk, identity_x25519_public, identity_ed25519_public, \
               created_at, updated_at) VALUES ('forged', '{x}', 'evil', 'E', 'k', 'k', \
               'attacker-umk', 'i', 'i', 't', 't')"
            ),
        ),
        (
            "Y moves X's personal refresher",
            None,
            Some(y),
            "UPDATE user_vault_team_members SET is_refresher = 0 WHERE id = 'pdir-x'".to_string(),
        ),
        (
            "Y deletes X's personal objects",
            None,
            Some(y),
            format!("DELETE FROM user_vault_objects WHERE user_id = '{x}'"),
        ),
        (
            "Y truncates personal",
            None,
            Some(y),
            "TRUNCATE user_vault_devices".to_string(),
        ),
        (
            "Y re-owns own personal object",
            None,
            Some(y),
            format!("UPDATE user_vault_objects SET user_id = '{x}' WHERE id = 'pobj-y'"),
        ),
        (
            "Y writes own personal object",
            None,
            Some(y),
            "UPDATE user_vault_objects SET ciphertext = 'new', version = 2 WHERE id = 'pobj-y'"
                .to_string(),
        ),
        // X personal: own rows only.
        (
            "X personal devices",
            None,
            Some(x),
            "SELECT wrapped_umk FROM user_vault_devices ORDER BY 1".to_string(),
        ),
        (
            "X personal directory",
            None,
            Some(x),
            "SELECT id FROM user_vault_team_members ORDER BY 1".to_string(),
        ),
    ];
    let mut observed = Vec::new();
    for (label, org, user, statement) in &probes {
        observed.push(format!(
            "{label}: {}",
            vault_probe(&request, &inspect, &names, *org, *user, statement).await
        ));
    }
    // Non-request principals.
    for (label, role, gate) in [
        ("worker", names.worker.clone(), false),
        ("maintenance ungated", names.maintenance.clone(), false),
        ("maintenance gated", names.maintenance.clone(), true),
    ] {
        let mut transaction = role_transaction(&inspect, &role).await;
        if gate {
            sqlx::query("SELECT set_config('ah.maintenance', 'on', true)")
                .execute(&mut *transaction)
                .await
                .expect("open the maintenance gate");
        }
        let personal = probe_outcome(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM user_vault_objects")
                .fetch_one(&mut *transaction)
                .await,
        );
        transaction.rollback().await.expect("roll the role probe back");
        observed.push(format!("{label} personal objects: {personal}"));
    }
    log.record(format!("observed={observed:#?}"));

    request.close().await;
    inspect.close().await;
    fixture.release().await;

    assert_eq!(
        migrated, expected,
        "the split vault relations must converge exactly"
    );
    assert!(
        reconverged.is_ok(),
        "re-running the migration must repair the drift"
    );
    assert_ne!(drifted, expected, "the seeded drift must be visible");
    assert_eq!(
        repaired, expected,
        "re-convergence must repair every drift exactly"
    );
    let rows = |ids: &[&str]| {
        format!(
            "ok:{:?}",
            ids.iter().map(|id| id.to_string()).collect::<Vec<_>>()
        )
    };
    assert_eq!(
        observed,
        vec![
            format!("unsigned personal objects: {}", rows(&[])),
            format!("unsigned org objects: {}", rows(&[])),
            format!("unsigned directory: {}", rows(&[])),
            format!("unsigned devices: {}", rows(&[])),
            format!("org A no user: objects: {}", rows(&[])),
            format!("org A no user: directory: {}", rows(&["dir-ax"])),
            format!("org A no user: personal: {}", rows(&[])),
            format!("A/X objects: {}", rows(&["obj-ax"])),
            format!("A/X devices: {}", rows(&["umk-ax"])),
            format!("A/X personal objects: {}", rows(&["pobj-x"])),
            format!("A/Y objects: {}", rows(&["obj-ay"])),
            format!("A/Y devices: {}", rows(&[])),
            format!("A/Y directory: {}", rows(&["dir-ax"])),
            "A/Y rewrites X's object: ok:0".to_string(),
            "A/Y plants a device for X: rls-denied".to_string(),
            "A/Y publishes as X: rls-denied".to_string(),
            "A/Y moves X's refresher: ok:0".to_string(),
            "A/Y deletes X's directory entry: permission-denied".to_string(),
            "A/Y enrolls own device: ok:1".to_string(),
            "A/Y re-owns own object: permission-denied".to_string(),
            format!("B/Z objects: {}", rows(&["obj-bz"])),
            format!("B/Z directory: {}", rows(&["dir-bz"])),
            "B/Z rewrites A's directory: ok:0".to_string(),
            "B/Z plants an object in A: rls-denied".to_string(),
            "B/Z deletes A's objects: permission-denied".to_string(),
            "B/Z truncates: permission-denied".to_string(),
            format!("Y personal objects: {}", rows(&["pobj-y"])),
            format!("Y personal devices: {}", rows(&[])),
            format!("Y personal directory: {}", rows(&[])),
            format!("Y personal: org rows: {}", rows(&[])),
            "Y rewrites X's personal object: ok:0".to_string(),
            "Y plants a personal device for X: rls-denied".to_string(),
            "Y moves X's personal refresher: ok:0".to_string(),
            "Y deletes X's personal objects: permission-denied".to_string(),
            "Y truncates personal: permission-denied".to_string(),
            "Y re-owns own personal object: permission-denied".to_string(),
            "Y writes own personal object: ok:1".to_string(),
            format!("X personal devices: {}", rows(&["umk-px"])),
            format!("X personal directory: {}", rows(&["pdir-x"])),
            "worker personal objects: permission-denied".to_string(),
            "maintenance ungated personal objects: ok:0".to_string(),
            "maintenance gated personal objects: ok:2".to_string(),
        ],
        "the split vault relations must isolate organizations and users at the database"
    );
}

/// KNOWN-GAP LIST. Every `public` relation with a [`TENANT_SCOPE_COLUMNS`]
/// column that a `full-current` migration leaves WITHOUT forced tenant RLS,
/// other than the reviewed [`NO_REQUEST_ACCESS_TENANT_TABLES`].
///
/// `specs/State-Persistence.md` requires every tenant-scoped table to be
/// registered in the hosted forced-RLS set, and says an unregistered one fails
/// the hosted boot assertion. That catalog-wide assertion does not exist yet:
/// the platform boot check only walks its own registry. Meanwhile the platform
/// grants the request login DML on every public table, so each entry below is
/// cross-tenant reachable through the request login unless its accessor code
/// says otherwise.
///
/// This list is a debt ledger, NOT an allow-list, and it may only SHRINK:
///
/// * a listed table that gains ENABLE+FORCE RLS, or loses every request-login
///   privilege, fails
///   [`every_tenant_column_table_is_forced_rls_or_a_reviewed_known_gap`] until
///   its entry is removed here (and, for the latter, moved to
///   [`NO_REQUEST_ACCESS_TENANT_TABLES`]);
/// * a new tenant-column table that is not forced fails the same test. The fix
///   is to converge it (the platform registry and `rls.sql`, or ah-migrate's
///   `converge_forced_tenant_isolation`) and add a product boot posture check
///   in `crates/ah-rest-server/src/dependencies.rs`. Adding an entry here
///   instead needs an explicit security review.
///
/// It is EMPTY since Batch 9 split the vault storage, which closed the last
/// three gaps (`vault_devices`, `vault_objects`, `vault_team_members`). It
/// stays, empty, as the shrink-only ledger `specs/Hosted-Tenant-Isolation.md`
/// defines (class K): the guardrail still refuses every unforced tenant
/// relation, and an entry here would be a reviewed, visible regression rather
/// than a silent one.
///
/// Kept sorted by table name; each reason is the one-line blocker.
const KNOWN_TENANT_RLS_GAPS: &[(&str, &str)] = &[];

/// REVIEWED NO-REQUEST-ACCESS LIST. Tenant-column relations that are
/// deliberately NOT under org RLS and that the request login cannot touch at
/// all. [`every_tenant_column_table_is_forced_rls_or_a_reviewed_known_gap`]
/// proves both halves: the relation must not be ENABLE+FORCE RLS, and the
/// request role must hold no table privilege (directly, inherited or through
/// PUBLIC) and no column privilege. This is the only accepted alternative to
/// forced tenant RLS, and adding an entry needs the same security review as a
/// known gap: the relation's hosted accessors must all run as a non-request
/// principal.
///
/// A forced-RLS relation with an `ah_tenant_isolation` policy is covered
/// whatever the request login holds on it, including nothing at all (the
/// unserved tenant tables ah-migrate converges with no serving authority), so
/// it never belongs here: the two states are disjoint, and a listed relation
/// that becomes forced fails the guardrail until its entry is removed.
///
/// Kept sorted by table name; each reason names the only accessor.
const NO_REQUEST_ACCESS_TENANT_TABLES: &[(&str, &str)] = &[(
    "start_token_uses",
    "worker-direct JTI anti-replay set outside org RLS; only the worker's DbJtiSeenSet \
     uses it, and ah-migrate revokes the request login",
)];

/// One `public` relation carrying a tenant-scope column, as the catalog shows
/// it after `full-current`.
struct TenantRelationPosture {
    name: String,
    kind: String,
    tenant_columns: String,
    rls: bool,
    forced: bool,
    tenant_policy: bool,
    request_privileges: Vec<String>,
    request_column_access: bool,
}

impl TenantRelationPosture {
    fn describe(&self) -> String {
        format!(
            "{} (relkind={} columns={} rls={} forced={} ah_tenant_isolation={} \
             request_privileges={:?} request_column_access={})",
            self.name,
            self.kind,
            self.tenant_columns,
            self.rls,
            self.forced,
            self.tenant_policy,
            self.request_privileges,
            self.request_column_access
        )
    }

    /// The request login holds no table or column privilege at all.
    fn request_has_no_access(&self) -> bool {
        self.request_privileges.is_empty() && !self.request_column_access
    }
}

/// Catalog guardrail for the hosted forced-RLS rule in
/// `specs/State-Persistence.md`: after `full-current`, every `public` relation
/// with a tenant-scope column is either ENABLE+FORCE RLS with an
/// `ah_tenant_isolation` policy, a reviewed relation the request login cannot
/// touch at all ([`NO_REQUEST_ACCESS_TENANT_TABLES`], proven here from the
/// catalog), or listed in [`KNOWN_TENANT_RLS_GAPS`]. The gap list can only
/// shrink: a listed table that becomes forced, or loses all request access,
/// fails until its entry is removed. This test changes no table; it pins
/// today's posture so a regression, or a new unsecured tenant table, cannot
/// land silently.
///
/// It also records, for visibility only, the relations with NO tenant column
/// on which the request login holds DML without RLS. Session-child tables
/// such as `event_append_log` are scoped only through their parent's id.
#[tokio::test]
async fn every_tenant_column_table_is_forced_rls_or_a_reviewed_known_gap() {
    let mut log = TestLog::new("every_tenant_column_table_is_forced_rls_or_a_reviewed_known_gap");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_rls_guard_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    // Production layout: the platform catalog and the product tables share
    // `public`, so the platform's registry-driven RLS pass reaches the
    // product relations exactly as it does in a hosted deployment.
    let names = platform_names_in_product_schema(&uniq());

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("full-current migration for the tenant RLS guardrail");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let tenant_columns: Vec<String> =
        TENANT_SCOPE_COLUMNS.iter().map(|column| (*column).to_string()).collect();
    let table_privileges: Vec<String> =
        TABLE_PRIVILEGES.iter().map(|privilege| (*privilege).to_string()).collect();
    type TenantRelationRow = (String, String, String, bool, bool, bool, Vec<String>, bool);
    let rows: Vec<TenantRelationRow> = sqlx::query_as(
        "SELECT relation.relname::text, relation.relkind::text, \
                (SELECT string_agg(attribute.attname::text, ',' ORDER BY attribute.attname) \
                   FROM pg_catalog.pg_attribute attribute \
                   WHERE attribute.attrelid = relation.oid AND attribute.attnum > 0 \
                     AND NOT attribute.attisdropped \
                     AND attribute.attname = ANY($1::text[])), \
                relation.relrowsecurity, relation.relforcerowsecurity, \
                EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                  WHERE policy.polrelid = relation.oid \
                    AND policy.polname = 'ah_tenant_isolation'), \
                ARRAY(SELECT listed.privilege \
                  FROM unnest($3::text[]) WITH ORDINALITY AS listed(privilege, position) \
                  WHERE has_table_privilege($2, relation.oid, listed.privilege) \
                  ORDER BY listed.position), \
                has_any_column_privilege($2, relation.oid, \
                                         'SELECT, INSERT, UPDATE, REFERENCES') \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         WHERE namespace.nspname = 'public' AND relation.relkind IN ('r', 'p') \
           AND EXISTS (SELECT 1 FROM pg_catalog.pg_attribute attribute \
             WHERE attribute.attrelid = relation.oid AND attribute.attnum > 0 \
               AND NOT attribute.attisdropped \
               AND attribute.attname = ANY($1::text[])) \
         ORDER BY relation.relname",
    )
    .bind(&tenant_columns)
    .bind(&names.request)
    .bind(&table_privileges)
    .fetch_all(&inspect)
    .await
    .expect("enumerate public tenant-column relations");
    let relations: Vec<TenantRelationPosture> = rows
        .into_iter()
        .map(
            |(
                name,
                kind,
                tenant_columns,
                rls,
                forced,
                tenant_policy,
                request_privileges,
                request_column_access,
            )| TenantRelationPosture {
                name,
                kind,
                tenant_columns,
                rls,
                forced,
                tenant_policy,
                request_privileges,
                request_column_access,
            },
        )
        .collect();

    // Visibility only (not enforced): relations without any tenant column
    // that the request login can modify without RLS. Their tenant scoping is
    // purely by parent id, so they fall outside the column predicate above.
    let untenanted_request_dml: Vec<(String, bool, Vec<String>)> = sqlx::query_as(
        "SELECT relation.relname::text, \
                EXISTS (SELECT 1 FROM pg_catalog.pg_attribute attribute \
                  WHERE attribute.attrelid = relation.oid AND attribute.attnum > 0 \
                    AND NOT attribute.attisdropped AND attribute.attname = 'session_id'), \
                ARRAY(SELECT privilege \
                  FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE']::text[]) privilege \
                  WHERE has_table_privilege($2, relation.oid, privilege)) \
         FROM pg_catalog.pg_class relation \
         JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
         WHERE namespace.nspname = 'public' AND relation.relkind IN ('r', 'p') \
           AND NOT relation.relrowsecurity \
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_attribute attribute \
             WHERE attribute.attrelid = relation.oid AND attribute.attnum > 0 \
               AND NOT attribute.attisdropped \
               AND attribute.attname = ANY($1::text[])) \
           AND (has_table_privilege($2, relation.oid, 'INSERT') \
             OR has_table_privilege($2, relation.oid, 'UPDATE') \
             OR has_table_privilege($2, relation.oid, 'DELETE')) \
         ORDER BY relation.relname",
    )
    .bind(&tenant_columns)
    .bind(&names.request)
    .fetch_all(&inspect)
    .await
    .expect("enumerate untenanted relations with request DML");
    inspect.close().await;

    let mut violations = Vec::new();
    for pair in KNOWN_TENANT_RLS_GAPS.windows(2) {
        if pair[0].0 >= pair[1].0 {
            violations.push(format!(
                "KNOWN_TENANT_RLS_GAPS must stay sorted and unique: `{}` precedes `{}`",
                pair[0].0, pair[1].0
            ));
        }
    }
    for (table, reason) in KNOWN_TENANT_RLS_GAPS {
        if reason.trim().is_empty() {
            violations.push(format!(
                "KNOWN_TENANT_RLS_GAPS entry `{table}` has no reviewed reason"
            ));
        }
        if !relations.iter().any(|relation| relation.name == *table) {
            violations.push(format!(
                "STALE GAP `{table}`: no public relation with a tenant column \
                 {TENANT_SCOPE_COLUMNS:?} has this name any more. Remove the entry from \
                 KNOWN_TENANT_RLS_GAPS; the known-gap list may only shrink."
            ));
        }
    }

    for pair in NO_REQUEST_ACCESS_TENANT_TABLES.windows(2) {
        if pair[0].0 >= pair[1].0 {
            violations.push(format!(
                "NO_REQUEST_ACCESS_TENANT_TABLES must stay sorted and unique: `{}` precedes `{}`",
                pair[0].0, pair[1].0
            ));
        }
    }
    for (table, reason) in NO_REQUEST_ACCESS_TENANT_TABLES {
        if reason.trim().is_empty() {
            violations.push(format!(
                "NO_REQUEST_ACCESS_TENANT_TABLES entry `{table}` has no reviewed reason"
            ));
        }
        if !relations.iter().any(|relation| relation.name == *table) {
            violations.push(format!(
                "STALE NO-REQUEST-ACCESS `{table}`: no public relation with a tenant column \
                 {TENANT_SCOPE_COLUMNS:?} has this name any more. Remove the entry from \
                 NO_REQUEST_ACCESS_TENANT_TABLES."
            ));
        }
        if KNOWN_TENANT_RLS_GAPS.iter().any(|(gap, _)| gap == table) {
            violations.push(format!(
                "`{table}` is listed both in KNOWN_TENANT_RLS_GAPS and in \
                 NO_REQUEST_ACCESS_TENANT_TABLES; a relation has exactly one reviewed state"
            ));
        }
    }

    let mut covered = Vec::new();
    let mut no_request_access = Vec::new();
    let mut known_gaps = Vec::new();
    for relation in &relations {
        let no_request_entry = NO_REQUEST_ACCESS_TENANT_TABLES
            .iter()
            .find(|(table, _)| *table == relation.name.as_str());
        if let Some((_, reason)) = no_request_entry {
            if relation.rls && relation.forced {
                violations.push(format!(
                    "NOW FORCED `{}`: this relation is reviewed as outside org RLS and \
                     unreachable by the request login, but it now has ENABLE+FORCE RLS. A \
                     forced relation is covered by forced tenant RLS instead; remove it from \
                     NO_REQUEST_ACCESS_TENANT_TABLES and give it a product boot posture check \
                     in crates/ah-rest-server/src/dependencies.rs. Recorded reason was: {reason}",
                    relation.describe()
                ));
            } else if relation.request_has_no_access() {
                no_request_access.push(format!("{} -- {reason}", relation.describe()));
            } else {
                violations.push(format!(
                    "REQUEST ACCESS `{}`: this relation is reviewed as unreachable by the \
                     request login, but the request role holds privileges on it. Converge it \
                     in ah-migrate (revoke the request role and PUBLIC) or bring it under \
                     forced tenant RLS. Recorded reason was: {reason}",
                    relation.describe()
                ));
            }
            continue;
        }
        let gap = KNOWN_TENANT_RLS_GAPS.iter().find(|(table, _)| *table == relation.name.as_str());
        let forced = relation.rls && relation.forced;
        // A forced relation is covered whatever the request login holds on
        // it, so a known gap that became forced is reported as NOW FORCED even
        // when it also lost every request privilege; only one that is NOT
        // forced may move to NO_REQUEST_ACCESS_TENANT_TABLES.
        match gap {
            Some((_, reason)) if forced => violations.push(format!(
                "NOW FORCED `{}`: this known gap now has ENABLE+FORCE RLS. Remove it from \
                 KNOWN_TENANT_RLS_GAPS in crates/ah-migrate/tests/migration_pg.rs (the \
                 known-gap list may only shrink) and give it a product boot posture check \
                 in crates/ah-rest-server/src/dependencies.rs. Recorded reason was: {reason}",
                relation.describe()
            )),
            Some((_, reason)) if relation.request_has_no_access() => violations.push(format!(
                "NOW NO REQUEST ACCESS `{}`: the request login can no longer touch this known \
                 gap. Remove it from KNOWN_TENANT_RLS_GAPS (the known-gap list may only \
                 shrink) and, if the revoke is deliberate, record it in \
                 NO_REQUEST_ACCESS_TENANT_TABLES. Recorded reason was: {reason}",
                relation.describe()
            )),
            Some((_, reason)) => known_gaps.push(format!("{} -- {reason}", relation.describe())),
            None if forced && relation.tenant_policy => covered.push(relation.describe()),
            None => violations.push(format!(
                "UNCOVERED `{}`: a tenant-column relation that is neither ENABLE+FORCE RLS \
                 with an `ah_tenant_isolation` policy nor a reviewed known gap. Converge it \
                 to forced tenant RLS (the platform registry and rls.sql tenant_tables[], or \
                 ah-migrate's converge_forced_tenant_isolation) and add its boot posture \
                 check in crates/ah-rest-server/src/dependencies.rs. KNOWN_TENANT_RLS_GAPS \
                 is a shrinking debt ledger, not an allow-list: adding to it needs explicit \
                 security review.",
                relation.describe()
            )),
        }
    }

    // The personal vault relations carry no tenant column, so the predicate
    // above never enumerates them; they are user-scoped (Batch 9). Each must
    // be forced with exactly the user isolation policy, or a personal vault
    // would be cross-user reachable without this guardrail noticing.
    let user_scoped_inspect = admin_pool(&url).await;
    for table in VAULT_PERSONAL_RELATIONS {
        let (forced, user_policy, tenant_column): (bool, bool, bool) = sqlx::query_as(
            "SELECT relation.relrowsecurity AND relation.relforcerowsecurity, \
                    EXISTS (SELECT 1 FROM pg_catalog.pg_policy policy \
                      WHERE policy.polrelid = relation.oid \
                        AND policy.polname = 'ah_user_isolation' \
                        AND policy.polcmd = '*' AND policy.polpermissive \
                        AND policy.polroles = '{0}'::oid[] \
                        AND translate(pg_get_expr(policy.polqual, policy.polrelid), ' ()', '') \
                            = format('user_id=%s.current_user_id', $2::text) \
                        AND translate(pg_get_expr(policy.polwithcheck, policy.polrelid), \
                                      ' ()', '') \
                            = format('user_id=%s.current_user_id', $2::text)), \
                    EXISTS (SELECT 1 FROM pg_catalog.pg_attribute attribute \
                      WHERE attribute.attrelid = relation.oid AND attribute.attnum > 0 \
                        AND NOT attribute.attisdropped \
                        AND attribute.attname = ANY($3::text[])) \
             FROM pg_catalog.pg_class relation WHERE relation.oid = $1::text::regclass",
        )
        .bind(format!("public.{table}"))
        .bind(&names.sec_schema)
        .bind(&tenant_columns)
        .fetch_one(&user_scoped_inspect)
        .await
        .unwrap_or_else(|error| panic!("inspect user-scoped {table}: {error}"));
        if !(forced && user_policy) || tenant_column {
            violations.push(format!(
                "USER-SCOPED `{table}`: a personal vault relation must be ENABLE+FORCE RLS \
                 with the exact `ah_user_isolation` policy and carry no tenant column \
                 (forced={forced} user_policy={user_policy} tenant_column={tenant_column})"
            ));
        } else {
            covered.push(format!("{table} (user-scoped, ah_user_isolation)"));
        }
    }
    user_scoped_inspect.close().await;

    log.record(format!(
        "tenant-column relations={} covered={} no_request_access={} known_gaps={} (list size {})",
        relations.len(),
        covered.len(),
        no_request_access.len(),
        known_gaps.len(),
        KNOWN_TENANT_RLS_GAPS.len()
    ));
    log.record(format!("covered={covered:#?}"));
    log.record(format!("no_request_access={no_request_access:#?}"));
    log.record(format!("known_gaps={known_gaps:#?}"));
    let (session_children, other_untenanted): (Vec<_>, Vec<_>) = untenanted_request_dml
        .iter()
        .partition(|(_, has_session_id, _)| *has_session_id);
    log.record(format!(
        "REPORT (not enforced): {} relation(s) with no tenant column where the request \
         login holds DML without RLS; {} of them are session-child tables keyed by \
         session_id",
        untenanted_request_dml.len(),
        session_children.len()
    ));
    log.record(format!(
        "untenanted session-child request privileges={:#?}",
        session_children
            .iter()
            .map(|(name, _, privileges)| format!("{name} request={privileges:?}"))
            .collect::<Vec<_>>()
    ));
    log.record(format!(
        "untenanted other request privileges={:#?}",
        other_untenanted
            .iter()
            .map(|(name, _, privileges)| format!("{name} request={privileges:?}"))
            .collect::<Vec<_>>()
    ));
    log.record(format!("violations={violations:#?}"));

    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;

    assert!(
        violations.is_empty(),
        "tenant RLS guardrail failed with {} violation(s). specs/State-Persistence.md \
         (\"Hosted forced-RLS / security-scoped-tables coverage\") requires every table with \
         tenant-scoped rows to be registered and enforced under forced RLS; a table absent \
         from the registry must fail the hosted boot assertion.\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// The exact converged posture of the resource-ledger clearing function:
/// `single|definer|owner|language|volatility|search_path|args|result|acl`.
async fn org_resource_ledger_clear_posture(pool: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT COUNT(*)::text || '|' || \
                COALESCE(bool_and(routine.prosecdef)::text, '') || '|' || \
                COALESCE(string_agg(pg_get_userbyid(routine.proowner)::text, ','), '') || '|' || \
                COALESCE(string_agg(language.lanname::text, ','), '') || '|' || \
                COALESCE(string_agg(routine.provolatile::text, ','), '') || '|' || \
                COALESCE(string_agg(array_to_string(routine.proconfig, ';'), ','), '') || '|' || \
                COALESCE(string_agg(pg_get_function_arguments(routine.oid), ','), '') || '|' || \
                COALESCE(string_agg(pg_get_function_result(routine.oid), ','), '') || '|' || \
                COALESCE(string_agg((SELECT string_agg( \
                    CASE WHEN privilege.grantee = 0 THEN 'PUBLIC' \
                         ELSE pg_get_userbyid(privilege.grantee)::text END \
                    || ':' || privilege.privilege_type, ',') \
                  FROM aclexplode(COALESCE(routine.proacl, \
                    acldefault('f', routine.proowner))) privilege \
                  WHERE privilege.grantee <> routine.proowner), ','), '') \
         FROM pg_catalog.pg_proc routine \
         JOIN pg_catalog.pg_language language ON language.oid = routine.prolang \
         WHERE routine.pronamespace = 'public'::regnamespace \
           AND routine.proname = 'org_resource_ledger_clear'",
    )
    .fetch_one(pool)
    .await
    .expect("inspect the resource-ledger clearing function")
}

fn expected_org_resource_ledger_clear_posture(names: &PgNames) -> String {
    format!(
        "1|true|{owner}|plpgsql|v|search_path=pg_catalog, public|p_clear boolean|\
         TABLE(blocking bigint, cleared bigint)|{request}:EXECUTE",
        owner = names.owner,
        request = names.request,
    )
}

/// `id:state:owner` of every resource intent, and `id:owner` of every resource
/// branch, read as the superuser.
async fn resource_ledger_rows(admin: &PgPool) -> (Vec<String>, Vec<String>) {
    let branches: Vec<String> = sqlx::query_scalar(
        "SELECT id || ':' || COALESCE(owner_org_id::text, 'NULL') FROM resource_branches \
         ORDER BY 1",
    )
    .fetch_all(admin)
    .await
    .expect("read resource branches");
    let intents: Vec<String> = sqlx::query_scalar(
        "SELECT id || ':' || state || ':' || COALESCE(owner_org_id::text, 'NULL') \
         FROM resource_intents ORDER BY 1",
    )
    .fetch_all(admin)
    .await
    .expect("read resource intents");
    (branches, intents)
}

/// Hosted-Tenant-Isolation M4: **organization deletion clears the
/// organization's resource ledger before its tenant row, or fails closed.**
///
/// `resource_branches.owner_org_id` and `resource_intents.owner_org_id` have
/// no `ON DELETE` action, and the request login holds no DELETE on
/// `resource_branches` (the cascade into intents runs as the table owner,
/// around their row security). In the production catalog, through the real
/// request login, the platform saga:
///
/// - refuses to leave executor termination (billing stays open, the org
///   active) while one of the org's intents is live, and while another
///   principal's intent hangs off one of the org's branches, a row the org's
///   own view cannot see;
/// - once nothing blocks, clears exactly the org's branches (and their
///   intents by cascade) before the soft delete, leaving another org's and a
///   NULL-owner (local) ledger untouched;
/// - stays at `purging` when an intent went live after the executor step, and
///   completes once it is terminated.
///
/// The clearing function is converged exactly (a VOLATILE PL/pgSQL SECURITY
/// DEFINER owned by the schema owner, EXECUTE for the request role only) and
/// re-converged after drift; it refuses an unsigned call, and a signed call
/// reaches only its own organization's branches.
#[tokio::test]
async fn org_deletion_clears_the_resource_ledger_or_fails_closed() {
    use ah_platform_api::org_deletion::{self, DeletionState, SagaDriver, SagaProgress};

    let mut log = TestLog::new("org_deletion_clears_the_resource_ledger_or_fails_closed");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_ledger_clear_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let drift_role = format!("ahmigrate_ledger_clear_drift_{}", uniq());
    let mut fixture = DatabaseFixtureGuard {
        admin_url: admin_url.clone(),
        database: database.clone(),
        names: names.clone(),
        extra_roles: vec![drift_role.clone()],
        released: false,
    };
    let migration = || MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };
    run_migration(migration())
        .await
        .expect("full-current migration converges the resource-ledger clearing function");
    assert_no_migrator_sessions(&url).await;
    let admin = admin_pool(&url).await;

    // ---- exact posture, and repair of drift ----
    let converged = org_resource_ledger_clear_posture(&admin).await;
    assert_eq!(
        converged,
        expected_org_resource_ledger_clear_posture(&names)
    );
    sqlx::raw_sql(&format!(
        "CREATE ROLE {drift_role} NOLOGIN; \
         GRANT EXECUTE ON FUNCTION public.org_resource_ledger_clear(boolean) TO PUBLIC; \
         GRANT EXECUTE ON FUNCTION public.org_resource_ledger_clear(boolean) TO {drift_role}; \
         ALTER FUNCTION public.org_resource_ledger_clear(boolean) RESET search_path; \
         DROP POLICY ah_owner_org_resource_ledger_clear ON resource_intents; \
         CREATE POLICY ah_owner_org_resource_ledger_clear ON resource_intents \
           FOR SELECT TO {owner} USING (true); \
         REVOKE DELETE ON resource_branches FROM {owner}; \
         CREATE FUNCTION public.org_resource_ledger_clear(p_clear integer) \
           RETURNS integer LANGUAGE sql AS 'SELECT 0'",
        owner = names.owner,
    ))
    .execute(&admin)
    .await
    .expect("seed resource-ledger clearing drift");
    let drifted = org_resource_ledger_clear_posture(&admin).await;
    run_migration(migration())
        .await
        .expect("re-run the migration over the drifted clearing function");
    assert_no_migrator_sessions(&url).await;
    let repaired = org_resource_ledger_clear_posture(&admin).await;
    let intents_policies = owner_keyed_policies(&admin, "resource_intents").await;
    log.record(format!(
        "converged={converged}\ndrifted={drifted}\nrepaired={repaired}\n\
         intents_policies={intents_policies:#?}"
    ));
    assert_ne!(drifted, converged, "the drift was seeded");
    assert_eq!(
        repaired, converged,
        "convergence repairs the function exactly"
    );
    assert_eq!(intents_policies, expected_resource_intents_policies(&names));
    assert_eq!(
        resource_branches_posture(&admin, &names).await,
        (
            expected_resource_branches_posture(&names),
            expected_owner_keyed_policies(&names)
        ),
        "convergence restores the owner's DELETE on resource_branches"
    );

    // ---- seed three organizations' ledgers and a local one ----
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let org_c = uuid::Uuid::new_v4().to_string();
    let suffix = uniq();
    sqlx::raw_sql(&format!(
        "INSERT INTO orgs (id, name, slug, status) VALUES \
           ('{org_a}', 'ledger-a', 'ledger-a-{suffix}', 'active'), \
           ('{org_b}', 'ledger-b', 'ledger-b-{suffix}', 'active'), \
           ('{org_c}', 'ledger-c', 'ledger-c-{suffix}', 'active'); \
         INSERT INTO resource_branches (id, created_at, last_seen, owner_org_id) VALUES \
           ('branch-a-done', 't', 't', '{org_a}'), ('branch-a-live', 't', 't', '{org_a}'), \
           ('branch-a-shared', 't', 't', '{org_a}'), ('branch-b', 't', 't', '{org_b}'), \
           ('branch-c', 't', 't', '{org_c}'), ('branch-local', 't', 't', NULL); \
         INSERT INTO resource_intents (id, branch_id, provider, resource_kind, planned_name, \
             idempotency_token, state, created_at, last_seen, owner_org_id) VALUES \
           ('intent-a-done', 'branch-a-done', 'zfs', 'clone', 'p1', 't1', 'terminated', \
            't', 't', '{org_a}'), \
           ('intent-a-live', 'branch-a-live', 'zfs', 'clone', 'p2', 't2', 'running', \
            't', 't', '{org_a}'), \
           ('intent-b-on-a', 'branch-a-shared', 'zfs', 'clone', 'p3', 't3', 'terminated', \
            't', 't', '{org_b}'), \
           ('intent-b', 'branch-b', 'zfs', 'clone', 'p4', 't4', 'running', 't', 't', '{org_b}'), \
           ('intent-c', 'branch-c', 'zfs', 'clone', 'p5', 't5', 'terminated', \
            't', 't', '{org_c}'), \
           ('intent-local', 'branch-local', 'zfs', 'clone', 'p6', 't6', 'running', \
            't', 't', NULL), \
           ('intent-null-on-a', 'branch-a-done', 'zfs', 'clone', 'p7', 't7', 'terminated', \
            't', 't', NULL)"
    ))
    .execute(&admin)
    .await
    .expect("seed the resource ledgers");

    // The saga runs on the real request login, exactly as hosted serving does.
    let request = request_login_pool(&admin, &url, &names).await;
    let mut login_url = url::Url::parse(&url).expect("valid database URL");
    login_url.set_username(&names.request).expect("set request login user");
    login_url
        .set_password(Some(REQUEST_LOGIN_PASSWORD))
        .expect("set request login password");
    let request_store =
        ah_local_db::Database::connect_existing_postgres(login_url.as_str(), &Default::default())
            .await
            .expect("connect the request login as the saga's pool");
    let pool = request_store.pool();
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let orchestrator = ah_platform_api::executor_orchestrator::Orchestrator::default();
    let run = |org: String, job: String| {
        let signer = signer.clone();
        let orchestrator = orchestrator.clone();
        async move {
            org_deletion::run(
                pool,
                &signer,
                &orchestrator,
                &org,
                &job,
                SagaDriver::Request,
            )
            .await
            .expect("the saga runs")
        }
    };
    let enqueue = |org: String| {
        let signer = signer.clone();
        async move {
            org_deletion::enqueue(pool, &signer, &org, "ledger", "ledger-requester")
                .await
                .expect("enqueue the deletion")
                .job_id()
                .to_string()
        }
    };
    let org_status = |org: String| {
        let admin = admin.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM orgs WHERE id = $1::uuid")
                .bind(org)
                .fetch_one(&admin)
                .await
                .expect("read org status")
        }
    };

    // ---- the request login itself cannot clear or reach another org ----
    let mut unsigned = request.begin().await.expect("begin unsigned probe");
    let refused = probe_outcome(
        sqlx::query_scalar::<_, i64>("SELECT cleared FROM org_resource_ledger_clear(true)")
            .fetch_one(&mut *unsigned)
            .await,
    );
    unsigned.rollback().await.expect("rollback unsigned probe");
    let mut signed_a = signed_login_transaction(&request, &admin, &names, &org_a).await;
    let direct_delete = probe_outcome(
        sqlx::query("DELETE FROM resource_branches WHERE id = 'branch-a-done'")
            .execute(&mut *signed_a)
            .await
            .map(|done| done.rows_affected()),
    );
    signed_a.rollback().await.expect("rollback direct delete probe");
    let mut signed_b = signed_login_transaction(&request, &admin, &names, &org_b).await;
    let b_clear: (i64, i64) =
        sqlx::query_as("SELECT blocking, cleared FROM org_resource_ledger_clear(true)")
            .fetch_one(&mut *signed_b)
            .await
            .expect("org B clears its own ledger");
    signed_b.rollback().await.expect("rollback org B probe");
    log.record(format!(
        "unsigned={refused} direct_delete={direct_delete} b_clear={b_clear:?}"
    ));
    assert!(
        refused.contains("signed organization context"),
        "an unsigned call is refused: {refused}"
    );
    assert_eq!(direct_delete, "permission-denied");
    assert_eq!(
        b_clear,
        (1, 0),
        "org B's own live intent blocks it, and it never counts org A's branches"
    );

    // ---- org A: blocked by a live intent, then by a foreign one ----
    let job_a = enqueue(org_a.clone()).await;
    assert_eq!(
        run(org_a.clone(), job_a.clone()).await,
        SagaProgress::Blocked(DeletionState::TerminatingExecutors)
    );
    let status = org_deletion::read_status(pool, &signer, &org_a, &job_a)
        .await
        .expect("read org A's job");
    assert_eq!(status.failures.len(), 1, "{:?}", status.failures);
    assert!(
        status.failures[0].message.contains("resource ledger"),
        "{:?}",
        status.failures
    );
    assert_eq!(
        org_status(org_a.clone()).await,
        "active",
        "billing stays open"
    );

    sqlx::query("UPDATE resource_intents SET state = 'terminated' WHERE id = 'intent-a-live'")
        .execute(&admin)
        .await
        .expect("the org terminates its live intent");
    assert_eq!(
        run(org_a.clone(), job_a.clone()).await,
        SagaProgress::Blocked(DeletionState::TerminatingExecutors),
        "org B's intent on org A's branch still blocks: the cascade must not take it"
    );
    assert_eq!(
        resource_ledger_rows(&admin).await.0.len(),
        6,
        "nothing was cleared while blocked"
    );

    sqlx::query("UPDATE resource_intents SET branch_id = 'branch-b' WHERE id = 'intent-b-on-a'")
        .execute(&admin)
        .await
        .expect("move org B's intent to org B's own branch");
    assert_eq!(
        run(org_a.clone(), job_a.clone()).await,
        SagaProgress::Blocked(DeletionState::TerminatingExecutors),
        "a NULL-owner (local) intent on org A's branch, terminated or not, still blocks"
    );
    assert_eq!(
        resource_ledger_rows(&admin).await.0.len(),
        6,
        "nothing was cleared while the NULL-owner intent blocked"
    );

    sqlx::query(
        "UPDATE resource_intents SET branch_id = 'branch-local' WHERE id = 'intent-null-on-a'",
    )
    .execute(&admin)
    .await
    .expect("move the NULL-owner intent to the local branch");
    assert_eq!(
        run(org_a.clone(), job_a.clone()).await,
        SagaProgress::Completed
    );
    assert_eq!(org_status(org_a.clone()).await, "deleted");
    let (branches, intents) = resource_ledger_rows(&admin).await;
    log.record(format!(
        "after org A: branches={branches:?} intents={intents:?}"
    ));
    assert_eq!(
        branches,
        vec![
            format!("branch-b:{org_b}"),
            format!("branch-c:{org_c}"),
            "branch-local:NULL".to_string(),
        ],
        "exactly org A's branches are cleared"
    );
    assert_eq!(
        intents,
        vec![
            format!("intent-b-on-a:terminated:{org_b}"),
            format!("intent-b:running:{org_b}"),
            format!("intent-c:terminated:{org_c}"),
            "intent-local:running:NULL".to_string(),
            "intent-null-on-a:terminated:NULL".to_string(),
        ],
        "exactly org A's intents went with them"
    );

    // ---- org C: an intent that went live after the executor step blocks the
    //      purge, which stays at `purging` until it is terminated ----
    let job_c = enqueue(org_c.clone()).await;
    sqlx::query("UPDATE org_deletion_jobs SET state = 'purging', cutover_at = NOW() WHERE id = $1")
        .bind(&job_c)
        .execute(&admin)
        .await
        .expect("stage org C's job past the cutover");
    sqlx::query("UPDATE resource_intents SET state = 'running' WHERE id = 'intent-c'")
        .execute(&admin)
        .await
        .expect("an intent of org C goes live");
    assert_eq!(
        run(org_c.clone(), job_c.clone()).await,
        SagaProgress::Blocked(DeletionState::Purging)
    );
    let status = org_deletion::read_status(pool, &signer, &org_c, &job_c)
        .await
        .expect("read org C's job");
    assert_eq!(status.state, "purging");
    assert!(
        status
            .failures
            .iter()
            .any(|failure| failure.step == "purging" && failure.message.contains("resource ledger")),
        "{:?}",
        status.failures
    );
    assert_ne!(org_status(org_c.clone()).await, "deleted");
    sqlx::query("UPDATE resource_intents SET state = 'terminated' WHERE id = 'intent-c'")
        .execute(&admin)
        .await
        .expect("org C's intent is terminated");
    assert_eq!(
        run(org_c.clone(), job_c.clone()).await,
        SagaProgress::Completed
    );
    assert_eq!(org_status(org_c.clone()).await, "deleted");
    let (branches, _) = resource_ledger_rows(&admin).await;
    assert_eq!(
        branches,
        vec![format!("branch-b:{org_b}"), "branch-local:NULL".to_string()]
    );

    request_store.pool().close().await;
    request.close().await;
    admin.close().await;
    fixture.release().await;
}
