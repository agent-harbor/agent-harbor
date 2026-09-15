// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]
// The legacy signed-context cutover is unix-only (its ledger authorizes on
// O_NOFOLLOW plus the file's mode/uid/gid and fails closed elsewhere), so the
// fixtures, constants and imports that serve only those two tests are dead on
// other platforms. Said once rather than annotated per item; the other seven
// PostgreSQL migration tests in this file still run everywhere.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]
use std::borrow::Cow;
use std::fs::File;
use std::io::Write as _;
// Only the rollout-document helper needs POSIX modes; the rollout ledger it
// feeds is unix-only (it authorizes on O_NOFOLLOW + mode/uid/gid and fails
// closed elsewhere), so both it and its two tests are gated to match.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_migrate::{
    LEGACY_CONTEXT_MIGRATION_APPLICATION_NAME, MIGRATION_DATABASE_URL_ENV, MigrationConfig,
    MigrationError, MigrationPhase, ORG_CONTEXT_HMAC_KEY_ENV, PLATFORM_MIGRATION_APPLICATION_NAME,
    PRODUCT_MIGRATION_APPLICATION_NAME, PRODUCT_POLICY_APPLICATION_NAME,
    ROLLOUT_AUTHORIZATION_FILE_ENV, ROLLOUT_EVIDENCE_FILE_ENV, run_migration,
};
use ah_platform_api::schema::PgNames;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

const PRE_RENAME_MAX_VERSION: i64 = 20260719000003;
const PRE_HOSTED_PARITY_MAX_VERSION: i64 = 20260728000002;
const RENAME_VERSION: i64 = 20260721000001;
const HOSTED_PARITY_VERSION: i64 = 20260805000001;
const LEGACY_BRIDGE_PRODUCT_REF: &str = "61d73a7ae69438890930731ffc0bfa55bd196d15";
const LEGACY_BRIDGE_PLATFORM_REF: &str = "3536c2efdbb97a6530ec2e6a2b127303c17a6bd3";
const LEGACY_BRIDGE_POSTGRES_SQL: &str = include_str!("fixtures/platform-3536/postgres.sql");
const LEGACY_BRIDGE_RLS_SQL: &str = include_str!("fixtures/platform-3536/rls.sql");
const LEGACY_BRIDGE_POSTGRES_SHA256: &str =
    "cc386d47330c9679551dcf642b8fbdb3ce56eec993ccffff407d377c26f27a06";
const LEGACY_BRIDGE_RLS_SHA256: &str =
    "9b59f8e5d6e4755efdf9ae40caa559438c007e6a8aaf747c9a59ced1b60ccd72";
const TEST_ORG_CONTEXT_KEY_HEX: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_ORG_CONTEXT_KEY_HEX: &str =
    "123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0";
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
    sqlx::raw_sql(&format!("DROP ROLE IF EXISTS {delivery_worker}"))
        .execute(&admin)
        .await
        .expect("drop product delivery worker role");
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
        PRODUCT_POLICY_APPLICATION_NAME,
        LEGACY_CONTEXT_MIGRATION_APPLICATION_NAME,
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

fn render_legacy_bridge_rls(names: &PgNames) -> String {
    LEGACY_BRIDGE_RLS_SQL
        .replace("@SCHEMA@", &names.schema)
        .replace("@SEC_SCHEMA@", &names.sec_schema)
        .replace("@OWNER@", &names.owner)
        .replace("@REQUEST@", &names.request)
        .replace("@WORKER@", &names.worker)
        .replace("@MAINT@", &names.maintenance)
}

async fn install_exact_unsigned_context_fixture(pool: &PgPool, names: &PgNames) {
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(LEGACY_BRIDGE_POSTGRES_SQL.as_bytes())
        ),
        LEGACY_BRIDGE_POSTGRES_SHA256,
        "tracked postgres.sql drifted from the byte-sealed platform source"
    );
    assert_eq!(
        format!("{:x}", Sha256::digest(LEGACY_BRIDGE_RLS_SQL.as_bytes())),
        LEGACY_BRIDGE_RLS_SHA256,
        "tracked rls.sql drifted from the byte-sealed platform source"
    );
    assert_eq!(
        LEGACY_BRIDGE_PLATFORM_REF, "3536c2efdbb97a6530ec2e6a2b127303c17a6bd3",
        "the platform source revision is part of the exact bridge contract"
    );

    sqlx::raw_sql(LEGACY_BRIDGE_POSTGRES_SQL)
        .execute(pool)
        .await
        .expect("apply byte-sealed platform postgres.sql");
    sqlx::raw_sql(&render_legacy_bridge_rls(names))
        .execute(pool)
        .await
        .expect("apply byte-sealed platform rls.sql");
}

