// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_activation_store::{
    ActivationStore, ActivationStoreError, PinnedPayloadReceipt,
    SessionObligationPayloadPinRequest, VersionId,
};
use ah_domain_types::{
    AgentSoftware, AhrContinuationCheckpoint, AhrImportMode, AuthorizedTerminalAcceptance,
    BlockedRecovery, BlockedRecoveryKind, CompletionAcceptance, CompletionProof,
    ContinuationOperationEvidence, ContinuationOperationKind, ContinuationOperationState,
    DesiredProgress, ExecutorSelector, ExecutorSessionAssignment, Initiator, InitiatorKind,
    ObservedExecution, RecoveryCause, SessionContinuationOperation, SessionObligationState,
    TargetExecutionProfile, TerminalAction, TerminalActionKind, TerminalTransitionEvidence,
};
use ah_local_db::models::{SessionRecord, SessionStore};
use ah_local_db::{
    ActivationPayloadIdentity, ActivationPayloadSource, AllocatedStart,
    AllocationFenceAbsenceProof, ContinuationAdmission, ContinuationApproval,
    ContinuationEffectIds, DEFAULT_TENANT_ID, Database, DatabaseBackend, ExecutionIdentity,
    ForkAdmission, LaunchFenceAbsenceProof, MAX_RECOVERY_LEASE_SECONDS, NativeSessionIdentities,
    NewSessionObligation, ObligationManagementMode, PayloadPinState, PoolConfig, PostgresConfig,
    PrerequisiteReadyProof, RecoveryClaimAuthority, RecoveryStatusUpdate, RedactedLaunchCapsule,
    ResourceIntentPlan, ResourceProvider, RuntimePayloadClassification,
    SessionObligationLifecycleOperation, SessionObligationLifecycleProbe, SessionObligationStore,
    StartEffects, StartPhase, TenantContext,
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use sqlx::Row;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Duration, timeout};

#[path = "support/pin_transport.rs"]
mod pin_transport;

#[path = "support/assignment_admission.rs"]
mod assignment_admission;

#[path = "support/effect_namespaces.rs"]
mod effect_namespaces;

#[path = "support/effect_namespace_upgrade.rs"]
mod effect_namespace_upgrade;

#[path = "support/m3_instruction_delivery_and_races.rs"]
mod m3_instruction_delivery_and_races;

#[path = "support/m3_recovery_evidence.rs"]
mod m3_recovery_evidence;

#[path = "support/m4_launch_capsules.rs"]
mod m4_launch_capsules;

static IDS: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockEventPhase {
    Requested,
    Acquired,
}

struct GatedLifecycleProbe {
    gated_operation: SessionObligationLifecycleOperation,
    events: mpsc::UnboundedSender<(SessionObligationLifecycleOperation, LockEventPhase, String)>,
    release: Arc<Notify>,
}

#[async_trait]
impl SessionObligationLifecycleProbe for GatedLifecycleProbe {
    async fn row_lock_requested(
        &self,
        operation: SessionObligationLifecycleOperation,
        session_id: &str,
    ) {
        let _ = self.events.send((operation, LockEventPhase::Requested, session_id.to_string()));
    }

    async fn row_lock_acquired(
        &self,
        operation: SessionObligationLifecycleOperation,
        session_id: &str,
    ) {
        let _ = self.events.send((operation, LockEventPhase::Acquired, session_id.to_string()));
        if operation == self.gated_operation {
            self.release.notified().await;
        }
    }
}

async fn expect_lock_event(
    events: &mut mpsc::UnboundedReceiver<(
        SessionObligationLifecycleOperation,
        LockEventPhase,
        String,
    )>,
    operation: SessionObligationLifecycleOperation,
    phase: LockEventPhase,
    session_id: &str,
) -> Result<()> {
    let observed = timeout(Duration::from_secs(5), events.recv())
        .await
        .context("timed out waiting for obligation lifecycle lock event")?
        .context("obligation lifecycle lock event stream closed")?;
    anyhow::ensure!(
        observed == (operation, phase, session_id.to_string()),
        "unexpected obligation lifecycle lock event: {observed:?}"
    );
    Ok(())
}

#[derive(Clone)]
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-local-db/session-supervision-m1");
        std::fs::create_dir_all(&directory).expect("create session supervision test log dir");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self { path }
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.path).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.path.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(std::io::stderr().lock(), "{}", self.hint());
        }
    }
}

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        IDS.fetch_add(1, Ordering::Relaxed)
    )
}

async fn databases(log: &TestLog) -> Result<Vec<(&'static str, Database)>> {
    let sqlite = Database::open_in_memory().await.context("open SQLite")?;
    let url = std::env::var("DATABASE_URL")
        .context("canonical just test target must provide an ephemeral PostgreSQL DATABASE_URL")?;
    let postgres = Database::open_postgres(&url, &PostgresConfig::default())
        .await
        .context("open PostgreSQL")?;
    log.record("opened SQLite and ephemeral PostgreSQL");
    Ok(vec![("sqlite", sqlite), ("postgres", postgres)])
}

