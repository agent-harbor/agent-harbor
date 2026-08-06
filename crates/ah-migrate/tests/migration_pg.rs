// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]

use std::borrow::Cow;
use std::fs::File;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_migrate::{
    MigrationConfig, MigrationError, MigrationPhase, PLATFORM_MIGRATION_APPLICATION_NAME,
    PRODUCT_MIGRATION_APPLICATION_NAME, run_migration,
};
use ah_platform_api::schema::PgNames;
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

const PRE_RENAME_MAX_VERSION: i64 = 20260719000003;
const PRE_HOSTED_PARITY_MAX_VERSION: i64 = 20260728000002;
const RENAME_VERSION: i64 = 20260721000001;
const HOSTED_PARITY_VERSION: i64 = 20260805000001;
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
    "start_token_uses",
    "support_tickets",
    "tenant_data_keys",
];
const HOSTED_TEAM_SCOPE_TABLES: &[&str] = &[
    "drafts",
    "events",
    "executor_gateways",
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
static POSTGRES_MIGRATOR: Migrator = sqlx::migrate!("../ah-local-db/migrations/postgres");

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

fn migrator_through(version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            POSTGRES_MIGRATOR
                .iter()
                .filter(|migration| migration.version <= version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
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

#[tokio::test]
async fn migrator_schema_only_preserves_old_manifest_and_prepares_platform_catalog() {
    let mut log =
        TestLog::new("migrator_schema_only_preserves_old_manifest_and_prepares_platform_catalog");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_expand_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename manifest");
    pool.close().await;

    let names = platform_names_in_product_schema(&uniq());
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::SchemaOnlyExpansion,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("schema-only product expansion + platform preparation");
    assert_no_migrator_sessions(&url).await;

    // Retry the exact schema-only orchestration after the platform has added
    // FORCE RLS, policies, grants, and its platform-owned team relations in the
    // product schema. Product structural authentication deliberately excludes
    // those platform-owned properties and must remain stable and idempotent.
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::SchemaOnlyExpansion,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("schema-only retry after platform preparation");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let rename_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect rename metadata");
    assert_eq!(rename_records, 0, "schema-only phase recorded the rename");
    let parity_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(HOSTED_PARITY_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect parity metadata");
    assert_eq!(
        parity_records, 0,
        "schema-only phase exposed parity migration metadata to the old manifest"
    );
    let orgs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = 'orgs'",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect expanded product root");
    assert_eq!(orgs, 1);
    assert_hosted_current_additive_catalog(&inspect).await;
    let platform_tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = $1 AND table_name = 'managed_executors'",
    )
    .bind(&names.schema)
    .fetch_one(&inspect)
    .await
    .expect("inspect platform catalog");
    assert_eq!(platform_tables, 1);
    assert_old_and_current_parity_keys_converge(&inspect).await;

    // The exact old embedded manifest still accepts restart because no unknown
    // rename/later record was inserted.
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&inspect)
        .await
        .expect("pre-rename manifest restarts after expansion");
    inspect.close().await;

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names),
    })
    .await
    .expect("full-current must record an already-prepared parity catalog idempotently");
    assert_no_migrator_sessions(&url).await;
    let transitioned = admin_pool(&url).await;
    let parity_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(HOSTED_PARITY_VERSION)
            .fetch_one(&transitioned)
            .await
            .expect("inspect transitioned parity metadata");
    assert_eq!(
        parity_records, 1,
        "transition did not record parity migration"
    );
    assert_old_and_current_parity_keys_converge(&transitioned).await;
    transitioned.close().await;
    log.record(
        "schema-only expansion preserved old restart, then full-current recorded parity exactly",
    );
    drop_database(&admin_url, &database).await;
}