async fn assert_unsigned_context_unmutated(pool: &PgPool, names: &PgNames) {
    let verifier_exists: bool = sqlx::query_scalar(
        "SELECT to_regclass(format('%I.%I', $1, 'org_context_verifier_key')) IS NOT NULL",
    )
    .bind(&names.sec_schema)
    .fetch_one(pool)
    .await
    .expect("inspect absent verifier relation");
    assert!(
        !verifier_exists,
        "a refused cutover created the verifier relation"
    );
    let signed_helpers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = $1 \
           AND p.proname IN ('constant_time_equal_32', 'context_mac', \
                             'context_is_valid', 'set_org_context')",
    )
    .bind(&names.sec_schema)
    .fetch_one(pool)
    .await
    .expect("inspect absent signed helpers");
    assert_eq!(
        signed_helpers, 0,
        "a refused cutover created signed helpers"
    );
    let crypto_schema_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname = $1)")
            .bind(&names.crypto_schema)
            .fetch_one(pool)
            .await
            .expect("inspect absent bridge crypto schema");
    assert!(
        !crypto_schema_exists,
        "a refused cutover created the bridge crypto schema"
    );
}

fn observed_bridge_processes() -> Vec<Value> {
    [
        (
            "agent-harbor-prod-001",
            "access-point",
            "access-point-001@61d73",
            '1',
            &["artifact-identity", "connect-existing", "health"][..],
        ),
        (
            "agent-harbor-prod-002",
            "access-point",
            "access-point-002@61d73",
            '2',
            &["artifact-identity", "connect-existing", "health"][..],
        ),
        (
            "agent-harbor-prod-gateway-001",
            "executor-gateway",
            "executor-gateway-001@61d73",
            '3',
            &[
                "artifact-identity",
                "connect-existing",
                "health",
                "quic-authorized",
                "quic-cross-org-denied",
            ][..],
        ),
        (
            "agent-harbor-prod-gateway-002",
            "executor-gateway",
            "executor-gateway-002@61d73",
            '4',
            &[
                "artifact-identity",
                "connect-existing",
                "health",
                "quic-authorized",
                "quic-cross-org-denied",
            ][..],
        ),
    ]
    .into_iter()
    .map(|(node, role, process_identity, digest, probes)| {
        serde_json::json!({
            "artifact_sha256": digest.to_string().repeat(64),
            "node": node,
            "platform_ref": LEGACY_BRIDGE_PLATFORM_REF,
            "probes": probes.iter().map(|probe| ((*probe).to_string(), true)).collect::<std::collections::BTreeMap<_, _>>(),
            "process_identity": process_identity,
            "product_ref": LEGACY_BRIDGE_PRODUCT_REF,
            "role": role
        })
    })
    .collect()
}