async fn callback_visible_databases(
    log: &TestLog,
) -> Result<(TempDir, Vec<(&'static str, Database)>)> {
    // The allocation callback deliberately performs an independent read while
    // the authorizer holds its serialization transaction. Use the repository's
    // file-backed WAL convention so SQLite has a second connection from which
    // the callback can observe the already-committed Planned row.
    let sqlite_directory = tempfile::tempdir().context("create SQLite callback fixture")?;
    let sqlite_url = format!(
        "sqlite:{}",
        sqlite_directory.path().join("start-order.sqlite").display()
    );
    let sqlite = Database::open(&sqlite_url, &PoolConfig::default())
        .await
        .context("open file-backed SQLite callback fixture")?;
    let url = std::env::var("DATABASE_URL")
        .context("canonical just test target must provide an ephemeral PostgreSQL DATABASE_URL")?;
    let postgres = Database::open_postgres(&url, &PostgresConfig::default())
        .await
        .context("open PostgreSQL")?;
    log.record("opened callback-visible WAL SQLite and ephemeral PostgreSQL");
    Ok((
        sqlite_directory,
        vec![("sqlite", sqlite), ("postgres", postgres)],
    ))
}

async fn reopen_pin_fixture_database(
    backend: &str,
    sqlite_directory: &TempDir,
    db: &Database,
) -> Result<Database> {
    db.pool().close().await;
    if backend == "sqlite" {
        Ok(Database::open_sqlite_path(
            &sqlite_directory.path().join("start-order.sqlite"),
            &PoolConfig::default(),
        )
        .await?)
    } else {
        let url = std::env::var("DATABASE_URL")
            .context("real ephemeral PostgreSQL URL required for durable reopen")?;
        Ok(Database::open_postgres(&url, &PostgresConfig::default()).await?)
    }
}

/// Real file-backed start admission and payload pins survive reopening with
/// durable connection policy. This is not an OS/power-cut storage test.
#[tokio::test]
async fn test_session_supervision_sqlite_start_reopens_with_durable_policy() -> Result<()> {
    let log = TestLog::new("test_session_supervision_sqlite_start_reopens_with_durable_policy");
    let result: Result<()> = async {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("obligation.sqlite");
        let config = PoolConfig {
            min_connections: 2,
            max_connections: 2,
            ..PoolConfig::default()
        };
        let activation = TestActivation::new()?;
        let id = unique("sqlite-durable-start");
        let launch = activation.bind(admission(
            &id,
            nonterminal_state(
                &id,
                0,
                DesiredProgress::Progressing,
                ObservedExecution::Absent,
            ),
        ));
        let mut before = None;
        for phase in ["admit", "reopen"] {
            let db = Database::open_sqlite_path(&path, &config).await?;
            // Holding both connections proves the policy is not confined to
            // the initial connection or to the closed migration keeper.
            let mut first = db.pool().acquire().await?;
            let mut second = db.pool().acquire().await?;
            for connection in [&mut first, &mut second] {
                let synchronous: i64 =
                    sqlx::query_scalar("PRAGMA synchronous").fetch_one(&mut **connection).await?;
                let fullfsync: i64 =
                    sqlx::query_scalar("PRAGMA fullfsync").fetch_one(&mut **connection).await?;
                let mode: String =
                    sqlx::query_scalar("PRAGMA journal_mode").fetch_one(&mut **connection).await?;
                log.record(format!(
                    "{phase}: synchronous={synchronous}, fullfsync={fullfsync}, journal={mode}"
                ));
                anyhow::ensure!(
                    synchronous == 2 && fullfsync == 1 && mode == "wal",
                    "each physical obligation connection must use WAL/FULL/fullfsync"
                );
            }
            drop(first);
            drop(second);
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            if phase == "admit" {
                pin_start_payloads(&store, &activation, &launch).await?;
                let row = store.get(&id).await?.context("committed start obligation")?;
                anyhow::ensure!(
                    row.start_phase == StartPhase::Planned
                        && row.payload_pin_state == PayloadPinState::Pinned
                );
                anyhow::ensure!(row.launch_capsule.as_ref() == Some(&launch.launch_capsule));
                before = Some(row);
                log.record("real start intent, immutable capsule and filesystem pins committed");
            } else {
                let row = store.get(&id).await?.context("reopened start obligation")?;
                anyhow::ensure!(
                    Some(&row) == before.as_ref(),
                    "reopen changed persisted obligation/capsule/effect identities"
                );
                anyhow::ensure!(
                    store.admit_start(&launch).await? == row,
                    "start replay must preserve the existing obligation"
                );
                anyhow::ensure!(
                    activation.store.live_references()?.len() == activation.payloads.len()
                );
                anyhow::ensure!(
                    store
                        .commit_terminal(&terminal_state(&id, 0, ObservedExecution::Absent), 0)
                        .await?
                );
                store.release_terminal_payloads(&activation.store, &id).await?;
                anyhow::ensure!(activation.store.live_references()?.is_empty());
                log.record(
                    "exact reopened start verified; actual terminal release retired owned pins",
                );
            }
            drop(store);
            db.close().await;
        }
        Ok(())
    }
    .await;
    log.record(format!("result={result:#?}"));
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_pin_partial_publication_retains_open_references() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_pin_partial_publication_retains_open_references");
    let result: Result<()> = async {
        let (sqlite_directory, databases) = callback_visible_databases(&log).await?;
        for (backend, db) in databases {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            let sentinel = activation._directory.path().join("foreign-gc-root");
            let immutable_root = activation._directory.path().join("immutable-package");
            std::fs::create_dir(&immutable_root)?;
            std::fs::write(&sentinel, b"owned foreign regular-file sentinel")?;
            let mut payloads = activation.payloads.clone();
            payloads.push(ActivationPayloadIdentity {
                component: "tool".to_string(),
                version: "immutable-tool-v1".to_string(),
                root: immutable_root.to_string_lossy().into_owned(),
                source: ActivationPayloadSource::ImmutablePackageRoot {
                    channel: "nix".to_string(),
                    gc_root: Some(sentinel.to_string_lossy().into_owned()),
                },
            });
            let id = unique(&format!("partial-publication-{backend}"));
            let mut launch = activation.bind(admission(&id, nonterminal_state(
                &id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )));
            launch.launch_capsule.activation_payloads = payloads.clone();
            store.admit_start(&launch).await?;
            let error = store.pin_persisted_payloads(&activation.store, &id, &payloads)
                .await.err().context("real second-component GC-root failure required")?;
            log.record(format!("{backend}: second component error: {error}"));
            anyhow::ensure!(error.to_string().contains("GC root"));
            anyhow::ensure!(std::fs::read(&sentinel)? == b"owned foreign regular-file sentinel");
            anyhow::ensure!(std::fs::symlink_metadata(&sentinel)?.is_file());
            let retained = activation.store.live_references()?;
            anyhow::ensure!(retained.len() == 1, "first publication must survive the second component failure");
            anyhow::ensure!(retained[0].metadata.get("session_id") == Some(&id));
            anyhow::ensure!(store.get(&id).await?.context("partial row")?.payload_pin_state == PayloadPinState::Unpinned);
            anyhow::ensure!(matches!(activation.store.cleanup_version(&VersionId::new("agent-v1")?),
                Err(ActivationStoreError::LiveReferences { .. })), "real activation cleanup must be blocked while obligation is open");
            // Repeating the actual failure is idempotent and never rewrites or
            // deletes the already-published first component.
            anyhow::ensure!(store.pin_persisted_payloads(&activation.store, &id, &payloads).await.is_err());
            anyhow::ensure!(activation.store.live_references()? == retained);
            let peer_id = unique("partial-pin-peer");
            store.admit_start(&activation.bind(admission(&peer_id, nonterminal_state(
                &peer_id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )))).await?;
            let peer = store.pin_persisted_payloads(&activation.store, &peer_id, &activation.payloads).await?;
            let peer_references = peer.references().to_vec();
            let reopened = reopen_pin_fixture_database(backend, &sqlite_directory, &db).await?;
            let restored = SessionObligationStore::new(reopened.pool(), &TenantContext::default());
            let pins = ActivationStore::open(activation._directory.path())?;
            anyhow::ensure!(restored.get(&id).await?.context("reopened partial row")?.payload_pin_state == PayloadPinState::Unpinned);
            anyhow::ensure!(restored.release_terminal_payloads(&pins, &id).await.is_err());
            let terminal = authorized_terminal_state(&id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(restored.commit_terminal(&terminal, 0).await?);
            anyhow::ensure!(restored.release_terminal_payloads(&pins, &id).await? == 1);
            anyhow::ensure!(restored.release_terminal_payloads(&pins, &id).await? == 0);
            anyhow::ensure!(pins.live_references()? == peer_references);
            anyhow::ensure!(std::fs::read(&sentinel)? == b"owned foreign regular-file sentinel");
            let terminal = authorized_terminal_state(&peer_id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(restored.commit_terminal(&terminal, 0).await?);
            anyhow::ensure!(restored.release_terminal_payloads(&pins, &peer_id).await? == 1);
            anyhow::ensure!(pins.live_references()?.is_empty());
            pins.cleanup_version(&VersionId::new("agent-v1")?)?;
            anyhow::ensure!(!std::path::Path::new(&activation.payloads[0].root).exists());
            anyhow::ensure!(std::fs::read(&sentinel)? == b"owned foreign regular-file sentinel");
            reopened.pool().close().await;
            log.record(format!("{backend}: open first ref blocked cleanup; reopened Unpinned released directly without successful repin; peer and regular-file sentinel survived"));
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

// GC-root creation is a Unix implementation. These use actual symlinks and
// filesystem failures; the native Windows gate cannot claim to execute them.
#[cfg(unix)]
#[tokio::test]
async fn test_session_supervision_pin_gc_root_publication_and_foreign_release() -> Result<()> {
    use std::os::unix::fs::symlink;
    let log = TestLog::new("test_session_supervision_pin_gc_root_publication_and_foreign_release");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            let immutable = activation._directory.path().join("immutable");
            std::fs::create_dir(&immutable)?;
            let gc_root = activation._directory.path().join("gc-root");
            let payload = ActivationPayloadIdentity {
                component: "tool".to_string(), version: "tool-v1".to_string(),
                root: immutable.to_string_lossy().into_owned(),
                source: ActivationPayloadSource::ImmutablePackageRoot {
                    channel: "nix".to_string(), gc_root: Some(gc_root.to_string_lossy().into_owned()),
                },
            };
            let id = unique("gc-reference-publication-failure");
            let mut launch = activation.bind(admission(&id, nonterminal_state(
                &id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )));
            launch.launch_capsule.activation_payloads = vec![payload.clone()];
            store.admit_start(&launch).await?;
            let reference_id = ah_domain_types::session_obligation_payload_reference_id(&id, "tool")?;
            let reference_path = activation.store.live_references_dir().join(format!("{reference_id}.json"));
            let missing = activation._directory.path().join("never-created");
            // Preflight refuses this owned dangling alias before any read:
            // validate_managed_path rejects the redirection, so neither the
            // JSON read nor create-if-absent ever runs for this path.
            symlink(&missing, &reference_path)?;
            anyhow::ensure!(store.pin_persisted_payloads(&activation.store, &id, std::slice::from_ref(&payload)).await.is_err());
            anyhow::ensure!(std::fs::read_link(&reference_path)? == missing);
            anyhow::ensure!(std::fs::symlink_metadata(&gc_root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                "failed reference publication must not create an orphan GC root");
            let terminal = authorized_terminal_state(&id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(store.commit_terminal(&terminal, 0).await?);
            // Terminal release is fail-closed as well: a squatting alias is
            // a refused redirection, not an absent reference, so release
            // reports the refusal instead of silently completing.
            anyhow::ensure!(store.release_terminal_payloads(&activation.store, &id).await.is_err());
            anyhow::ensure!(std::fs::read_link(&reference_path)? == missing);
            // Retire only our exact dangling fixture alias after assertions.
            std::fs::remove_file(&reference_path)?;
            // After operator cleanup the retry completes: nothing was ever
            // published, so zero references are removed.
            anyhow::ensure!(store.release_terminal_payloads(&activation.store, &id).await? == 0);

            let id = unique("gc-foreign-target-release");
            let mut launch = activation.bind(admission(&id, nonterminal_state(
                &id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )));
            launch.launch_capsule.activation_payloads.push(payload);
            store.admit_start(&launch).await?;
            store.pin_persisted_payloads(&activation.store, &id, &launch.launch_capsule.activation_payloads).await?;
            let before = activation.store.live_references()?;
            anyhow::ensure!(before.len() == 2);
            anyhow::ensure!(std::fs::read_link(&gc_root)? == immutable);
            std::fs::remove_file(&gc_root)?;
            let foreign = activation._directory.path().join("foreign-immutable");
            std::fs::create_dir(&foreign)?;
            symlink(&foreign, &gc_root)?;
            let terminal = authorized_terminal_state(&id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(store.commit_terminal(&terminal, 0).await?);
            let error = store.release_terminal_payloads(&activation.store, &id).await
                .err().context("foreign GC target must reject terminal release")?;
            anyhow::ensure!(error.to_string().contains("does not point at immutable runtime"));
            anyhow::ensure!(std::fs::read_link(&gc_root)? == foreign);
            anyhow::ensure!(activation.store.live_references()? == before,
                "foreign-target preflight must preserve every reference in the release batch");
            std::fs::remove_file(&gc_root)?;
            symlink(&immutable, &gc_root)?;
            anyhow::ensure!(store.release_terminal_payloads(&activation.store, &id).await? == 2);
            anyhow::ensure!(activation.store.live_references()?.is_empty());
            anyhow::ensure!(std::fs::symlink_metadata(&gc_root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));
            db.pool().close().await;
            log.record(format!("{backend}: real JSON publication failure created no root; terminal foreign-target rejection preserved exact batch and link"));
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

async fn recovery_attempt_count(db: &Database, session_id: &str) -> Result<i64> {
    let session_bind = match db.backend() {
        DatabaseBackend::Sqlite => "?",
        DatabaseBackend::Postgres => "$1",
    };
    Ok(sqlx::query(&format!(
        "SELECT COUNT(*) AS attempt_count FROM session_recovery_attempts WHERE session_id = {session_bind}"
    ))
    .bind(session_id)
    .fetch_one(db.pool())
    .await?
    .try_get("attempt_count")?)
}

async fn expire_claim_lease(
    db: &Database,
    session_id: &str,
    authority: &RecoveryClaimAuthority,
) -> Result<RecoveryClaimAuthority> {
    let (session_bind, owner_bind) = match db.backend() {
        DatabaseBackend::Sqlite => ("?", "?"),
        DatabaseBackend::Postgres => ("$1", "$2"),
    };
    let expired_deadline = "2000-01-01T00:00:00.000Z";
    let sql = format!(
        "UPDATE session_obligations SET claim_lease_deadline = '{expired_deadline}' \
         WHERE session_id = {session_bind} AND claim_owner_id = {owner_bind}"
    );
    let changed = sqlx::query(&sql)
        .bind(session_id)
        .bind(&authority.owner_id)
        .execute(db.pool())
        .await?
        .rows_affected();
    assert_eq!(changed, 1, "expire exactly one recovery claim lease");
    let mut expired = authority.clone();
    expired.lease_deadline = expired_deadline.to_string();
    Ok(expired)
}

async fn assert_recovery_index_contract(backend: &str, db: &Database) -> Result<()> {
    let definition_column = if backend == "sqlite" {
        "sql"
    } else {
        "indexdef"
    };
    let catalog = if backend == "sqlite" {
        "sqlite_master"
    } else {
        "pg_indexes"
    };
    let name_column = if backend == "sqlite" {
        "name"
    } else {
        "indexname"
    };
    for (index_name, required_columns) in [
        (
            "idx_session_obligations_recovery_scan",
            [
                "org_id",
                "management_mode",
                "desired_progress",
                "observed_execution",
                "next_recovery_at",
                "claim_lease_deadline",
                "session_id",
            ]
            .as_slice(),
        ),
        (
            "idx_session_obligations_claim_lease",
            [
                "org_id",
                "session_id",
                "execution_epoch",
                "claim_lease_deadline",
            ]
            .as_slice(),
        ),
    ] {
        let bind = match db.backend() {
            DatabaseBackend::Sqlite => "?",
            DatabaseBackend::Postgres => "$1",
        };
        let sql = format!(
            "SELECT {definition_column} AS definition FROM {catalog} WHERE {name_column} = {bind}"
        );
        let definition: String = sqlx::query(&sql)
            .bind(index_name)
            .fetch_one(db.pool())
            .await?
            .try_get("definition")?;
        let mut previous = 0;
        for column in required_columns {
            let position = definition[previous..]
                .find(column)
                .map(|offset| previous + offset)
                .unwrap_or_else(|| panic!("{index_name} must include {column}: {definition}"));
            previous = position + column.len();
        }
    }
    Ok(())
}

fn capsule(revision: &str) -> RedactedLaunchCapsule {
    RedactedLaunchCapsule {
        revision: revision.to_string(),
        executable_identity: "sha256:agent-binary".to_string(),
        runtime_identity: "runtime:nix:fixture".to_string(),
        working_directory: "/workspace/project".to_string(),
        arguments: vec![
            "resume".to_string(),
            "--model".to_string(),
            "fixture-model".to_string(),
        ],
        policy_settings: BTreeMap::from([
            ("network".to_string(), "isolated".to_string()),
            ("secret_policy".to_string(), digest('f')),
        ]),
        environment_key_allowlist: vec!["PATH".to_string(), "OPENAI_API_KEY".to_string()],
        credential_references: vec!["secret://provider/account-a".to_string()],
        sandbox_policy_digest: digest('a'),
        approval_policy_digest: digest('b'),
        tool_policy_digest: digest('c'),
        network_policy_digest: digest('d'),
        filesystem_policy_digest: digest('e'),
        secret_policy_digest: digest('f'),
        resource_policy_digest: digest('1'),
        model: "fixture-model".to_string().into(),
        provider_account_reference: Some("credential-ref:provider-account".to_string()),
        import_mode: AhrImportMode::Native,
        context_policy: "complete-ahr-prefix".to_string(),
        workspace_provider: "agentfs".to_string(),
        runtime_payload: RuntimePayloadClassification::InstalledManaged,
        activation_payloads: vec![ActivationPayloadIdentity {
            component: "agent".to_string(),
            version: "agent-v1".to_string(),
            root: "/activation/versions/agent-v1".to_string(),
            source: ActivationPayloadSource::ActivationStoreVersion,
        }],
    }
}

struct TestActivation {
    _directory: TempDir,
    store: ActivationStore,
    payloads: Vec<ActivationPayloadIdentity>,
}

impl TestActivation {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir().context("create activation fixture directory")?;
        let store = ActivationStore::open(directory.path()).context("open activation fixture")?;
        let version = VersionId::new("agent-v1")?;
        let root = store.stage_version(version.clone())?.commit()?;
        Ok(Self {
            _directory: directory,
            store,
            payloads: vec![ActivationPayloadIdentity {
                component: "agent".to_string(),
                version: version.as_str().to_string(),
                root: root.to_string_lossy().into_owned(),
                source: ActivationPayloadSource::ActivationStoreVersion,
            }],
        })
    }

    fn bind(&self, mut value: NewSessionObligation) -> NewSessionObligation {
        value.launch_capsule.activation_payloads = self.payloads.clone();
        value
    }

    fn with_runtime(mut self) -> Result<Self> {
        let version = VersionId::new("ah-v1")?;
        let root = self.store.stage_version(version.clone())?.commit()?;
        self.payloads.push(ActivationPayloadIdentity {
            component: "ah".to_string(),
            version: version.as_str().to_string(),
            root: root.to_string_lossy().into_owned(),
            source: ActivationPayloadSource::ActivationStoreVersion,
        });
        Ok(self)
    }
}

struct DeferredPinCommitFailure {
    backend: DatabaseBackend,
    trigger: String,
    function: Option<String>,
    child_table: Option<String>,
    parent_table: Option<String>,
}

impl DeferredPinCommitFailure {
    async fn install(db: &Database, session_id: &str) -> Result<Self> {
        let suffix = unique("pin_commit_failure").replace('-', "_");
        let trigger = format!("trg_{suffix}");
        let quoted_session = session_id.replace('\'', "''");
        match db.backend() {
            DatabaseBackend::Sqlite => {
                let parent_table = format!("parent_{suffix}");
                let child_table = format!("child_{suffix}");
                let ddl = format!(
                    "CREATE TABLE {parent_table} (id TEXT PRIMARY KEY); \
                     CREATE TABLE {child_table} (session_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL \
                         REFERENCES {parent_table}(id) DEFERRABLE INITIALLY DEFERRED); \
                     CREATE TRIGGER {trigger} AFTER UPDATE OF payload_pin_state \
                     ON session_obligations FOR EACH ROW \
                     WHEN NEW.session_id = '{quoted_session}' AND NEW.payload_pin_state = 'pinned' \
                     BEGIN INSERT INTO {child_table}(session_id, parent_id) \
                          VALUES (NEW.session_id, 'missing-parent'); END;"
                );
                sqlx::raw_sql(&ddl).execute(db.pool()).await?;
                Ok(Self {
                    backend: DatabaseBackend::Sqlite,
                    trigger,
                    function: None,
                    child_table: Some(child_table),
                    parent_table: Some(parent_table),
                })
            }
            DatabaseBackend::Postgres => {
                let function = format!("fn_{suffix}");
                let ddl = format!(
                    "CREATE FUNCTION {function}() RETURNS trigger LANGUAGE plpgsql AS $$ \
                     BEGIN RAISE EXCEPTION 'injected deferred pin commit failure'; END $$; \
                     CREATE CONSTRAINT TRIGGER {trigger} AFTER UPDATE OF payload_pin_state \
                     ON session_obligations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                     WHEN (NEW.session_id = '{quoted_session}' AND NEW.payload_pin_state = 'pinned') \
                     EXECUTE FUNCTION {function}();"
                );
                sqlx::raw_sql(&ddl).execute(db.pool()).await?;
                Ok(Self {
                    backend: DatabaseBackend::Postgres,
                    trigger,
                    function: Some(function),
                    child_table: None,
                    parent_table: None,
                })
            }
        }
    }

    async fn remove(self, db: &Database) -> Result<()> {
        let ddl = match self.backend {
            DatabaseBackend::Sqlite => format!(
                "DROP TRIGGER {trigger}; DROP TABLE {child}; DROP TABLE {parent};",
                trigger = self.trigger,
                child = self.child_table.expect("SQLite child table"),
                parent = self.parent_table.expect("SQLite parent table"),
            ),
            DatabaseBackend::Postgres => format!(
                "DROP TRIGGER {trigger} ON session_obligations; DROP FUNCTION {function}();",
                trigger = self.trigger,
                function = self.function.expect("PostgreSQL trigger function"),
            ),
        };
        sqlx::raw_sql(&ddl).execute(db.pool()).await?;
        Ok(())
    }
}

async fn pin_start_payloads(
    obligations: &SessionObligationStore,
    activation: &TestActivation,
    admission: &NewSessionObligation,
) -> Result<PinnedPayloadReceipt> {
    obligations.admit_start(admission).await?;
    obligations
        .pin_persisted_payloads(
            &activation.store,
            &admission.session_id,
            &activation.payloads,
        )
        .await
        .map_err(Into::into)
}

/// The revision of a real registry entry whose completion predicate accepts a
/// completion proof: the Cloud Codex entry, which accepts a provider terminal
/// job (no ACP entry accepts a completion proof since 2026-11-23, SS-16).
/// `commit_terminal` judges a completion proof again against the revision the
/// obligation recorded (Agent Session Supervision SS-14), so a revision the
/// registry does not hold would accept no proof.
fn completing_revision() -> String {
    ah_recovery_capability::registry()
        .classification(
            AgentSoftware::CloudCodex,
            ah_recovery_capability::Backend::Cloud,
        )
        .expect("the registry classifies Cloud Codex")
        .revision_id()
}

/// The provider job identity every test obligation records, which the
/// completion proofs of [`completing_revision`] name.
fn provider_job(session_id: &str) -> String {
    format!("job:{session_id}")
}

/// The generation's crash instruction, as the §5 decision selects it, for a
/// recovery attempt that carries one (SS-12).
fn crash_instruction(
    session_id: &str,
    generation: u64,
    capture: Option<&str>,
) -> ah_domain_types::session_supervision::RecoveryInstruction {
    use ah_domain_types::session_supervision::{
        CrashEvidence, RecoveryEvidence, RecoveryEvidenceRecord, RecoveryInstruction,
        RecoveryInstructionIdentity, RestartCaptureSummary,
    };
    RecoveryInstruction::new(
        RecoveryInstructionIdentity {
            session_id: session_id.to_string(),
            recovery_generation: generation,
        },
        RecoveryEvidence::new(RecoveryEvidenceRecord::Crash {
            crash: CrashEvidence::AbnormalExit { code: 3 },
        })
        .expect("crash evidence"),
        capture.map(|text| {
            RestartCaptureSummary::new(format!("capture:{session_id}"), text).expect("summary")
        }),
    )
    .expect("a crash instruction")
}

/// Store the evidence of [`crash_instruction`] in `session_id`'s
/// recovery-evidence ledger, as the supervisor must before it persists an
/// instruction that refers to it (Agent Session Supervision §5
/// "Persistence"). A repeated call replays the same record.
async fn record_crash_evidence(store: &SessionObligationStore, session_id: &str) -> Result<()> {
    let instruction = crash_instruction(session_id, 1, None);
    store
        .record_recovery_evidence(&ah_local_db::NewRecoveryEvidence {
            evidence_record_id: format!("crash-evidence:{session_id}"),
            session_id: session_id.to_string(),
            execution_epoch: 0,
            source: "test-supervisor".to_string(),
            evidence: instruction.evidence().clone(),
        })
        .await?;
    Ok(())
}

fn digest(hex: char) -> String {
    format!("sha256:{}", hex.to_string().repeat(64))
}

fn admission(session_id: &str, state: SessionObligationState) -> NewSessionObligation {
    NewSessionObligation {
        obligation_id: format!("obligation:{session_id}"),
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: Some(format!("branch:{session_id}")),
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:managed-start".to_string(),
        state,
        profile_generation: 3,
        agent_software: ah_domain_types::AgentSoftware::Codex,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "=fixture-1".to_string(),
        capability_revision: completing_revision(),
        native_identities: NativeSessionIdentities {
            native_session_id: Some(format!("native:{session_id}")),
            provider_job_id: Some(provider_job(session_id)),
            ..Default::default()
        },
        launch_capsule: capsule(&format!("capsule:{session_id}:3")),
        start_effect_root_id: format!("start-root:{session_id}"),
        prerequisite: Some(PrerequisiteReadyProof {
            command_digest: digest('2'),
            ready_generation: 4,
        }),
        last_event_id: Some(format!("event:{session_id}:admitted")),
    }
}

fn nonterminal_state(
    session_id: &str,
    epoch: u64,
    desired: DesiredProgress,
    observed: ObservedExecution,
) -> SessionObligationState {
    SessionObligationState::new(session_id, epoch, desired, observed)
        .expect("valid non-terminal state")
}

fn completion_acceptance(session_id: &str, epoch: u64) -> CompletionAcceptance {
    let proof_id = format!("proof:{session_id}:{epoch}");
    completion_acceptance_with_proof(
        session_id,
        epoch,
        CompletionProof::ProviderTerminalJob {
            proof_id,
            job_identity: provider_job(session_id),
            execution_epoch: epoch,
        },
    )
}

fn completion_acceptance_with_proof(
    session_id: &str,
    epoch: u64,
    proof: CompletionProof,
) -> CompletionAcceptance {
    let proof_id = match &proof {
        CompletionProof::ProtocolTerminal { proof_id, .. }
        | CompletionProof::ProviderTerminalJob { proof_id, .. }
        | CompletionProof::NativeFinalResult { proof_id, .. } => proof_id.clone(),
    };
    CompletionAcceptance {
        ah_session_id: session_id.to_string(),
        accepted_execution_epoch: epoch,
        proof,
        capability_revision: completing_revision(),
        capability_acceptance_id: format!("capability-acceptance:{session_id}"),
        accepted_capability_revision: completing_revision(),
        accepted_proof_id: proof_id,
        capability_accepts_proof: true,
        durable_acceptance_event_id: format!("event:{session_id}:terminal"),
        result_history_durability_evidence_id: format!("durability:{session_id}"),
        result_and_history_writes_durable: true,
        staleness_decision_id: format!("staleness:{session_id}"),
        no_newer_claim_or_input: true,
        publisher_fencing_decision_id: format!("publisher-fence:{session_id}"),
        all_publishers_fenced_or_absent: true,
    }
}

fn authorized_terminal_state(
    session_id: &str,
    epoch: u64,
    observed: ObservedExecution,
    kind: TerminalActionKind,
) -> SessionObligationState {
    let authorization_id = format!("authorization:{session_id}:{epoch}");
    let mut state = nonterminal_state(session_id, epoch, DesiredProgress::Progressing, observed);
    state
        .transition_desired_progress(
            DesiredProgress::Terminal,
            Some(TerminalTransitionEvidence::AuthorizedAction {
                acceptance: AuthorizedTerminalAcceptance {
                    ah_session_id: session_id.to_string(),
                    accepted_execution_epoch: epoch,
                    action: TerminalAction {
                        kind,
                        action_id: format!("action:{session_id}:{epoch}"),
                        authorization_id: authorization_id.clone(),
                        initiator: initiator(session_id),
                        source_execution_fenced: true,
                    },
                    authorization_acceptance_id: format!(
                        "authorization-acceptance:{session_id}:{epoch}"
                    ),
                    accepted_authorization_id: authorization_id,
                    authorization_confirmed: true,
                    durable_acceptance_event_id: format!("event:{session_id}:authorized-terminal"),
                    staleness_decision_id: format!("staleness:{session_id}:authorized-terminal"),
                    no_newer_claim_or_input: true,
                    publisher_fencing_decision_id: format!(
                        "publisher-fence:{session_id}:authorized-terminal"
                    ),
                    all_publishers_fenced_or_absent: true,
                },
            }),
        )
        .expect("valid authorized terminal transition");
    state
}

fn terminal_state(
    session_id: &str,
    epoch: u64,
    observed: ObservedExecution,
) -> SessionObligationState {
    let mut state = nonterminal_state(session_id, epoch, DesiredProgress::Progressing, observed);
    state
        .transition_desired_progress(
            DesiredProgress::Terminal,
            Some(TerminalTransitionEvidence::Completion {
                acceptance: completion_acceptance(session_id, epoch),
            }),
        )
        .expect("valid terminal transition");
    state
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_session_supervision_payload_lifecycle_is_linearizable() -> Result<()> {
    let log = TestLog::new("test_session_supervision_payload_lifecycle_is_linearizable");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            // First force pin to win the row lock. Terminal publication must
            // remain blocked before its write while the pinner is between the
            // authoritative open-state check and the filesystem mutation.
            let activation = TestActivation::new()?;
            let pin_first_id = unique(&format!("pin-first-{backend}"));
            let launch = activation.bind(admission(
                &pin_first_id,
                nonterminal_state(
                    &pin_first_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let base = SessionObligationStore::new(db.pool(), &TenantContext::default());
            base.admit_start(&launch).await?;
            let (event_tx, mut events) = mpsc::unbounded_channel();
            let release_pin = Arc::new(Notify::new());
            let probed = base.clone().with_lifecycle_probe(Arc::new(GatedLifecycleProbe {
                gated_operation: SessionObligationLifecycleOperation::PinPayloads,
                events: event_tx,
                release: release_pin.clone(),
            }));
            let pin_store = probed.clone();
            let pin_activations = activation.store.clone();
            let pin_id = pin_first_id.clone();
            let pin_payloads = activation.payloads.clone();
            let pin_task = tokio::spawn(async move {
                pin_store.pin_persisted_payloads(&pin_activations, &pin_id, &pin_payloads).await
            });
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::PinPayloads,
                LockEventPhase::Requested,
                &pin_first_id,
            )
            .await?;
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::PinPayloads,
                LockEventPhase::Acquired,
                &pin_first_id,
            )
            .await?;

            let terminal = terminal_state(&pin_first_id, 0, ObservedExecution::Absent);
            let terminal_store = probed.clone();
            let terminal_task =
                tokio::spawn(async move { terminal_store.commit_terminal(&terminal, 0).await });
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::CommitTerminal,
                LockEventPhase::Requested,
                &pin_first_id,
            )
            .await?;
            assert!(
                timeout(Duration::from_millis(150), events.recv()).await.is_err(),
                "{backend}: terminal row lock must wait for the active pinner"
            );
            assert!(
                activation.store.live_references()?.is_empty(),
                "{backend}: probe holds pin before its filesystem mutation"
            );
            release_pin.notify_one();
            pin_task.await.context("pin task panicked")??;
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::CommitTerminal,
                LockEventPhase::Acquired,
                &pin_first_id,
            )
            .await?;
            assert!(terminal_task.await.context("terminal task panicked")??);
            assert_eq!(
                base.get(&pin_first_id).await?.expect("pin-first row").payload_pin_state,
                PayloadPinState::Pinned
            );
            assert_eq!(
                base.release_terminal_payloads(&activation.store, &pin_first_id).await?,
                activation.payloads.len()
            );
            assert_eq!(
                base.get(&pin_first_id).await?.expect("released row").payload_pin_state,
                PayloadPinState::Released
            );

            // Now force terminal publication to win. A pinner that was already
            // requested must not use its stale pre-terminal intent after the
            // successful terminal commit/release ordering point.
            let activation = TestActivation::new()?;
            let terminal_first_id = unique(&format!("terminal-first-{backend}"));
            let launch = activation.bind(admission(
                &terminal_first_id,
                nonterminal_state(
                    &terminal_first_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            base.admit_start(&launch).await?;
            let (event_tx, mut events) = mpsc::unbounded_channel();
            let release_terminal = Arc::new(Notify::new());
            let probed = base.clone().with_lifecycle_probe(Arc::new(GatedLifecycleProbe {
                gated_operation: SessionObligationLifecycleOperation::CommitTerminal,
                events: event_tx,
                release: release_terminal.clone(),
            }));
            let terminal = terminal_state(&terminal_first_id, 0, ObservedExecution::Absent);
            let terminal_store = probed.clone();
            let terminal_task =
                tokio::spawn(async move { terminal_store.commit_terminal(&terminal, 0).await });
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::CommitTerminal,
                LockEventPhase::Requested,
                &terminal_first_id,
            )
            .await?;
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::CommitTerminal,
                LockEventPhase::Acquired,
                &terminal_first_id,
            )
            .await?;

            let pin_store = probed.clone();
            let pin_activations = activation.store.clone();
            let pin_id = terminal_first_id.clone();
            let pin_payloads = activation.payloads.clone();
            let pin_task = tokio::spawn(async move {
                pin_store.pin_persisted_payloads(&pin_activations, &pin_id, &pin_payloads).await
            });
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::PinPayloads,
                LockEventPhase::Requested,
                &terminal_first_id,
            )
            .await?;
            assert!(
                timeout(Duration::from_millis(150), events.recv()).await.is_err(),
                "{backend}: pinner row lock must wait for terminal publication"
            );
            release_terminal.notify_one();
            assert!(terminal_task.await.context("terminal task panicked")??);
            expect_lock_event(
                &mut events,
                SessionObligationLifecycleOperation::PinPayloads,
                LockEventPhase::Acquired,
                &terminal_first_id,
            )
            .await?;
            assert!(
                pin_task.await.context("stale pin task panicked")?.is_err(),
                "{backend}: stale pinner must observe terminal state and fail"
            );
            assert!(activation.store.live_references()?.is_empty());
            assert_eq!(
                base.release_terminal_payloads(&activation.store, &terminal_first_id).await?,
                0
            );
            assert_eq!(
                base.get(&terminal_first_id)
                    .await?
                    .expect("terminal-first row")
                    .payload_pin_state,
                PayloadPinState::Released
            );
            assert!(
                base.pin_persisted_payloads(
                    &activation.store,
                    &terminal_first_id,
                    &activation.payloads,
                )
                .await
                .is_err(),
                "{backend}: no pinner can follow a successful release"
            );

            // The durable allocation reservation excludes terminal publication
            // without retaining a database lock across the external callback.
            // The callback's store read is also a regression test for the
            // one-connection SQLite deadlock that motivated this fence.
            let activation = TestActivation::new()?;
            let allocate_first_id = unique(&format!("allocate-first-{backend}"));
            let launch = activation.bind(admission(
                &allocate_first_id,
                nonterminal_state(
                    &allocate_first_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let receipt = pin_start_payloads(&base, &activation, &launch).await?;
            let allocation_reached = Arc::new(Notify::new());
            let release_allocation = Arc::new(Notify::new());
            let start_store = base.clone();
            let start_launch = launch.clone();
            let start_id = allocate_first_id.clone();
            let callback_store = base.clone();
            let callback_reached = allocation_reached.clone();
            let callback_release = release_allocation.clone();
            let start_task = tokio::spawn(async move {
                start_store
                    .authorize_first_allocation(
                        &start_launch,
                        Some(&receipt),
                        |effect_id| async move {
                            let reserved = callback_store
                                .get(&start_id)
                                .await?
                                .expect("allocation reservation must be callback-visible");
                            assert_eq!(reserved.start_phase, StartPhase::Allocating);
                            let fence = reserved
                                .allocation_fence
                                .as_ref()
                                .expect("callback-visible allocation fence");
                            assert!(fence.is_consumed());
                            assert!(fence.is_outstanding());
                            callback_reached.notify_one();
                            callback_release.notified().await;
                            Ok((
                                AllocatedStart {
                                    execution_id: format!("execution:{start_id}"),
                                    executor_id: "executor-a".to_string(),
                                    vm_id: None,
                                    container_id: Some(format!("container:{start_id}")),
                                },
                                effect_id,
                            ))
                        },
                    )
                    .await
            });
            timeout(Duration::from_secs(5), allocation_reached.notified())
                .await
                .context("allocation callback did not observe its committed reservation")?;
            let terminal = terminal_state(&allocate_first_id, 0, ObservedExecution::Absent);
            assert!(
                !timeout(Duration::from_secs(5), base.commit_terminal(&terminal, 0))
                    .await
                    .context("terminal CAS blocked behind the external allocator")??,
                "{backend}: outstanding allocation reservation must exclude terminal publication"
            );
            release_allocation.notify_one();
            let (allocated_row, allocation_effect) =
                start_task.await.context("start task panicked")??;
            assert_eq!(allocated_row.start_phase, StartPhase::Allocated);
            assert!(
                allocation_effect.is_some(),
                "first allocation callback must execute exactly once"
            );
            assert!(base.commit_terminal(&terminal, 0).await?);
            let allocated = base.get(&allocate_first_id).await?.expect("allocated row");
            assert_eq!(allocated.start_phase, StartPhase::Allocated);
            assert_eq!(allocated.desired_progress(), DesiredProgress::Terminal);
            log.record(format!(
                "{backend}: pin/release locks and lock-free allocation fence interleavings linearized"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_pin_lost_commit_ack_retains_durable_references() -> Result<()> {
    use ah_local_db::connection::SslMode;
    use pin_transport::CommitAckProxy;

    let log =
        TestLog::new("test_session_supervision_pin_lost_commit_ack_retains_durable_references");
    let result: Result<()> = async {
        let url = std::env::var("DATABASE_URL")
            .context("canonical just test target must provide real ephemeral PostgreSQL")?;
        for reject_reconnect in [false, true] {
            let direct = Database::open_postgres(&url, &PostgresConfig::default()).await?;
            let store = SessionObligationStore::new(direct.pool(), &TenantContext::default());
            let activation = TestActivation::new()?.with_runtime()?;
            let session_id = unique("lost-commit-ack");
            let launch = activation.bind(admission(&session_id, nonterminal_state(
                &session_id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )));
            store.admit_start(&launch).await?;
            let mut proxy = CommitAckProxy::start(&url, reject_reconnect, &log).await?;
            let scenario: Result<()> = async {
                let mut config = PostgresConfig::default().with_ssl_mode(SslMode::Disable);
                config.pool.min_connections = 1;
                config.pool.max_connections = 1;
                config.pool.connect_timeout = 2;
                let proxied = Database::open_postgres(&proxy.url, &config).await?;
                let pinner = SessionObligationStore::new(proxied.pool(), &TenantContext::default());
                let pin_store = activation.store.clone();
                let pin_id = session_id.clone();
                let payloads = activation.payloads.clone();
                // Nothing else uses this one-connection proxy while armed.
                // Admission/migrations completed before selecting the pin call.
                proxy.arm();
                let pin = tokio::spawn(async move {
                    pinner.pin_persisted_payloads(&pin_store, &pin_id, &payloads).await
                });
                let observation: Result<()> = async {
                    timeout(Duration::from_secs(5), proxy.observed.recv()).await?
                        .context("proxy did not observe actual COMMIT CommandComplete")?;
                    let committed = store.get(&session_id).await?.context("independent durable row")?;
                    anyhow::ensure!(committed.payload_pin_state == PayloadPinState::Pinned,
                        "independent connection must prove actual commit before ack is lost");
                    anyhow::ensure!(committed.desired_progress() == DesiredProgress::Progressing);
                    anyhow::ensure!(activation.store.live_references()?.len() == activation.payloads.len());
                    log.record(format!("{session_id}: independent unproxied read proves Pinned while COMMIT ack is withheld"));
                    Ok(())
                }.await;
                // Release/join even if the independent proof failed. The
                // proxy listener/pumps are joined by the enclosing cleanup.
                proxy.release.notify_one();
                let outcome = pin.await.context("pin call panicked")?;
                proxied.pool().close().await;
                observation?;
                let error = outcome.err().context("lost ack must surface as original pin failure")?;
                log.record(format!("{session_id}: {error}"));
                anyhow::ensure!(activation.store.live_references()?.len() == activation.payloads.len(),
                    "a committed pin must survive whether transport reconnection is available or not");
                // Failed publication never depends on reopening the transport
                // or a connection-dependent reconciliation to retain its pins.
                anyhow::ensure!(error.to_string().contains("retained until authorized terminal release"));
                Ok(())
            }.await;
            let cleanup = proxy.shutdown().await;
            direct.pool().close().await;
            scenario?;
            cleanup?;

            // Reconstruct all handles from durable storage, not the old receipt.
            let reopened = Database::open_postgres(&url, &PostgresConfig::default()).await?;
            let restored = SessionObligationStore::new(reopened.pool(), &TenantContext::default());
            let pins = ActivationStore::open(activation._directory.path())?;
            let before = pins.live_references()?;
            for _ in 0..2 {
                restored.pin_persisted_payloads(&pins, &session_id, &activation.payloads).await?;
                anyhow::ensure!(pins.live_references()? == before, "retry must retain exactly one complete reference set");
            }
            // A different obligation owns pins to the same payloads. Releasing
            // the recovered obligation must not delete this peer's references.
            let peer_id = unique("lost-ack-peer");
            let peer = activation.bind(admission(&peer_id, nonterminal_state(
                &peer_id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )));
            restored.admit_start(&peer).await?;
            let peer_receipt = restored.pin_persisted_payloads(&pins, &peer_id, &activation.payloads).await?;
            let mut peer_references = peer_receipt.references().to_vec();
            peer_references.sort_by(|left, right| left.reference_id.cmp(&right.reference_id));
            let terminal = authorized_terminal_state(&session_id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(restored.commit_terminal(&terminal, 0).await?);
            anyhow::ensure!(restored.release_terminal_payloads(&pins, &session_id).await? == activation.payloads.len());
            anyhow::ensure!(pins.live_references()? == peer_references, "terminal release removed a peer's references");
            anyhow::ensure!(restored.get(&session_id).await?.context("released row")?.payload_pin_state == PayloadPinState::Released);
            log.record(format!("{session_id}: reopen, two idempotent retries and authorized exact terminal release passed"));
            let peer_terminal = authorized_terminal_state(&peer_id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(restored.commit_terminal(&peer_terminal, 0).await?);
            anyhow::ensure!(restored.release_terminal_payloads(&pins, &peer_id).await? == activation.payloads.len());
            anyhow::ensure!(pins.live_references()?.is_empty());
            reopened.pool().close().await;
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinPublicationPhase {
    Prepublication,
    Published,
    Failed,
}

struct GatedPinPublicationProbe {
    phase: PinPublicationPhase,
    events: mpsc::UnboundedSender<(PinPublicationPhase, String)>,
    release: Arc<Notify>,
}

impl GatedPinPublicationProbe {
    async fn observe(&self, phase: PinPublicationPhase, id: &str) {
        if phase == self.phase {
            let _ = self.events.send((phase, id.to_string()));
            self.release.notified().await;
        }
    }
}

#[async_trait]
impl SessionObligationLifecycleProbe for GatedPinPublicationProbe {
    async fn row_lock_requested(&self, _: SessionObligationLifecycleOperation, _: &str) {}
    async fn row_lock_acquired(&self, _: SessionObligationLifecycleOperation, _: &str) {}

    async fn payloads_published(&self, id: &str) {
        self.observe(PinPublicationPhase::Published, id).await;
    }

    async fn payloads_prepublication(&self, id: &str) {
        self.observe(PinPublicationPhase::Prepublication, id).await;
    }

    async fn pin_publication_failed(&self, id: &str) {
        self.observe(PinPublicationPhase::Failed, id).await;
    }
}

async fn expect_pin_event(
    events: &mut mpsc::UnboundedReceiver<(PinPublicationPhase, String)>,
    phase: PinPublicationPhase,
    id: &str,
) -> Result<()> {
    let observed = timeout(Duration::from_secs(5), events.recv())
        .await
        .context("timed out waiting for pin publication boundary")?
        .context("pin publication event stream closed")?;
    anyhow::ensure!(
        observed == (phase, id.to_string()),
        "unexpected pin event: {observed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn test_session_supervision_prepublication_backend_loss_cannot_repin_terminal() -> Result<()>
{
    let log =
        TestLog::new("test_session_supervision_prepublication_backend_loss_cannot_repin_terminal");
    let result: Result<()> = async {
        let url = std::env::var("DATABASE_URL").context("real ephemeral PostgreSQL required")?;
        let db = Database::open_postgres(&url, &PostgresConfig::default()).await?;
        let base = SessionObligationStore::new(db.pool(), &TenantContext::default());
        let activation = TestActivation::new()?.with_runtime()?;
        let id = unique("prepublication-backend-loss");
        let peer = unique("prepublication-peer");
        for session in [&id, &peer] {
            base.admit_start(&activation.bind(admission(session, nonterminal_state(
                session, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )))).await?;
        }
        base.pin_persisted_payloads(&activation.store, &peer, &activation.payloads).await?;
        let peers = activation.store.live_references()?;
        let owned = sqlx::any::AnyPoolOptions::new().min_connections(1).max_connections(1).connect(&url).await?;
        let application = unique("m1-owned-final-prepublication");
        sqlx::query("SELECT set_config('application_name', $1, false)").bind(&application).execute(&owned).await?;
        let backend_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&owned).await?;
        log.record(format!("owned original pinner application={application} backend_pid={backend_pid}"));
        let (event_tx, mut events) = mpsc::unbounded_channel();
        let resume = Arc::new(Notify::new());
        let original = SessionObligationStore::new(&owned, &TenantContext::default())
            .with_lifecycle_probe(Arc::new(GatedPinPublicationProbe {
                phase: PinPublicationPhase::Prepublication, events: event_tx, release: resume.clone(),
            }));
        let old_store = activation.store.clone();
        let old_id = id.clone();
        let old_payloads = activation.payloads.clone();
        let original = tokio::spawn(async move {
            original.pin_persisted_payloads(&old_store, &old_id, &old_payloads).await
        });
        let interleaving: Result<()> = async {
            expect_pin_event(&mut events, PinPublicationPhase::Prepublication, &id).await?;
            let backends: Vec<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE application_name = $1 AND datname = current_database() AND state = 'idle in transaction'",
            ).bind(&application).fetch_all(db.pool()).await?;
            anyhow::ensure!(backends == vec![backend_pid], "must identify only the previously recorded owned backend");
            let locks: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_locks WHERE pid = $1 AND relation = 'session_obligations'::regclass AND granted",
            ).bind(backend_pid).fetch_one(db.pool()).await?;
            anyhow::ensure!(locks > 0, "original pinner must hold real PostgreSQL locks");
            anyhow::ensure!(activation.store.live_references()? == peers, "pause must precede the first filesystem publication");
            anyhow::ensure!(base.get(&id).await?.context("original row")?.payload_pin_state == PayloadPinState::Unpinned);
            let terminated: bool = sqlx::query_scalar(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid = $1 AND application_name = $2 AND datname = current_database()",
            ).bind(backend_pid).bind(&application).fetch_one(db.pool()).await?;
            anyhow::ensure!(terminated);
            let terminal = authorized_terminal_state(&id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(timeout(Duration::from_secs(5), base.commit_terminal(&terminal, 0)).await??);
            anyhow::ensure!(base.release_terminal_payloads(&activation.store, &id).await? == 0);
            anyhow::ensure!(base.get(&id).await?.context("released row")?.payload_pin_state == PayloadPinState::Released);
            log.record("exact owned backend killed after final DB-time/plan validation; independent terminal release committed before stale pinner resumes");
            Ok(())
        }.await;
        resume.notify_one();
        let outcome = original.await.context("original pinner panicked")?;
        owned.close().await;
        interleaving?;
        let error = outcome.err().context("stale original pinner must fail")?;
        log.record(format!("stale pinner error={error}"));
        anyhow::ensure!(error.to_string().contains("terminal"), "filesystem terminal fence must reject stale pin");
        anyhow::ensure!(activation.store.live_references()? == peers, "no repin/orphan and exact peer manifests preserved");
        anyhow::ensure!(base.get(&id).await?.context("final row")?.payload_pin_state == PayloadPinState::Released);
        anyhow::ensure!(base.release_terminal_payloads(&activation.store, &id).await? == 0);
        let terminal = authorized_terminal_state(&peer, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
        anyhow::ensure!(base.commit_terminal(&terminal, 0).await?);
        anyhow::ensure!(base.release_terminal_payloads(&activation.store, &peer).await? == activation.payloads.len());
        anyhow::ensure!(activation.store.live_references()?.is_empty());
        db.pool().close().await;
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_released_retry_reconciles_filesystem() -> Result<()> {
    let log = TestLog::new("test_session_supervision_released_retry_reconciles_filesystem");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let base = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?.with_runtime()?;
            let id = unique(&format!("released-reconcile-{backend}"));
            base.admit_start(&activation.bind(admission(&id, nonterminal_state(
                &id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )))).await?;
            base.pin_persisted_payloads(&activation.store, &id, &activation.payloads).await?;
            let pins = activation.store.live_references()?;
            let terminal = authorized_terminal_state(&id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(base.commit_terminal(&terminal, 0).await?);
            anyhow::ensure!(base.release_terminal_payloads(&activation.store, &id).await? == pins.len());
            let released = base.get(&id).await?.context("released row")?;
            anyhow::ensure!(released.payload_pin_state == PayloadPinState::Released);
            // Reintroduce actual previously owned bytes to model a filesystem
            // effect not reflected by SQL. No ledger decision is mocked.
            for reference in &pins {
                std::fs::write(activation.store.live_references_dir().join(format!("{}.json", reference.reference_id)), serde_json::to_vec(reference)?)?;
            }
            let reopened = ActivationStore::open(activation.store.root())?;
            anyhow::ensure!(base.release_terminal_payloads(&reopened, &id).await? == pins.len());
            anyhow::ensure!(reopened.live_references()?.is_empty());
            anyhow::ensure!(base.get(&id).await?.context("retry row")?.revision == released.revision);
            anyhow::ensure!(base.release_terminal_payloads(&reopened, &id).await? == 0);
            log.record(format!("{backend}: Released retry reconciled {} real stale reference files without changing terminal revision", pins.len()));
            db.pool().close().await;
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_pin_backend_loss_preserves_adoption() -> Result<()> {
    let log = TestLog::new("test_session_supervision_pin_backend_loss_preserves_adoption");
    let result: Result<()> = async {
        let url = std::env::var("DATABASE_URL")
            .context("canonical just test target must provide real ephemeral PostgreSQL")?;
        let db = Database::open_postgres(&url, &PostgresConfig::default()).await?;
        let base = SessionObligationStore::new(db.pool(), &TenantContext::default());
        let activation = TestActivation::new()?.with_runtime()?;
        let id = unique("pin-backend-loss");
        base.admit_start(&activation.bind(admission(
            &id, nonterminal_state(&id, 0, DesiredProgress::Progressing, ObservedExecution::Absent),
        ))).await?;

        // Preserve the review's real remote-lock-loss/adoption boundary without
        // inventing a reconciliation transaction. Pause the ORIGINAL pinner
        // after filesystem publication, before its pin-state SQL. Its local
        // transaction survives loss of the positively identified server backend.
        let owned = sqlx::any::AnyPoolOptions::new()
            .min_connections(1).max_connections(1).connect(&url).await?;
        let application = unique("m1-owned-pin-backend");
        sqlx::query("SELECT set_config('application_name', $1, false)")
            .bind(&application).execute(&owned).await?;
        let backend_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&owned).await?;
        log.record(format!("owned original-pin application={application} backend_pid={backend_pid}"));
        let (event_tx, mut events) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let failing = SessionObligationStore::new(&owned, &TenantContext::default())
            .with_lifecycle_probe(Arc::new(GatedPinPublicationProbe {
                phase: PinPublicationPhase::Published, events: event_tx, release: release.clone(),
            }));
        let failed_id = id.clone();
        let failed_activation = activation.store.clone();
        let payloads = activation.payloads.clone();
        let failed = tokio::spawn(async move {
            failing.pin_persisted_payloads(&failed_activation, &failed_id, &payloads).await
        });
        let interleaving: Result<()> = async {
            expect_pin_event(&mut events, PinPublicationPhase::Published, &id).await?;
            let owned_backends: Vec<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE application_name = $1 \
                 AND datname = current_database() AND state = 'idle in transaction'",
            ).bind(&application).fetch_all(db.pool()).await?;
            anyhow::ensure!(owned_backends == vec![backend_pid],
                "must identify exactly the previously observed owned pin backend");
            let held: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_locks WHERE pid = $1 \
                 AND relation = 'session_obligations'::regclass AND granted",
            ).bind(backend_pid).fetch_one(db.pool()).await?;
            anyhow::ensure!(held > 0, "owned pin must hold actual PostgreSQL locks");
            anyhow::ensure!(base.get(&id).await?.context("pre-loss row")?.payload_pin_state
                == PayloadPinState::Unpinned);
            let terminated: bool = sqlx::query_scalar(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE pid = $1 AND application_name = $2 AND datname = current_database()",
            ).bind(backend_pid).bind(&application).fetch_one(db.pool()).await?;
            anyhow::ensure!(terminated, "owned backend termination rejected");
            timeout(Duration::from_secs(5),
                base.pin_persisted_payloads(&activation.store, &id, &activation.payloads),
            ).await.context("adoption remained blocked after exact backend loss")??;
            anyhow::ensure!(base.get(&id).await?.context("adopted row")?.payload_pin_state
                == PayloadPinState::Pinned);
            anyhow::ensure!(activation.store.live_references()?.len() == activation.payloads.len());
            log.record("exact original backend terminated; independent adoption committed Pinned with both references before stale pinner resumes");
            Ok(())
        }.await;
        release.notify_one();
        let failed_outcome = failed.await.context("old pinner panicked")?;
        owned.close().await;
        interleaving?;
        let error = failed_outcome.err().context("original backend loss must surface")?;
        log.record(format!("old pinner outcome: {error}"));
        anyhow::ensure!(error.to_string().contains("retained until authorized terminal release"));
        anyhow::ensure!(base.get(&id).await?.context("final durable row")?.payload_pin_state
            == PayloadPinState::Pinned);
        anyhow::ensure!(activation.store.live_references()?.len() == activation.payloads.len(),
            "a committed adoption must survive pin backend loss before SQL publication");
        db.pool().close().await;
        let reopened = Database::open_postgres(&url, &PostgresConfig::default()).await?;
        let restored = SessionObligationStore::new(reopened.pool(), &TenantContext::default());
        let pins = ActivationStore::open(activation._directory.path())?;
        let before = pins.live_references()?;
        for _ in 0..2 {
            restored.pin_persisted_payloads(&pins, &id, &activation.payloads).await?;
            anyhow::ensure!(pins.live_references()? == before);
        }
        let terminal = authorized_terminal_state(&id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
        anyhow::ensure!(restored.commit_terminal(&terminal, 0).await?);
        anyhow::ensure!(restored.release_terminal_payloads(&pins, &id).await? == activation.payloads.len());
        anyhow::ensure!(pins.live_references()?.is_empty());
        reopened.pool().close().await;
        log.record("durable reopen, idempotent retries and authorized exact terminal cleanup passed");
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_pin_failure_retains_concurrent_adoption() -> Result<()> {
    let log = TestLog::new("test_session_supervision_pin_failure_retains_concurrent_adoption");
    let result: Result<()> = async {
        let (_sqlite_directory, databases) = callback_visible_databases(&log).await?;
        for (backend, db) in databases {
            let base = SessionObligationStore::new(db.pool(), &TenantContext::default());
            for adoption_before_error_return in [true, false] {
                let activation = TestActivation::new()?.with_runtime()?;
                let id = unique(&format!("pin-adoption-{backend}"));
                base.admit_start(&activation.bind(admission(
                    &id, nonterminal_state(&id, 0, DesiredProgress::Progressing, ObservedExecution::Absent),
                ))).await?;
                let failure = DeferredPinCommitFailure::install(&db, &id).await?;
                let (event_tx, mut events) = mpsc::unbounded_channel();
                let release = Arc::new(Notify::new());
                let failing = base.clone().with_lifecycle_probe(Arc::new(GatedPinPublicationProbe {
                    phase: PinPublicationPhase::Failed, events: event_tx, release: release.clone(),
                }));
                let failed_id = id.clone();
                let failed_activation = activation.store.clone();
                let payloads = activation.payloads.clone();
                let failed = tokio::spawn(async move {
                    failing.pin_persisted_payloads(&failed_activation, &failed_id, &payloads).await
                });
                let interleaving: Result<()> = async {
                    expect_pin_event(&mut events, PinPublicationPhase::Failed, &id).await?;
                    failure.remove(&db).await?;
                    anyhow::ensure!(base.get(&id).await?.context("rejected row")?.payload_pin_state
                        == PayloadPinState::Unpinned);
                    anyhow::ensure!(activation.store.live_references()?.len() == activation.payloads.len());
                    if adoption_before_error_return {
                        base.pin_persisted_payloads(&activation.store, &id, &activation.payloads).await?;
                        anyhow::ensure!(base.get(&id).await?.context("adopted row")?.payload_pin_state
                            == PayloadPinState::Pinned);
                    }
                    Ok(())
                }.await;
                release.notify_one();
                let failed_outcome = failed.await.context("failed pinner panicked")?;
                interleaving?;
                let error = failed_outcome.err().context("real deferred rejection must surface")?;
                anyhow::ensure!(error.to_string().contains("retained until authorized terminal release"));
                let retained = activation.store.live_references()?;
                anyhow::ensure!(retained.len() == activation.payloads.len(),
                    "{backend}: failed pinner removed open-owned references");
                for _ in 0..2 {
                    base.pin_persisted_payloads(&activation.store, &id, &activation.payloads).await?;
                    anyhow::ensure!(activation.store.live_references()? == retained);
                }
                let terminal = authorized_terminal_state(&id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
                anyhow::ensure!(base.commit_terminal(&terminal, 0).await?);
                anyhow::ensure!(base.release_terminal_payloads(&activation.store, &id).await? == activation.payloads.len());
                anyhow::ensure!(activation.store.live_references()?.is_empty());
                log.record(format!("{backend}: adoption_before_error_return={adoption_before_error_return}; retained refs, retries and terminal cleanup passed; original error={error}"));
            }
            db.pool().close().await;
        }
        Ok(())
    }.await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_pin_failure_retains_open_references() -> Result<()> {
    let log = TestLog::new("test_session_supervision_pin_failure_retains_open_references");
    let result: Result<()> = async {
        let (sqlite_directory, databases) = callback_visible_databases(&log).await?;
        for (backend, db) in databases {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());

            // Definite database rejection does not close the admitted obligation.
            // Newly published references remain owned until terminal cleanup.
            let activation = TestActivation::new()?.with_runtime()?;
            let new_id = unique(&format!("commit-failure-new-{backend}"));
            let launch = activation.bind(admission(
                &new_id,
                nonterminal_state(
                    &new_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            store.admit_start(&launch).await?;
            let failure = DeferredPinCommitFailure::install(&db, &new_id).await?;
            assert!(
                store
                    .pin_persisted_payloads(&activation.store, &new_id, &activation.payloads)
                    .await
                    .is_err(),
                "{backend}: deferred database commit failure must surface"
            );
            assert_eq!(
                activation.store.live_references()?.len(), activation.payloads.len(),
                "{backend}: admitted open obligation must retain newly-created pins"
            );
            assert_eq!(
                store.get(&new_id).await?.expect("new failure row").payload_pin_state,
                PayloadPinState::Unpinned
            );
            failure.remove(&db).await?;
            for payload in &activation.payloads {
                anyhow::ensure!(matches!(activation.store.cleanup_version(&VersionId::new(&payload.version)?),
                    Err(ActivationStoreError::LiveReferences { .. })));
            }
            let peer_id = unique("rejected-pin-peer");
            store.admit_start(&activation.bind(admission(&peer_id, nonterminal_state(
                &peer_id, 0, DesiredProgress::Progressing, ObservedExecution::Absent,
            )))).await?;
            let peer = store.pin_persisted_payloads(&activation.store, &peer_id, &activation.payloads).await?;
            let mut peer_references = peer.references().to_vec();
            peer_references.sort_by(|a, b| a.reference_id.cmp(&b.reference_id));
            let db = reopen_pin_fixture_database(backend, &sqlite_directory, &db).await?;
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let pins = ActivationStore::open(activation._directory.path())?;
            anyhow::ensure!(store.get(&new_id).await?.context("reopened rejected row")?.payload_pin_state == PayloadPinState::Unpinned);
            anyhow::ensure!(store.release_terminal_payloads(&pins, &new_id).await.is_err());
            let terminal = authorized_terminal_state(&new_id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(store.commit_terminal(&terminal, 0).await?);
            anyhow::ensure!(store.release_terminal_payloads(&pins, &new_id).await? == activation.payloads.len());
            anyhow::ensure!(store.release_terminal_payloads(&pins, &new_id).await? == 0);
            anyhow::ensure!(pins.live_references()? == peer_references);
            let terminal = authorized_terminal_state(&peer_id, 0, ObservedExecution::Absent, TerminalActionKind::Cancel);
            anyhow::ensure!(store.commit_terminal(&terminal, 0).await?);
            anyhow::ensure!(store.release_terminal_payloads(&pins, &peer_id).await? == activation.payloads.len());
            anyhow::ensure!(pins.live_references()?.is_empty());
            for payload in &activation.payloads {
                pins.cleanup_version(&VersionId::new(&payload.version)?)?;
                anyhow::ensure!(!std::path::Path::new(&payload.root).exists());
            }
            log.record(format!("{backend}: rejected SQL pin reopened Unpinned; terminal cleanup without repin preserved peer references; both runtime and agent versions reclaimed"));

            // A crash-adoption retry sees matching preexisting references. Its
            // failed database commit must preserve all open-owned references.
            let activation = TestActivation::new()?;
            let adopted_id = unique(&format!("commit-failure-adopted-{backend}"));
            let launch = activation.bind(admission(
                &adopted_id,
                nonterminal_state(
                    &adopted_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            store.admit_start(&launch).await?;
            store
                .pin_persisted_payloads(&activation.store, &adopted_id, &activation.payloads)
                .await?;
            let session_bind = match db.backend() {
                DatabaseBackend::Sqlite => "?",
                DatabaseBackend::Postgres => "$1",
            };
            sqlx::query(&format!(
                "UPDATE session_obligations SET payload_pin_state = 'unpinned' \
                 WHERE session_id = {session_bind}"
            ))
            .bind(&adopted_id)
            .execute(db.pool())
            .await?;
            let failure = DeferredPinCommitFailure::install(&db, &adopted_id).await?;
            assert!(
                store
                    .pin_persisted_payloads(&activation.store, &adopted_id, &activation.payloads,)
                    .await
                    .is_err()
            );
            assert_eq!(
                activation.store.live_references()?.len(),
                activation.payloads.len(),
                "{backend}: failure must preserve adopted references"
            );
            assert_eq!(
                store.get(&adopted_id).await?.expect("adopted failure row").payload_pin_state,
                PayloadPinState::Unpinned
            );
            failure.remove(&db).await?;
            store
                .pin_persisted_payloads(&activation.store, &adopted_id, &activation.payloads)
                .await?;
            assert_eq!(
                activation.store.live_references()?.len(),
                activation.payloads.len(),
                "{backend}: idempotent adoption retry must not duplicate references"
            );

            // A conflicting second identity is preflighted before the first
            // missing identity is written, leaving the durable row unpinned and
            // no partially-created reference.
            let activation = TestActivation::new()?;
            let conflict_id = unique(&format!("partial-pin-failure-{backend}"));
            let mut launch = activation.bind(admission(
                &conflict_id,
                nonterminal_state(
                    &conflict_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let mut tool_payload = activation.payloads[0].clone();
            tool_payload.component = "tool".to_string();
            launch.launch_capsule.activation_payloads.push(tool_payload.clone());
            store.admit_start(&launch).await?;
            let mut wrong_tool = tool_payload;
            wrong_tool.version = "wrong-tool-version".to_string();
            // The conflicting pin must itself name a real, correctly bound
            // payload; only its immutable identity/capability conflicts with
            // the admitted request. Do not bypass production pin validation.
            wrong_tool.root = activation.store.stage_version(VersionId::new(&wrong_tool.version)?)?
                .commit()?.to_string_lossy().into_owned();
            activation.store.pin_session_obligation_payloads(
                SessionObligationPayloadPinRequest::new(
                    &launch.obligation_id,
                    &launch.launch_capsule.revision,
                    &launch.state,
                    &[wrong_tool],
                    "caller-owned-conflicting-authority",
                ),
            )?;
            assert!(
                store
                    .pin_persisted_payloads(
                        &activation.store,
                        &conflict_id,
                        &launch.launch_capsule.activation_payloads,
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                activation.store.live_references()?.len(),
                1,
                "{backend}: all existing bindings are checked before the first write"
            );
            assert_eq!(
                store.get(&conflict_id).await?.expect("partial failure row").payload_pin_state,
                PayloadPinState::Unpinned
            );
            log.record(format!(
                "{backend}: rejected/adopted pins retained; binding-conflict preflight unchanged"
            ));
            db.pool().close().await;
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_native_default_model_selection_round_trip() -> Result<()> {
    use ah_local_db::LaunchModelSelection;

    let log = TestLog::new("test_session_supervision_native_default_model_selection_round_trip");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            for model in [
                LaunchModelSelection::AgentDefault,
                LaunchModelSelection::Explicit {
                    model: "selected-model".to_string(),
                },
            ] {
                let session_id = unique(&format!("model-selection-{backend}"));
                let mut launch = admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                );
                launch.launch_capsule.model = model.clone();
                launch.launch_capsule.arguments = model
                    .explicit_model()
                    .map(|model| vec!["--model".to_string(), model.to_string()])
                    .unwrap_or_default();
                store.admit_start(&launch).await?;
                let restored =
                    store.get(&session_id).await?.context("read persisted model choice")?;
                assert_eq!(
                    restored.launch_capsule.context("restored capsule")?.model,
                    model
                );
                let serialized = serde_json::to_value(&launch.launch_capsule)?;
                assert_eq!(serialized["model"], serde_json::to_value(&model)?);
            }
            for invalid_model in ["", " "] {
                let session_id = unique(&format!("empty-explicit-model-{backend}"));
                let mut launch = admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                );
                launch.launch_capsule.model = LaunchModelSelection::Explicit {
                    model: invalid_model.to_string(),
                };
                assert!(store.admit_start(&launch).await.is_err());
                assert!(store.get(&session_id).await?.is_none());
            }
            assert!(
                serde_json::from_value::<LaunchModelSelection>(serde_json::json!({
                    "kind": "agent_default", "model": "silently-overridden-model",
                }))
                .is_err()
            );
            log.record(format!(
                "{backend}: explicit/default choices persist; empty explicit models reject"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_legacy_explicit_model_remains_readable() -> Result<()> {
    use ah_local_db::LaunchModelSelection;

    async fn insert_persisted_capsule(
        db: &Database,
        template_session_id: &str,
        capsule: &serde_json::Value,
    ) -> Result<String> {
        // An old writer inserted the old encoding at admission time. Seed that
        // exact persisted shape without disabling the immutable-capsule trigger
        // or asking the current writer to serialize an obsolete representation.
        let session_id = unique("persisted-model-fixture");
        // Persisted-capsule fixtures are never recovery candidates. The
        // PostgreSQL database is shared by the whole suite, and
        // list_recovery_candidates decodes every progressing row it
        // selects: a malformed fixture left as progressing would fail
        // unrelated tests that list candidates. Suspended fixtures stay
        // readable by session id, which is all this test asserts.
        let copied_columns = "org_id, task_id, branch_id, owner_id, launch_surface_id, \
            management_mode, observed_execution, profile_generation, \
            execution_epoch, agent_software, integration_kind, agent_version_constraint, \
            capability_revision, native_session_id, acp_session_id, remote_thread_id, \
            conversation_id, provider_job_id, launch_capsule_revision, activation_payload_identity, \
            payload_pin_state, start_phase, admitted_at, updated_at";
        let binds = match db.backend() {
            DatabaseBackend::Sqlite => ["?", "?", "?", "?", "?", "?"],
            DatabaseBackend::Postgres => ["$1", "$2", "$3", "$4", "$5", "$6"],
        };
        let query = format!(
            "INSERT INTO session_obligations \
             (obligation_id, session_id, launch_capsule_json, start_effect_root_id, \
              payload_release_authority, desired_progress, {copied_columns}) \
             SELECT {}, {}, {}, {}, {}, 'suspended', {copied_columns} FROM session_obligations \
             WHERE session_id = {}",
            binds[0], binds[1], binds[2], binds[3], binds[4], binds[5]
        );
        assert_eq!(
            sqlx::query(&query)
                .bind(unique("persisted-model-obligation"))
                .bind(&session_id)
                .bind(serde_json::to_string(capsule)?)
                .bind(unique("persisted-model-start"))
                .bind(unique("persisted-model-release"))
                .bind(template_session_id)
                .execute(db.pool())
                .await?
                .rows_affected(),
            1,
            "insert exactly one pre-existing capsule fixture"
        );
        Ok(session_id)
    }

    let log = TestLog::new("test_session_supervision_legacy_explicit_model_remains_readable");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session_id = unique(&format!("legacy-explicit-model-{backend}"));
            let launch = admission(
                &session_id,
                nonterminal_state(
                    &session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            );
            store.admit_start(&launch).await?;
            let mut legacy_capsule = serde_json::to_value(&launch.launch_capsule)?;
            legacy_capsule["model"] = serde_json::json!("fixture-model");
            let update = match db.backend() {
                DatabaseBackend::Sqlite => {
                    "UPDATE session_obligations SET launch_capsule_json = ? WHERE session_id = ?"
                }
                DatabaseBackend::Postgres => {
                    "UPDATE session_obligations SET launch_capsule_json = $1 WHERE session_id = $2"
                }
            };
            assert!(
                sqlx::query(update)
                    .bind(serde_json::to_string(&legacy_capsule)?)
                    .bind(&session_id)
                    .execute(db.pool())
                    .await
                    .is_err(),
                "{backend}: changing a current capsule to the legacy encoding stays forbidden"
            );
            assert_eq!(
                store.get(&session_id).await?.context("current capsule remains")?.launch_capsule,
                Some(launch.launch_capsule.clone()),
                "{backend}: the rejected mutation preserves the admitted capsule"
            );
            let legacy_session_id =
                insert_persisted_capsule(&db, &session_id, &legacy_capsule).await?;
            let restored =
                store.get(&legacy_session_id).await?.context("restore old-format obligation")?;
            let restored_capsule = restored.launch_capsule.context("restored legacy capsule")?;
            assert_eq!(
                restored_capsule.model,
                LaunchModelSelection::Explicit {
                    model: "fixture-model".to_string(),
                }
            );
            assert_eq!(
                serde_json::to_value(&restored_capsule)?["model"],
                serde_json::json!({
                    "kind": "explicit", "model": "fixture-model",
                })
            );
            for malformed in [
                serde_json::json!(""),
                serde_json::json!(" "),
                serde_json::Value::Null,
                serde_json::json!({"kind": "explicit", "model": ""}),
                serde_json::json!({"kind": "explicit"}),
                serde_json::json!({"kind": "unknown"}),
                serde_json::json!({"kind": "agent_default", "model": "hidden-override"}),
            ] {
                legacy_capsule["model"] = malformed;
                let malformed_session_id =
                    insert_persisted_capsule(&db, &session_id, &legacy_capsule).await?;
                assert!(
                    store.get(&malformed_session_id).await.is_err(),
                    "{backend}: invalid old or new model must fail closed"
                );
            }
            log.record(format!(
                "{backend}: old explicit model restores; malformed persisted choices reject"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// SS-1 and `specs/Agent-Session-Supervision.md` section 3.1, rule 7: the
/// obligation of a launch that allocates its own workspace is committed, naming
/// the branch, before the workspace exists; its provisional capsule is replaced
/// exactly once by the final one, by compare-and-swap, before any fence or pin
/// depends on it, and the retention guard (`open_obligation_*`) names the
/// branch for exactly as long as the obligation is open.
#[tokio::test]
async fn test_session_supervision_workspace_intent_capsule_binds_once_before_any_fence()
-> Result<()> {
    let log = TestLog::new(
        "test_session_supervision_workspace_intent_capsule_binds_once_before_any_fence",
    );
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            let session_id = unique(&format!("workspace-intent-{backend}"));
            let branch = format!("branch-{}", unique("intent"));

            // The intent: the obligation names the branch, the capsule is
            // provisional (the working directory is the source directory).
            let mut provisional = activation.bind(admission(
                &session_id,
                nonterminal_state(
                    &session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            provisional.branch_id = Some(branch.clone());
            provisional.owner_id = Some(branch.clone());
            provisional.launch_capsule.revision = format!("capsule:{session_id}:provisional");
            provisional.launch_capsule.working_directory = "/source/project".to_string();
            provisional.launch_capsule.arguments = Vec::new();
            provisional
                .launch_capsule
                .policy_settings
                .insert("workspaceBinding".to_string(), "provisional".to_string());
            let provisional_revision = provisional.launch_capsule.revision.clone();
            let admitted = store.admit_start(&provisional).await?;
            assert_eq!(admitted.branch_id.as_deref(), Some(branch.as_str()));
            assert_eq!(admitted.start_phase, StartPhase::Planned);

            // The retention guard names the branch while the obligation is open.
            assert!(
                SessionObligationStore::open_obligation_names_branch(db.pool(), &branch).await?,
                "{backend}: an open obligation protects the branch it names"
            );
            assert!(
                !SessionObligationStore::open_obligation_names_branch(db.pool(), "branch-other")
                    .await?
            );
            assert!(
                SessionObligationStore::open_obligation_branch_ids(db.pool())
                    .await?
                    .contains(&branch)
            );

            // The final capsule: the realized working directory and command.
            let mut final_admission = provisional.clone();
            final_admission.launch_capsule.revision = format!("capsule:{session_id}:final");
            final_admission.launch_capsule.working_directory = "/branches/workspace".to_string();
            final_admission.launch_capsule.arguments = vec![
                "launch".to_string(),
                "--cwd".to_string(),
                "/branches/workspace".to_string(),
            ];
            final_admission
                .launch_capsule
                .policy_settings
                .insert("workspaceBinding".to_string(), "bound".to_string());
            // The capability is probed in the launcher's environment, which
            // exists only now: the final admission may carry a different one.
            final_admission.capability_revision = "capability:probed".to_string();
            final_admission.agent_version_constraint = "=9.9.9".to_string();

            // Refused: another branch, another runtime payload, a stale
            // expected revision. None of them changes the stored capsule.
            let mut other_branch = final_admission.clone();
            other_branch.branch_id = Some("branch-other".to_string());
            other_branch.owner_id = Some("branch-other".to_string());
            assert!(
                store.bind_launch_capsule(&provisional_revision, &other_branch).await.is_err(),
                "{backend}: binding cannot move the obligation to another branch"
            );
            let mut other_payload = final_admission.clone();
            other_payload.launch_capsule.activation_payloads[0].version = "agent-v2".to_string();
            assert!(
                store.bind_launch_capsule(&provisional_revision, &other_payload).await.is_err(),
                "{backend}: binding cannot change the runtime payload"
            );
            assert!(
                store
                    .bind_launch_capsule("capsule:not-the-provisional", &final_admission)
                    .await
                    .is_err(),
                "{backend}: the swap is conditional on the provisional revision"
            );
            let unchanged = store.get(&session_id).await?.context("obligation")?;
            assert_eq!(
                unchanged.launch_capsule.as_ref(),
                Some(&provisional.launch_capsule)
            );

            // The bind replaces the capsule, nothing else, and replays.
            let bound = store.bind_launch_capsule(&provisional_revision, &final_admission).await?;
            assert_eq!(
                bound.launch_capsule.as_ref(),
                Some(&final_admission.launch_capsule)
            );
            assert_eq!(
                bound.capability_revision.as_deref(),
                Some("capability:probed"),
                "{backend}: the bind records the probed capability"
            );
            assert_eq!(bound.agent_version_constraint.as_deref(), Some("=9.9.9"));
            assert_eq!(bound.obligation_id, admitted.obligation_id);
            assert_eq!(bound.branch_id, admitted.branch_id);
            assert_eq!(bound.start_phase, StartPhase::Planned);
            assert_eq!(bound.revision, admitted.revision + 1);
            let replayed =
                store.bind_launch_capsule(&provisional_revision, &final_admission).await?;
            assert_eq!(
                replayed.revision, bound.revision,
                "{backend}: an exact replay writes nothing"
            );

            // Pins and the allocation fence follow the final capsule, and the
            // fence closes the swap for good.
            let receipt = store
                .pin_persisted_payloads(&activation.store, &session_id, &activation.payloads)
                .await?;
            let (_, fence) = store.issue_allocation_fence(&final_admission, Some(&receipt)).await?;
            assert!(fence.is_some());
            let mut later = final_admission.clone();
            later.launch_capsule.revision = format!("capsule:{session_id}:later");
            assert!(
                store
                    .bind_launch_capsule(&final_admission.launch_capsule.revision, &later)
                    .await
                    .is_err(),
                "{backend}: no capsule swap once an allocation fence exists"
            );

            // A terminal obligation no longer protects its branch.
            let closed_session = unique(&format!("workspace-intent-closed-{backend}"));
            let closed_branch = format!("branch-{}", unique("closed"));
            let mut closed = activation.bind(admission(
                &closed_session,
                nonterminal_state(
                    &closed_session,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            closed.branch_id = Some(closed_branch.clone());
            closed.owner_id = Some(closed_branch.clone());
            store.admit_start(&closed).await?;
            assert!(
                SessionObligationStore::open_obligation_names_branch(db.pool(), &closed_branch)
                    .await?
            );
            let terminal = authorized_terminal_state(
                &closed_session,
                0,
                ObservedExecution::Absent,
                TerminalActionKind::Cancel,
            );
            assert!(store.commit_terminal(&terminal, 0).await?);
            assert!(
                !SessionObligationStore::open_obligation_names_branch(db.pool(), &closed_branch)
                    .await?,
                "{backend}: a terminal obligation releases the branch to the ordinary reapers"
            );
            assert!(
                !SessionObligationStore::open_obligation_branch_ids(db.pool())
                    .await?
                    .contains(&closed_branch)
            );
            log.record(format!(
                "{backend}: workspace intent binds once, retention guard follows"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// Agent Session Supervision SS-17, "Write-once": a recorded native session
/// id is never replaced. On both backends: an obligation admitted with no
/// native session id records the first one offered; the same id again changes
/// nothing (and does not advance `revision`); a different id is refused as a
/// conflict and the recorded one stays; an id admitted with the obligation is
/// held the same way; a session with no obligation records nothing.
#[tokio::test]
async fn test_session_supervision_native_session_id_is_write_once() -> Result<()> {
    let log = TestLog::new("test_session_supervision_native_session_id_is_write_once");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session_id = unique(&format!("native-id-{backend}"));
            let state = nonterminal_state(
                &session_id,
                1,
                DesiredProgress::Progressing,
                ObservedExecution::Absent,
            );
            let mut unnamed = admission(&session_id, state);
            unnamed.native_identities.native_session_id = None;
            let admitted = store.admit_start(&unnamed).await?;
            assert_eq!(
                admitted.native_identities.native_session_id, None,
                "{backend}"
            );

            let first = "0b5f3c1e-8d2a-4c47-9e61-2f7a9d4b8c10";
            let second = "7d4e2a90-1c3b-4f58-a6d7-e9b0c1f2a3d4";
            assert_eq!(
                store.record_native_session_id(&session_id, first).await?,
                ah_local_db::NativeSessionIdRecording::Recorded,
                "{backend}: the first id is recorded"
            );
            let recorded = store.get(&session_id).await?.context("the obligation")?;
            assert_eq!(
                recorded.native_identities.native_session_id.as_deref(),
                Some(first)
            );
            assert!(
                recorded.revision > admitted.revision,
                "{backend}: recording advances revision"
            );

            assert_eq!(
                store.record_native_session_id(&session_id, first).await?,
                ah_local_db::NativeSessionIdRecording::AlreadyRecorded,
                "{backend}: the same id again is idempotent"
            );
            let again = store.get(&session_id).await?.context("the obligation")?;
            assert_eq!(
                again.revision, recorded.revision,
                "{backend}: nothing changed"
            );

            let refused = store.record_native_session_id(&session_id, second).await;
            assert!(
                matches!(refused, Err(ah_local_db::Error::Conflict(_))),
                "{backend}: a different id must be refused as a conflict: {refused:?}"
            );
            let kept = store.get(&session_id).await?.context("the obligation")?;
            assert_eq!(
                kept.native_identities.native_session_id.as_deref(),
                Some(first),
                "{backend}: the recorded id stays"
            );
            assert_eq!(
                kept.revision, recorded.revision,
                "{backend}: a refusal writes nothing"
            );

            // An id admitted with the obligation is recorded the same way.
            let admitted_id = unique(&format!("native-id-admitted-{backend}"));
            let named = store
                .admit_start(&admission(
                    &admitted_id,
                    nonterminal_state(
                        &admitted_id,
                        1,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let named_id = named.native_identities.native_session_id.clone().context("named")?;
            assert_eq!(
                store.record_native_session_id(&admitted_id, &named_id).await?,
                ah_local_db::NativeSessionIdRecording::AlreadyRecorded
            );
            assert!(matches!(
                store.record_native_session_id(&admitted_id, second).await,
                Err(ah_local_db::Error::Conflict(_))
            ));

            assert!(store.record_native_session_id(&session_id, "").await.is_err());
            assert!(
                store.record_native_session_id(&unique("no-obligation"), first).await.is_err(),
                "{backend}: a session with no obligation records nothing"
            );
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_obligation_store_round_trip() -> Result<()> {
    let log = TestLog::new("test_session_supervision_obligation_store_round_trip");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            assert_recovery_index_contract(backend, &db).await?;
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            for desired in DesiredProgress::ALL {
                for observed in ObservedExecution::ALL {
                    let session_id = unique(&format!("roundtrip-{backend}"));
                    let state = if desired == DesiredProgress::Terminal {
                        terminal_state(&session_id, 7, observed)
                    } else {
                        nonterminal_state(&session_id, 7, desired, observed)
                    };
                    let expected_capsule = capsule(&format!("capsule:{session_id}:3"));
                    let stored = store.admit_start(&admission(&session_id, state.clone())).await?;
                    assert_eq!(stored.state.as_ref(), Some(&state), "{}", log.hint());
                    assert_eq!(stored.launch_capsule.as_ref(), Some(&expected_capsule));
                    assert_eq!(stored.profile_generation, 3);
                    assert_eq!(stored.execution_epoch, 7);
                    assert_eq!(
                        stored.prerequisite.as_ref().map(|proof| proof.ready_generation),
                        Some(4)
                    );
                }
            }

            for proof in [
                CompletionProof::ProviderTerminalJob {
                    proof_id: unique("provider-terminal-proof"),
                    job_identity: unique("provider-job"),
                    execution_epoch: 7,
                },
                CompletionProof::NativeFinalResult {
                    proof_id: unique("native-final-proof"),
                    native_identity: unique("native-result"),
                    execution_epoch: 7,
                },
            ] {
                let session_id = unique(&format!("terminal-proof-{backend}"));
                let mut state = nonterminal_state(
                    &session_id,
                    7,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                );
                state.transition_desired_progress(
                    DesiredProgress::Terminal,
                    Some(TerminalTransitionEvidence::Completion {
                        acceptance: completion_acceptance_with_proof(&session_id, 7, proof),
                    }),
                )?;
                let stored = store.admit_start(&admission(&session_id, state.clone())).await?;
                assert_eq!(stored.state, Some(state));
            }

            for action_kind in TerminalActionKind::ALL {
                for observed in ObservedExecution::ALL {
                    let session_id = unique(&format!("terminal-action-{backend}"));
                    let state = authorized_terminal_state(&session_id, 7, observed, action_kind);
                    let stored = store.admit_start(&admission(&session_id, state.clone())).await?;
                    assert_eq!(stored.state, Some(state));
                }
            }

            for cause in RecoveryCause::ALL {
                let session_id = unique(&format!("recovery-{backend}"));
                let state = nonterminal_state(
                    &session_id,
                    2,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                );
                let row = store.admit_start(&admission(&session_id, state)).await?;
                let claim =
                    store.claim_recovery(&session_id, 2, &unique("owner"), 60, cause).await?;
                let authority = claim.authority.expect("eligible recovery claim");
                let recovered = store.get(&session_id).await?.expect("claimed obligation");
                assert_eq!(recovered.execution_epoch, 3);
                assert_eq!(recovered.recovery_cause, Some(cause));
                let update = RecoveryStatusUpdate {
                    cause: Some(cause),
                    attempt: recovered.recovery_attempt,
                    backoff_exponent: 5,
                    next_recovery_at: Some("2099-01-01T00:00:00.000Z".to_string()),
                    instruction_id: Some(unique("instruction")),
                    request_disposition: Some("accepted".to_string()),
                    provider_response_identity: Some(unique("provider-response")),
                    blocked: Some(BlockedRecovery {
                        kind: BlockedRecoveryKind::ProviderUnavailable,
                        public_reason: "temporary provider outage".to_string(),
                        retryable: true,
                        automatic_attempts_exhausted: false,
                    }),
                };
                let updated = store
                    .update_recovery_status(&session_id, &authority, recovered.revision, &update)
                    .await?;
                assert_eq!(updated.recovery_backoff_exponent, 5);
                assert_eq!(updated.blocked_recovery, update.blocked);
                assert_eq!(updated.observed_execution(), ObservedExecution::Blocked);
                assert!(row.launch_capsule.is_some());
            }

            let secret_session = unique(&format!("secret-rejection-{backend}"));
            let mut unsafe_admission = admission(
                &secret_session,
                nonterminal_state(
                    &secret_session,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            );
            unsafe_admission.launch_capsule.credential_references = vec!["raw-api-key".to_string()];
            assert!(store.admit_start(&unsafe_admission).await.is_err());
            assert!(store.get(&secret_session).await?.is_none());

            let mut unsafe_capsules = Vec::new();
            for (label, arguments) in [
                ("separate-api-key", vec!["--api-key", "raw-value"]),
                ("inline-token", vec!["--token=raw-value"]),
                (
                    "separate-header",
                    vec!["--header", "Authorization: Bearer raw-value"],
                ),
                (
                    "inline-header",
                    vec!["--header=Proxy-Authorization: Basic raw-value"],
                ),
                ("compact-header", vec!["-HX-Api-Key: raw-value"]),
                ("positional-bearer", vec!["Bearer raw-value"]),
                ("split-positional-basic", vec!["Basic", "raw-value"]),
                ("compact-user-password", vec!["-uuser:password"]),
                (
                    "environment-option",
                    vec!["--env", "OPENAI_API_KEY=raw-value"],
                ),
                ("environment-assignment", vec!["OPENAI_API_KEY=raw-value"]),
                (
                    "query-credential",
                    vec!["https://provider.invalid/run?access_token=raw-value"],
                ),
                (
                    "url-user-info",
                    vec!["https://user:password@provider.invalid/run"],
                ),
                (
                    "encoded-url-user-info",
                    vec!["https://user%3Apassword@provider.invalid/run"],
                ),
                (
                    "encoded-query-name",
                    vec!["https://provider.invalid/run?access_%74oken=raw-value"],
                ),
            ] {
                let mut candidate = capsule(&format!("capsule:redaction:{label}"));
                candidate.arguments = arguments.into_iter().map(str::to_string).collect();
                unsafe_capsules.push((label, candidate));
            }
            let mut disguised_policy = capsule("capsule:redaction:disguised-policy");
            disguised_policy.policy_settings.insert(
                "headers".to_string(),
                "Authorization: Bearer raw-value".to_string(),
            );
            unsafe_capsules.push(("disguised-policy", disguised_policy));
            let mut nested_policy = capsule("capsule:redaction:nested-policy");
            nested_policy.policy_settings.insert(
                "transport".to_string(),
                r#"{"headers":{"Authorization":"Bearer raw-value"}}"#.to_string(),
            );
            unsafe_capsules.push(("nested-policy", nested_policy));
            let mut nested_auth = capsule("capsule:redaction:nested-auth");
            nested_auth.policy_settings.insert(
                "transport".to_string(),
                r#"{"auth":{"scheme":"Basic","credentials":"user:password"}}"#.to_string(),
            );
            unsafe_capsules.push(("nested-auth", nested_auth));
            let mut nested_argument = capsule("capsule:redaction:nested-argument");
            nested_argument.arguments =
                vec![r#"{"metadata":"{\"apiKey\":\"raw-secret\"}"}"#.to_string()];
            unsafe_capsules.push(("nested-argument", nested_argument));
            let encoded_credential =
                serde_json::to_string(&serde_json::to_string(r#"{"apiKey":"raw-secret"}"#)?)?;
            let mut double_encoded = capsule("capsule:redaction:double-encoded");
            double_encoded.arguments = vec![encoded_credential];
            unsafe_capsules.push(("double-encoded", double_encoded));
            let mut malformed_embedded = capsule("capsule:redaction:malformed-embedded");
            malformed_embedded.arguments = vec![r#"{"apiKey":"raw-secret""#.to_string()];
            unsafe_capsules.push(("malformed-embedded", malformed_embedded));
            let mut excessive_depth = capsule("capsule:redaction:excessive-depth");
            excessive_depth.arguments =
                vec![format!("{}\"ordinary\"{}", "[".repeat(24), "]".repeat(24))];
            unsafe_capsules.push(("excessive-depth", excessive_depth));
            let mut oversized_embedded = capsule("capsule:redaction:oversized-embedded");
            oversized_embedded.arguments = vec![format!("[\"{}\"]", "x".repeat(70_000))];
            unsafe_capsules.push(("oversized-embedded", oversized_embedded));
            let mut raw_sensitive_policy = capsule("capsule:redaction:raw-sensitive-policy");
            raw_sensitive_policy
                .policy_settings
                .insert("client_secret".to_string(), "raw-value".to_string());
            unsafe_capsules.push(("raw-sensitive-policy", raw_sensitive_policy));
            let mut invalid_environment = capsule("capsule:redaction:invalid-environment");
            invalid_environment.environment_key_allowlist = vec!["TOKEN=raw-value".to_string()];
            unsafe_capsules.push(("invalid-environment", invalid_environment));
            let mut duplicate_environment = capsule("capsule:redaction:duplicate-environment");
            duplicate_environment.environment_key_allowlist =
                vec!["PATH".to_string(), "PATH".to_string()];
            unsafe_capsules.push(("duplicate-environment", duplicate_environment));
            let mut empty_reference = capsule("capsule:redaction:empty-reference");
            empty_reference.credential_references = vec!["secret://".to_string()];
            unsafe_capsules.push(("empty-reference", empty_reference));
            let mut malformed_digest = capsule("capsule:redaction:malformed-digest");
            malformed_digest.sandbox_policy_digest = "sha256:short".to_string();
            unsafe_capsules.push(("malformed-digest", malformed_digest));
            let mut uppercase_digest = capsule("capsule:redaction:uppercase-digest");
            uppercase_digest.approval_policy_digest = format!("sha256:{}", "A".repeat(64));
            unsafe_capsules.push(("uppercase-digest", uppercase_digest));
            let mut disguised_digest = capsule("capsule:redaction:disguised-digest");
            disguised_digest.policy_settings.insert(
                "command_digest".to_string(),
                "sha256:not-a-digest".to_string(),
            );
            unsafe_capsules.push(("disguised-digest", disguised_digest));
            for (label, unsafe_capsule) in unsafe_capsules {
                let unsafe_session = unique(&format!("redaction-{label}-{backend}"));
                let mut unsafe_admission = admission(
                    &unsafe_session,
                    nonterminal_state(
                        &unsafe_session,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                );
                unsafe_admission.launch_capsule = unsafe_capsule;
                assert!(
                    store.admit_start(&unsafe_admission).await.is_err(),
                    "redaction bypass '{label}' must fail closed"
                );
                assert!(store.get(&unsafe_session).await?.is_none());
            }

            let safe_reference_session = unique(&format!("safe-reference-{backend}"));
            let mut safe_reference_admission = admission(
                &safe_reference_session,
                nonterminal_state(
                    &safe_reference_session,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            );
            safe_reference_admission.launch_capsule.arguments = vec![
                "--api-key=secret://provider/key".to_string(),
                "--token".to_string(),
                "env://OPENAI_API_KEY".to_string(),
                "--header".to_string(),
                "Authorization: Bearer credential-ref:provider-account".to_string(),
                "--env".to_string(),
                "OPENAI_API_KEY=vault://provider/key".to_string(),
                "Bearer".to_string(),
                "credential-ref:provider-account".to_string(),
                "-ucredential-ref:provider-user".to_string(),
                "https://provider.invalid/run?access_%74oken=secret%3A%2F%2Fprovider%2Fkey"
                    .to_string(),
                r#"{"metadata":{"label":"ordinary"}}"#.to_string(),
                r#"{"metadata":{"apiKey":"secret://provider/key"}}"#.to_string(),
                "-h".to_string(),
            ];
            safe_reference_admission.launch_capsule.policy_settings.insert(
                "headers".to_string(),
                "Authorization: Bearer credential-ref:provider-account".to_string(),
            );
            store
                .admit_start(&safe_reference_admission)
                .await
                .context("safe nested JSON and credential references must be admitted")?;

            let immutable_session = unique(&format!("immutable-{backend}"));
            let row = store
                .admit_start(&admission(
                    &immutable_session,
                    nonterminal_state(
                        &immutable_session,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let mutation = sqlx::query(
                "UPDATE session_obligations SET launch_capsule_json = '{}' WHERE session_id = ?",
            )
            .bind(&immutable_session)
            .execute(db.pool())
            .await;
            assert!(
                mutation.is_err(),
                "capsule trigger must reject mutation: {}",
                log.hint()
            );
            assert_eq!(
                store.get(&immutable_session).await?.expect("row").launch_capsule,
                row.launch_capsule
            );
            log.record(format!(
                "{backend}: state/cause/redaction/immutability parity passed"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailAt {
    Never,
    Allocate,
    Spawn,
    Acknowledge,
}

struct FaultInjectedStart {
    store: SessionObligationStore,
    session_id: String,
    fail_at: FailAt,
    verify_reservation_before_allocate: bool,
}

struct SuppliedIdentityStart {
    store: SessionObligationStore,
    session_id: String,
    allocation: AllocatedStart,
    identity: ExecutionIdentity,
}

#[async_trait]
impl StartEffects for SuppliedIdentityStart {
    async fn allocate(&mut self, _key: &str) -> ah_local_db::Result<AllocatedStart> {
        let durable = self.store.get(&self.session_id).await?.expect("allocating row");
        assert_eq!(durable.start_phase, StartPhase::Allocating);
        let fence = durable.allocation_fence.as_ref().expect("durable allocation fence");
        assert!(fence.is_consumed());
        assert!(fence.is_outstanding());
        Ok(self.allocation.clone())
    }

    async fn spawn(
        &mut self,
        _key: &str,
        _allocation: &AllocatedStart,
        _capsule: &RedactedLaunchCapsule,
    ) -> ah_local_db::Result<ExecutionIdentity> {
        let durable = self.store.get(&self.session_id).await?.expect("launching row");
        assert_eq!(durable.start_phase, StartPhase::Launching);
        Ok(self.identity.clone())
    }

    async fn acknowledge(
        &mut self,
        _key: &str,
        _execution: &ExecutionIdentity,
    ) -> ah_local_db::Result<()> {
        Ok(())
    }
}

fn base_execution_identity(session_id: &str, allocation: &AllocatedStart) -> ExecutionIdentity {
    ExecutionIdentity {
        execution_id: allocation.execution_id.clone(),
        runner_manifest_id: format!("manifest:{session_id}"),
        native_execution_id: None,
        process_id: None,
        process_birth_identity: None,
        unix_process_group_id: None,
        unix_cgroup_id: None,
        vm_id: allocation.vm_id.clone(),
        container_id: allocation.container_id.clone(),
        windows_creation_time: None,
        windows_job_object_id: None,
        executor_id: allocation.executor_id.clone(),
        daemon_boot_id: format!("daemon-boot:{session_id}"),
        host_boot_id: format!("host-boot:{session_id}"),
        execution_started_at: "2026-09-03T00:00:00.000Z".to_string(),
    }
}

#[async_trait]
impl StartEffects for FaultInjectedStart {
    async fn allocate(&mut self, _key: &str) -> ah_local_db::Result<AllocatedStart> {
        if self.verify_reservation_before_allocate {
            let durable = self.store.get(&self.session_id).await?.expect("allocating row");
            assert_eq!(durable.start_phase, StartPhase::Allocating);
            assert!(durable.allocated_execution_id.is_none());
            assert!(durable.launch_fence.is_none());
            let fence = durable.allocation_fence.as_ref().expect("durable allocation fence");
            assert!(fence.is_consumed());
            assert!(fence.is_outstanding());
        }
        if self.fail_at == FailAt::Allocate {
            return Err(ah_local_db::Error::generic("injected allocation failure"));
        }
        Ok(AllocatedStart {
            execution_id: format!("execution:{}", self.session_id),
            executor_id: "executor-a".to_string(),
            vm_id: None,
            container_id: Some(format!("container:{}", self.session_id)),
        })
    }

    async fn spawn(
        &mut self,
        _key: &str,
        allocation: &AllocatedStart,
        _capsule: &RedactedLaunchCapsule,
    ) -> ah_local_db::Result<ExecutionIdentity> {
        let durable = self.store.get(&self.session_id).await?.expect("launching row");
        assert_eq!(durable.start_phase, StartPhase::Launching);
        if self.fail_at == FailAt::Spawn {
            return Err(ah_local_db::Error::generic("injected spawn failure"));
        }
        Ok(ExecutionIdentity {
            execution_id: allocation.execution_id.clone(),
            runner_manifest_id: format!("manifest:{}", self.session_id),
            native_execution_id: None,
            process_id: Some(4242),
            process_birth_identity: Some("boot-a:4242:17".to_string()),
            unix_process_group_id: Some(4242),
            unix_cgroup_id: Some(format!("ah/{}", self.session_id)),
            vm_id: allocation.vm_id.clone(),
            container_id: allocation.container_id.clone(),
            windows_creation_time: None,
            windows_job_object_id: None,
            executor_id: allocation.executor_id.clone(),
            daemon_boot_id: "daemon-boot-a".to_string(),
            host_boot_id: "host-boot-a".to_string(),
            execution_started_at: "2026-09-03T00:00:00.000Z".to_string(),
        })
    }

    async fn acknowledge(
        &mut self,
        _key: &str,
        _execution: &ExecutionIdentity,
    ) -> ah_local_db::Result<()> {
        let durable = self.store.get(&self.session_id).await?.expect("pre-ack row");
        assert_eq!(durable.start_phase, StartPhase::Launching);
        if self.fail_at == FailAt::Acknowledge {
            return Err(ah_local_db::Error::generic(
                "injected acknowledgement failure",
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn test_session_supervision_start_intent_precedes_spawn() -> Result<()> {
    let log = TestLog::new("test_session_supervision_start_intent_precedes_spawn");
    let result: Result<()> = async {
        let (_sqlite_directory, databases) = callback_visible_databases(&log).await?;
        for (backend, db) in databases {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            for fail_at in [
                FailAt::Allocate,
                FailAt::Spawn,
                FailAt::Acknowledge,
                FailAt::Never,
            ] {
                let session_id = unique(&format!("start-order-{backend}"));
                let admission = activation.bind(admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ));
                let receipt = pin_start_payloads(&store, &activation, &admission).await?;
                let planned = store.get(&session_id).await?.expect("committed planned row");
                assert_eq!(planned.start_phase, StartPhase::Planned);
                assert!(planned.allocated_execution_id.is_none());
                assert!(planned.launch_fence.is_none());
                let mut effects = FaultInjectedStart {
                    store: store.clone(),
                    session_id: session_id.clone(),
                    fail_at,
                    verify_reservation_before_allocate: true,
                };
                let outcome = store
                    .start_managed(&admission, Some(&receipt), &mut effects)
                    .await;
                let durable = store.get(&session_id).await?.expect("write-ahead obligation");
                match fail_at {
                    FailAt::Allocate => {
                        assert!(outcome.is_err());
                        assert_eq!(durable.start_phase, StartPhase::Allocating);
                        let fence = durable
                            .allocation_fence
                            .as_ref()
                            .expect("ambiguous allocation fence");
                        assert!(fence.is_consumed());
                        assert!(fence.is_outstanding());
                    }
                    FailAt::Spawn | FailAt::Acknowledge => {
                        assert!(outcome.is_err());
                        assert_eq!(durable.start_phase, StartPhase::Launching);
                        let fence = durable.launch_fence.as_ref().expect("durable launch fence");
                        assert!(fence.is_consumed());
                        assert!(fence.is_outstanding());
                    }
                    FailAt::Never => {
                        assert!(outcome.is_ok());
                        assert_eq!(durable.start_phase, StartPhase::Live);
                        assert!(
                            !durable
                                .launch_fence
                                .as_ref()
                                .expect("resolved launch fence")
                                .is_outstanding()
                        );
                        assert!(durable.execution_identity.is_some());
                    }
                }
            }

            for label in ["unix", "container", "vm", "windows"] {
                let session_id = unique(&format!("identity-{label}-{backend}"));
                let mut allocation = AllocatedStart {
                    execution_id: format!("execution:{session_id}"),
                    executor_id: "executor-a".to_string(),
                    vm_id: None,
                    container_id: None,
                };
                match label {
                    "container" => {
                        allocation.container_id = Some(format!("container:{session_id}"));
                    }
                    "vm" => allocation.vm_id = Some(format!("vm:{session_id}")),
                    _ => {}
                }
                let mut identity = base_execution_identity(&session_id, &allocation);
                match label {
                    "unix" => {
                        identity.process_id = Some(4242);
                        identity.process_birth_identity = Some("boot:4242:17".to_string());
                        identity.unix_process_group_id = Some(4242);
                        identity.unix_cgroup_id = Some(format!("ah/{session_id}"));
                    }
                    "windows" => {
                        identity.process_id = Some(5252);
                        identity.process_birth_identity =
                            Some("windows-creation:133801632000000000".to_string());
                        identity.windows_creation_time =
                            Some("133801632000000000".to_string());
                        identity.windows_job_object_id = Some(format!("job:{session_id}"));
                    }
                    "container" | "vm" => {}
                    other => unreachable!("unknown identity fixture {other}"),
                }
                let expected = identity.clone();
                let admission = activation.bind(admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ));
                let receipt = pin_start_payloads(&store, &activation, &admission).await?;
                let mut effects = SuppliedIdentityStart {
                    store: store.clone(),
                    session_id: session_id.clone(),
                    allocation,
                    identity,
                };
                let stored = store
                    .start_managed(&admission, Some(&receipt), &mut effects)
                    .await?;
                assert_eq!(stored.execution_identity.as_ref(), Some(&expected));
                assert_eq!(
                    store
                        .get(&session_id)
                        .await?
                        .expect("identity round trip")
                        .execution_identity,
                    Some(expected),
                    "{label} stable identity must round-trip exactly"
                );
            }

            for label in [
                "empty-execution",
                "empty-manifest",
                "empty-executor",
                "empty-daemon-boot",
                "empty-host-boot",
                "empty-started-at",
                "no-substrate",
                "bare-pid-birth",
                "pid-without-birth",
                "birth-without-pid",
                "zero-pid",
                "zero-pgid",
                "unix-without-process",
                "windows-creation-only",
                "windows-job-only",
                "windows-without-process",
                "mixed-platform",
                "empty-birth",
                "empty-cgroup",
                "empty-vm",
                "empty-container",
                "empty-windows-creation",
                "empty-windows-job",
                "allocation-mixed-substrate",
            ] {
                let session_id = unique(&format!("invalid-identity-{label}-{backend}"));
                let mut allocation = AllocatedStart {
                    execution_id: format!("execution:{session_id}"),
                    executor_id: "executor-a".to_string(),
                    vm_id: None,
                    container_id: Some(format!("container:{session_id}")),
                };
                let mut identity = base_execution_identity(&session_id, &allocation);
                match label {
                    "empty-execution" => {
                        allocation.execution_id.clear();
                        identity.execution_id.clear();
                    }
                    "empty-manifest" => identity.runner_manifest_id.clear(),
                    "empty-executor" => {
                        allocation.executor_id.clear();
                        identity.executor_id.clear();
                    }
                    "empty-daemon-boot" => identity.daemon_boot_id.clear(),
                    "empty-host-boot" => identity.host_boot_id.clear(),
                    "empty-started-at" => identity.execution_started_at.clear(),
                    "no-substrate" => {
                        allocation.container_id = None;
                        identity.container_id = None;
                    }
                    "bare-pid-birth" => {
                        allocation.container_id = None;
                        identity.container_id = None;
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                    }
                    "pid-without-birth" => identity.process_id = Some(42),
                    "birth-without-pid" => {
                        identity.process_birth_identity = Some("birth:42".to_string());
                    }
                    "zero-pid" => {
                        identity.process_id = Some(0);
                        identity.process_birth_identity = Some("birth:0".to_string());
                    }
                    "zero-pgid" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                        identity.unix_process_group_id = Some(0);
                    }
                    "unix-without-process" => identity.unix_process_group_id = Some(42),
                    "windows-creation-only" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                        identity.windows_creation_time = Some("creation:42".to_string());
                    }
                    "windows-job-only" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                        identity.windows_job_object_id = Some("job:42".to_string());
                    }
                    "windows-without-process" => {
                        identity.windows_creation_time = Some("creation:42".to_string());
                        identity.windows_job_object_id = Some("job:42".to_string());
                    }
                    "mixed-platform" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                        identity.unix_process_group_id = Some(42);
                        identity.windows_creation_time = Some("creation:42".to_string());
                        identity.windows_job_object_id = Some("job:42".to_string());
                    }
                    "empty-birth" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some(String::new());
                    }
                    "empty-cgroup" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                        identity.unix_cgroup_id = Some(String::new());
                    }
                    "empty-vm" => {
                        allocation.vm_id = Some(String::new());
                        identity.vm_id = Some(String::new());
                    }
                    "empty-container" => {
                        allocation.container_id = Some(String::new());
                        identity.container_id = Some(String::new());
                    }
                    "empty-windows-creation" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                        identity.windows_creation_time = Some(String::new());
                        identity.windows_job_object_id = Some("job:42".to_string());
                    }
                    "empty-windows-job" => {
                        identity.process_id = Some(42);
                        identity.process_birth_identity = Some("birth:42".to_string());
                        identity.windows_creation_time = Some("creation:42".to_string());
                        identity.windows_job_object_id = Some(String::new());
                    }
                    "allocation-mixed-substrate" => {
                        allocation.vm_id = Some("vm:mixed".to_string());
                        identity.vm_id = Some("vm:mixed".to_string());
                    }
                    other => unreachable!("unknown invalid identity fixture {other}"),
                }
                let mut effects = SuppliedIdentityStart {
                    store: store.clone(),
                    session_id: session_id.clone(),
                    allocation,
                    identity,
                };
                let admission = activation.bind(admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ));
                let receipt = pin_start_payloads(&store, &activation, &admission).await?;
                assert!(
                    store
                        .start_managed(&admission, Some(&receipt), &mut effects)
                        .await
                        .is_err(),
                    "invalid identity combination '{label}' must fail closed"
                );
                assert!(
                    store
                        .get(&session_id)
                        .await?
                        .expect("durable failed launch")
                        .execution_identity
                        .is_none()
                );
            }
            log.record(format!(
                "{backend}: start faults and exact Unix/VM/container/Windows identity matrices passed"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_allocation_fence_one_shot_and_terminal_exclusion() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_allocation_fence_one_shot_and_terminal_exclusion");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            let session_id = unique(&format!("allocation-fence-{backend}"));
            let launch_admission = activation.bind(admission(
                &session_id,
                nonterminal_state(
                    &session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let receipt = pin_start_payloads(&store, &activation, &launch_admission).await?;

            let (allocating, first_fence) =
                store.issue_allocation_fence(&launch_admission, Some(&receipt)).await?;
            let first_fence = first_fence.expect("first allocation fence");
            assert_eq!(allocating.start_phase, StartPhase::Allocating);
            assert!(!first_fence.is_consumed());
            assert!(first_fence.is_outstanding());
            let (_, repeated_fence) =
                store.issue_allocation_fence(&launch_admission, Some(&receipt)).await?;
            assert_eq!(repeated_fence.as_ref(), Some(&first_fence));

            let terminal = authorized_terminal_state(
                &session_id,
                0,
                ObservedExecution::Absent,
                TerminalActionKind::Cancel,
            );
            assert!(
                !store.commit_terminal(&terminal, 0).await?,
                "an issued allocation fence must exclude terminal publication"
            );

            let consumed = store.consume_allocation_fence(&launch_admission, &first_fence).await?;
            let durable_fence =
                consumed.allocation_fence.as_ref().expect("consumed allocation fence");
            assert!(durable_fence.is_consumed());
            assert!(durable_fence.is_outstanding());
            assert!(
                store.consume_allocation_fence(&launch_admission, &first_fence).await.is_err(),
                "a second process must not consume the same allocation fence"
            );
            assert!(
                !store
                    .list_recovery_candidates(100)
                    .await?
                    .iter()
                    .any(|candidate| candidate.session_id == session_id),
                "an ambiguous allocation cannot enter ordinary recovery"
            );
            assert!(
                !store
                    .claim_recovery(
                        &session_id,
                        0,
                        "allocation-fence-test-owner",
                        30,
                        RecoveryCause::AgentCrash,
                    )
                    .await?
                    .claimed(),
                "an ambiguous allocation cannot advance its execution epoch"
            );
            assert!(!store.commit_terminal(&terminal, 0).await?);

            let wrong_proof = AllocationFenceAbsenceProof::new(
                first_fence.execution_epoch() + 1,
                "workspace-provider-absence",
                format!("sha256:wrong-allocation-proof-{session_id}"),
            )?;
            assert!(
                store
                    .resolve_allocation_fence_absent(&launch_admission, &first_fence, &wrong_proof,)
                    .await
                    .is_err(),
                "absence evidence for another epoch must fail closed"
            );
            let proof = AllocationFenceAbsenceProof::new(
                first_fence.execution_epoch(),
                "workspace-provider-absence",
                format!("sha256:allocation-proof-{session_id}"),
            )?;
            let resolved = store
                .resolve_allocation_fence_absent(&launch_admission, &first_fence, &proof)
                .await?;
            assert_eq!(resolved.start_phase, StartPhase::Planned);
            assert!(
                !resolved
                    .allocation_fence
                    .as_ref()
                    .expect("resolved allocation fence")
                    .is_outstanding()
            );
            assert!(
                store.issue_allocation_fence(&launch_admission, Some(&receipt)).await.is_err(),
                "the same execution epoch must not mint a second allocation nonce"
            );
            assert!(store.commit_terminal(&terminal, 0).await?);

            // A generic callback error is not evidence that its effect was
            // absent. It must retain the same consumed reservation on retry.
            let error_session_id = unique(&format!("allocation-error-{backend}"));
            let error_admission = activation.bind(admission(
                &error_session_id,
                nonterminal_state(
                    &error_session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let error_receipt = pin_start_payloads(&store, &activation, &error_admission).await?;
            let callback_count = Arc::new(AtomicU64::new(0));
            let calls = callback_count.clone();
            let allocation_error = store
                .authorize_first_allocation(
                    &error_admission,
                    Some(&error_receipt),
                    move |_effect_id| async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Err::<(AllocatedStart, ()), _>(ah_local_db::Error::generic(
                            "allocator returned an untyped error",
                        ))
                    },
                )
                .await;
            assert!(allocation_error.is_err());
            assert_eq!(callback_count.load(Ordering::SeqCst), 1);
            let ambiguous = store.get(&error_session_id).await?.expect("ambiguous allocation row");
            assert_eq!(ambiguous.start_phase, StartPhase::Allocating);
            let ambiguous_fence =
                ambiguous.allocation_fence.as_ref().expect("ambiguous allocation fence");
            assert!(ambiguous_fence.is_consumed());
            assert!(ambiguous_fence.is_outstanding());
            let retry = store
                .authorize_first_allocation(
                    &error_admission,
                    Some(&error_receipt),
                    |_effect_id| async move {
                        panic!("consumed allocation fence must prevent callback replay");
                        #[allow(unreachable_code)]
                        Ok::<(AllocatedStart, ()), ah_local_db::Error>((
                            AllocatedStart {
                                execution_id: String::new(),
                                executor_id: String::new(),
                                vm_id: None,
                                container_id: None,
                            },
                            (),
                        ))
                    },
                )
                .await;
            assert!(retry.is_err());
            assert_eq!(callback_count.load(Ordering::SeqCst), 1);
            log.record(format!(
                "{backend}: allocation reservation was one-shot, lock-free, and proof-gated"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// Task-Completion-Criteria.md TCC-AREQ6: a launch that published no live
/// identity (macOS and Windows until M4m/M4w) leaves its consumed fence
/// outstanding, so `commit_terminal` refuses the authorized action
/// `complete` that a met completion check carries. The executor, which
/// reaped the launcher, resolves the session's own outstanding fence without
/// the admission record (`resolve_current_launch_fence_absent`); the commit
/// then wins. The resolution is bound to the fence's epoch, and a session
/// with no outstanding fence has nothing to resolve.
#[tokio::test]
async fn test_tcc_an_outstanding_launch_fence_is_resolved_for_a_completion() -> Result<()> {
    let log = TestLog::new("test_tcc_an_outstanding_launch_fence_is_resolved_for_a_completion");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            let session_id = unique(&format!("tcc-fence-{backend}"));
            let launch_admission = activation.bind(admission(
                &session_id,
                nonterminal_state(
                    &session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let receipt = pin_start_payloads(&store, &activation, &launch_admission).await?;
            store
                .authorize_first_allocation(&launch_admission, Some(&receipt), |effect_id| async move {
                    Ok((
                        AllocatedStart {
                            execution_id: effect_id,
                            executor_id: "tcc-fence-executor".to_string(),
                            vm_id: None,
                            container_id: None,
                        },
                        (),
                    ))
                })
                .await?;
            let (_, fence) = store.issue_launch_fence(&launch_admission).await?;
            store.consume_launch_fence(&launch_admission, &fence).await?;
            let complete = authorized_terminal_state(
                &session_id,
                0,
                ObservedExecution::Absent,
                TerminalActionKind::Complete,
            );
            assert!(
                !store.commit_terminal(&complete, 0).await?,
                "{backend}: the outstanding fence refuses `complete`, as it refuses any terminal record"
            );

            let wrong_epoch =
                LaunchFenceAbsenceProof::new(fence.execution_epoch() + 1, "executor-reaped-launcher", "check:1")?;
            assert!(
                store
                    .resolve_current_launch_fence_absent(&session_id, &wrong_epoch)
                    .await
                    .is_err(),
                "{backend}: a proof for another epoch resolves nothing"
            );
            let proof =
                LaunchFenceAbsenceProof::new(fence.execution_epoch(), "executor-reaped-launcher", "check:1")?;
            let resolved = store
                .resolve_current_launch_fence_absent(&session_id, &proof)
                .await?
                .expect("the outstanding fence is resolved");
            assert!(!resolved.launch_fence.as_ref().expect("fence").is_outstanding());
            assert_eq!(
                store.resolve_current_launch_fence_absent(&session_id, &proof).await?,
                None,
                "{backend}: a resolved fence leaves nothing to resolve"
            );
            assert!(
                store.commit_terminal(&complete, 0).await?,
                "{backend}: with the fence resolved, `complete` commits"
            );
            let terminal = store.get(&session_id).await?.expect("obligation");
            assert_eq!(terminal.desired_progress(), DesiredProgress::Terminal);
            log.record(format!("{backend}: an outstanding fence was resolved for `complete`"));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_launch_fence_one_shot_and_terminal_exclusion() -> Result<()> {
    let log = TestLog::new("test_session_supervision_launch_fence_one_shot_and_terminal_exclusion");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let activation = TestActivation::new()?;
            let session_id = unique(&format!("launch-fence-{backend}"));
            let launch_admission = activation.bind(admission(
                &session_id,
                nonterminal_state(
                    &session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let receipt = pin_start_payloads(&store, &activation, &launch_admission).await?;
            store
                .authorize_first_allocation(
                    &launch_admission,
                    Some(&receipt),
                    |effect_id| async move {
                    Ok((
                        AllocatedStart {
                            execution_id: effect_id,
                            executor_id: "launch-fence-test-executor".to_string(),
                            vm_id: None,
                            container_id: Some("launch-fence-test-container".to_string()),
                        },
                        (),
                    ))
                    },
                )
                .await?;

            let (_, first_fence) = store.issue_launch_fence(&launch_admission).await?;
            let (_, repeated_fence) = store.issue_launch_fence(&launch_admission).await?;
            assert_eq!(first_fence, repeated_fence);
            assert!(!first_fence.is_consumed());
            assert!(first_fence.is_outstanding());

            let terminal = authorized_terminal_state(
                &session_id,
                0,
                ObservedExecution::Absent,
                TerminalActionKind::Cancel,
            );
            assert!(
                !store.commit_terminal(&terminal, 0).await?,
                "an issued fence must exclude terminal publication"
            );

            let consumed = store
                .consume_launch_fence(&launch_admission, &first_fence)
                .await?;
            let durable_fence = consumed.launch_fence.as_ref().expect("consumed launch fence");
            assert!(durable_fence.is_consumed());
            assert!(durable_fence.is_outstanding());
            assert!(
                store
                    .consume_launch_fence(&launch_admission, &repeated_fence)
                    .await
                    .is_err(),
                "a second process must not consume the same fence"
            );
            assert!(
                !store.commit_terminal(&terminal, 0).await?,
                "an ambiguous consumed-before-spawn fence must remain non-terminal"
            );

            // This models the exec-replace crash window: the durable row is
            // recoverable even though no post-exec acknowledgement can run.
            let crash_row = store.get(&session_id).await?.expect("crash-window row");
            assert_eq!(crash_row.start_phase, StartPhase::Launching);
            assert_eq!(
                crash_row.launch_fence.as_ref().map(|fence| fence.nonce()),
                Some(first_fence.nonce())
            );

            let proof = LaunchFenceAbsenceProof::new(
                first_fence.execution_epoch(),
                "container-runtime-absence",
                format!("sha256:absence-proof-{session_id}"),
            )?;
            let resolved = store
                .resolve_launch_fence_absent(&launch_admission, &first_fence, &proof)
                .await?;
            assert!(
                !resolved
                    .launch_fence
                    .as_ref()
                    .expect("resolved launch fence")
                    .is_outstanding()
            );
            assert!(store.commit_terminal(&terminal, 0).await?);

            let live_session_id = unique(&format!("launch-fence-live-{backend}"));
            let live_admission = activation.bind(admission(
                &live_session_id,
                nonterminal_state(
                    &live_session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let live_receipt = pin_start_payloads(&store, &activation, &live_admission).await?;
            let (_, allocation) = store
                .authorize_first_allocation(
                    &live_admission,
                    Some(&live_receipt),
                    |effect_id| async move {
                        let allocation = AllocatedStart {
                            execution_id: effect_id,
                            executor_id: "launch-fence-live-executor".to_string(),
                            vm_id: Some("launch-fence-live-vm".to_string()),
                            container_id: None,
                        };
                        Ok((allocation.clone(), allocation))
                    },
                )
                .await?;
            let allocation = allocation.expect("first live allocation output");
            let (_, live_fence) = store.issue_launch_fence(&live_admission).await?;
            store.consume_launch_fence(&live_admission, &live_fence).await?;
            let mut mismatched_identity = base_execution_identity(&live_session_id, &allocation);
            mismatched_identity.vm_id = Some("substituted-vm".to_string());
            assert!(
                store
                    .acknowledge_launch_live(
                        &live_admission,
                        &live_fence,
                        &mismatched_identity,
                    )
                    .await
                    .is_err(),
                "{backend}: acknowledgement must preserve the allocated substrate identity"
            );
            let identity = base_execution_identity(&live_session_id, &allocation);
            let live = store
                .acknowledge_launch_live(&live_admission, &live_fence, &identity)
                .await?;
            assert_eq!(live.start_phase, StartPhase::Live);
            assert_eq!(live.execution_identity, Some(identity));
            assert!(
                !live
                    .launch_fence
                    .as_ref()
                    .expect("live launch fence")
                    .is_outstanding()
            );
            assert!(
                store
                    .acknowledge_launch_live(&live_admission, &live_fence, &mismatched_identity)
                    .await
                    .is_err(),
                "{backend}: a resolved fence must reject duplicate acknowledgement"
            );
            log.record(format!(
                "{backend}: one-shot fence excluded terminal, required absence proof, and bound live acknowledgement"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_claim_compare_and_swap() -> Result<()> {
    let log = TestLog::new("test_session_supervision_claim_compare_and_swap");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session_id = unique(&format!("claim-{backend}"));
            store
                .admit_start(&admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        9,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            assert!(
                store
                    .list_recovery_candidates(100)
                    .await?
                    .iter()
                    .any(|candidate| candidate.session_id == session_id),
                "new open obligation must be selected for startup recovery: {}",
                log.hint()
            );
            let (left, right) = tokio::join!(
                store.claim_recovery(&session_id, 9, "supervisor-left", 60, RecoveryCause::AgentCrash),
                store.claim_recovery(&session_id, 9, "supervisor-right", 60, RecoveryCause::AgentCrash),
            );
            let left = left?;
            let right = right?;
            assert_eq!(
                usize::from(left.claimed()) + usize::from(right.claimed()),
                1,
                "{}",
                log.hint()
            );
            let authority = left
                .authority
                .or(right.authority)
                .expect("one claimant must receive publication authority");
            assert_eq!(authority.execution_epoch, 10);
            assert_eq!(authority.claim_epoch, 1);
            assert_eq!(authority.recovery_attempt, 1);
            assert_eq!(authority.recovery_cause, RecoveryCause::AgentCrash);
            assert!(matches!(
                authority.owner_id.as_str(),
                "supervisor-left" | "supervisor-right"
            ));
            let claimed_row = store.get(&session_id).await?.expect("claimed row");
            assert_eq!(claimed_row.execution_epoch, authority.execution_epoch);
            assert_eq!(claimed_row.claim_epoch, authority.claim_epoch);
            assert_eq!(claimed_row.revision, authority.obligation_revision);
            assert_eq!(
                claimed_row.claim_owner_id.as_deref(),
                Some(authority.owner_id.as_str())
            );
            let mut wrong_revision = authority.clone();
            wrong_revision.obligation_revision += 1;
            let mut wrong_execution_epoch = authority.clone();
            wrong_execution_epoch.execution_epoch += 1;
            let mut wrong_claim_epoch = authority.clone();
            wrong_claim_epoch.claim_epoch += 1;
            let mut wrong_fence_owner = authority.clone();
            wrong_fence_owner.owner_id = "other-supervisor".to_string();
            let mut wrong_lease = authority.clone();
            wrong_lease.lease_deadline = "2099-01-01T00:00:00.001Z".to_string();
            let mut wrong_cause = authority.clone();
            wrong_cause.recovery_cause = RecoveryCause::ProviderDisconnect;
            let mut wrong_attempt = authority.clone();
            wrong_attempt.recovery_attempt += 1;
            for (label, altered) in [
                ("revision", wrong_revision),
                ("execution-epoch", wrong_execution_epoch),
                ("claim-epoch", wrong_claim_epoch),
                ("owner", wrong_fence_owner),
                ("exact-lease", wrong_lease),
                ("cause", wrong_cause),
                ("attempt", wrong_attempt),
            ] {
                let before = store.get(&session_id).await?.expect("fenced row before attempt");
                let before_attempts = recovery_attempt_count(&db, &session_id).await?;
                let altered_cause = altered.recovery_cause;
                assert!(
                    store
                        .record_recovery_attempt(
                            &session_id,
                            &altered,
                            altered_cause,
                            &unique(&format!("wrong-{label}-attempt")),
                            None,
                        )
                        .await
                        .is_err(),
                    "altered {label} claim predicate must fail closed"
                );
                assert_eq!(
                    recovery_attempt_count(&db, &session_id).await?,
                    before_attempts,
                    "altered {label} must insert zero recovery-attempt rows"
                );
                assert_eq!(
                    store.get(&session_id).await?.expect("fenced row after attempt"),
                    before,
                    "altered {label} must mutate zero obligation fields"
                );
            }
            let stale_epoch = store
                .claim_recovery(&session_id, 9, "stale-epoch", 60, RecoveryCause::AgentCrash)
                .await?;
            assert!(!stale_epoch.claimed());
            assert!(stale_epoch.authority.is_none());

            assert!(
                !store
                    .list_recovery_candidates(100)
                    .await?
                    .iter()
                    .any(|candidate| candidate.session_id == session_id),
                "leased obligation must not be selected by periodic recovery"
            );

            let mut wrong_owner = authority.clone();
            wrong_owner.owner_id = "losing-supervisor".to_string();
            assert!(
                store
                    .record_recovery_attempt(
                        &session_id,
                        &wrong_owner,
                        RecoveryCause::AgentCrash,
                        &unique("wrong-owner-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            let publication = RecoveryStatusUpdate {
                cause: Some(RecoveryCause::AgentCrash),
                attempt: 1,
                backoff_exponent: 0,
                next_recovery_at: None,
                instruction_id: Some(unique("claimed-instruction")),
                request_disposition: Some("planned".to_string()),
                provider_response_identity: None,
                blocked: None,
            };
            for invalid in [
                RecoveryStatusUpdate {
                    cause: None,
                    ..publication.clone()
                },
                RecoveryStatusUpdate {
                    cause: Some(RecoveryCause::ProviderDisconnect),
                    ..publication.clone()
                },
                RecoveryStatusUpdate {
                    attempt: 0,
                    ..publication.clone()
                },
                RecoveryStatusUpdate {
                    attempt: authority.recovery_attempt + 1,
                    ..publication.clone()
                },
            ] {
                assert!(
                    store
                        .update_recovery_status(
                            &session_id,
                            &authority,
                            authority.obligation_revision,
                            &invalid,
                        )
                        .await
                        .is_err(),
                    "claim cause/attempt mutation must fail closed"
                );
            }
            assert_eq!(
                store.get(&session_id).await?.expect("unchanged claimed row"),
                claimed_row,
                "rejected recovery publications must not mutate durable claim state"
            );
            let mut altered_cause_authority = authority.clone();
            altered_cause_authority.recovery_cause = RecoveryCause::ProviderDisconnect;
            assert!(
                store
                    .record_recovery_attempt(
                        &session_id,
                        &altered_cause_authority,
                        RecoveryCause::ProviderDisconnect,
                        &unique("altered-cause-authority-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            let mut altered_attempt_authority = authority.clone();
            altered_attempt_authority.recovery_attempt += 1;
            assert!(
                store
                    .record_recovery_attempt(
                        &session_id,
                        &altered_attempt_authority,
                        RecoveryCause::AgentCrash,
                        &unique("altered-number-authority-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            assert!(
                store
                    .update_recovery_status(
                        &session_id,
                        &wrong_owner,
                        claimed_row.revision,
                        &publication,
                    )
                    .await
                    .is_err()
            );
            let mut stale_claim = authority.clone();
            stale_claim.claim_epoch -= 1;
            assert!(
                store
                    .record_recovery_attempt(
                        &session_id,
                        &stale_claim,
                        RecoveryCause::AgentCrash,
                        &unique("stale-claim-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            record_crash_evidence(&store, &session_id).await?;
            let attempt = store
                .record_recovery_attempt(
                    &session_id,
                    &authority,
                    RecoveryCause::AgentCrash,
                    &unique("winning-attempt"),
                    Some(&crash_instruction(&session_id, authority.recovery_attempt, None)),
                )
                .await?;
            assert_eq!(attempt.execution_epoch, authority.execution_epoch);
            let published = store
                .update_recovery_status(
                    &session_id,
                    &authority,
                    claimed_row.revision,
                    &publication,
                )
                .await?;
            assert_eq!(published.recovery_instruction_id, publication.instruction_id);

            let terminal = terminal_state(
                &session_id,
                authority.execution_epoch,
                ObservedExecution::Recovering,
            );
            assert!(store.commit_terminal(&terminal, authority.claim_epoch).await?);
            assert!(!store.commit_terminal(&terminal, authority.claim_epoch).await?);
            assert!(
                store
                    .update_recovery_status(
                        &session_id,
                        &authority,
                        authority.obligation_revision,
                        &publication,
                    )
                    .await
                    .is_err(),
                "terminal state must revoke recovery publication authority"
            );
            let terminal_before_attempt = store.get(&session_id).await?.expect("terminal row");
            let terminal_attempts = recovery_attempt_count(&db, &session_id).await?;
            assert!(
                store
                    .record_recovery_attempt(
                        &session_id,
                        &authority,
                        RecoveryCause::AgentCrash,
                        &unique("post-terminal-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                recovery_attempt_count(&db, &session_id).await?,
                terminal_attempts
            );
            assert_eq!(
                store.get(&session_id).await?.expect("terminal row after attempt"),
                terminal_before_attempt
            );
            assert!(
                !store
                    .claim_recovery(
                        &session_id,
                        authority.execution_epoch,
                        "after-terminal",
                        60,
                        RecoveryCause::UnexpectedTermination,
                    )
                    .await?
                    .claimed()
            );
            let persisted = store.get(&session_id).await?.expect("terminal row");
            assert_eq!(persisted.desired_progress(), DesiredProgress::Terminal);
            assert_eq!(persisted.state, Some(terminal));
            assert_eq!(persisted.claim_owner_id, None);
            assert_eq!(persisted.claim_lease_deadline, None);

            let invalid_lease_session = unique(&format!("invalid-lease-{backend}"));
            store
                .admit_start(&admission(
                    &invalid_lease_session,
                    nonterminal_state(
                        &invalid_lease_session,
                        2,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            for invalid_lease in [0, -1, MAX_RECOVERY_LEASE_SECONDS + 1] {
                assert!(
                    store
                        .claim_recovery(
                            &invalid_lease_session,
                            2,
                            "invalid-lease-supervisor",
                            invalid_lease,
                            RecoveryCause::AgentCrash,
                        )
                        .await
                        .is_err()
                );
            }

            let live_session = unique(&format!("live-claim-{backend}"));
            store
                .admit_start(&admission(
                    &live_session,
                    nonterminal_state(
                        &live_session,
                        3,
                        DesiredProgress::Progressing,
                        ObservedExecution::Live,
                    ),
                ))
                .await?;
            assert!(
                !store
                    .claim_recovery(
                        &live_session,
                        3,
                        "live-row-supervisor",
                        60,
                        RecoveryCause::AgentCrash,
                    )
                    .await?
                    .claimed()
            );

            let expiry_session = unique(&format!("publication-expiry-{backend}"));
            store
                .admit_start(&admission(
                    &expiry_session,
                    nonterminal_state(
                        &expiry_session,
                        3,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let expiry_authority = store
                .claim_recovery(
                    &expiry_session,
                    3,
                    "expiry-supervisor",
                    60,
                    RecoveryCause::RunnerLoss,
                )
                .await?
                .authority
                .expect("expiry claim");
            let expired_authority =
                expire_claim_lease(&db, &expiry_session, &expiry_authority).await?;
            assert!(
                store
                    .update_recovery_status(
                        &expiry_session,
                        &expired_authority,
                        expiry_authority.obligation_revision,
                        &RecoveryStatusUpdate {
                            cause: Some(RecoveryCause::RunnerLoss),
                            attempt: expiry_authority.recovery_attempt,
                            request_disposition: Some("late".to_string()),
                            ..Default::default()
                        },
                    )
                    .await
                    .is_err(),
                "database-time lease expiry must revoke recovery status publication"
            );

            let delayed_session = unique(&format!("not-due-{backend}"));
            store
                .admit_start(&admission(
                    &delayed_session,
                    nonterminal_state(
                        &delayed_session,
                        4,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let delayed_authority = store
                .claim_recovery(
                    &delayed_session,
                    4,
                    "delayed-supervisor",
                    60,
                    RecoveryCause::ProviderDisconnect,
                )
                .await?
                .authority
                .expect("initial delayed claim");
            let delayed_row = store.get(&delayed_session).await?.expect("delayed row");
            let delayed_update = RecoveryStatusUpdate {
                cause: Some(RecoveryCause::ProviderDisconnect),
                attempt: delayed_row.recovery_attempt,
                backoff_exponent: 1,
                next_recovery_at: Some("2099-01-01T00:00:00.000Z".to_string()),
                ..Default::default()
            };
            let delayed_updated = store
                .update_recovery_status(
                    &delayed_session,
                    &delayed_authority,
                    delayed_row.revision,
                    &delayed_update,
                )
                .await?;
            let expired_delayed = expire_claim_lease(&db, &delayed_session, &delayed_authority).await?;
            let expired_before_attempt =
                store.get(&delayed_session).await?.expect("expired claimed row");
            let expired_attempts = recovery_attempt_count(&db, &delayed_session).await?;
            assert!(
                store
                    .record_recovery_attempt(
                        &delayed_session,
                        &expired_delayed,
                        RecoveryCause::ProviderDisconnect,
                        &unique("expired-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                recovery_attempt_count(&db, &delayed_session).await?,
                expired_attempts
            );
            assert_eq!(
                store.get(&delayed_session).await?.expect("expired row after attempt"),
                expired_before_attempt
            );
            assert!(
                store
                    .update_recovery_status(
                        &delayed_session,
                        &expired_delayed,
                        delayed_updated.revision,
                        &delayed_update,
                    )
                    .await
                    .is_err()
            );
            assert!(
                !store
                    .claim_recovery(
                        &delayed_session,
                        delayed_authority.execution_epoch,
                        "too-early-supervisor",
                        60,
                        RecoveryCause::ProviderDisconnect,
                    )
                    .await?
                    .claimed()
            );

            let blocked_session = unique(&format!("blocked-claim-{backend}"));
            store
                .admit_start(&admission(
                    &blocked_session,
                    nonterminal_state(
                        &blocked_session,
                        5,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let blocked_authority = store
                .claim_recovery(
                    &blocked_session,
                    5,
                    "blocked-supervisor",
                    60,
                    RecoveryCause::ProviderDisconnect,
                )
                .await?
                .authority
                .expect("initial blocked claim");
            let blocked_row = store.get(&blocked_session).await?.expect("blocked row");
            let blocked_update = RecoveryStatusUpdate {
                cause: Some(RecoveryCause::ProviderDisconnect),
                attempt: blocked_row.recovery_attempt,
                blocked: Some(BlockedRecovery {
                    kind: BlockedRecoveryKind::ProviderUnavailable,
                    public_reason: "operator action required".to_string(),
                    retryable: false,
                    automatic_attempts_exhausted: true,
                }),
                ..Default::default()
            };
            store
                .update_recovery_status(
                    &blocked_session,
                    &blocked_authority,
                    blocked_row.revision,
                    &blocked_update,
                )
                .await?;
            expire_claim_lease(&db, &blocked_session, &blocked_authority).await?;
            assert!(
                !store
                    .claim_recovery(
                        &blocked_session,
                        blocked_authority.execution_epoch,
                        "blocked-retry-supervisor",
                        60,
                        RecoveryCause::ProviderDisconnect,
                    )
                    .await?
                    .claimed()
            );

            let reclaimed_session = unique(&format!("expired-reclaim-{backend}"));
            store
                .admit_start(&admission(
                    &reclaimed_session,
                    nonterminal_state(
                        &reclaimed_session,
                        6,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let old_authority = store
                .claim_recovery(
                    &reclaimed_session,
                    6,
                    "old-supervisor",
                    60,
                    RecoveryCause::AgentCrash,
                )
                .await?
                .authority
                .expect("old claim");
            let expired_authority = expire_claim_lease(&db, &reclaimed_session, &old_authority).await?;
            assert!(
                store
                    .record_recovery_attempt(
                        &reclaimed_session,
                        &expired_authority,
                        RecoveryCause::AgentCrash,
                        &unique("expired-owner-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            let new_authority = store
                .claim_recovery(
                    &reclaimed_session,
                    old_authority.execution_epoch,
                    "new-supervisor",
                    60,
                    RecoveryCause::AgentCrash,
                )
                .await?
                .authority
                .expect("expired claim must be reclaimable");
            assert_eq!(new_authority.execution_epoch, old_authority.execution_epoch + 1);
            assert_eq!(new_authority.claim_epoch, old_authority.claim_epoch + 1);
            let reclaimed_before_stale = store
                .get(&reclaimed_session)
                .await?
                .expect("reclaimed row before stale attempt");
            let reclaimed_attempts = recovery_attempt_count(&db, &reclaimed_session).await?;
            assert!(
                store
                    .record_recovery_attempt(
                        &reclaimed_session,
                        &old_authority,
                        RecoveryCause::AgentCrash,
                        &unique("stale-owner-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                recovery_attempt_count(&db, &reclaimed_session).await?,
                reclaimed_attempts
            );
            assert_eq!(
                store
                    .get(&reclaimed_session)
                    .await?
                    .expect("reclaimed row after stale attempt"),
                reclaimed_before_stale
            );
            store
                .record_recovery_attempt(
                    &reclaimed_session,
                    &new_authority,
                    RecoveryCause::AgentCrash,
                    &unique("new-owner-attempt"),
                    None,
                )
                .await?;

            let cancellation_session = unique(&format!("cancellation-race-{backend}"));
            store
                .admit_start(&admission(
                    &cancellation_session,
                    nonterminal_state(
                        &cancellation_session,
                        4,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let cancellation = authorized_terminal_state(
                &cancellation_session,
                4,
                ObservedExecution::Absent,
                TerminalActionKind::Cancel,
            );
            let (recovery, cancelled) = tokio::join!(
                store.claim_recovery(
                    &cancellation_session,
                    4,
                    "cancellation-race-supervisor",
                    60,
                    RecoveryCause::SupervisorRestart,
                ),
                store.commit_terminal(&cancellation, 0),
            );
            let recovery = recovery?;
            let cancelled = cancelled?;
            let cancellation_authority = recovery.authority.clone();
            let (expected_state, expected_claim_epoch, expected_recovery_attempt) =
                match (recovery.authority, cancelled) {
                    (None, true) => (cancellation, 0, 0),
                    (Some(authority), false) => {
                        assert_eq!(authority.execution_epoch, 5);
                        let after_claim = authorized_terminal_state(
                            &cancellation_session,
                            authority.execution_epoch,
                            ObservedExecution::Recovering,
                            TerminalActionKind::Cancel,
                        );
                        assert!(
                            store
                                .commit_terminal(&after_claim, authority.claim_epoch)
                                .await?
                        );
                        (after_claim, authority.claim_epoch, 1)
                    }
                    outcome => panic!("illegal recovery/cancellation CAS outcome: {outcome:?}"),
                };
            let cancelled_row = store.get(&cancellation_session).await?.expect("cancelled row");
            let cancelled_state = cancelled_row
                .state
                .as_ref()
                .expect("managed cancellation state");
            assert_eq!(cancelled_state.desired_progress(), DesiredProgress::Terminal);
            assert_eq!(cancelled_state, &expected_state);
            assert_eq!(cancelled_row.claim_epoch, expected_claim_epoch);
            assert_eq!(cancelled_row.recovery_attempt, expected_recovery_attempt);
            assert_eq!(cancelled_row.claim_owner_id, None);
            assert_eq!(cancelled_row.claim_lease_deadline, None);
            assert!(!store.commit_terminal(&expected_state, expected_claim_epoch).await?);
            let cancellation_attempts = recovery_attempt_count(&db, &cancellation_session).await?;
            let cancellation_before_attempt = cancelled_row.clone();
            let revoked_authority = cancellation_authority.unwrap_or(RecoveryClaimAuthority {
                execution_epoch: cancelled_row.execution_epoch,
                claim_epoch: 1,
                recovery_attempt: 1,
                recovery_cause: RecoveryCause::SupervisorRestart,
                owner_id: "cancellation-race-supervisor".to_string(),
                lease_deadline: "2099-01-01T00:00:00.000Z".to_string(),
                obligation_revision: cancelled_row.revision,
            });
            assert!(
                store
                    .record_recovery_attempt(
                        &cancellation_session,
                        &revoked_authority,
                        RecoveryCause::SupervisorRestart,
                        &unique("post-cancellation-attempt"),
                        None,
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                recovery_attempt_count(&db, &cancellation_session).await?,
                cancellation_attempts
            );
            assert_eq!(
                store
                    .get(&cancellation_session)
                    .await?
                    .expect("cancelled row after attempt"),
                cancellation_before_attempt
            );
            let post_terminal_claim = store
                .claim_recovery(
                    &cancellation_session,
                    cancelled_row.execution_epoch,
                    "post-terminal-supervisor",
                    60,
                    RecoveryCause::SupervisorRestart,
                )
                .await?;
            assert!(!post_terminal_claim.claimed());
            assert!(post_terminal_claim.authority.is_none());
            assert!(
                !store
                    .list_recovery_candidates(100)
                    .await?
                    .iter()
                    .any(|candidate| candidate.session_id == cancellation_session)
            );
            log.record(format!(
                "{backend}: eligibility, bounded lease, epoch/owner fencing, expiry, and terminal races passed"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

fn legacy_session(id: &str, status: &str) -> SessionRecord {
    SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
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
        pid_agent: Some(999),
        status: status.to_string(),
        log_path: None,
        workspace_path: None,
        started_at: "2026-09-03T00:00:00.000Z".to_string(),
        ended_at: (status == "completed").then(|| "2026-09-03T01:00:00.000Z".to_string()),
        agent_config: None,
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// Create and return an org this fixture exclusively owns.
///
/// `classify_legacy_sessions` deliberately classifies EVERY session in the
/// caller's org — that is the migration's contract, and the cutover has no
/// smaller unit to work on. A fixture that asserts an exact classified count
/// therefore must not sit in the default org: the `just` test target hands the
/// whole run ONE ephemeral PostgreSQL database, and other suites seed sessions
/// into org zero there (`ah-local-db`'s own
/// `session_delivery_operations::tests::postgres_claim_crash_recovery_quarantines_ambiguity_and_finalizes_once`
/// seeds eight). Sharing org zero made the exact count depend on scheduling
/// order rather than on the classifier. Owning an org keeps the assertion
/// exact — the only form that can still catch an over- or under-classifying
/// migration — without weakening it or changing production semantics.
///
/// `sessions.org_id` carries a foreign key to `orgs(id)`, so the row has to
/// exist before any session can reference it; this mirrors the org-seeding
/// helpers already used by the OT* and tenant-to-org suites.
async fn owned_org(db: &Database, backend: &str) -> Result<TenantContext> {
    let id = uuid::Uuid::new_v4().to_string();
    let sql = if backend == "postgres" {
        "INSERT INTO orgs (id, name, slug) VALUES ($1::uuid, $2, $3)"
    } else {
        "INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)"
    };
    sqlx::query(sql)
        .bind(&id)
        .bind(&id)
        .bind(&id)
        .execute(db.pool())
        .await
        .with_context(|| format!("seed fixture-owned org on {backend}"))?;
    Ok(TenantContext::new(ah_local_db::TenantId::new(id)?))
}

#[tokio::test]
async fn test_session_supervision_legacy_migration_fail_closed() -> Result<()> {
    let log = TestLog::new("test_session_supervision_legacy_migration_fail_closed");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let tenant = owned_org(&db, backend).await?;
            let sessions = SessionStore::new(db.pool(), &tenant);
            let completed_id = unique(&format!("legacy-completed-{backend}"));
            let running_id = unique(&format!("legacy-running-{backend}"));
            sessions.insert(&legacy_session(&completed_id, "completed")).await?;
            sessions.insert(&legacy_session(&running_id, "running")).await?;
            let obligations = SessionObligationStore::new(db.pool(), &tenant);
            assert_eq!(obligations.classify_legacy_sessions().await?, 2);
            let completed = obligations.get(&completed_id).await?.expect("legacy terminal");
            assert_eq!(
                completed.management_mode,
                ObligationManagementMode::LegacyTerminal
            );
            assert_eq!(completed.desired_progress(), DesiredProgress::Terminal);
            let running = obligations.get(&running_id).await?.expect("legacy unmanaged");
            assert_eq!(
                running.management_mode,
                ObligationManagementMode::LegacyUnmanaged
            );
            assert_eq!(running.desired_progress(), DesiredProgress::Suspended);
            assert!(!running.is_automatic_recovery_candidate());
            assert!(
                !obligations
                    .claim_recovery(
                        &running_id,
                        0,
                        "must-not-claim",
                        60,
                        RecoveryCause::SupervisorRestart,
                    )
                    .await?
                    .claimed()
            );
            assert_eq!(obligations.classify_legacy_sessions().await?, 0);
            log.record(format!(
                "{backend}: legacy terminal preserved; live projection fail-closed"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// NI-OD5 / SS-2: a `stopped` or `interrupted` session is DORMANT, not over.
/// Both are in `SessionStatus::is_terminal`'s set because no further event of
/// that execution arrives, but "neither ends the session or closes the
/// obligation" (`specs/Agent-Session-Supervision.md` §2.1; SS-6), so
/// the legacy classifier must not turn either into a closed
/// (`legacy_terminal`, `desired_progress = terminal`) obligation: that is a
/// status string standing in for completion proof, which SS-2 forbids. The
/// outcome statuses and both resource-axis statuses stay closed.
///
/// Real SQLite and PostgreSQL databases and the real classifier; no mocks.
#[tokio::test]
async fn test_session_supervision_lost_execution_legacy_classification_never_closes() -> Result<()>
{
    let log =
        TestLog::new("test_session_supervision_lost_execution_legacy_classification_never_closes");
    let result: Result<()> = async {
        // (status, the obligation is closed)
        let statuses = [
            ("running", false),
            ("paused", false),
            ("stopping", false),
            ("stopped", false),
            ("interrupted", false),
            ("completed", true),
            ("failed", true),
            ("cancelled", true),
            ("finished", true),
            ("reclaimed", true),
        ];
        for (backend, db) in databases(&log).await? {
            let tenant = owned_org(&db, backend).await?;
            let sessions = SessionStore::new(db.pool(), &tenant);
            let mut ids = Vec::new();
            for (status, closed) in statuses {
                let id = unique(&format!("legacy-{status}-{backend}"));
                sessions.insert(&legacy_session(&id, status)).await?;
                ids.push((id, status, closed));
            }
            let obligations = SessionObligationStore::new(db.pool(), &tenant);
            assert_eq!(
                obligations.classify_legacy_sessions().await?,
                statuses.len() as u64
            );
            for (id, status, closed) in ids {
                let row = obligations.get(&id).await?.expect("classified obligation");
                if closed {
                    assert_eq!(
                        row.management_mode,
                        ObligationManagementMode::LegacyTerminal,
                        "{backend}: `{status}` is an outcome or resource-axis end"
                    );
                    assert_eq!(row.desired_progress(), DesiredProgress::Terminal);
                } else {
                    assert_eq!(
                        row.management_mode,
                        ObligationManagementMode::LegacyUnmanaged,
                        "{backend}: `{status}` must leave the obligation open"
                    );
                    assert_ne!(
                        row.desired_progress(),
                        DesiredProgress::Terminal,
                        "{backend}: `{status}` must not be read as completion proof"
                    );
                    // Open, but never blindly respawned: there is no capsule
                    // or identity to recover from yet.
                    assert!(!row.is_automatic_recovery_candidate());
                    assert!(
                        !obligations
                            .claim_recovery(&id, 0, "must-not-claim", 60, RecoveryCause::AgentCrash)
                            .await?
                            .claimed()
                    );
                }
                assert_eq!(row.legacy_status.as_deref(), Some(status));
            }
            log.record(format!(
                "{backend}: stopped/interrupted legacy rows stay open"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// What a lost-or-stopped execution does to the session row, as the store
/// receives it.
#[derive(Clone, Copy)]
enum SessionEnd {
    /// A recorder or launch publishes a terminal status
    /// (`SessionStore::publish_terminal_status`).
    Publish(&'static str),
    /// The daemon's startup or a host reboot's reconciliation interrupts the
    /// rows it left `running`
    /// (`SessionStore::mark_running_sessions_interrupted`).
    RestartMark,
}

/// Admit a managed, open, pinned obligation for `session_id`, whose session
/// row reads `row_status`, in the org `tenant`.
async fn open_pinned_session(
    db: &Database,
    tenant: &TenantContext,
    activation: &TestActivation,
    session_id: &str,
    row_status: &str,
) -> Result<SessionObligationStore> {
    let sessions = SessionStore::new(db.pool(), tenant);
    sessions.insert(&legacy_session(session_id, "running")).await?;
    if row_status != "running" {
        sessions.update_status(session_id, row_status, None).await?;
    }
    let obligations = SessionObligationStore::new(db.pool(), tenant);
    let launch = activation.bind(admission(
        session_id,
        nonterminal_state(
            session_id,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        ),
    ));
    obligations.admit_start(&launch).await?;
    obligations
        .pin_persisted_payloads(&activation.store, session_id, &activation.payloads)
        .await?;
    Ok(obligations)
}

fn pins_held_for(activation: &TestActivation, session_id: &str) -> Result<usize> {
    Ok(activation
        .store
        .live_references()?
        .iter()
        .filter(|reference| {
            reference.metadata.get("session_id").map(String::as_str) == Some(session_id)
        })
        .count())
}

/// Everything SS-2 says must survive a lost or deliberately stopped
/// execution: the row is byte-for-byte what it was, nothing is closed, the
/// activation payload pins are still held and cannot be released, and the
/// store holds no completion proof.
async fn assert_obligation_still_open(
    obligations: &SessionObligationStore,
    activation: &TestActivation,
    session_id: &str,
    before: &ah_local_db::SessionObligation,
    what: &str,
) -> Result<()> {
    let after = obligations.get(session_id).await?.context("obligation row")?;
    assert_eq!(
        &after, before,
        "{what}: the ledger row must not change at all"
    );
    assert_eq!(
        after.desired_progress(),
        DesiredProgress::Progressing,
        "{what}"
    );
    assert!(
        after.state.as_ref().is_some_and(|state| state.terminal_evidence().is_none()),
        "{what}: no terminal evidence may exist"
    );
    assert_eq!(after.payload_pin_state, PayloadPinState::Pinned, "{what}");
    assert_eq!(
        pins_held_for(activation, session_id)?,
        activation.payloads.len(),
        "{what}: every activation pin stays held"
    );
    assert!(
        obligations
            .release_terminal_payloads(&activation.store, session_id)
            .await
            .is_err(),
        "{what}: pins are released only on persisted terminal evidence"
    );
    assert_eq!(
        pins_held_for(activation, session_id)?,
        activation.payloads.len(),
        "{what}: a refused release removes nothing"
    );
    Ok(())
}

/// SS-2 and NI-OD5 (SS-6): a LOST execution is `interrupted`, a
/// DELIBERATE stop is `stopped`, and neither closes, completes or releases the
/// obligation.
///
/// Every lost cause of `specs/Agent-Session-Supervision.md` §2.1 reaches the
/// store as one of two writes, so each is driven through the real
/// `SessionStore` against a managed obligation with real activation pins:
/// a recorder's or launch's `interrupted` status (a crash by signal, a
/// non-zero exit no stop explains, a vanished recorder, a launch that lost its
/// terminal, a reboot's or logout's `SIGTERM`), and the startup reconciliation
/// of a row a daemon restart or host reboot left `running`. The CLASSIFICATION
/// of a signal or exit code into that status is the recorder's
/// (`crates/ah-tui/src/record/terminal_status.rs`, NI-M7), not the ledger's;
/// what the ledger owes is that none of these writes touches the obligation.
/// The distinguishing evidence the store reads is the `stopping` row a daemon
/// writes before it signals anything: an `interrupted` that reaches it is
/// written `stopped`, with or without a non-zero exit.
///
/// The obligation is admitted `progressing` + `absent`, the observed state of
/// a execution the supervisor knows is gone (the demotion of a row that still
/// reads `live` is the reconciliation of M5). No mocks: real SQLite and
/// PostgreSQL, the real session and obligation stores, a real activation
/// store on disk.
#[tokio::test]
async fn test_session_supervision_lost_execution_never_closes_obligation() -> Result<()> {
    let log = TestLog::new("test_session_supervision_lost_execution_never_closes_obligation");
    let result: Result<()> = async {
        // (cause, row before, what reaches the store, status after, recovery cause or
        // None for a deliberate stop, whose resumption is the operator's)
        let cases: [(&str, &str, SessionEnd, &str, Option<RecoveryCause>); 11] = [
            (
                "crash-by-signal",
                "running",
                SessionEnd::Publish("interrupted"),
                "interrupted",
                Some(RecoveryCause::AgentCrash),
            ),
            (
                "nonzero-exit-no-explaining-stop",
                "running",
                SessionEnd::Publish("interrupted"),
                "interrupted",
                Some(RecoveryCause::UnexpectedTermination),
            ),
            (
                "recorder-vanished",
                "running",
                SessionEnd::Publish("interrupted"),
                "interrupted",
                Some(RecoveryCause::RunnerLoss),
            ),
            (
                "launch-lost-its-terminal",
                "running",
                SessionEnd::Publish("interrupted"),
                "interrupted",
                Some(RecoveryCause::UnexpectedTermination),
            ),
            (
                "sigterm-at-reboot-or-logout",
                "running",
                SessionEnd::Publish("interrupted"),
                "interrupted",
                Some(RecoveryCause::SystemRestart),
            ),
            (
                "daemon-restart-left-running",
                "running",
                SessionEnd::RestartMark,
                "interrupted",
                Some(RecoveryCause::SupervisorRestart),
            ),
            (
                "host-reboot-left-running",
                "running",
                SessionEnd::RestartMark,
                "interrupted",
                Some(RecoveryCause::SystemRestart),
            ),
            (
                "deliberate-stop-by-recorder",
                "running",
                SessionEnd::Publish("stopped"),
                "stopped",
                None,
            ),
            (
                "deliberate-stop-sigterm-over-stopping-row",
                "stopping",
                SessionEnd::Publish("interrupted"),
                "stopped",
                None,
            ),
            (
                "nonzero-exit-with-explaining-stop",
                "stopping",
                SessionEnd::Publish("interrupted"),
                "stopped",
                None,
            ),
            (
                "stop-requested-before-restart-mark",
                "stopping",
                SessionEnd::RestartMark,
                "stopping",
                None,
            ),
        ];
        for (backend, db) in databases(&log).await? {
            let ended = "2026-11-13T00:00:00.000Z";
            for (cause, row_before, end, status_after, recovery) in cases {
                let tenant = owned_org(&db, backend).await?;
                let activation = TestActivation::new()?;
                let session_id = unique(&format!("lost-{cause}-{backend}"));
                let obligations =
                    open_pinned_session(&db, &tenant, &activation, &session_id, row_before).await?;
                let before = obligations.get(&session_id).await?.context("admitted row")?;
                assert_eq!(
                    pins_held_for(&activation, &session_id)?,
                    activation.payloads.len()
                );

                let sessions = SessionStore::new(db.pool(), &tenant);
                match end {
                    SessionEnd::Publish(status) => {
                        sessions.publish_terminal_status(&session_id, status, ended).await?;
                    }
                    SessionEnd::RestartMark => {
                        sessions.mark_running_sessions_interrupted(ended).await?;
                    }
                }
                assert_eq!(
                    sessions.get(&session_id).await?.context("session row")?.status,
                    status_after,
                    "{backend}/{cause}: the session status"
                );
                let what = format!("{backend}/{cause}");
                // The ledger must refetch to the same row (revision included).
                let refetched = obligations.get(&session_id).await?.context("row")?;
                assert_eq!(refetched, before, "{what}: untouched by the status write");
                assert_obligation_still_open(
                    &obligations,
                    &activation,
                    &session_id,
                    &before,
                    &what,
                )
                .await?;

                if let Some(recovery) = recovery {
                    // A lost execution leaves the obligation recoverable: the
                    // supervisor selects it and wins the claim.
                    assert!(
                        obligations
                            .list_recovery_candidates(1000)
                            .await?
                            .iter()
                            .any(|candidate| candidate.session_id == session_id),
                        "{what}: a lost execution must stay a recovery candidate"
                    );
                    let claim = obligations
                        .claim_recovery(
                            &session_id,
                            before.execution_epoch,
                            "supervisor",
                            60,
                            recovery,
                        )
                        .await?;
                    assert!(
                        claim.claimed(),
                        "{what}: the claim API must still recover it"
                    );
                    let claimed = obligations.get(&session_id).await?.context("claimed row")?;
                    assert_eq!(claimed.desired_progress(), DesiredProgress::Progressing);
                    assert_eq!(claimed.payload_pin_state, PayloadPinState::Pinned);
                    assert_eq!(
                        pins_held_for(&activation, &session_id)?,
                        activation.payloads.len()
                    );
                }
                log.record(format!(
                    "{what}: session {status_after}, obligation open, pins held"
                ));
            }
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// SS-2 and §8 for a lost execution: the execution a recorder lost may still
/// be alive or may report late, so a lost execution is raced by a completion
/// proof, and the proof closes the obligation only when it is the real,
/// current, fenced proof. A session status of `interrupted` is not one, a
/// proof for a superseded execution epoch is stale, and the supervisor's claim
/// and the proof are resolved by one compare-and-swap.
///
/// Real SQLite and PostgreSQL, real stores, real activation pins; the
/// concurrent leg races the two real store calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_session_supervision_lost_execution_racing_completion_proof() -> Result<()> {
    let log = TestLog::new("test_session_supervision_lost_execution_racing_completion_proof");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let tenant = owned_org(&db, backend).await?;
            let sessions = SessionStore::new(db.pool(), &tenant);
            let activation = TestActivation::new()?;
            let session_id = unique(&format!("lost-race-{backend}"));
            let obligations =
                open_pinned_session(&db, &tenant, &activation, &session_id, "running").await?;
            let ended = "2026-11-13T00:00:00.000Z";

            // 1. The execution is lost and the session reads `interrupted`;
            //    the status is not a completion proof.
            assert!(sessions.publish_terminal_status(&session_id, "interrupted", ended).await?);
            let open = obligations.get(&session_id).await?.context("open row")?;
            assert_obligation_still_open(&obligations, &activation, &session_id, &open, backend)
                .await?;

            // 2. A supervisor wins recovery: execution epoch 0 is superseded.
            let claim = obligations
                .claim_recovery(&session_id, 0, "supervisor", 60, RecoveryCause::AgentCrash)
                .await?;
            assert!(claim.claimed());
            let claimed = obligations.get(&session_id).await?.context("claimed row")?;
            assert_eq!((claimed.execution_epoch, claimed.claim_epoch), (1, 1));

            // 3. The lost execution reports late, with a proof for epoch 0.
            assert!(
                !obligations
                    .commit_terminal(
                        &terminal_state(&session_id, 0, ObservedExecution::Absent),
                        0
                    )
                    .await?,
                "{backend}: a proof for a superseded epoch must not close the obligation"
            );
            assert_eq!(
                obligations.get(&session_id).await?.context("row")?,
                claimed,
                "{backend}: the stale proof changed nothing"
            );

            // 4. Evidence that is not a real proof cannot even be formed: each
            //    missing fact of §8 is refused before any commit.
            let mut broken = Vec::new();
            for field in 0..4 {
                let mut acceptance = completion_acceptance(&session_id, 1);
                match field {
                    0 => acceptance.capability_accepts_proof = false,
                    1 => acceptance.result_and_history_writes_durable = false,
                    2 => acceptance.no_newer_claim_or_input = false,
                    _ => acceptance.all_publishers_fenced_or_absent = false,
                }
                broken.push(acceptance);
            }
            let mut cross_session = completion_acceptance(&session_id, 1);
            cross_session.ah_session_id = "another-session".to_string();
            broken.push(cross_session);
            broken.push(completion_acceptance(&session_id, 0));
            for acceptance in broken {
                let mut state = nonterminal_state(
                    &session_id,
                    1,
                    DesiredProgress::Progressing,
                    ObservedExecution::Recovering,
                );
                assert!(
                    state
                        .transition_desired_progress(
                            DesiredProgress::Terminal,
                            Some(TerminalTransitionEvidence::Completion { acceptance }),
                        )
                        .is_err(),
                    "{backend}: incomplete or foreign evidence must not form a terminal state"
                );
            }
            assert_eq!(
                pins_held_for(&activation, &session_id)?,
                activation.payloads.len()
            );

            // 5. The real, current proof closes it, once, and only then do
            //    the pins release.
            let proof = terminal_state(&session_id, 1, ObservedExecution::Recovering);
            assert!(obligations.commit_terminal(&proof, 1).await?);
            let closed = obligations.get(&session_id).await?.context("closed row")?;
            assert_eq!(closed.desired_progress(), DesiredProgress::Terminal);
            assert!(closed.state.as_ref().is_some_and(|s| s.terminal_evidence().is_some()));
            assert!(
                !obligations
                    .claim_recovery(
                        &session_id,
                        1,
                        "late-supervisor",
                        60,
                        RecoveryCause::AgentCrash
                    )
                    .await?
                    .claimed(),
                "{backend}: nothing recovers a closed obligation"
            );
            assert_eq!(
                obligations.release_terminal_payloads(&activation.store, &session_id).await?,
                activation.payloads.len()
            );
            assert_eq!(pins_held_for(&activation, &session_id)?, 0);

            // 6. The race itself: the proof of the execution epoch the
            //    supervisor is claiming against, and that claim, issued at the
            //    same instant. One wins, and the obligation is closed exactly
            //    when the proof won.
            let mut proof_wins = 0;
            let mut claim_wins = 0;
            for round in 0..12 {
                let activation = TestActivation::new()?;
                let id = unique(&format!("lost-race-{round}-{backend}"));
                let obligations =
                    open_pinned_session(&db, &tenant, &activation, &id, "running").await?;
                sessions.publish_terminal_status(&id, "interrupted", ended).await?;
                let proof = terminal_state(&id, 0, ObservedExecution::Absent);
                let (committed, claimed) = tokio::join!(
                    obligations.commit_terminal(&proof, 0),
                    obligations.claim_recovery(&id, 0, "racer", 60, RecoveryCause::AgentCrash),
                );
                let (committed, claimed) = (committed?, claimed?.claimed());
                assert!(
                    committed ^ claimed,
                    "{backend}: exactly one of proof and claim wins"
                );
                let row = obligations.get(&id).await?.context("raced row")?;
                if committed {
                    proof_wins += 1;
                    assert_eq!(row.desired_progress(), DesiredProgress::Terminal);
                    assert!(row.state.as_ref().is_some_and(|s| s.terminal_evidence().is_some()));
                } else {
                    claim_wins += 1;
                    assert_eq!(row.desired_progress(), DesiredProgress::Progressing);
                    assert_eq!(row.payload_pin_state, PayloadPinState::Pinned);
                    assert_eq!(pins_held_for(&activation, &id)?, activation.payloads.len());
                }
            }
            log.record(format!(
                "{backend}: race resolved: proof {proof_wins}, claim {claim_wins}"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

fn initiator(session_id: &str) -> Initiator {
    Initiator {
        kind: InitiatorKind::Developer,
        principal_id: "developer:test".to_string(),
        session_id: Some(session_id.to_string()),
        granted_scope: "session.continue".to_string(),
        request_channel: "rest".to_string(),
        causation_event_id: format!("event:{session_id}:continue"),
    }
}

fn profile(executor: ExecutorSelector) -> TargetExecutionProfile {
    TargetExecutionProfile {
        agent_software: ah_domain_types::AgentSoftware::Claude,
        version_constraint: "=fixture-2".to_string(),
        integration: "native-cli".to_string(),
        recovery_capability_revision: "recovery-r2".to_string(),
        model: "target-model".to_string(),
        provider_account_reference: Some("credential-ref:provider-account".to_string()),
        sandbox_policy_digest: digest('a'),
        approval_policy_digest: digest('b'),
        tool_policy_digest: digest('c'),
        network_policy_digest: digest('d'),
        filesystem_policy_digest: digest('e'),
        secret_policy_digest: digest('f'),
        resource_policy_digest: digest('1'),
        activation_payloads: capsule("profile").activation_payloads,
        executor,
        import_mode: AhrImportMode::Native,
        context_policy: "complete-ahr-prefix".to_string(),
    }
}

#[tokio::test]
async fn test_session_supervision_continuation_store_round_trip() -> Result<()> {
    let log = TestLog::new("test_session_supervision_continuation_store_round_trip");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let (source, source_row) =
                start_continuation_parent(&store, backend, "roundtrip-source").await?;
            let root = unique("continuation-root");
            let (effects, operation) =
                transition_operation_with_assignment(&root, &source, "executor-target")?;
            let assignment = ExecutorSessionAssignment::new(
                effects.target_assignment_id.clone(),
                &source,
                "executor-target",
                4,
                2,
                effects.resource_intent_ids.clone(),
            )?;
            let request = ContinuationAdmission {
                operation: operation.clone(),
                approval: Some(ContinuationApproval {
                    approval_id: unique("approval"),
                    decision: "approved".to_string(),
                    policy_digest: digest('5'),
                    decided_by_principal_id: "developer:test".to_string(),
                    decided_at: "2026-09-03T00:00:00.000Z".to_string(),
                }),
                target_profile_generation: 4,
                root_idempotency_key: root.clone(),
                target_assignment: Some(assignment.clone()),
                target_resource_plans: vec![ResourceIntentPlan {
                    branch_id: source_row.branch_id.clone().expect("source branch"),
                    provider: ResourceProvider::Devcontainer,
                    resource_kind: "target-runtime".to_string(),
                    planned_name: unique("target-runtime"),
                    idempotency_token: effects.resource_intent_ids[0].clone(),
                }],
                fork: None,
            };
            let first = store.admit_continuation(&request).await?;
            assert!(!first.replayed);
            let stored = store
                .get_continuation(&effects.operation_id)
                .await?
                .expect("canonical continuation admission");
            assert_eq!(stored.operation, operation);
            assert_eq!(stored.approval, request.approval);
            assert_eq!(stored.target_profile_generation, 4);
            let replay = store.admit_continuation(&request).await?;
            assert!(replay.replayed);
            let regressed_operation = SessionContinuationOperation::new(
                effects.operation_id.clone(),
                &source,
                1,
                ContinuationOperationKind::ProfileTransition,
                initiator(&source),
                profile(ExecutorSelector::Specific("executor-target".to_string())),
            )?;
            let mut regressed_replay = request.clone();
            regressed_replay.operation = regressed_operation;
            assert!(
                store.admit_continuation(&regressed_replay).await.is_err(),
                "an idempotent retry cannot regress operation state or evidence"
            );
            let mut approval_erasing_replay = request.clone();
            approval_erasing_replay.approval = None;
            assert!(
                store.admit_continuation(&approval_erasing_replay).await.is_err(),
                "an idempotent retry cannot erase immutable approval evidence"
            );
            assert_eq!(
                store.get_assignment(assignment.assignment_id()).await?.as_ref(),
                Some(&assignment)
            );
            let raw = serde_json::to_string(&(&stored.operation, &stored.approval))?;
            assert!(!raw.contains("Bearer "));
            assert!(!raw.contains("api-key-value"));
            assert!(raw.contains("credential-ref:provider-account"));

            let mut unsafe_profile = profile(ExecutorSelector::Current);
            unsafe_profile.provider_account_reference = Some("api-key-value".to_string());
            let unsafe_root = unique("unsafe-provider-root");
            let unsafe_effects =
                ContinuationEffectIds::derive(&TenantContext::default(), &unsafe_root, 0)?;
            let unsafe_operation = SessionContinuationOperation::new(
                unsafe_effects.operation_id,
                &source,
                1,
                ContinuationOperationKind::ProfileTransition,
                initiator(&source),
                unsafe_profile,
            )?;
            let unsafe_request = ContinuationAdmission {
                operation: unsafe_operation,
                approval: None,
                target_profile_generation: 4,
                root_idempotency_key: unsafe_root,
                target_assignment: None,
                target_resource_plans: Vec::new(),
                fork: None,
            };
            assert!(store.admit_continuation(&unsafe_request).await.is_err());

            let mut token_initiator = initiator(&source);
            token_initiator.granted_scope = "capability-token:raw-value".to_string();
            let token_root = unique("unsafe-token-root");
            let token_effects =
                ContinuationEffectIds::derive(&TenantContext::default(), &token_root, 0)?;
            let token_operation = SessionContinuationOperation::new(
                token_effects.operation_id,
                &source,
                1,
                ContinuationOperationKind::ProfileTransition,
                token_initiator,
                profile(ExecutorSelector::Current),
            )?;
            assert!(
                store
                    .admit_continuation(&ContinuationAdmission {
                        operation: token_operation,
                        approval: None,
                        target_profile_generation: 4,
                        root_idempotency_key: token_root,
                        target_assignment: None,
                        target_resource_plans: Vec::new(),
                        fork: None,
                    })
                    .await
                    .is_err()
            );

            let orphan = ExecutorSessionAssignment::new(
                unique("orphan-assignment"),
                unique("missing-session"),
                "executor-target",
                4,
                2,
                vec![unique("missing-resource")],
            )?;
            assert!(store.admit_current_assignment(&orphan).await.is_err());

            let missing_source = unique("missing-continuation-source");
            let missing_root = unique("missing-continuation-root");
            let (missing_effects, missing_operation) = transition_operation_with_assignment(
                &missing_root,
                &missing_source,
                "executor-target",
            )?;
            assert!(
                store
                    .admit_continuation(&ContinuationAdmission {
                        operation: missing_operation,
                        approval: None,
                        target_profile_generation: 1,
                        root_idempotency_key: missing_root,
                        target_assignment: Some(ExecutorSessionAssignment::new(
                            missing_effects.target_assignment_id.clone(),
                            &missing_source,
                            "executor-target",
                            1,
                            2,
                            missing_effects.resource_intent_ids.clone(),
                        )?),
                        target_resource_plans: vec![ResourceIntentPlan {
                            branch_id: unique("missing-branch"),
                            provider: ResourceProvider::Devcontainer,
                            resource_kind: "target-runtime".to_string(),
                            planned_name: unique("missing-source-runtime"),
                            idempotency_token: missing_effects.resource_intent_ids[0].clone(),
                        }],
                        fork: None,
                    })
                    .await
                    .is_err(),
                "continuation admission cannot bypass its source obligation"
            );
            assert!(store.get_continuation(&missing_effects.operation_id).await?.is_none());
            log.record(format!(
                "{backend}: continuation/checkpoint/approval/assignment round-trip"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

fn requested_operation(
    root: &str,
    source: &str,
    kind: ContinuationOperationKind,
    executor: ExecutorSelector,
    resource_count: usize,
) -> Result<(ContinuationEffectIds, SessionContinuationOperation)> {
    let effects = ContinuationEffectIds::derive(&TenantContext::default(), root, resource_count)?;
    let operation = SessionContinuationOperation::new(
        effects.operation_id.clone(),
        source,
        1,
        kind,
        initiator(source),
        profile(executor),
    )?;
    Ok((effects, operation))
}

fn fork_operation_with_provenance(
    root: &str,
    source: &str,
    executor: ExecutorSelector,
    resolved_executor_id: &str,
) -> Result<(ContinuationEffectIds, SessionContinuationOperation)> {
    fork_operation_with_tenant(
        &TenantContext::default(),
        root,
        source,
        executor,
        resolved_executor_id,
    )
}

fn fork_operation_with_tenant(
    tenant: &TenantContext,
    root: &str,
    source: &str,
    executor: ExecutorSelector,
    resolved_executor_id: &str,
) -> Result<(ContinuationEffectIds, SessionContinuationOperation)> {
    let effects = ContinuationEffectIds::derive(tenant, root, 1)?;
    let request_initiator = initiator(source);
    let mut operation = SessionContinuationOperation::new(
        effects.operation_id.clone(),
        source,
        1,
        ContinuationOperationKind::Fork,
        request_initiator.clone(),
        profile(executor),
    )?;
    let mut evidence = ContinuationOperationEvidence {
        resolved_target_executor_id: Some(resolved_executor_id.to_string()),
        target_assignment_intent_id: Some(effects.target_assignment_id.clone()),
        target_resource_intent_ids: effects.resource_intent_ids.clone(),
        child_session_id: Some(effects.child_session_id.clone()),
        child_obligation_committed: true,
        child_branch_intent_id: Some(effects.branch_intent_id.clone()),
        child_assignment_intent_id: Some(effects.target_assignment_id.clone()),
        child_resource_intent_ids: effects.resource_intent_ids.clone(),
        ..Default::default()
    };
    operation.transition_to(ContinuationOperationState::Preflight, evidence.clone())?;
    operation.transition_to(ContinuationOperationState::Checkpointing, evidence.clone())?;
    evidence.checkpoint = Some(AhrContinuationCheckpoint {
        checkpoint_id: format!("ahr:sha256:{}", effects.operation_id),
        content_digest: digest('6'),
        source_session_id: source.to_string(),
        recording_id: format!("recording:{source}"),
        acknowledged_event_sequence: 91,
        session_moment_id: format!("moment:{source}:91"),
        filesystem_content_id: "fs:sha256:fork-snapshot".to_string(),
        source_profile_generation: 3,
        source_native_identity: Some(format!("native:{source}")),
        source_executor_id: "executor-a".to_string(),
        source_execution_epoch: 1,
        launch_capsule_revision: format!("capsule:{source}:3"),
        coverage_manifest_digest: digest('7'),
        operation_id: effects.operation_id.clone(),
        initiator: request_initiator,
    });
    operation.transition_to(ContinuationOperationState::TargetPreparing, evidence)?;
    Ok((effects, operation))
}

fn transition_operation_with_assignment(
    root: &str,
    source: &str,
    target_executor: &str,
) -> Result<(ContinuationEffectIds, SessionContinuationOperation)> {
    let (effects, mut operation) = requested_operation(
        root,
        source,
        ContinuationOperationKind::ProfileTransition,
        ExecutorSelector::Specific(target_executor.to_string()),
        1,
    )?;
    operation.transition_to(
        ContinuationOperationState::Preflight,
        ContinuationOperationEvidence {
            resolved_target_executor_id: Some(target_executor.to_string()),
            target_assignment_intent_id: Some(effects.target_assignment_id.clone()),
            target_resource_intent_ids: effects.resource_intent_ids.clone(),
            ..Default::default()
        },
    )?;
    Ok((effects, operation))
}

fn same_executor_profile_transition_admission(
    root: &str,
    source: &ah_local_db::SessionObligation,
    target_profile: TargetExecutionProfile,
) -> Result<ContinuationAdmission> {
    let effects = ContinuationEffectIds::derive(
        &TenantContext::new(ah_local_db::TenantId::new(&source.org_id)?),
        root,
        1,
    )?;
    let mut operation = SessionContinuationOperation::new(
        effects.operation_id.clone(),
        &source.session_id,
        source.execution_epoch,
        ContinuationOperationKind::ProfileTransition,
        initiator(&source.session_id),
        target_profile,
    )?;
    operation.transition_to(
        ContinuationOperationState::Preflight,
        ContinuationOperationEvidence {
            resolved_target_executor_id: source.executor_id.clone(),
            target_assignment_intent_id: Some(effects.target_assignment_id.clone()),
            target_resource_intent_ids: effects.resource_intent_ids.clone(),
            ..Default::default()
        },
    )?;
    let executor_id = source.executor_id.as_deref().expect("started source executor");
    Ok(ContinuationAdmission {
        operation,
        approval: None,
        target_profile_generation: source.profile_generation + 1,
        root_idempotency_key: root.to_string(),
        target_assignment: Some(ExecutorSessionAssignment::new(
            effects.target_assignment_id,
            &source.session_id,
            executor_id,
            source.profile_generation + 1,
            source.execution_epoch + 1,
            effects.resource_intent_ids.clone(),
        )?),
        target_resource_plans: vec![ResourceIntentPlan {
            branch_id: source.branch_id.clone().expect("managed source branch"),
            provider: ResourceProvider::Devcontainer,
            resource_kind: "replacement-runtime".to_string(),
            planned_name: unique("same-executor-replacement-runtime"),
            idempotency_token: effects.resource_intent_ids[0].clone(),
        }],
        fork: None,
    })
}

fn in_process_model_switch_admission(
    root: &str,
    source: &ah_local_db::SessionObligation,
) -> Result<ContinuationAdmission> {
    let effects = ContinuationEffectIds::derive(&TenantContext::default(), root, 0)?;
    Ok(ContinuationAdmission {
        operation: SessionContinuationOperation::new(
            effects.operation_id,
            &source.session_id,
            source.execution_epoch,
            ContinuationOperationKind::InProcessModelSwitch,
            initiator(&source.session_id),
            in_process_profile(source),
        )?,
        approval: None,
        target_profile_generation: source.profile_generation + 1,
        root_idempotency_key: root.to_string(),
        target_assignment: None,
        target_resource_plans: Vec::new(),
        fork: None,
    })
}

async fn start_continuation_parent(
    store: &SessionObligationStore,
    backend: &str,
    label: &str,
) -> Result<(String, ah_local_db::SessionObligation)> {
    let session_id = unique(&format!("{label}-{backend}"));
    let activation = TestActivation::new()?;
    let parent_admission = activation.bind(admission(
        &session_id,
        nonterminal_state(
            &session_id,
            1,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        ),
    ));
    let receipt = pin_start_payloads(store, &activation, &parent_admission).await?;
    let mut effects = FaultInjectedStart {
        store: store.clone(),
        session_id: session_id.clone(),
        fail_at: FailAt::Never,
        verify_reservation_before_allocate: false,
    };
    let row = store.start_managed(&parent_admission, Some(&receipt), &mut effects).await?;
    store
        .admit_current_assignment(&ExecutorSessionAssignment::new(
            unique("current-assignment"),
            &session_id,
            "executor-a",
            row.profile_generation,
            row.execution_epoch,
            vec![unique("current-resource-intent")],
        )?)
        .await?;
    Ok((session_id, row))
}

#[tokio::test]
async fn test_session_supervision_concurrent_continuation_conflicts_are_normalized() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_concurrent_continuation_conflicts_are_normalized");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());

            // The same derived operation identity with different immutable
            // profile fields must select one winner and return the same stable
            // domain conflict from SQLite and PostgreSQL.
            let (_parent, parent_row) =
                start_continuation_parent(&store, backend, "same-op-conflict-parent").await?;
            let root = unique("same-op-different-fields-root");
            let left = same_executor_profile_transition_admission(
                &root,
                &parent_row,
                profile(ExecutorSelector::Current),
            )?;
            let mut right_profile = profile(ExecutorSelector::Current);
            right_profile.model = "different-immutable-model".to_string();
            let right =
                same_executor_profile_transition_admission(&root, &parent_row, right_profile)?;
            let (left_result, right_result) = tokio::join!(
                store.admit_continuation(&left),
                store.admit_continuation(&right),
            );
            let winner = match (left_result, right_result) {
                (Ok(_), Err(error)) => {
                    assert!(
                        error
                            .to_string()
                            .contains("different immutable operation admission")
                    );
                    &left.operation
                }
                (Err(error), Ok(_)) => {
                    assert!(
                        error
                            .to_string()
                            .contains("different immutable operation admission")
                    );
                    &right.operation
                }
                outcome => panic!(
                    "{backend}: exactly one same-operation conflicting admission must win: {outcome:?}"
                ),
            };
            assert_eq!(
                store
                    .get_continuation(winner.operation_id())
                    .await?
                    .expect("same-operation conflict winner")
                    .operation,
                *winner
            );

            // Different operation kinds sharing one root-derived identity are
            // a distinct collision shape. It must receive the same normalized
            // result instead of leaking whichever unique constraint a dialect
            // happens to report first.
            let (_parent, parent_row) =
                start_continuation_parent(&store, backend, "different-op-conflict-parent").await?;
            let root = unique("different-op-same-root");
            let transition = same_executor_profile_transition_admission(
                &root,
                &parent_row,
                profile(ExecutorSelector::Current),
            )?;
            let model_switch = in_process_model_switch_admission(&root, &parent_row)?;
            let (transition_result, switch_result) = tokio::join!(
                store.admit_continuation(&transition),
                store.admit_continuation(&model_switch),
            );
            let winner = match (transition_result, switch_result) {
                (Ok(_), Err(error)) => {
                    assert!(
                        error
                            .to_string()
                            .contains("different immutable operation admission")
                    );
                    &transition.operation
                }
                (Err(error), Ok(_)) => {
                    assert!(
                        error
                            .to_string()
                            .contains("different immutable operation admission")
                    );
                    &model_switch.operation
                }
                outcome => panic!(
                    "{backend}: exactly one different-operation admission sharing a root must win: {outcome:?}"
                ),
            };
            assert_eq!(
                store
                    .get_continuation(winner.operation_id())
                    .await?
                    .expect("different-operation conflict winner")
                    .operation,
                *winner
            );
            log.record(format!(
                "{backend}: concurrent operation/root conflicts normalized"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_continuation_obligation_matrix_full_regressions() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_continuation_obligation_matrix_full_regressions");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let (parent, parent_row) =
                start_continuation_parent(&store, backend, "matrix-parent").await?;

            let concurrent_root = unique("concurrent-identical-transition-root");
            let concurrent_request = same_executor_profile_transition_admission(
                &concurrent_root,
                &parent_row,
                profile(ExecutorSelector::Current),
            )?;
            let (concurrent_left, concurrent_right) = tokio::join!(
                store.admit_continuation(&concurrent_request),
                store.admit_continuation(&concurrent_request),
            );
            let concurrent_left = concurrent_left?;
            let concurrent_right = concurrent_right?;
            assert_eq!(concurrent_left.effect_ids, concurrent_right.effect_ids);
            assert_eq!(concurrent_left.operation_id, concurrent_right.operation_id);
            assert_eq!(
                usize::from(concurrent_left.replayed) + usize::from(concurrent_right.replayed),
                1,
                "one identical concurrent admission must insert and the other must replay"
            );
            assert_eq!(concurrent_left.assignment_ids.len(), 1);
            assert_eq!(concurrent_left.resource_intent_ids.len(), 1);

            let competing_root = unique("competing-transition-root");
            let competing_request = same_executor_profile_transition_admission(
                &competing_root,
                &parent_row,
                profile(ExecutorSelector::Current),
            )?;
            assert!(
                store
                    .admit_continuation(&competing_request)
                    .await
                    .is_err(),
                "a second active in-place continuation must not own the same source"
            );

            let (_conflicting_parent, conflicting_parent_row) =
                start_continuation_parent(&store, backend, "conflicting-parent").await?;
            let conflicting_root = unique("concurrent-conflicting-transition-root");
            let conflicting_left_request = same_executor_profile_transition_admission(
                &conflicting_root,
                &conflicting_parent_row,
                profile(ExecutorSelector::Current),
            )?;
            let mut right_profile = profile(ExecutorSelector::Current);
            right_profile.model = "conflicting-model".to_string();
            let conflicting_right_request = same_executor_profile_transition_admission(
                &conflicting_root,
                &conflicting_parent_row,
                right_profile,
            )?;
            let (conflicting_left, conflicting_right) = tokio::join!(
                store.admit_continuation(&conflicting_left_request),
                store.admit_continuation(&conflicting_right_request),
            );
            let winning_profile = match (conflicting_left, conflicting_right) {
                (Ok(_), Err(error)) => {
                    assert!(
                        error.to_string().contains("different immutable operation admission")
                    );
                    conflicting_left_request.operation.target_profile()
                }
                (Err(error), Ok(_)) => {
                    assert!(
                        error.to_string().contains("different immutable operation admission")
                    );
                    conflicting_right_request.operation.target_profile()
                }
                outcome => panic!(
                    "exactly one conflicting concurrent admission must win: {outcome:?}"
                ),
            };
            let conflicting_stored = store
                .get_continuation(conflicting_left_request.operation.operation_id())
                .await?
                .expect("winning conflicting admission");
            assert_eq!(
                conflicting_stored.operation.target_profile(),
                winning_profile
            );
            assert!(matches!(
                &conflicting_stored.operation.target_profile().executor,
                ExecutorSelector::Current
            ));

            let (_same_parent, same_parent_row) =
                start_continuation_parent(&store, backend, "same-parent").await?;
            let same_root = unique("same-transition-root");
            let same_request = same_executor_profile_transition_admission(
                &same_root,
                &same_parent_row,
                profile(ExecutorSelector::Current),
            )?;
            let same = store.admit_continuation(&same_request).await?;
            assert_eq!(same.assignment_ids.len(), 1);
            assert!(same.child_session_id.is_none());

            let (different_parent, different_parent_row) =
                start_continuation_parent(&store, backend, "different-parent").await?;
            let different_root = unique("different-transition-root");
            let (different_effects, different_operation) = transition_operation_with_assignment(
                &different_root,
                &different_parent,
                "executor-b",
            )?;
            let target_assignment = ExecutorSessionAssignment::new(
                different_effects.target_assignment_id.clone(),
                &different_parent,
                "executor-b",
                4,
                2,
                different_effects.resource_intent_ids.clone(),
            )?;
            let different = store
                .admit_continuation(&ContinuationAdmission {
                    operation: different_operation,
                    approval: None,
                    target_profile_generation: 4,
                    root_idempotency_key: different_root,
                    target_assignment: Some(target_assignment),
                    target_resource_plans: vec![ResourceIntentPlan {
                        branch_id: different_parent_row
                            .branch_id
                            .clone()
                            .expect("parent branch"),
                        provider: ResourceProvider::Devcontainer,
                        resource_kind: "target-runtime".to_string(),
                        planned_name: unique("target-runtime"),
                        idempotency_token: different_effects.resource_intent_ids[0].clone(),
                    }],
                    fork: None,
                })
                .await?;
            assert_eq!(different.assignment_ids, vec![different_effects.target_assignment_id]);
            assert_eq!(different.resource_intent_ids, different_effects.resource_intent_ids);

            let (binding_parent, binding_parent_row) =
                start_continuation_parent(&store, backend, "binding-parent").await?;
            let binding_root = unique("binding-transition-root");
            let (binding_effects, binding_operation) =
                transition_operation_with_assignment(&binding_root, &binding_parent, "executor-b")?;
            let binding_plan = ResourceIntentPlan {
                branch_id: binding_parent_row.branch_id.clone().expect("binding parent branch"),
                provider: ResourceProvider::Devcontainer,
                resource_kind: "target-runtime".to_string(),
                planned_name: unique("binding-target-runtime"),
                idempotency_token: binding_effects.resource_intent_ids[0].clone(),
            };
            for (label, session, executor, assignment_generation, epoch, admission_generation) in [
                (
                    "wrong-session",
                    "another-session",
                    "executor-b",
                    4,
                    2,
                    4,
                ),
                (
                    "wrong-executor",
                    binding_parent.as_str(),
                    "executor-c",
                    4,
                    2,
                    4,
                ),
                (
                    "wrong-assignment-generation",
                    binding_parent.as_str(),
                    "executor-b",
                    5,
                    2,
                    4,
                ),
                (
                    "wrong-epoch",
                    binding_parent.as_str(),
                    "executor-b",
                    4,
                    3,
                    4,
                ),
                (
                    "wrong-target-generation",
                    binding_parent.as_str(),
                    "executor-b",
                    5,
                    2,
                    5,
                ),
            ] {
                let assignment = ExecutorSessionAssignment::new(
                    binding_effects.target_assignment_id.clone(),
                    session,
                    executor,
                    assignment_generation,
                    epoch,
                    binding_effects.resource_intent_ids.clone(),
                )?;
                let request = ContinuationAdmission {
                    operation: binding_operation.clone(),
                    approval: None,
                    target_profile_generation: admission_generation,
                    root_idempotency_key: binding_root.clone(),
                    target_assignment: Some(assignment),
                    target_resource_plans: vec![binding_plan.clone()],
                    fork: None,
                };
                assert!(
                    store.admit_continuation(&request).await.is_err(),
                    "{label} must fail closed"
                );
                assert!(
                    store
                        .get_continuation(&binding_effects.operation_id)
                        .await?
                        .is_none(),
                    "{label} failure must roll back the operation insert"
                );
            }
            let binding_assignment = ExecutorSessionAssignment::new(
                binding_effects.target_assignment_id.clone(),
                &binding_parent,
                "executor-b",
                4,
                2,
                binding_effects.resource_intent_ids.clone(),
            )?;
            store
                .admit_continuation(&ContinuationAdmission {
                    operation: binding_operation,
                    approval: None,
                    target_profile_generation: 4,
                    root_idempotency_key: binding_root,
                    target_assignment: Some(binding_assignment),
                    target_resource_plans: vec![binding_plan],
                    fork: None,
                })
                .await?;

            let missing_root = unique("missing-parent-root");
            let (_, missing_operation) = requested_operation(
                &missing_root,
                "missing-parent",
                ContinuationOperationKind::ProfileTransition,
                ExecutorSelector::Current,
                0,
            )?;
            assert!(
                store
                    .admit_continuation(&ContinuationAdmission {
                        operation: missing_operation,
                        approval: None,
                        target_profile_generation: 1,
                        root_idempotency_key: missing_root,
                        target_assignment: None,
                        target_resource_plans: Vec::new(),
                        fork: None,
                    })
                    .await
                    .is_err(),
                "missing source obligation must reject admission"
            );

            let (stale_parent, _) =
                start_continuation_parent(&store, backend, "stale-parent").await?;
            let stale_root = unique("stale-parent-root");
            let stale_effects = ContinuationEffectIds::derive(&TenantContext::default(), &stale_root, 0)?;
            let stale_operation = SessionContinuationOperation::new(
                stale_effects.operation_id,
                &stale_parent,
                0,
                ContinuationOperationKind::ProfileTransition,
                initiator(&stale_parent),
                profile(ExecutorSelector::Current),
            )?;
            assert!(
                store
                    .admit_continuation(&ContinuationAdmission {
                        operation: stale_operation,
                        approval: None,
                        target_profile_generation: 4,
                        root_idempotency_key: stale_root,
                        target_assignment: None,
                        target_resource_plans: Vec::new(),
                        fork: None,
                    })
                    .await
                    .is_err(),
                "stale source epoch must reject admission"
            );

            let (terminal_parent, _) =
                start_continuation_parent(&store, backend, "terminal-parent").await?;
            let terminal_parent_state =
                terminal_state(&terminal_parent, 1, ObservedExecution::Live);
            assert!(store.commit_terminal(&terminal_parent_state, 0).await?);
            let terminal_transition_root = unique("terminal-transition-root");
            let (_, terminal_transition) = requested_operation(
                &terminal_transition_root,
                &terminal_parent,
                ContinuationOperationKind::ProfileTransition,
                ExecutorSelector::Current,
                0,
            )?;
            assert!(
                store
                    .admit_continuation(&ContinuationAdmission {
                        operation: terminal_transition,
                        approval: None,
                        target_profile_generation: 4,
                        root_idempotency_key: terminal_transition_root,
                        target_assignment: None,
                        target_resource_plans: Vec::new(),
                        fork: None,
                    })
                    .await
                    .is_err(),
                "terminal parent must reject an in-place transition"
            );

            let terminal_fork_root = unique("terminal-fork-root");
            let (terminal_fork_effects, terminal_fork_operation) =
                fork_operation_with_provenance(
                    &terminal_fork_root,
                    &terminal_parent,
                    ExecutorSelector::Current,
                    "executor-a",
                )?;
            let terminal_child =
                exact_fork_child(&terminal_fork_effects, &terminal_fork_operation);
            store
                .admit_continuation(&fork_admission(
                    &terminal_fork_root,
                    &terminal_fork_effects,
                    terminal_fork_operation,
                    terminal_child,
                    "executor-a",
                )?)
                .await?;

            for (label, target_executor) in [
                ("same-fork", "executor-a"),
                ("different-fork", "executor-b"),
            ] {
                let root = unique(&format!("{label}-root"));
                let (effects, operation) = fork_operation_with_provenance(
                    &root,
                    &parent,
                    if target_executor == "executor-a" {
                        ExecutorSelector::Current
                    } else {
                        ExecutorSelector::Specific(target_executor.to_string())
                    },
                    target_executor,
                )?;
                let child = exact_fork_child(&effects, &operation);
                let request =
                    fork_admission(&root, &effects, operation, child, target_executor)?;
                let first = store.admit_continuation(&request).await?;
                let replay = store.admit_continuation(&request).await?;
                assert!(!first.replayed);
                assert!(replay.replayed);
                assert_eq!(first.operation_id, replay.operation_id);
                assert_eq!(first.child_session_id, replay.child_session_id);
                assert_eq!(first.assignment_ids, replay.assignment_ids);
                assert_eq!(first.resource_intent_ids, replay.resource_intent_ids);
                assert_eq!(first.child_session_id.as_deref(), Some(effects.child_session_id.as_str()));
                let persisted_operation = store
                    .get_continuation(&effects.operation_id)
                    .await?
                    .expect("fork operation");
                assert_eq!(
                    persisted_operation.operation.state(),
                    ContinuationOperationState::TargetPreparing
                );
                assert!(persisted_operation.operation.evidence().checkpoint.is_some());
                assert_eq!(
                    persisted_operation.operation.evidence().child_session_id.as_deref(),
                    Some(effects.child_session_id.as_str())
                );
                assert_eq!(
                    persisted_operation.operation.evidence().child_branch_intent_id.as_deref(),
                    Some(effects.branch_intent_id.as_str())
                );
                assert_eq!(
                    persisted_operation.operation.evidence().child_resource_intent_ids,
                    effects.resource_intent_ids
                );
                let persisted_child = store
                    .get(&effects.child_session_id)
                    .await?
                    .expect("durable fork child");
                assert_eq!(persisted_child.obligation_id, effects.child_obligation_id);
                assert_eq!(persisted_child.branch_id.as_deref(), Some(effects.branch_intent_id.as_str()));
                let persisted_assignment = store
                    .get_assignment(&effects.target_assignment_id)
                    .await?
                    .expect("durable child assignment");
                assert_eq!(persisted_assignment.session_id(), effects.child_session_id);
                assert_eq!(persisted_assignment.executor_id(), target_executor);
                assert_eq!(persisted_assignment.resource_intent_ids(), effects.resource_intent_ids);
                let id_bind = match db.backend() {
                    DatabaseBackend::Sqlite => "?",
                    DatabaseBackend::Postgres => "$1",
                };
                let resource_sql = format!(
                    "SELECT branch_id, idempotency_token, CAST(owner_org_id AS TEXT) AS owner_org_id_text \
                     FROM resource_intents WHERE id = {id_bind}"
                );
                let resource = sqlx::query(&resource_sql)
                .bind(&effects.resource_intent_ids[0])
                .fetch_one(db.pool())
                .await?;
                assert_eq!(resource.try_get::<String, _>("branch_id")?, effects.branch_intent_id);
                assert_eq!(
                    resource.try_get::<String, _>("idempotency_token")?,
                    effects.resource_intent_ids[0]
                );
                assert_eq!(
                    resource.try_get::<Option<String>, _>("owner_org_id_text")?.as_deref(),
                    Some(DEFAULT_TENANT_ID)
                );

                let mut conflicting_replay = request.clone();
                conflicting_replay
                    .fork
                    .as_mut()
                    .expect("fork")
                    .resource_plans[0]
                    .planned_name = unique("conflicting-fork-name");
                assert!(store.admit_continuation(&conflicting_replay).await.is_err());
            }

            assert_eq!(store.get(&parent).await?.expect("parent unchanged"), parent_row);
            log.record(format!("{backend}: transition/fork executor matrix and retries passed"));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

fn in_process_profile(source: &ah_local_db::SessionObligation) -> TargetExecutionProfile {
    let capsule = source.launch_capsule.as_ref().expect("managed source capsule");
    TargetExecutionProfile {
        agent_software: source.agent_software.expect("managed source software"),
        version_constraint: source
            .agent_version_constraint
            .clone()
            .expect("managed source version"),
        integration: source.integration_kind.clone().expect("managed source integration"),
        recovery_capability_revision: source
            .capability_revision
            .clone()
            .expect("managed source capability"),
        model: "switched-model".to_string(),
        provider_account_reference: capsule.provider_account_reference.clone(),
        sandbox_policy_digest: capsule.sandbox_policy_digest.clone(),
        approval_policy_digest: capsule.approval_policy_digest.clone(),
        tool_policy_digest: capsule.tool_policy_digest.clone(),
        network_policy_digest: capsule.network_policy_digest.clone(),
        filesystem_policy_digest: capsule.filesystem_policy_digest.clone(),
        secret_policy_digest: capsule.secret_policy_digest.clone(),
        resource_policy_digest: capsule.resource_policy_digest.clone(),
        activation_payloads: capsule.activation_payloads.clone(),
        executor: ExecutorSelector::Current,
        import_mode: capsule.import_mode,
        context_policy: capsule.context_policy.clone(),
    }
}

fn executor_migration_profile(
    source: &ah_local_db::SessionObligation,
    target_executor: &str,
) -> TargetExecutionProfile {
    let mut target = in_process_profile(source);
    target.model = source
        .launch_capsule
        .as_ref()
        .expect("managed source capsule")
        .model
        .explicit_model()
        .expect("continuation source has an explicit model")
        .to_string();
    target.executor = ExecutorSelector::Specific(target_executor.to_string());
    target
}

fn executor_migration_operation(
    root: &str,
    source: &ah_local_db::SessionObligation,
    resolved_executor: &str,
    target_profile: TargetExecutionProfile,
) -> Result<(ContinuationEffectIds, SessionContinuationOperation)> {
    let effects = ContinuationEffectIds::derive(
        &TenantContext::new(ah_local_db::TenantId::new(&source.org_id)?),
        root,
        1,
    )?;
    let mut operation = SessionContinuationOperation::new(
        effects.operation_id.clone(),
        &source.session_id,
        source.execution_epoch,
        ContinuationOperationKind::ExecutorMigration,
        initiator(&source.session_id),
        target_profile,
    )?;
    operation.transition_to(
        ContinuationOperationState::Preflight,
        ContinuationOperationEvidence {
            resolved_target_executor_id: Some(resolved_executor.to_string()),
            target_assignment_intent_id: Some(effects.target_assignment_id.clone()),
            target_resource_intent_ids: effects.resource_intent_ids.clone(),
            ..Default::default()
        },
    )?;
    Ok((effects, operation))
}

fn executor_migration_admission(
    root: &str,
    source: &ah_local_db::SessionObligation,
    resolved_executor: &str,
    target_profile: TargetExecutionProfile,
    assignment: Option<(&str, u64, u64)>,
) -> Result<ContinuationAdmission> {
    let (effects, operation) =
        executor_migration_operation(root, source, resolved_executor, target_profile)?;
    let target_assignment = assignment
        .map(|(executor_id, profile_generation, execution_epoch)| {
            ExecutorSessionAssignment::new(
                effects.target_assignment_id,
                &source.session_id,
                executor_id,
                profile_generation,
                execution_epoch,
                effects.resource_intent_ids.clone(),
            )
        })
        .transpose()?;
    Ok(ContinuationAdmission {
        operation,
        approval: None,
        target_profile_generation: source.profile_generation + 1,
        root_idempotency_key: root.to_string(),
        target_assignment,
        target_resource_plans: vec![ResourceIntentPlan {
            branch_id: source.branch_id.clone().expect("managed source branch"),
            provider: ResourceProvider::Devcontainer,
            resource_kind: "migration-runtime".to_string(),
            planned_name: unique("migration-runtime"),
            idempotency_token: effects.resource_intent_ids[0].clone(),
        }],
        fork: None,
    })
}

fn exact_fork_child(
    effects: &ContinuationEffectIds,
    operation: &SessionContinuationOperation,
) -> NewSessionObligation {
    let target = operation.target_profile();
    let mut child = admission(
        &effects.child_session_id,
        nonterminal_state(
            &effects.child_session_id,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        ),
    );
    child.obligation_id = effects.child_obligation_id.clone();
    child.branch_id = Some(effects.branch_intent_id.clone());
    child.profile_generation = 0;
    child.agent_software = target.agent_software;
    child.integration_kind = target.integration.clone();
    child.agent_version_constraint = target.version_constraint.clone();
    child.capability_revision = target.recovery_capability_revision.clone();
    child.launch_capsule.model = target.model.clone().into();
    child.launch_capsule.provider_account_reference = target.provider_account_reference.clone();
    child.launch_capsule.sandbox_policy_digest = target.sandbox_policy_digest.clone();
    child.launch_capsule.approval_policy_digest = target.approval_policy_digest.clone();
    child.launch_capsule.tool_policy_digest = target.tool_policy_digest.clone();
    child.launch_capsule.network_policy_digest = target.network_policy_digest.clone();
    child.launch_capsule.filesystem_policy_digest = target.filesystem_policy_digest.clone();
    child.launch_capsule.secret_policy_digest = target.secret_policy_digest.clone();
    child.launch_capsule.resource_policy_digest = target.resource_policy_digest.clone();
    child.launch_capsule.activation_payloads = target.activation_payloads.clone();
    child.launch_capsule.import_mode = target.import_mode;
    child.launch_capsule.context_policy = target.context_policy.clone();
    child.start_effect_root_id = effects.child_start_effect_root_id.clone();
    child
}

fn fork_admission(
    root: &str,
    effects: &ContinuationEffectIds,
    operation: SessionContinuationOperation,
    child: NewSessionObligation,
    target_executor: &str,
) -> Result<ContinuationAdmission> {
    Ok(ContinuationAdmission {
        operation,
        approval: None,
        target_profile_generation: 0,
        root_idempotency_key: root.to_string(),
        target_assignment: None,
        target_resource_plans: Vec::new(),
        fork: Some(ForkAdmission {
            child_obligation: child,
            child_assignment: ExecutorSessionAssignment::new(
                effects.target_assignment_id.clone(),
                effects.child_session_id.clone(),
                target_executor,
                0,
                0,
                effects.resource_intent_ids.clone(),
            )?,
            branch_id: effects.branch_intent_id.clone(),
            resource_plans: vec![ResourceIntentPlan {
                branch_id: effects.branch_intent_id.clone(),
                provider: ResourceProvider::AgentHarborFsBranch,
                resource_kind: "writable-branch".to_string(),
                planned_name: unique("fork-branch"),
                idempotency_token: effects.resource_intent_ids[0].clone(),
            }],
        }),
    })
}

#[tokio::test]
async fn test_session_supervision_continuation_obligation_matrix() -> Result<()> {
    let log = TestLog::new("test_session_supervision_continuation_obligation_matrix");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());

            let (parent, parent_row) =
                start_continuation_parent(&store, backend, "matrix-parent").await?;
            let transition_root = unique("same-executor-transition");
            let (transition_effects, transition_operation) =
                transition_operation_with_assignment(&transition_root, &parent, "executor-a")?;
            let transition_assignment = ExecutorSessionAssignment::new(
                transition_effects.target_assignment_id.clone(),
                &parent,
                "executor-a",
                parent_row.profile_generation + 1,
                parent_row.execution_epoch + 1,
                transition_effects.resource_intent_ids.clone(),
            )?;
            let transition_request = ContinuationAdmission {
                operation: transition_operation,
                approval: None,
                target_profile_generation: parent_row.profile_generation + 1,
                root_idempotency_key: transition_root.clone(),
                target_assignment: Some(transition_assignment),
                target_resource_plans: vec![ResourceIntentPlan {
                    branch_id: parent_row.branch_id.clone().expect("parent branch"),
                    provider: ResourceProvider::Devcontainer,
                    resource_kind: "replacement-runtime".to_string(),
                    planned_name: unique("replacement-runtime"),
                    idempotency_token: transition_effects.resource_intent_ids[0].clone(),
                }],
                fork: None,
            };
            let (left, right) = tokio::join!(
                store.admit_continuation(&transition_request),
                store.admit_continuation(&transition_request),
            );
            let left = left?;
            let right = right?;
            assert_eq!(left.effect_ids, right.effect_ids);
            assert_eq!(
                usize::from(left.replayed) + usize::from(right.replayed),
                1,
                "identical concurrent transition must insert exactly once"
            );
            assert_eq!(
                left.assignment_ids,
                vec![transition_effects.target_assignment_id]
            );

            let (missing_parent, missing_parent_row) =
                start_continuation_parent(&store, backend, "missing-assignment-parent").await?;
            let missing_root = unique("missing-assignment-transition");
            let (_, missing_operation) =
                transition_operation_with_assignment(&missing_root, &missing_parent, "executor-a")?;
            assert!(
                store
                    .admit_continuation(&ContinuationAdmission {
                        operation: missing_operation,
                        approval: None,
                        target_profile_generation: missing_parent_row.profile_generation + 1,
                        root_idempotency_key: missing_root,
                        target_assignment: None,
                        target_resource_plans: Vec::new(),
                        fork: None,
                    })
                    .await
                    .is_err(),
                "profile transition without next-epoch assignment must fail"
            );

            let (_, migration_row) =
                start_continuation_parent(&store, backend, "migration-parent").await?;
            let migration_profile = executor_migration_profile(&migration_row, "executor-b");
            let migration_generation = migration_row.profile_generation + 1;
            let migration_epoch = migration_row.execution_epoch + 1;

            let no_assignment_root = unique("migration-no-assignment");
            assert!(
                store
                    .admit_continuation(&executor_migration_admission(
                        &no_assignment_root,
                        &migration_row,
                        "executor-b",
                        migration_profile.clone(),
                        None,
                    )?)
                    .await
                    .is_err(),
                "executor migration without an assignment must fail"
            );
            for (label, executor, generation, epoch) in [
                (
                    "wrong-executor",
                    "executor-c",
                    migration_generation,
                    migration_epoch,
                ),
                (
                    "wrong-generation",
                    "executor-b",
                    migration_generation + 1,
                    migration_epoch,
                ),
                (
                    "wrong-epoch",
                    "executor-b",
                    migration_generation,
                    migration_epoch + 1,
                ),
            ] {
                let root = unique(&format!("migration-{label}"));
                assert!(
                    store
                        .admit_continuation(&executor_migration_admission(
                            &root,
                            &migration_row,
                            "executor-b",
                            migration_profile.clone(),
                            Some((executor, generation, epoch)),
                        )?)
                        .await
                        .is_err(),
                    "executor migration {label} assignment must fail"
                );
            }

            let baseline_profile_json = serde_json::to_value(&migration_profile)?;
            for (field, replacement) in [
                ("agentSoftware", serde_json::json!("Claude")),
                ("versionConstraint", serde_json::json!("=different")),
                ("integration", serde_json::json!("different-integration")),
                (
                    "recoveryCapabilityRevision",
                    serde_json::json!("different-capability"),
                ),
                ("model", serde_json::json!("different-model")),
                (
                    "providerAccountReference",
                    serde_json::json!("secret://provider/different"),
                ),
                ("sandboxPolicyDigest", serde_json::json!(digest('9'))),
                ("approvalPolicyDigest", serde_json::json!(digest('9'))),
                ("toolPolicyDigest", serde_json::json!(digest('9'))),
                ("networkPolicyDigest", serde_json::json!(digest('9'))),
                ("filesystemPolicyDigest", serde_json::json!(digest('9'))),
                ("secretPolicyDigest", serde_json::json!(digest('9'))),
                ("resourcePolicyDigest", serde_json::json!(digest('9'))),
                (
                    "activationPayloads",
                    serde_json::json!([{
                        "component": "agent",
                        "version": "agent-v2",
                        "root": "/activation/versions/agent-v2"
                    }]),
                ),
                ("importMode", serde_json::json!("replay")),
                ("contextPolicy", serde_json::json!("different-context")),
            ] {
                let mut mutated_json = baseline_profile_json.clone();
                mutated_json[field] = replacement;
                let mutated_profile: TargetExecutionProfile = serde_json::from_value(mutated_json)?;
                let root = unique(&format!("migration-profile-{field}"));
                assert!(
                    store
                        .admit_continuation(&executor_migration_admission(
                            &root,
                            &migration_row,
                            "executor-b",
                            mutated_profile,
                            Some(("executor-b", migration_generation, migration_epoch)),
                        )?)
                        .await
                        .is_err(),
                    "executor migration must reject a mutated {field}"
                );
            }

            let same_executor_root = unique("migration-same-executor");
            let same_executor_profile = executor_migration_profile(&migration_row, "executor-a");
            assert!(
                store
                    .admit_continuation(&executor_migration_admission(
                        &same_executor_root,
                        &migration_row,
                        "executor-a",
                        same_executor_profile,
                        Some(("executor-a", migration_generation, migration_epoch)),
                    )?)
                    .await
                    .is_err(),
                "executor migration must change executor placement"
            );

            let valid_migration_root = unique("migration-valid");
            let migrated = store
                .admit_continuation(&executor_migration_admission(
                    &valid_migration_root,
                    &migration_row,
                    "executor-b",
                    migration_profile,
                    Some(("executor-b", migration_generation, migration_epoch)),
                )?)
                .await?;
            assert_eq!(migrated.assignment_ids.len(), 1);

            let (switch_parent, switch_row) =
                start_continuation_parent(&store, backend, "model-switch-parent").await?;
            let switch_root = unique("model-switch");
            let switch_effects =
                ContinuationEffectIds::derive(&TenantContext::default(), &switch_root, 0)?;
            let switch_operation = SessionContinuationOperation::new(
                switch_effects.operation_id.clone(),
                &switch_parent,
                switch_row.execution_epoch,
                ContinuationOperationKind::InProcessModelSwitch,
                initiator(&switch_parent),
                in_process_profile(&switch_row),
            )?;
            let switched = store
                .admit_continuation(&ContinuationAdmission {
                    operation: switch_operation,
                    approval: None,
                    target_profile_generation: switch_row.profile_generation + 1,
                    root_idempotency_key: switch_root,
                    target_assignment: None,
                    target_resource_plans: Vec::new(),
                    fork: None,
                })
                .await?;
            assert!(switched.assignment_ids.is_empty());

            let unassigned_id = unique(&format!("unassigned-switch-{backend}"));
            let activation = TestActivation::new()?;
            let unassigned_admission = activation.bind(admission(
                &unassigned_id,
                nonterminal_state(
                    &unassigned_id,
                    1,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            ));
            let unassigned_receipt =
                pin_start_payloads(&store, &activation, &unassigned_admission).await?;
            let mut unassigned_effects = FaultInjectedStart {
                store: store.clone(),
                session_id: unassigned_id.clone(),
                fail_at: FailAt::Never,
                verify_reservation_before_allocate: false,
            };
            let unassigned_row = store
                .start_managed(
                    &unassigned_admission,
                    Some(&unassigned_receipt),
                    &mut unassigned_effects,
                )
                .await?;
            let unassigned_root = unique("unassigned-model-switch");
            let unassigned_ids =
                ContinuationEffectIds::derive(&TenantContext::default(), &unassigned_root, 0)?;
            let unassigned_operation = SessionContinuationOperation::new(
                unassigned_ids.operation_id,
                &unassigned_id,
                unassigned_row.execution_epoch,
                ContinuationOperationKind::InProcessModelSwitch,
                initiator(&unassigned_id),
                in_process_profile(&unassigned_row),
            )?;
            assert!(
                store
                    .admit_continuation(&ContinuationAdmission {
                        operation: unassigned_operation,
                        approval: None,
                        target_profile_generation: unassigned_row.profile_generation + 1,
                        root_idempotency_key: unassigned_root,
                        target_assignment: None,
                        target_resource_plans: Vec::new(),
                        fork: None,
                    })
                    .await
                    .is_err(),
                "model switch without a durable current assignment must fail"
            );

            let fork_root = unique("exact-fork");
            let (fork_effects, fork_operation) = fork_operation_with_provenance(
                &fork_root,
                &parent,
                ExecutorSelector::Specific("executor-b".to_string()),
                "executor-b",
            )?;
            let exact_child = exact_fork_child(&fork_effects, &fork_operation);

            let mut invalid_children = Vec::new();
            let mut child = exact_child.clone();
            child.agent_software = AgentSoftware::Codex;
            invalid_children.push(("agent", child));
            let mut child = exact_child.clone();
            child.agent_version_constraint = "=wrong".to_string();
            invalid_children.push(("version", child));
            let mut child = exact_child.clone();
            child.integration_kind = "wrong-integration".to_string();
            invalid_children.push(("integration", child));
            let mut child = exact_child.clone();
            child.capability_revision = "wrong-capability".to_string();
            invalid_children.push(("capability", child));
            let mut child = exact_child.clone();
            child.launch_capsule.model = "wrong-model".to_string().into();
            invalid_children.push(("model", child));
            let mut child = exact_child.clone();
            child.launch_capsule.provider_account_reference =
                Some("credential-ref:wrong-account".to_string());
            invalid_children.push(("provider-account", child));
            let mut child = exact_child.clone();
            child.launch_capsule.import_mode = AhrImportMode::Replay;
            invalid_children.push(("import-mode", child));
            let mut child = exact_child.clone();
            child.launch_capsule.context_policy = "wrong-context".to_string();
            invalid_children.push(("context-policy", child));
            let mut child = exact_child.clone();
            child.launch_capsule.activation_payloads[0].version = "wrong-payload".to_string();
            invalid_children.push(("payload", child));
            let mut child = exact_child.clone();
            child.start_effect_root_id = "caller-chosen-child-start".to_string();
            invalid_children.push(("child-start-root", child));
            for (label, child) in invalid_children {
                let invalid = fork_admission(
                    &fork_root,
                    &fork_effects,
                    fork_operation.clone(),
                    child,
                    "executor-b",
                )?;
                assert!(
                    store.admit_continuation(&invalid).await.is_err(),
                    "fork child mismatch '{label}' must fail closed"
                );
                assert!(store.get(&fork_effects.child_session_id).await?.is_none());
            }
            for label in [
                "sandbox",
                "approval",
                "tool",
                "network",
                "filesystem",
                "secret",
                "resource",
            ] {
                let mut child = exact_child.clone();
                match label {
                    "sandbox" => child.launch_capsule.sandbox_policy_digest = digest('2'),
                    "approval" => child.launch_capsule.approval_policy_digest = digest('2'),
                    "tool" => child.launch_capsule.tool_policy_digest = digest('2'),
                    "network" => child.launch_capsule.network_policy_digest = digest('2'),
                    "filesystem" => child.launch_capsule.filesystem_policy_digest = digest('2'),
                    "secret" => child.launch_capsule.secret_policy_digest = digest('2'),
                    "resource" => child.launch_capsule.resource_policy_digest = digest('2'),
                    _ => unreachable!(),
                }
                assert!(
                    store
                        .admit_continuation(&fork_admission(
                            &fork_root,
                            &fork_effects,
                            fork_operation.clone(),
                            child,
                            "executor-b",
                        )?)
                        .await
                        .is_err(),
                    "fork {label} policy mismatch must fail closed"
                );
            }

            let fork_request = fork_admission(
                &fork_root,
                &fork_effects,
                fork_operation.clone(),
                exact_child,
                "executor-b",
            )?;
            let first = store.admit_continuation(&fork_request).await?;
            let replay = store.admit_continuation(&fork_request).await?;
            assert!(!first.replayed);
            assert!(replay.replayed);
            let persisted_child = store
                .get(&fork_effects.child_session_id)
                .await?
                .expect("persisted exact fork child");
            assert_eq!(
                persisted_child.start_effect_root_id.as_deref(),
                Some(fork_effects.child_start_effect_root_id.as_str())
            );
            assert_eq!(
                persisted_child
                    .launch_capsule
                    .as_ref()
                    .expect("child capsule")
                    .activation_payloads,
                fork_operation.target_profile().activation_payloads
            );
            log.record(format!(
                "{backend}: checked transition/model-switch/fork matrix passed"
            ));
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// A runner report of `kind` for `session_id` under `epoch` (Agent Session
/// Supervision §3.3).
fn runner_report(
    session_id: &str,
    epoch: Option<u64>,
    kind: ah_domain_types::session_supervision::RunnerReportKind,
    sent_at_ms: u64,
) -> ah_domain_types::session_supervision::RunnerReport {
    use ah_domain_types::session_supervision::{
        RUNNER_REPORT_SCHEMA, RunnerContainmentState, RunnerReport, RunnerReportKind,
    };
    RunnerReport {
        schema: RUNNER_REPORT_SCHEMA,
        kind,
        session_id: session_id.to_string(),
        execution_epoch: epoch,
        runner_pid: 4242,
        host_boot_id: "boot-fixture".to_string(),
        sent_at_ms,
        containment: RunnerContainmentState {
            cgroup: Some("/sys/fs/cgroup/user.slice/ah-runner-s-1/session".to_string()),
            populated: Some(kind == RunnerReportKind::Heartbeat),
            oom_kill: Some(0),
            oom_group_kill: Some(0),
            unavailable: None,
        },
        end: (kind == RunnerReportKind::Ended)
            .then(|| serde_json::json!({"evidence": {"class": "vanished_process"}})),
    }
}

/// Counts the statements sqlx logs (`sqlx::query` events) while installed.
struct StatementCounter(Arc<AtomicU64>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StatementCounter {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// RA-M4 follow-up (the daemon's idle wakeups scale with the runners'
/// heartbeats, one every 5 s per session): storing one heartbeat, which
/// differs from the last only in its time, costs the database a bounded
/// handful of statements, not one lookup per table of the tenant's spelling
/// plus a read, a clock query and a write. `synchronous = FULL` stays: the
/// cost to cut is the statements, not the commit's durability.
#[tokio::test(flavor = "current_thread")]
async fn test_session_supervision_a_heartbeat_costs_a_bounded_number_of_statements() -> Result<()> {
    use ah_domain_types::session_supervision::RunnerReportKind::Heartbeat;
    use ah_local_db::RunnerReportRecording as Recorded;
    use tracing_subscriber::layer::SubscriberExt;
    /// BEGIN, the one UPDATE, COMMIT, and one spare.
    const STATEMENT_BUDGET: u64 = 4;

    // The repository's pools turn sqlx's statement logging off, so the
    // statements are counted on a second pool of the test's own, over the same
    // file, with logging on. The row is admitted through the repository's.
    let directory = tempfile::tempdir().context("create the SQLite fixture")?;
    let url = format!("sqlite:{}", directory.path().join("cost.sqlite").display());
    let db = Database::open(&url, &PoolConfig::default()).await.context("open SQLite")?;
    let counting_pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .context("open the counting pool")?;
    let admit_store = SessionObligationStore::new(db.pool(), &TenantContext::default());
    let store = SessionObligationStore::new(&counting_pool, &TenantContext::default());
    let session_id = unique("runner-report-cost");
    admit_store
        .admit_start(&admission(
            &session_id,
            nonterminal_state(
                &session_id,
                9,
                DesiredProgress::Progressing,
                ObservedExecution::Absent,
            ),
        ))
        .await?;
    let counted = Arc::new(AtomicU64::new(0));
    let subscriber = tracing_subscriber::registry()
        .with(tracing_subscriber::filter::LevelFilter::TRACE)
        .with(StatementCounter(Arc::clone(&counted)));
    // SQLite runs a statement on the connection's own worker thread, where a
    // thread-local subscriber is not set, so the counter is the process's
    // default. Each test is its own process under nextest (the repository's
    // runner), so only this test's statements are counted.
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|error| anyhow::anyhow!("a tracing subscriber is already set: {error}"))?;

    // The first report is stored from nothing; measure the ones after it.
    let first = runner_report(&session_id, Some(9), Heartbeat, 1);
    anyhow::ensure!(store.record_runner_report(&first).await? == Recorded::Stored);
    let mut worst = 0;
    for sent_at_ms in 2..=6 {
        let before = counted.load(Ordering::Relaxed);
        let beat = runner_report(&session_id, Some(9), Heartbeat, sent_at_ms);
        anyhow::ensure!(store.record_runner_report(&beat).await? == Recorded::Stored);
        worst = worst.max(counted.load(Ordering::Relaxed) - before);
    }
    // The fast path matches the row by session AND tenant: a runner of
    // another organization presenting this session's id stores nothing.
    let other = TenantContext::new(
        ah_local_db::TenantId::new("00000000-0000-4000-8000-0000000000b2").expect("other org"),
    );
    let foreign = SessionObligationStore::new(db.pool(), &other);
    let (kept, kept_at) =
        store.latest_runner_report(&session_id).await?.expect("the stored heartbeat");
    let forged = runner_report(&session_id, Some(9), Heartbeat, 99);
    let outcome = foreign.record_runner_report(&forged).await?;
    anyhow::ensure!(
        outcome != Recorded::Stored,
        "another organization's heartbeat was stored: {outcome:?}"
    );
    let (after, after_at) =
        store.latest_runner_report(&session_id).await?.expect("the stored heartbeat");
    anyhow::ensure!(
        after == kept && after_at == kept_at,
        "another organization's heartbeat changed the row: {after:?}"
    );
    anyhow::ensure!(
        worst > 0,
        "no statement was counted: the sqlx::query events are not reaching the counter"
    );
    anyhow::ensure!(
        worst <= STATEMENT_BUDGET,
        "a heartbeat cost {worst} statements (budget {STATEMENT_BUDGET})"
    );
    Ok(())
}

/// Seconds between the stored arrival time of `session_id`'s latest runner
/// report and now, read on SQLite.
async fn seconds_behind(db: &Database, session_id: &str) -> Result<i64> {
    let row = sqlx::query(
        "SELECT CAST(strftime('%s','now') AS INTEGER) \
         - CAST(strftime('%s', latest_heartbeat_at) AS INTEGER) AS behind \
         FROM session_obligations WHERE session_id = ?",
    )
    .bind(session_id)
    .fetch_one(db.pool())
    .await?;
    Ok(row.try_get("behind")?)
}

/// RA-M12 review F1 (Agent Session Supervision §3.3 rule 3): a beat the daemon
/// held in memory and writes later, at its shutdown, is stored with the time
/// it arrived, so a runner that died hours earlier without an end record
/// still reads stale. Contrast: the plain store stamps the time of writing.
#[tokio::test(flavor = "current_thread")]
async fn test_session_supervision_a_held_report_is_stored_with_the_time_it_arrived() -> Result<()> {
    use ah_domain_types::session_supervision::RunnerReportKind::Heartbeat;
    use ah_local_db::RunnerReportRecording as Recorded;
    let directory = tempfile::tempdir().context("create the SQLite fixture")?;
    let url = format!("sqlite:{}", directory.path().join("aged.sqlite").display());
    let db = Database::open(&url, &PoolConfig::default()).await.context("open SQLite")?;
    let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
    let session_id = unique("runner-report-aged");
    store
        .admit_start(&admission(
            &session_id,
            nonterminal_state(
                &session_id,
                9,
                DesiredProgress::Progressing,
                ObservedExecution::Absent,
            ),
        ))
        .await?;
    anyhow::ensure!(
        store
            .record_runner_report(&runner_report(&session_id, Some(9), Heartbeat, 1))
            .await?
            == Recorded::Stored
    );

    // Held three minutes ago, written now: stored as three minutes old.
    let mut held = runner_report(&session_id, Some(9), Heartbeat, 2);
    held.containment.oom_kill = Some(1);
    anyhow::ensure!(
        store.record_runner_report_aged(&held, Duration::from_secs(180)).await? == Recorded::Stored
    );
    let behind = seconds_behind(&db, &session_id).await?;
    anyhow::ensure!(
        (179..240).contains(&behind),
        "a beat that arrived 180 s ago is stored {behind} s old"
    );

    // The plain store, which the shutdown flush used, stamps now.
    let mut plain = runner_report(&session_id, Some(9), Heartbeat, 3);
    plain.containment.oom_kill = Some(2);
    anyhow::ensure!(store.record_runner_report(&plain).await? == Recorded::Stored);
    let behind = seconds_behind(&db, &session_id).await?;
    anyhow::ensure!(behind < 30, "the plain store stamped {behind} s old");
    Ok(())
}

/// RA-M12 review F4: a stored report that is not valid JSON does not fail every
/// heartbeat after it; the next heartbeat replaces it.
#[tokio::test(flavor = "current_thread")]
async fn test_session_supervision_a_stored_report_that_is_not_json_is_replaced() -> Result<()> {
    use ah_domain_types::session_supervision::RunnerReportKind::Heartbeat;
    use ah_local_db::RunnerReportRecording as Recorded;
    let directory = tempfile::tempdir().context("create the SQLite fixture")?;
    let url = format!(
        "sqlite:{}",
        directory.path().join("broken.sqlite").display()
    );
    let db = Database::open(&url, &PoolConfig::default()).await.context("open SQLite")?;
    let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
    let session_id = unique("runner-report-broken");
    store
        .admit_start(&admission(
            &session_id,
            nonterminal_state(
                &session_id,
                9,
                DesiredProgress::Progressing,
                ObservedExecution::Absent,
            ),
        ))
        .await?;
    sqlx::query(
        "UPDATE session_obligations SET latest_heartbeat_json = 'not json', \
         latest_heartbeat_at = '2026-01-01T00:00:00.000Z' WHERE session_id = ?",
    )
    .bind(&session_id)
    .execute(db.pool())
    .await?;
    let beat = runner_report(&session_id, Some(9), Heartbeat, 5);
    let outcome = store.record_runner_report(&beat).await?;
    anyhow::ensure!(
        outcome == Recorded::Stored,
        "a heartbeat over a broken report: {outcome:?}"
    );
    let (stored, _) = store.latest_runner_report(&session_id).await?.expect("a stored report");
    anyhow::ensure!(
        stored == beat,
        "the broken report was not replaced: {stored:?}"
    );
    Ok(())
}

/// Agent Session Supervision §3.3 (operator decision 2026-11-25), on SQLite
/// and PostgreSQL: the latest runner report is stored in the obligation only
/// for its current execution epoch; an end record is not replaced by a
/// heartbeat of its epoch; storing a report leaves `revision` alone, so a
/// concurrent recovery claim still wins its compare-and-swap, and a report of
/// the superseded epoch is then refused; a terminal obligation takes none.
#[tokio::test]
async fn test_session_supervision_runner_report_is_stored_for_the_current_epoch() -> Result<()> {
    use ah_domain_types::session_supervision::RunnerReportKind::{Ended, Heartbeat};
    use ah_local_db::RunnerReportRecording as Recorded;
    let log =
        TestLog::new("test_session_supervision_runner_report_is_stored_for_the_current_epoch");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session_id = unique(&format!("runner-report-{backend}"));
            store
                .admit_start(&admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        9,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let before = store.get(&session_id).await?.expect("admitted row");

            let outcome = store
                .record_runner_report(&runner_report(&session_id, None, Heartbeat, 1))
                .await?;
            log.record(format!("{backend}: no epoch -> {outcome:?}"));
            anyhow::ensure!(outcome == Recorded::NoEpoch, "{backend}: {outcome:?}");
            let outcome = store
                .record_runner_report(&runner_report(&session_id, Some(8), Heartbeat, 1))
                .await?;
            log.record(format!("{backend}: epoch 8 -> {outcome:?}"));
            anyhow::ensure!(
                outcome == Recorded::OtherEpoch { current: 9 },
                "{backend}: a report of another epoch: {outcome:?}"
            );
            anyhow::ensure!(
                store.latest_runner_report(&session_id).await?.is_none(),
                "{backend}: a refused report was stored"
            );

            let first = runner_report(&session_id, Some(9), Heartbeat, 1);
            anyhow::ensure!(store.record_runner_report(&first).await? == Recorded::Stored);
            let (stored, at) =
                store.latest_runner_report(&session_id).await?.expect("stored heartbeat");
            anyhow::ensure!(
                stored == first && at.is_some(),
                "{backend}: {stored:?} at {at:?}"
            );
            anyhow::ensure!(
                store.record_runner_report(&first).await? == Recorded::Unchanged,
                "{backend}: a repeated report is not unchanged"
            );
            let row = store.get(&session_id).await?.expect("row after heartbeat");
            anyhow::ensure!(
                row.revision == before.revision
                    && row.observed_execution() == before.observed_execution(),
                "{backend}: a heartbeat changed the revision or the observed state"
            );
            anyhow::ensure!(
                row.latest_heartbeat_at.is_some(),
                "{backend}: no arrival time"
            );

            let end = runner_report(&session_id, Some(9), Ended, 2);
            anyhow::ensure!(store.record_runner_report(&end).await? == Recorded::Stored);
            let late = runner_report(&session_id, Some(9), Heartbeat, 3);
            let outcome = store.record_runner_report(&late).await?;
            log.record(format!("{backend}: heartbeat after the end -> {outcome:?}"));
            anyhow::ensure!(
                outcome == Recorded::EndAlreadyRecorded,
                "{backend}: a heartbeat replaced the end record: {outcome:?}"
            );
            let (stored, _) = store.latest_runner_report(&session_id).await?.expect("end");
            anyhow::ensure!(stored == end, "{backend}: the end record is not kept");

            // A claim that advances the epoch still wins after the reports,
            // and the superseded epoch's reports are refused afterwards.
            let claim = store
                .claim_recovery(&session_id, 9, "supervisor", 60, RecoveryCause::AgentCrash)
                .await?;
            anyhow::ensure!(claim.claimed(), "{backend}: the claim lost to a report");
            let outcome = store
                .record_runner_report(&runner_report(&session_id, Some(9), Ended, 4))
                .await?;
            log.record(format!("{backend}: superseded epoch -> {outcome:?}"));
            anyhow::ensure!(
                outcome == Recorded::OtherEpoch { current: 10 },
                "{backend}: a superseded epoch's report: {outcome:?}"
            );
            let outcome = store
                .record_runner_report(&runner_report(&unique("no-such"), Some(1), Heartbeat, 1))
                .await?;
            anyhow::ensure!(outcome == Recorded::NoObligation, "{backend}: {outcome:?}");

            // A terminal obligation takes no report, even of its own epoch.
            let closed = unique(&format!("runner-report-terminal-{backend}"));
            store
                .admit_start(&admission(
                    &closed,
                    terminal_state(&closed, 3, ObservedExecution::Absent),
                ))
                .await?;
            let outcome = store
                .record_runner_report(&runner_report(&closed, Some(3), Heartbeat, 1))
                .await?;
            log.record(format!("{backend}: terminal obligation -> {outcome:?}"));
            anyhow::ensure!(
                outcome == Recorded::Terminal,
                "{backend}: a terminal obligation took a report: {outcome:?}"
            );
            anyhow::ensure!(
                store.latest_runner_report(&closed).await?.is_none(),
                "{backend}: a report was stored for a terminal obligation"
            );
        }
        Ok(())
    }
    .await;
    result.map_err(|error| anyhow::anyhow!("{error:#}\n{}", log.hint()))
}

/// How long [`ObligationWriterBetweenReadAndWrite`] gives its concurrent
/// writer to commit before it lets the report's write go on. A writer that
/// is not waiting on a lock commits within milliseconds; one that is waits
/// on the report's transaction, and would wait the whole grace for nothing.
const CONCURRENT_WRITER_GRACE: Duration = Duration::from_millis(300);

/// A lifecycle probe that, each time `record_runner_report` has read the
/// obligation row and before it writes the report, starts a concurrent
/// writer of that very row on another pooled connection (a committed
/// `revision` bump, which the report's conditional write does not read) and
/// lets the report go on once that writer committed, or after
/// [`CONCURRENT_WRITER_GRACE`] when the writer is still waiting for a lock.
/// The writers still waiting are kept for the test to see them commit.
struct ObligationWriterBetweenReadAndWrite {
    db: Database,
    log: TestLog,
    pending: std::sync::Mutex<Vec<tokio::task::JoinHandle<Result<()>>>>,
}

impl ObligationWriterBetweenReadAndWrite {
    async fn write(db: Database, session_id: String) -> Result<()> {
        let sql = match db.backend() {
            DatabaseBackend::Sqlite => {
                "UPDATE session_obligations SET revision = revision + 1 WHERE session_id = ?"
            }
            DatabaseBackend::Postgres => {
                "UPDATE session_obligations SET revision = revision + 1 WHERE session_id = $1"
            }
        };
        let changed = sqlx::query(sql).bind(&session_id).execute(db.pool()).await?.rows_affected();
        anyhow::ensure!(changed == 1, "the concurrent writer changed {changed} rows");
        Ok(())
    }
}

#[async_trait]
impl SessionObligationLifecycleProbe for ObligationWriterBetweenReadAndWrite {
    async fn row_lock_requested(&self, _: SessionObligationLifecycleOperation, _: &str) {}

    async fn row_lock_acquired(&self, _: SessionObligationLifecycleOperation, _: &str) {}

    async fn runner_report_read(&self, session_id: &str) {
        let mut writer = tokio::spawn(Self::write(self.db.clone(), session_id.to_string()));
        match timeout(CONCURRENT_WRITER_GRACE, &mut writer).await {
            Ok(joined) => {
                let outcome = joined.map_err(anyhow::Error::from).and_then(|result| result);
                self.log.record(format!(
                    "concurrent writer committed between the read and the write: {outcome:?}"
                ));
                // Keep a failed writer for the test to report.
                if outcome.is_err() {
                    self.pending
                        .lock()
                        .expect("pending writers")
                        .push(tokio::spawn(async move { outcome }));
                }
            }
            Err(_) => {
                self.log.record("concurrent writer waits for the report's write lock");
                self.pending.lock().expect("pending writers").push(writer);
            }
        }
    }
}

/// The defect of the internal issue record
/// (Agent Session Supervision §3.3 rules 3 and 4, "Storing on a busy
/// ledger"; §4 "The supervisor pass over an ended runner report" acts only on
/// a stored `ended` report), on a file-backed WAL SQLite ledger and on
/// PostgreSQL: another writer of the obligation row commits between
/// `record_runner_report`'s read of the row and its write of the report, and
/// every report is stored anyway, and the concurrent writer commits too. On
/// SQLite a transaction that read first fails such an upgrade at once with
/// `SQLITE_BUSY_SNAPSHOT` (517), which the busy timeout does not wait out
/// (<https://www.sqlite.org/rescode.html#busy_snapshot>); a transaction that
/// takes the write lock before it reads makes the writer wait instead.
///
/// Only the store's read-then-write path (the "slow path") has a read to
/// race: a heartbeat that its one-statement update can store (RA-M12) never
/// reads the row, so this test drives only reports that take the slow path.
/// Its heartbeats each replace a stored report that is not JSON, which makes
/// the one-statement update's JSON functions fail (the case of
/// `test_session_supervision_a_stored_report_that_is_not_json_is_replaced`),
/// and its `ended` reports take the slow path always: the first replaces the
/// last heartbeat, each later one the previous `ended` report of the epoch.
/// The vacuity guard counts the concurrent writers that committed, one per
/// report, so a report that took the one-statement update instead (and met
/// no writer) fails the test.
///
/// Not real, and why: the interleaving is placed by the store's test-only
/// lifecycle probe (`SessionObligationLifecycleProbe::runner_report_read`),
/// which only starts a real writer on a real pooled connection at that point;
/// the databases, the transactions and the locks are the real ones.
#[tokio::test]
async fn test_session_supervision_runner_report_is_stored_past_a_concurrent_writer() -> Result<()> {
    use ah_domain_types::session_supervision::RunnerReportKind::{Ended, Heartbeat};
    use ah_local_db::RunnerReportRecording as Recorded;
    /// Slow-path heartbeats, then slow-path `ended` reports.
    const HEARTBEATS: u64 = 4;
    const ENDS: u64 = 4;
    let log =
        TestLog::new("test_session_supervision_runner_report_is_stored_past_a_concurrent_writer");
    let result: Result<()> = async {
        let (_sqlite_directory, databases) = callback_visible_databases(&log).await?;
        for (backend, db) in databases {
            let probe = Arc::new(ObligationWriterBetweenReadAndWrite {
                db: db.clone(),
                log: log.clone(),
                pending: std::sync::Mutex::new(Vec::new()),
            });
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default())
                .with_lifecycle_probe(probe.clone());
            let session_id = unique(&format!("runner-report-race-{backend}"));
            store
                .admit_start(&admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        5,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let before = store.get(&session_id).await?.context("the admitted obligation")?.revision;
            let not_json = match db.backend() {
                DatabaseBackend::Sqlite => {
                    "UPDATE session_obligations SET latest_heartbeat_json = 'not json' \
                     WHERE session_id = ?"
                }
                DatabaseBackend::Postgres => {
                    "UPDATE session_obligations SET latest_heartbeat_json = 'not json' \
                     WHERE session_id = $1"
                }
            };
            let mut failures = Vec::new();
            let mut last = None;
            for round in 1..=HEARTBEATS + ENDS {
                let kind = if round > HEARTBEATS { Ended } else { Heartbeat };
                if kind == Heartbeat {
                    // Leaves `revision` alone, so the vacuity guard below
                    // counts only the concurrent writers.
                    let changed = sqlx::query(not_json)
                        .bind(&session_id)
                        .execute(db.pool())
                        .await?
                        .rows_affected();
                    anyhow::ensure!(
                        changed == 1,
                        "{backend}: the stored report was not replaced"
                    );
                }
                let report = runner_report(&session_id, Some(5), kind, round);
                let outcome = store.record_runner_report(&report).await;
                log.record(format!("{backend}: round {round} {kind:?} -> {outcome:?}"));
                match outcome {
                    Ok(Recorded::Stored) => last = Some(report),
                    other => failures.push(format!("round {round} {kind:?}: {other:?}")),
                }
            }
            let writers: Vec<_> =
                probe.pending.lock().expect("pending writers").drain(..).collect();
            for writer in writers {
                let outcome = timeout(Duration::from_secs(90), writer)
                    .await
                    .context("a concurrent writer never committed")?;
                if let Err(error) = outcome.map_err(anyhow::Error::from).and_then(|r| r) {
                    failures.push(format!("concurrent writer: {error:#}"));
                }
            }
            anyhow::ensure!(
                failures.is_empty(),
                "{backend}: a report lost to a concurrent writer: {failures:#?}"
            );
            let (stored, _) =
                store.latest_runner_report(&session_id).await?.context("a stored report")?;
            anyhow::ensure!(
                Some(&stored) == last.as_ref() && stored.kind == Ended,
                "{backend}: the stored report is not the last ended one: {stored:?}"
            );
            // Vacuity guard: every round reached the slow path's read, and
            // its concurrent writer ran and committed, so each report met one
            // (storing a report itself leaves `revision` alone, §3.3 "Only
            // the current epoch writes").
            let row = store.get(&session_id).await?.context("the obligation row")?;
            log.record(format!("{backend}: revision {before} -> {}", row.revision));
            anyhow::ensure!(
                row.revision == before + HEARTBEATS + ENDS,
                "{backend}: {} concurrent writers committed, not one per report ({})",
                row.revision.saturating_sub(before),
                HEARTBEATS + ENDS
            );
        }
        Ok(())
    }
    .await;
    result.map_err(|error| anyhow::anyhow!("{error:#}\n{}", log.hint()))
}

/// The obligation's `daemon_boot_id` and the session's durable
/// `session_supervision` events, read for the adoption test.
async fn adoption_state(db: &Database, session_id: &str) -> Result<(Option<String>, Vec<String>)> {
    let bind = match db.backend() {
        DatabaseBackend::Sqlite => "?",
        DatabaseBackend::Postgres => "$1",
    };
    let boot: Option<String> = sqlx::query(&format!(
        "SELECT daemon_boot_id FROM session_obligations WHERE session_id = {bind}"
    ))
    .bind(session_id)
    .fetch_one(db.pool())
    .await?
    .try_get("daemon_boot_id")?;
    let events = sqlx::query(&format!(
        "SELECT payload FROM session_events WHERE session_id = {bind} \
         AND kind = 'session_supervision' ORDER BY seq"
    ))
    .bind(session_id)
    .fetch_all(db.pool())
    .await?
    .iter()
    .map(|row| row.try_get::<Option<String>, _>("payload").map(Option::unwrap_or_default))
    .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok((boot, events))
}

/// Make every insert of a `session_events` row for `session_id` fail, with a
/// trigger named `name`; or remove it again.
async fn fail_event_inserts(db: &Database, name: &str, session_id: &str, on: bool) -> Result<()> {
    let statements: Vec<String> = match (db.backend(), on) {
        (DatabaseBackend::Sqlite, true) => vec![format!(
            "CREATE TRIGGER {name} BEFORE INSERT ON session_events \
             WHEN NEW.session_id = '{session_id}' BEGIN SELECT RAISE(ABORT, 'injected'); END"
        )],
        (DatabaseBackend::Sqlite, false) => vec![format!("DROP TRIGGER {name}")],
        (DatabaseBackend::Postgres, true) => vec![
            format!(
                "CREATE FUNCTION {name}() RETURNS trigger AS $$ BEGIN \
                 IF NEW.session_id = '{session_id}' THEN RAISE EXCEPTION 'injected'; END IF; \
                 RETURN NEW; END $$ LANGUAGE plpgsql"
            ),
            format!(
                "CREATE TRIGGER {name} BEFORE INSERT ON session_events FOR EACH ROW \
                 EXECUTE FUNCTION {name}()"
            ),
        ],
        (DatabaseBackend::Postgres, false) => vec![
            format!("DROP TRIGGER {name} ON session_events"),
            format!("DROP FUNCTION {name}()"),
        ],
    };
    for statement in statements {
        sqlx::query(&statement).execute(db.pool()).await?;
    }
    Ok(())
}

/// Agent Session Supervision §4, operator decision 2026-12-06, requirement
/// 3, on SQLite and PostgreSQL: adopting a surviving execution records the
/// adopting daemon's boot id as the obligation's `daemon_boot_id` and appends
/// the `execution_adopted` event in one transaction. An adoption of an
/// execution the obligation no longer names writes neither; and when the
/// event cannot be appended (a trigger makes the insert fail, a real database
/// fault), the boot id is not changed either: both are present or neither is.
/// The epoch and the published identity are kept.
#[tokio::test]
async fn test_session_supervision_execution_adoption_is_atomic() -> Result<()> {
    let log = TestLog::new("test_session_supervision_execution_adoption_is_atomic");
    let result: Result<()> = async {
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session_id = unique(&format!("adoption-{backend}"));
            store
                .admit_start(&admission(
                    &session_id,
                    nonterminal_state(
                        &session_id,
                        5,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            // The published identity of the execution a launch made live,
            // set directly: what this test checks is the adoption, not the
            // launch that publishes it.
            let (a, b, c, d) = match db.backend() {
                DatabaseBackend::Sqlite => ("?", "?", "?", "?"),
                DatabaseBackend::Postgres => ("$1", "$2", "$3", "$4"),
            };
            sqlx::query(&format!(
                "UPDATE session_obligations SET process_id = {a}, process_birth_identity = {b}, \
                 daemon_boot_id = {c} WHERE session_id = {d}"
            ))
            .bind(4242_i64)
            .bind("linux-starttime:777")
            .bind("daemon-boot:first")
            .bind(&session_id)
            .execute(db.pool())
            .await?;
            let before = store.get(&session_id).await?.expect("admitted row");
            let payload = r#"{"type":"session_supervision","phase":"execution_adopted"}"#;
            let adoption = ah_local_db::ExecutionAdoption {
                session_id: &session_id,
                execution_epoch: before.execution_epoch,
                process_id: 4242,
                process_birth_identity: "linux-starttime:777",
                adopting_daemon_boot_id: "daemon-boot:second",
                event_kind: "session_supervision",
                event_payload: payload,
            };

            // Another start time: not the execution the obligation names.
            let stale = store
                .record_execution_adopted(&ah_local_db::ExecutionAdoption {
                    process_birth_identity: "linux-starttime:778",
                    ..adoption
                })
                .await;
            let state = adoption_state(&db, &session_id).await?;
            log.record(format!("{backend}: stale -> {stale:?}, {state:?}"));
            anyhow::ensure!(stale.is_err(), "{backend}: a stale adoption was recorded");
            anyhow::ensure!(
                state == (Some("daemon-boot:first".to_string()), Vec::new()),
                "{backend}: a refused adoption wrote {state:?}"
            );

            // The event cannot be appended: nothing is written.
            let trigger = format!("fail_adoption_{backend}_{}", std::process::id());
            fail_event_inserts(&db, &trigger, &session_id, true).await?;
            let failed = store.record_execution_adopted(&adoption).await;
            fail_event_inserts(&db, &trigger, &session_id, false).await?;
            let state = adoption_state(&db, &session_id).await?;
            log.record(format!(
                "{backend}: injected fault -> {failed:?}, {state:?}"
            ));
            anyhow::ensure!(
                failed.is_err(),
                "{backend}: the injected fault was not seen"
            );
            anyhow::ensure!(
                state == (Some("daemon-boot:first".to_string()), Vec::new()),
                "{backend}: the boot id changed without its event: {state:?}"
            );

            // The adoption: both, and the execution unchanged.
            let seq = store.record_execution_adopted(&adoption).await?;
            let state = adoption_state(&db, &session_id).await?;
            let after = store.get(&session_id).await?.expect("row");
            log.record(format!("{backend}: adopted seq {seq}, {state:?}"));
            anyhow::ensure!(
                state
                    == (
                        Some("daemon-boot:second".to_string()),
                        vec![payload.to_string()]
                    ),
                "{backend}: adoption wrote {state:?}"
            );
            anyhow::ensure!(
                after.execution_epoch == before.execution_epoch
                    && after.revision == before.revision + 1,
                "{backend}: epoch {} -> {}, revision {} -> {}",
                before.execution_epoch,
                after.execution_epoch,
                before.revision,
                after.revision
            );
        }
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}