#[tokio::test]
async fn migrator_full_current_is_explicit_and_records_rename() {
    let mut log = TestLog::new("migrator_full_current_is_explicit_and_records_rename");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_current_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = PgNames::with_suffix(&uniq());

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names),
    })
    .await
    .expect("explicit full-current migration");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let rename_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(RENAME_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect rename metadata");
    assert_eq!(
        rename_records, 1,
        "full-current phase did not record rename"
    );
    let latest: Option<i64> = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&inspect)
        .await
        .expect("inspect current metadata");
    assert!(
        latest.is_some_and(|version| version > RENAME_VERSION),
        "later current migrations were not applied"
    );
    let parity_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(HOSTED_PARITY_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect full-current parity metadata");
    assert_eq!(
        parity_records, 1,
        "full-current did not record parity migration"
    );
    assert_old_and_current_parity_keys_converge(&inspect).await;
    inspect.close().await;
    log.record("full-current recorded rename and later manifest");
    drop_database(&admin_url, &database).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn migrator_full_current_accepts_authentic_current_pre_parity_catalog() {
    let mut log =
        TestLog::new("migrator_full_current_accepts_authentic_current_pre_parity_catalog");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_pre_parity_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    migrator_through(PRE_HOSTED_PARITY_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact current manifest immediately before hosted parity");
    pool.close().await;

    let names = platform_names_in_product_schema(&uniq());
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names),
    })
    .await
    .expect("authentic current pre-parity catalog must advance to full current");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let parity_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = $1")
            .bind(HOSTED_PARITY_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect hosted parity metadata");
    assert_eq!(
        parity_records, 1,
        "hosted parity migration was not recorded"
    );
    assert_hosted_current_additive_catalog(&inspect).await;
    assert_current_hosted_store_shapes(&url).await;
    inspect.close().await;
    log.record("authentic current pre-parity catalog advanced to full current exactly");
    drop_database(&admin_url, &database).await;
}

#[tokio::test]
async fn migrator_failure_closes_privileged_pool_and_does_not_prepare_platform() {
    let mut log =
        TestLog::new("migrator_failure_closes_privileged_pool_and_does_not_prepare_platform");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_failure_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename manifest");
    sqlx::raw_sql("ALTER TABLE tenants ADD COLUMN hostile_root_shape TEXT")
        .execute(&pool)
        .await
        .expect("corrupt authenticated legacy catalog");
    pool.close().await;

    let names = PgNames::with_suffix(&uniq());
    let error = run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::SchemaOnlyExpansion,
        platform_names: Some(names.clone()),
    })
    .await
    .expect_err("hostile product catalog must fail closed");
    assert_eq!(
        error,
        MigrationError::ProductMigration {
            phase: "schema-only-expansion"
        }
    );
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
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
    log.record("hostile product catalog failed closed and left no privileged session");
    drop_database(&admin_url, &database).await;
}