#[cfg(unix)]
fn write_valid_rollout_documents(directory: &tempfile::TempDir) -> (PathBuf, PathBuf) {
    let observed = observed_bridge_processes();
    let authorized: Vec<Value> = observed
        .iter()
        .map(|process| {
            serde_json::json!({
                "artifact_sha256": process["artifact_sha256"],
                "node": process["node"],
                "process_identity": process["process_identity"],
                "required_probes": process["probes"].as_object().unwrap().keys().collect::<Vec<_>>(),
                "role": process["role"]
            })
        })
        .collect();
    let payload = serde_json::json!({
        "bridge_platform_ref": LEGACY_BRIDGE_PLATFORM_REF,
        "bridge_product_ref": LEGACY_BRIDGE_PRODUCT_REF,
        "observed_at_unix_seconds": 100,
        "processes": observed,
        "unsigned_legacy_process_count": 0
    });
    // All schema strings are ASCII and all numbers are integers. serde_json's
    // default sorted map representation is therefore byte-identical to the
    // RFC 8785 serialization enforced by the production reader.
    let payload_bytes = serde_json::to_vec(&payload).expect("serialize canonical payload");
    let evidence_sha256 = format!("{:x}", Sha256::digest(payload_bytes));
    let authorization = serde_json::json!({
        "authorization": {
            "bridge_platform_ref": LEGACY_BRIDGE_PLATFORM_REF,
            "bridge_product_ref": LEGACY_BRIDGE_PRODUCT_REF,
            "evidence_sha256": evidence_sha256,
            "observed_at_unix_seconds_max": 200,
            "observed_at_unix_seconds_min": 50,
            "processes": authorized
        },
        "schema": "agent-harbor.legacy-bridge-authorization.v1"
    });
    let evidence = serde_json::json!({
        "evidence_sha256": evidence_sha256,
        "payload": payload,
        "schema": "agent-harbor.legacy-bridge-evidence.v1"
    });
    let authorization_path = directory.path().join("authorization.json");
    let evidence_path = directory.path().join("evidence.json");
    std::fs::write(
        &authorization_path,
        serde_json::to_vec(&authorization).expect("serialize canonical authorization"),
    )
    .expect("write rollout authorization");
    std::fs::write(
        &evidence_path,
        serde_json::to_vec(&evidence).expect("serialize canonical evidence"),
    )
    .expect("write rollout evidence");
    std::fs::set_permissions(&authorization_path, std::fs::Permissions::from_mode(0o400))
        .expect("protect rollout authorization");
    std::fs::set_permissions(&evidence_path, std::fs::Permissions::from_mode(0o400))
        .expect("protect rollout evidence");
    (authorization_path, evidence_path)
}

fn legacy_context_config(
    url: &str,
    names: &PgNames,
    authorization: &Path,
    evidence: &Path,
    key_hex: &str,
) -> MigrationConfig {
    let mut config =
        MigrationConfig::from_lookup(MigrationPhase::LegacySignedContext, |name| match name {
            MIGRATION_DATABASE_URL_ENV => Some(url.to_string()),
            ORG_CONTEXT_HMAC_KEY_ENV => Some(key_hex.to_string()),
            ROLLOUT_AUTHORIZATION_FILE_ENV => Some(authorization.to_string_lossy().into_owned()),
            ROLLOUT_EVIDENCE_FILE_ENV => Some(evidence.to_string_lossy().into_owned()),
            _ => None,
        })
        .expect("construct independently ledger-gated legacy-context config");
    config.platform_names = Some(names.clone());
    config
}

async fn assert_legacy_cutover_refused_without_mutation(
    url: &str,
    names: &PgNames,
    authorization: &Path,
    evidence: &Path,
) {
    let error = run_migration(legacy_context_config(
        url,
        names,
        authorization,
        evidence,
        TEST_ORG_CONTEXT_KEY_HEX,
    ))
    .await
    .expect_err("hostile shared catalog must refuse the legacy cutover");
    assert_eq!(error, MigrationError::LegacyContextMigration);
    assert_no_migrator_sessions(url).await;
    let inspect = admin_pool(url).await;
    assert_unsigned_context_unmutated(&inspect, names).await;
    let later_product_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version > $1")
            .bind(PRE_RENAME_MAX_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect metadata after refused cutover");
    assert_eq!(
        later_product_records, 0,
        "refused cutover advanced product migration metadata"
    );
    inspect.close().await;
}

fn hostile_catalog_sql(case: &str, names: &PgNames) -> String {
    match case {
        "additional-relation" => {
            "CREATE TABLE bridge_attacker_extra (id BIGINT PRIMARY KEY)".to_string()
        }
        "missing-index" => "DROP INDEX idx_users_email".to_string(),
        "column" => "ALTER TABLE users ALTER COLUMN email DROP NOT NULL".to_string(),
        // The old sequential substring normalizer mapped both the released
        // `x25519_public` name and this literal-token name to
        // `x25519_@DATA_SCHEMA@`. The injective normalizer must distinguish the
        // reserved NUL sentinel from catalog-controlled text and refuse this
        // catalog before any signed helper or migration metadata is installed.
        "normalization-token-collision" => {
            "ALTER TABLE vault_devices RENAME COLUMN x25519_public TO \"x25519_@DATA_SCHEMA@\""
                .to_string()
        }
        "constraint" => {
            "ALTER TABLE users ADD CONSTRAINT bridge_attacker_constraint CHECK (email <> '')"
                .to_string()
        }
        "trigger" => {
            "ALTER TABLE admin_audit_log DISABLE TRIGGER trg_admin_audit_log_immutable".to_string()
        }
        "rule" => {
            "CREATE RULE bridge_attacker_rule AS ON UPDATE TO users DO ALSO NOTHING".to_string()
        }
        "inheritance" => "CREATE TABLE bridge_attacker_parent (id BIGINT); \
             CREATE TABLE bridge_attacker_child (id BIGINT) INHERITS (bridge_attacker_parent)"
            .to_string(),
        "policy" => format!(
            "ALTER POLICY ah_tenant_isolation ON org_members TO {} \
             USING (true) WITH CHECK (true)",
            names.request
        ),
        "function" => format!(
            "CREATE OR REPLACE FUNCTION {}.current_org_id() RETURNS TEXT \
             LANGUAGE sql VOLATILE SET search_path = pg_catalog \
             AS $$ SELECT 'attacker'::text $$; \
             REVOKE EXECUTE ON FUNCTION {}.current_org_id() FROM {}",
            names.sec_schema, names.sec_schema, names.request
        ),
        "schema-relation-acl" => format!(
            "GRANT CREATE ON SCHEMA {} TO {}; GRANT INSERT ON users TO {}",
            names.sec_schema, names.request, names.maintenance
        ),
        "owner-provenance" => format!("ALTER TABLE users OWNER TO {}", names.maintenance),
        "sequence" => format!(
            "DO $$ DECLARE target_sequence TEXT; BEGIN \
               SELECT format('%I.%I', schemaname, sequencename) INTO target_sequence \
               FROM pg_sequences WHERE schemaname = '{}' ORDER BY sequencename LIMIT 1; \
               IF target_sequence IS NULL THEN RAISE EXCEPTION 'released sequence missing'; END IF; \
               EXECUTE format('ALTER SEQUENCE %s INCREMENT BY 2', target_sequence); \
             END $$",
            names.schema
        ),
        "type-domain-enum" => format!(
            "CREATE TYPE {}.bridge_attacker_enum AS ENUM ('hostile'); \
             CREATE DOMAIN {}.bridge_attacker_domain AS TEXT CHECK (VALUE <> '')",
            names.sec_schema, names.sec_schema
        ),
        "default-acl" => format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA {} \
             REVOKE DELETE ON TABLES FROM {}",
            names.schema, names.request
        ),
        "extension" => format!("CREATE EXTENSION hstore WITH SCHEMA {}", names.sec_schema),
        "event-trigger" => "CREATE SCHEMA bridge_event_aux; \
             CREATE FUNCTION bridge_event_aux.guard() RETURNS event_trigger \
             LANGUAGE plpgsql AS $$ BEGIN NULL; END $$; \
             CREATE EVENT TRIGGER bridge_attacker_event ON ddl_command_start \
             WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION bridge_event_aux.guard()"
            .to_string(),
        _ => panic!("unknown hostile catalog case: {case}"),
    }
}