#[tokio::test]
async fn current_additive_fingerprint_authenticates_intended_binding_and_jti_shapes() {
    let mut log =
        TestLog::new("current_additive_fingerprint_authenticates_intended_binding_and_jti_shapes");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_fingerprint_delta_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename manifest");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect("apply authenticated current additive catalog");

    let columns: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text, is_nullable::text \
         FROM information_schema.columns \
         WHERE table_schema = 'public' AND ( \
           (table_name = 'chat_user_bindings' AND column_name = 'delivery_failed_at') OR \
           (table_name = 'start_token_uses' AND column_name IN ('tenant_id', 'org_id')) \
         ) ORDER BY table_name, column_name",
    )
    .fetch_all(&pool)
    .await
    .expect("inspect binding/JTI columns");
    assert_eq!(
        columns,
        vec![
            (
                "chat_user_bindings".to_string(),
                "delivery_failed_at".to_string(),
                "YES".to_string(),
            ),
            (
                "start_token_uses".to_string(),
                "org_id".to_string(),
                "YES".to_string(),
            ),
            (
                "start_token_uses".to_string(),
                "tenant_id".to_string(),
                "YES".to_string(),
            ),
        ]
    );
    let equality_constraint: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid, false) FROM pg_constraint \
         WHERE conrelid = 'start_token_uses'::regclass \
           AND conname = 'ah_hosted_parity_start_token_uses_keys_equal'",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect JTI equality constraint");
    assert!(equality_constraint.contains("tenant_id"));
    assert!(equality_constraint.contains("org_id"));
    sqlx::raw_sql(
        "INSERT INTO start_token_uses (jti, consumed_at) VALUES ('shape-null', 'now'); \
         INSERT INTO start_token_uses (jti, consumed_at, tenant_id, org_id) \
           VALUES ('shape-equal', 'now', 'org-a', 'org-a')",
    )
    .execute(&pool)
    .await
    .expect("JTI equality constraint must accept jointly-null and equal keys");
    sqlx::raw_sql(
        "INSERT INTO start_token_uses (jti, consumed_at, tenant_id, org_id) \
         VALUES ('shape-mismatch', 'now', 'org-a', 'org-b')",
    )
    .execute(&pool)
    .await
    .expect_err("JTI equality constraint must reject mismatched keys");
    sqlx::raw_sql("DELETE FROM start_token_uses WHERE jti LIKE 'shape-%'")
        .execute(&pool)
        .await
        .expect("remove JTI shape probes");
    let dual_key_triggers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_trigger \
         WHERE tgrelid = 'start_token_uses'::regclass AND NOT tgisinternal",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect absent JTI dual-key trigger");
    assert_eq!(dual_key_triggers, 0);

    sqlx::raw_sql("ALTER TABLE start_token_uses ALTER COLUMN tenant_id SET NOT NULL")
        .execute(&pool)
        .await
        .expect("mutate JTI nullability");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect_err("JTI nullability mutation must fail authentication");
    sqlx::raw_sql("ALTER TABLE start_token_uses ALTER COLUMN tenant_id DROP NOT NULL")
        .execute(&pool)
        .await
        .expect("restore JTI nullability");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect("restored JTI nullability must recover the authenticated catalog");

    sqlx::raw_sql(
        "ALTER TABLE start_token_uses \
         DROP CONSTRAINT ah_hosted_parity_start_token_uses_keys_equal",
    )
    .execute(&pool)
    .await
    .expect("mutate JTI equality constraint");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect_err("missing JTI equality constraint must fail authentication");
    sqlx::raw_sql(
        "ALTER TABLE start_token_uses \
         ADD CONSTRAINT ah_hosted_parity_start_token_uses_keys_equal \
         CHECK (tenant_id IS NOT DISTINCT FROM org_id)",
    )
    .execute(&pool)
    .await
    .expect("restore JTI equality constraint");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect("restored JTI equality constraint must recover the authenticated catalog");

    sqlx::raw_sql(
        "CREATE TRIGGER ah_hosted_parity_dual_start_token_uses \
         BEFORE INSERT OR UPDATE OF tenant_id, org_id ON start_token_uses \
         FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn()",
    )
    .execute(&pool)
    .await
    .expect("mutate JTI trigger shape");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect_err("unexpected JTI dual-key trigger must fail authentication");
    sqlx::raw_sql("DROP TRIGGER ah_hosted_parity_dual_start_token_uses ON start_token_uses")
        .execute(&pool)
        .await
        .expect("restore absent JTI trigger");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect("removing the hostile JTI trigger must recover the authenticated catalog");

    sqlx::raw_sql("ALTER TABLE chat_user_bindings DROP COLUMN delivery_failed_at")
        .execute(&pool)
        .await
        .expect("mutate binding delivery marker");
    ah_local_db::expand_postgres_org_schema(&pool)
        .await
        .expect_err("missing binding delivery marker must fail authentication");

    pool.close().await;
    log.record("intended binding/JTI shapes present and each hostile mutation refused");
    drop_database(&admin_url, &database).await;
}