async fn assert_hostile_catalog_case(
    admin_url: &str,
    case: &str,
    authorization: &Path,
    evidence: &Path,
) {
    let database = format!("ahmigrate_legacy_hostile_{}", uniq());
    let url = create_database(admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename product manifest for hostile probe");
    install_exact_unsigned_context_fixture(&pool, &names).await;
    sqlx::raw_sql(&hostile_catalog_sql(case, &names))
        .execute(&pool)
        .await
        .unwrap_or_else(|error| panic!("inject hostile catalog case {case}: {error}"));
    pool.close().await;

    assert_legacy_cutover_refused_without_mutation(&url, &names, authorization, evidence).await;
    drop_database(admin_url, &database).await;
    drop_bridge_roles(admin_url, &names).await;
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

#[cfg(unix)]
#[tokio::test]
async fn legacy_signed_context_exact_cutover_is_atomic_fail_closed_and_idempotent() {
    let mut log =
        TestLog::new("legacy_signed_context_exact_cutover_is_atomic_fail_closed_and_idempotent");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_legacy_context_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename product manifest");
    let names = platform_names_in_product_schema(&uniq());
    install_exact_unsigned_context_fixture(&pool, &names).await;

    // Exercise the exact product admission API directly as well as through the
    // one-shot. Its error includes the actual digest during deliberate fixture
    // regeneration; the public ah-migrate error remains sanitized.
    let mut admission = pool.begin().await.expect("begin exact admission probe");
    ah_local_db::authenticate_legacy_postgres_shared_catalog_in_transaction(
        &mut admission,
        &ah_local_db::LegacySharedCatalogNames {
            data_schema: &names.schema,
            security_schema: &names.sec_schema,
            schema_owner: &names.owner,
            request: &names.request,
            worker: &names.worker,
            maintenance: &names.maintenance,
        },
    )
    .await
    .expect("byte-sealed product/platform fixture must match the unsigned catalog seal");
    admission.rollback().await.expect("rollback admission-only probe");
    assert_unsigned_context_unmutated(&pool, &names).await;
    pool.close().await;

    let rollout_directory = tempfile::tempdir().expect("rollout document directory");
    let (authorization, evidence) = write_valid_rollout_documents(&rollout_directory);

    run_migration(legacy_context_config(
        &url,
        &names,
        &authorization,
        &evidence,
        TEST_ORG_CONTEXT_KEY_HEX,
    ))
    .await
    .expect("atomically cut over the exact unsigned shared catalog");
    assert_no_migrator_sessions(&url).await;

    let inspect = admin_pool(&url).await;
    let later_product_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version > $1")
            .bind(PRE_RENAME_MAX_VERSION)
            .fetch_one(&inspect)
            .await
            .expect("inspect unchanged product migration metadata");
    assert_eq!(
        later_product_records, 0,
        "policy-only cutover advanced product migration metadata"
    );

    let org_id = uuid::Uuid::new_v4().to_string();
    let user_id = format!("bridge-user-{}", uniq());
    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1::uuid, $2, $3)")
        .bind(&org_id)
        .bind(format!("Bridge org {org_id}"))
        .bind(format!("bridge-org-{}", uniq()))
        .execute(&inspect)
        .await
        .expect("seed exact legacy tenant");
    sqlx::query("INSERT INTO users (id, email, name) VALUES ($1, $2, $3)")
        .bind(&user_id)
        .bind(format!("{user_id}@example.invalid"))
        .bind("Bridge user")
        .execute(&inspect)
        .await
        .expect("seed exact legacy user");
    sqlx::query("INSERT INTO org_members (id, org_id, user_id) VALUES ($1, $2::uuid, $3)")
        .bind(format!("bridge-member-{}", uniq()))
        .bind(&org_id)
        .bind(&user_id)
        .execute(&inspect)
        .await
        .expect("seed exact legacy membership");

    let mut raw = inspect.begin().await.expect("begin raw-GUC probe");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.request))
        .execute(&mut *raw)
        .await
        .expect("assume request role");
    sqlx::query("SELECT set_config('ah.org_id', $1, true)")
        .bind(&org_id)
        .execute(&mut *raw)
        .await
        .expect("set attacker-controlled raw org GUC");
    let raw_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM org_members")
        .fetch_one(&mut *raw)
        .await
        .expect("query under raw org GUC");
    assert_eq!(raw_rows, 0, "raw org GUC bypassed signed RLS");
    raw.rollback().await.expect("rollback raw-GUC probe");

    let mut signed = inspect.begin().await.expect("begin signed-context probe");
    let mac: Vec<u8> = sqlx::query_scalar(&format!("SELECT {}.context_mac($1)", names.sec_schema))
        .bind(&org_id)
        .fetch_one(&mut *signed)
        .await
        .expect("derive proof as migration principal");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.request))
        .execute(&mut *signed)
        .await
        .expect("assume request role for signed probe");
    sqlx::query(&format!(
        "SELECT {}.set_org_context($1, $2)",
        names.sec_schema
    ))
    .bind(&org_id)
    .bind(mac)
    .execute(&mut *signed)
    .await
    .expect("install HMAC-verified org context");
    let settings: (String, String) =
        sqlx::query_as("SELECT current_setting('ah.tenant_id'), current_setting('ah.org_id')")
            .fetch_one(&mut *signed)
            .await
            .expect("inspect dual compatibility GUCs");
    assert_eq!(settings, (org_id.clone(), org_id.clone()));
    let signed_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM org_members")
        .fetch_one(&mut *signed)
        .await
        .expect("query under signed org context");
    assert_eq!(signed_rows, 1);
    signed.rollback().await.expect("rollback signed-context probe");
    inspect.close().await;

    let signed_catalog = admin_pool(&url).await;
    let mut signed_admission =
        signed_catalog.begin().await.expect("begin signed terminal admission probe");
    ah_local_db::authenticate_legacy_postgres_shared_catalog_in_transaction(
        &mut signed_admission,
        &ah_local_db::LegacySharedCatalogNames {
            data_schema: &names.schema,
            security_schema: &names.sec_schema,
            schema_owner: &names.owner,
            request: &names.request,
            worker: &names.worker,
            maintenance: &names.maintenance,
        },
    )
    .await
    .expect("exact signed terminal catalog must match its independently sealed digest");
    signed_admission
        .rollback()
        .await
        .expect("rollback signed terminal admission probe");
    signed_catalog.close().await;

    run_migration(legacy_context_config(
        &url,
        &names,
        &authorization,
        &evidence,
        TEST_ORG_CONTEXT_KEY_HEX,
    ))
    .await
    .expect("exact same-key retry must be idempotent");
    assert_no_migrator_sessions(&url).await;
    let wrong_key = run_migration(legacy_context_config(
        &url,
        &names,
        &authorization,
        &evidence,
        OTHER_ORG_CONTEXT_KEY_HEX,
    ))
    .await
    .expect_err("signed terminal catalog must reject a different key");
    assert_eq!(wrong_key, MigrationError::LegacyContextMigration);
    assert_no_migrator_sessions(&url).await;

    let drift = admin_pool(&url).await;
    sqlx::raw_sql(&format!(
        "ALTER TABLE {}.org_context_verifier_key ADD COLUMN attacker_marker TEXT",
        names.sec_schema
    ))
    .execute(&drift)
    .await
    .expect("drift signed verifier catalog");
    drift.close().await;
    let signed_drift = run_migration(legacy_context_config(
        &url,
        &names,
        &authorization,
        &evidence,
        TEST_ORG_CONTEXT_KEY_HEX,
    ))
    .await
    .expect_err("drifted signed terminal catalog must fail closed");
    assert_eq!(signed_drift, MigrationError::LegacyContextMigration);
    assert_no_migrator_sessions(&url).await;

    log.record(
        "exact bridge refused hostile catalogs, committed one atomic cutover, denied raw GUCs, and accepted only same-key retry",
    );
    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_signed_context_complete_catalog_seal_rejects_hostile_object_classes() {
    let mut log =
        TestLog::new("legacy_signed_context_complete_catalog_seal_rejects_hostile_object_classes");
    let admin_url = required_postgres_url(&log);
    let rollout_directory = tempfile::tempdir().expect("hostile rollout document directory");
    let (authorization, evidence) = write_valid_rollout_documents(&rollout_directory);

    let cases = [
        "additional-relation",
        "missing-index",
        "column",
        "normalization-token-collision",
        "constraint",
        "trigger",
        "rule",
        "inheritance",
        "policy",
        "function",
        "schema-relation-acl",
        "owner-provenance",
        "sequence",
        "type-domain-enum",
        "default-acl",
        "extension",
        "event-trigger",
    ];
    for case in cases {
        assert_hostile_catalog_case(&admin_url, case, &authorization, &evidence).await;
        log.record(format!(
            "case={case}: refused before platform and SQLx mutation; privileged session closed"
        ));
    }
}

#[tokio::test]
async fn legacy_signed_context_outer_transaction_rolls_back_mid_cutover_failure() {
    let mut log =
        TestLog::new("legacy_signed_context_outer_transaction_rolls_back_mid_cutover_failure");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_legacy_rollback_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let names = platform_names_in_product_schema(&uniq());
    let pool = admin_pool(&url).await;
    migrator_through(PRE_RENAME_MAX_VERSION)
        .run(&pool)
        .await
        .expect("apply exact pre-rename product manifest");
    install_exact_unsigned_context_fixture(&pool, &names).await;

    let mut transaction = pool.begin().await.expect("begin composite cutover");
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(transaction.as_mut())
        .await
        .expect("set production cutover isolation");
    ah_local_db::authenticate_legacy_postgres_shared_catalog_in_transaction(
        &mut transaction,
        &ah_local_db::LegacySharedCatalogNames {
            data_schema: &names.schema,
            security_schema: &names.sec_schema,
            schema_owner: &names.owner,
            request: &names.request,
            worker: &names.worker,
            maintenance: &names.maintenance,
        },
    )
    .await
    .expect("authenticate exact product catalog before failure injection");
    sqlx::raw_sql(
        "CREATE SCHEMA bridge_failure_aux; \
         CREATE FUNCTION bridge_failure_aux.reject_table() RETURNS event_trigger \
         LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected cutover failure'; END $$; \
         CREATE EVENT TRIGGER bridge_failure_event ON ddl_command_start \
         WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION bridge_failure_aux.reject_table()",
    )
    .execute(transaction.as_mut())
    .await
    .expect("install transaction-local cutover failure injection");
    ah_platform_api::schema::upgrade_legacy_signed_org_context_in_transaction(
        &mut transaction,
        &names,
        &[0x42; 32],
    )
    .await
    .expect_err("injected platform DDL failure must escape the transaction slice");
    transaction
        .rollback()
        .await
        .expect("caller must immediately roll back the composite transaction");

    assert_unsigned_context_unmutated(&pool, &names).await;
    let injected_objects: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM pg_event_trigger WHERE evtname = 'bridge_failure_event') \
              + (SELECT COUNT(*) FROM pg_namespace WHERE nspname = 'bridge_failure_aux')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect rolled-back failure injection");
    assert_eq!(injected_objects, 0, "outer rollback retained injected DDL");
    let later_product_records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version > $1")
            .bind(PRE_RENAME_MAX_VERSION)
            .fetch_one(&pool)
            .await
            .expect("inspect metadata after platform failure");
    assert_eq!(later_product_records, 0);
    let mut retry = pool.begin().await.expect("begin unsigned admission retry");
    ah_local_db::authenticate_legacy_postgres_shared_catalog_in_transaction(
        &mut retry,
        &ah_local_db::LegacySharedCatalogNames {
            data_schema: &names.schema,
            security_schema: &names.sec_schema,
            schema_owner: &names.owner,
            request: &names.request,
            worker: &names.worker,
            maintenance: &names.maintenance,
        },
    )
    .await
    .expect("rollback must reproduce the exact unsigned catalog seal");
    retry.rollback().await.expect("rollback retry admission");
    pool.close().await;

    log.record("mid-platform DDL failure rolled back product/platform/injected state atomically");
    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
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
        legacy_bridge_rollout: None,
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
        legacy_bridge_rollout: None,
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
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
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
    drop_bridge_roles(&admin_url, &names).await;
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
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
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
    drop_bridge_roles(&admin_url, &names).await;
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

    let cluster_admin = admin_pool(&admin_url).await;
    sqlx::raw_sql(&format!(
        "CREATE ROLE {migration_role} LOGIN PASSWORD 'migrationpw' \
           CREATEROLE NOSUPERUSER NOCREATEDB NOREPLICATION NOBYPASSRLS"
    ))
    .execute(&cluster_admin)
    .await
    .expect("create production-shaped migration principal");
    sqlx::raw_sql(&format!("CREATE DATABASE {database} OWNER {migration_role}"))
        .execute(&cluster_admin)
        .await
        .expect("create migration-owned database");
    cluster_admin.close().await;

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
    restricted_url
        .set_username(&migration_role)
        .expect("set migration principal");
    restricted_url
        .set_password(Some("migrationpw"))
        .expect("set migration password");
    let restricted_url = restricted_url.to_string();
    let config = || MigrationConfig {
        migration_database_url: restricted_url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
    };

    run_migration(config())
        .await
        .expect("restricted CREATEROLE migration principal must converge the delivery role");
    log.record("restricted migration created and converged the safe delivery role");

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

    let drift_role = format!("delivery_drift_{suffix}");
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
           WITH ADMIN FALSE, SET TRUE, INHERIT TRUE"
    ))
    .execute(&restricted)
    .await
    .expect("inject creator-revocable delivery member drift");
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
    bootstrap.close().await;

    drop_database(&admin_url, &database).await;
    drop_bridge_roles(&admin_url, &names).await;
    let cluster_admin = admin_pool(&admin_url).await;
    sqlx::raw_sql(&format!("DROP ROLE {drift_role}, {migration_role}"))
        .execute(&cluster_admin)
        .await
        .expect("drop restricted migration principal");
    cluster_admin.close().await;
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
        legacy_bridge_rollout: None,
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
        legacy_bridge_rollout: None,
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