#[tokio::test]
async fn migrator_hostile_partial_additive_shape_rolls_back_org_expansion_and_platform_preparation()
{
    let mut log = TestLog::new(
        "migrator_hostile_partial_additive_shape_rolls_back_org_expansion_and_platform_preparation",
    );
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_additive_partial_hostile_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename manifest");
    sqlx::raw_sql("CREATE TABLE channels (id INTEGER PRIMARY KEY, hostile TEXT)")
        .execute(&pool)
        .await
        .expect("seed hostile partial additive catalog");
    pool.close().await;

    let names = PgNames::with_suffix(&uniq());
    let error = run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::SchemaOnlyExpansion,
        platform_names: Some(names.clone()),
    })
    .await
    .expect_err("hostile partial additive catalog must fail closed");
    assert_eq!(
        error,
        MigrationError::ProductMigration {
            phase: "schema-only-expansion"
        }
    );
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let orgs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = 'orgs'",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect rolled-back org root");
    assert_eq!(orgs, 0, "additive refusal committed the org expansion");
    let parity_relations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = ANY($1)",
    )
    .bind(vec![
        "channel_secrets",
        "channels",
        "scheduled_task_run_extras",
        "scheduled_task_runs",
        "scheduled_tasks",
        "scheduled_tasks_wakeup_signals",
        "tenant_data_keys",
    ])
    .fetch_one(&inspect)
    .await
    .expect("inspect parity relations after refusal");
    assert_eq!(
        parity_relations, 1,
        "additive refusal partially created relations"
    );
    let hostile_columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'channels' \
         ORDER BY ordinal_position",
    )
    .fetch_all(&inspect)
    .await
    .expect("inspect unchanged hostile relation");
    assert_eq!(hostile_columns, vec!["id", "hostile"]);
    let platform_tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = $1",
    )
    .bind(&names.schema)
    .fetch_one(&inspect)
    .await
    .expect("inspect absent platform catalog");
    assert_eq!(
        platform_tables, 0,
        "platform prepared after additive refusal"
    );
    inspect.close().await;
    log.record("hostile partial additive shape refused atomically before platform preparation");
    drop_database(&admin_url, &database).await;
}

#[tokio::test]
async fn migrator_hostile_complete_additive_shape_blocks_full_current_without_partial_metadata() {
    let mut log = TestLog::new(
        "migrator_hostile_complete_additive_shape_blocks_full_current_without_partial_metadata",
    );
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_additive_complete_hostile_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename manifest");
    pool.close().await;

    let names = platform_names_in_product_schema(&uniq());
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::SchemaOnlyExpansion,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare authentic complete additive catalog");
    assert_no_migrator_sessions(&url).await;

    let hostile = admin_pool(&url).await;
    assert_hosted_current_additive_catalog(&hostile).await;
    sqlx::raw_sql("ALTER TABLE api_keys ALTER COLUMN key_prefix DROP NOT NULL")
        .execute(&hostile)
        .await
        .expect("corrupt a structurally authenticated additive column");
    hostile.close().await;

    let error = run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names),
    })
    .await
    .expect_err("hostile complete additive catalog must block full-current");
    assert_eq!(
        error,
        MigrationError::ProductMigration {
            phase: "full-current"
        }
    );
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let later_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version > $1")
            .bind(PRE_RENAME_MAX_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect migration metadata after hostile full-current refusal");
    assert_eq!(
        later_records, 0,
        "hostile full-current refusal recorded rename or later migrations"
    );
    let key_prefix_not_null: bool = sqlx::query_scalar(
        "SELECT is_nullable = 'NO' FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'api_keys' \
           AND column_name = 'key_prefix'",
    )
    .fetch_one(&inspect)
    .await
    .expect("inspect hostile additive column after refusal");
    assert!(
        !key_prefix_not_null,
        "full-current refusal silently repaired the unknown hostile shape"
    );
    inspect.close().await;
    log.record("hostile complete additive shape blocked full-current before metadata changes");
    drop_database(&admin_url, &database).await;
}