#[tokio::test]
async fn durable_session_delivery_product_migration_reverts_its_schema() {
    const PRE_DELIVERY_VERSION: i64 = 20260813000001;

    let mut log = TestLog::new("durable-session-delivery-product-migration-down");
    let admin_url = required_postgres_url(&log);
    let database = format!("ahmigrate_delivery_down_{}", uniq());
    let url = create_database(&admin_url, &database).await;
    let pool = admin_pool(&url).await;

    migrator_through(PRE_DELIVERY_VERSION)
        .run(&pool)
        .await
        .expect("prepare schema immediately before durable delivery migration");
    POSTGRES_MIGRATOR.run(&pool).await.expect("apply durable delivery migration");
    let table_after_up: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = 'session_delivery_operations'",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect durable delivery table after up");
    assert_eq!(table_after_up, 1);

    POSTGRES_MIGRATOR
        .undo(&pool, PRE_DELIVERY_VERSION)
        .await
        .expect("revert durable delivery migration");
    let table_after_down: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = 'session_delivery_operations'",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect durable delivery table after down");
    let delivery_columns_after_down: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = 'public' \
           AND ((table_name = 'session_events' \
                 AND column_name IN ('delivery_operation_id', 'delivery_event_index')) \
             OR (table_name IN ('session_suggestions', 'feedback_requests') \
                 AND column_name = 'delivery_operation_id'))",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect durable delivery columns after down");
    let feedback_columns_after_down: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'feedback_requests' \
           AND column_name IN ('attachments', 'context', 'session_id', 'timeout', \
                               'response_comment')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect rich feedback columns after down");
    let delivery_indexes_after_down: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_catalog.pg_indexes \
         WHERE schemaname = 'public' \
           AND indexname IN ('idx_sessions_id_org_delivery', \
                             'idx_session_delivery_source', \
                             'idx_session_delivery_queue', \
                             'idx_session_delivery_claim_deadline', \
                             'idx_session_suggestions_delivery_operation', \
                             'idx_feedback_delivery_operation', \
                             'idx_session_events_delivery_operation')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect durable delivery indexes after down");
    let metadata_after_down: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = 20260909000001")
            .fetch_one(&pool)
            .await
            .expect("inspect durable delivery migration metadata after down");
    log.record(format!(
        "table_after_up={table_after_up}\ntable_after_down={table_after_down}\n\
         delivery_columns_after_down={delivery_columns_after_down}\n\
         feedback_columns_after_down={feedback_columns_after_down}\n\
         delivery_indexes_after_down={delivery_indexes_after_down}\n\
         metadata_after_down={metadata_after_down}"
    ));

    assert_eq!(table_after_down, 0);
    assert_eq!(delivery_columns_after_down, 0);
    assert_eq!(feedback_columns_after_down, 0);
    assert_eq!(delivery_indexes_after_down, 0);
    assert_eq!(metadata_after_down, 0);

    pool.close().await;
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
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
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
    drop_bridge_roles(&admin_url, &names).await;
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
        legacy_bridge_rollout: None,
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
    drop_bridge_roles(&admin_url, &names).await;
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
        legacy_bridge_rollout: None,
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
    drop_bridge_roles(&admin_url, &names).await;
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
        legacy_bridge_rollout: None,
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
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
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
    drop_bridge_roles(&admin_url, &names).await;
}
