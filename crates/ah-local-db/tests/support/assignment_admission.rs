// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real-database schedules for initial executor assignment admission.
use super::*;
use sha2::Digest;
use tokio::task::JoinHandle;

#[derive(Clone, Copy, Debug)]
enum Competitor {
    Terminal,
    Claim,
}

impl Competitor {
    async fn run(self, store: SessionObligationStore, id: String) -> Result<()> {
        match self {
            Self::Terminal => anyhow::ensure!(
                store
                    .commit_terminal(&terminal_state(&id, 0, ObservedExecution::Absent), 0)
                    .await?,
                "terminal contender must win after assignment commits"
            ),
            Self::Claim => anyhow::ensure!(
                store
                    .claim_recovery(
                        &id,
                        0,
                        &unique("assignment-claim"),
                        60,
                        RecoveryCause::AgentCrash
                    )
                    .await?
                    .claimed(),
                "claim contender must win after assignment commits"
            ),
        }
        Ok(())
    }
}

/// All three pools own different physical connections. The observer must never
/// borrow either worker's sole connection while that worker is paused.
struct Connections {
    directory: TempDir,
    dbs: Vec<Database>,
    postgres: bool,
    worker_pids: Vec<i32>,
    applications: Vec<String>,
}

impl Connections {
    async fn open(postgres: bool, log: &TestLog) -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let mut dbs = Vec::new();
        let mut worker_pids = Vec::new();
        let mut applications = Vec::new();
        for index in 0..3 {
            let pool = PoolConfig {
                min_connections: 1,
                max_connections: 1,
                ..PoolConfig::default()
            };
            let app = unique(&format!("assignment-worker-{index}"));
            let db = if postgres {
                let url =
                    std::env::var("DATABASE_URL").context("real ephemeral PostgreSQL required")?;
                Database::open_postgres(
                    &url,
                    &PostgresConfig {
                        pool,
                        application_name: Some(app.clone()),
                        ..PostgresConfig::default()
                    },
                )
                .await?
            } else {
                Database::open_sqlite_path(&directory.path().join("assignment.sqlite"), &pool)
                    .await?
            };
            if postgres {
                // open_postgres uses a separate migration PgPool. Enroll the
                // actual single runtime AnyPool connection, then read it back
                // before using the label to identify a lock owner.
                sqlx::query("SELECT set_config('application_name', $1, false)")
                    .bind(&app)
                    .execute(db.pool())
                    .await?;
                let enrolled: String =
                    sqlx::query_scalar("SELECT current_setting('application_name')")
                        .fetch_one(db.pool())
                        .await?;
                anyhow::ensure!(enrolled == app, "runtime backend label was not installed");
                let pid: i32 =
                    sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(db.pool()).await?;
                worker_pids.push(pid);
                applications.push(app);
            } else {
                let mode: String =
                    sqlx::query_scalar("PRAGMA journal_mode").fetch_one(db.pool()).await?;
                anyhow::ensure!(
                    mode == "wal",
                    "assignment fixture must use real file-backed WAL"
                );
                // TEMP schema is physical-connection-local: a peer's marker
                // cannot be visible even though all pools share the same file.
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM sqlite_temp_master WHERE name = 'physical_marker'",
                )
                .fetch_one(db.pool())
                .await?;
                anyhow::ensure!(
                    count == 0,
                    "must not reacquire another worker's physical connection"
                );
                sqlx::query("CREATE TEMP TABLE physical_marker (value INTEGER)")
                    .execute(db.pool())
                    .await?;
            }
            dbs.push(db);
        }
        if postgres {
            anyhow::ensure!(
                worker_pids.iter().collect::<std::collections::BTreeSet<_>>().len() == 3,
                "each worker and observer needs an independent PostgreSQL backend"
            );
        }
        log.record(format!(
            "postgres={postgres} database={} physical_pids={worker_pids:?}",
            directory.path().display()
        ));
        Ok(Self {
            directory,
            dbs,
            postgres,
            worker_pids,
            applications,
        })
    }

    fn store(&self, index: usize) -> SessionObligationStore {
        // Like the other ledger primitive fixtures, exercise explicit tenant
        // predicates on the real pool. Hosted signed-context/RLS setup belongs
        // to hosted_rls_boot, not a fabricated context provider in this test.
        SessionObligationStore::new(self.dbs[index].pool(), &TenantContext::default())
    }

    async fn close(self) {
        for db in self.dbs {
            db.close().await;
        }
        // Close all pools before TempDir drops the SQLite WAL/database.
    }

    async fn prove_blocked(
        &self,
        competitor: &JoinHandle<Result<()>>,
        log: &TestLog,
    ) -> Result<()> {
        if self.postgres {
            let (holder, waiter) = (self.worker_pids[1], self.worker_pids[2]);
            timeout(Duration::from_secs(5), async {
                loop {
                    anyhow::ensure!(!competitor.is_finished(), "contender completed while assignment was paused after validation");
                    let blocked: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM pg_stat_activity w JOIN pg_stat_activity h ON h.pid = $1
                         WHERE w.pid = $2 AND w.application_name = $3 AND h.application_name = $4
                           AND w.datname = current_database() AND h.datname = current_database()
                           AND w.wait_event_type = 'Lock' AND $1 = ANY(pg_blocking_pids(w.pid))
                           AND h.state = 'idle in transaction'"
                    ).bind(holder).bind(waiter).bind(&self.applications[2]).bind(&self.applications[1])
                        .fetch_one(self.dbs[0].pool()).await?;
                    if blocked == 1 {
                        log.record(format!("actual pg_blocking_pids: waiter={waiter} blocked by owned holder={holder}"));
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.context("no real owned PostgreSQL lock wait observed")??;
        } else {
            // Independent zero-timeout write proves the reservation is real,
            // not merely the observer or a one-connection pool delaying work.
            let pool = self.dbs[0].pool();
            let busy: i64 = sqlx::query_scalar("PRAGMA busy_timeout").fetch_one(pool).await?;
            sqlx::query("PRAGMA busy_timeout = 0").execute(pool).await?;
            let write = sqlx::query("UPDATE session_obligations SET revision = revision WHERE 0")
                .execute(pool)
                .await;
            sqlx::query(&format!("PRAGMA busy_timeout = {busy}")).execute(pool).await?;
            let error =
                write.err().context("independent SQLite writer must be blocked by assignment")?;
            anyhow::ensure!(
                error.to_string().contains("locked"),
                "unexpected SQLite write error: {error}"
            );
            tokio::time::sleep(Duration::from_millis(150)).await;
            anyhow::ensure!(
                !competitor.is_finished(),
                "SQLite contender bypassed assignment's writer reservation"
            );
            log.record(
                "independent physical SQLite writer returned locked; contender remains pending",
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    Validated,
    Missing,
}

struct AdmissionProbe {
    boundary: Boundary,
    operation: SessionObligationLifecycleOperation,
    events: mpsc::UnboundedSender<(Boundary, String)>,
    release: Arc<Notify>,
}

impl AdmissionProbe {
    async fn observe(
        &self,
        boundary: Boundary,
        operation: SessionObligationLifecycleOperation,
        id: &str,
    ) {
        if self.boundary == boundary && self.operation == operation {
            let _ = self.events.send((boundary, id.to_string()));
            self.release.notified().await;
        }
    }
}

#[async_trait]
impl SessionObligationLifecycleProbe for AdmissionProbe {
    async fn row_lock_requested(&self, _: SessionObligationLifecycleOperation, _: &str) {}
    async fn row_lock_acquired(&self, _: SessionObligationLifecycleOperation, _: &str) {}
    async fn row_lock_missing(&self, operation: SessionObligationLifecycleOperation, id: &str) {
        self.observe(Boundary::Missing, operation, id).await;
    }
    async fn assignment_validated(&self, id: &str) {
        self.observe(
            Boundary::Validated,
            SessionObligationLifecycleOperation::AdmitAssignment,
            id,
        )
        .await;
    }
}

async fn expect_boundary(
    events: &mut mpsc::UnboundedReceiver<(Boundary, String)>,
    boundary: Boundary,
    id: &str,
) -> Result<()> {
    let event = timeout(Duration::from_secs(5), events.recv())
        .await?
        .context("observer closed")?;
    anyhow::ensure!(
        event == (boundary, id.to_string()),
        "unexpected boundary {event:?}"
    );
    Ok(())
}

/// Even an assertion error must release/join the owned blocked futures. A task
/// that does not retire after release is aborted and joined before pools close.
async fn finish<T>(mut task: JoinHandle<T>) -> Result<T> {
    match timeout(Duration::from_secs(5), &mut task).await {
        Ok(result) => result.context("owned assignment task panicked"),
        Err(error) => {
            task.abort();
            let _ = task.await;
            Err(error).context("owned assignment task failed to retire")
        }
    }
}

fn assignment(id: &str) -> Result<ExecutorSessionAssignment> {
    Ok(ExecutorSessionAssignment::new(
        unique("assignment"),
        id,
        "executor-a",
        3,
        0,
        vec![unique("resource")],
    )?)
}

/// The real admission/pin/allocation API establishes executor identity. Its
/// allocator creates an actual, exclusively owned directory (no agent launch).
async fn allocated(
    fixture: &Connections,
    activation: &TestActivation,
    id: &str,
) -> Result<NewSessionObligation> {
    let launch = activation.bind(admission(
        id,
        nonterminal_state(
            id,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        ),
    ));
    let base = fixture.store(0);
    let receipt = pin_start_payloads(&base, activation, &launch).await?;
    let resource = fixture.directory.path().join(unique("allocated"));
    let (row, output) = base
        .authorize_first_allocation(&launch, Some(&receipt), |effect| async move {
            std::fs::create_dir(&resource)
                .map_err(|error| ah_local_db::Error::generic(error.to_string()))?;
            Ok((
                AllocatedStart {
                    execution_id: effect,
                    executor_id: "executor-a".to_string(),
                    vm_id: None,
                    container_id: None,
                },
                resource,
            ))
        })
        .await?;
    anyhow::ensure!(output.context("first allocation must execute")?.is_dir());
    anyhow::ensure!(
        row.executor_id.as_deref() == Some("executor-a")
            && row.observed_execution() == ObservedExecution::Absent
    );
    Ok(launch)
}

async fn assignment_wins(fixture: &Connections, kind: Competitor, log: &TestLog) -> Result<()> {
    let activation = TestActivation::new()?;
    let id = unique("assignment-first");
    allocated(fixture, &activation, &id).await?;
    let expected = assignment(&id)?;
    let (events_tx, mut events) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let store = fixture.store(1).with_lifecycle_probe(Arc::new(AdmissionProbe {
        boundary: Boundary::Validated,
        operation: SessionObligationLifecycleOperation::AdmitAssignment,
        events: events_tx,
        release: release.clone(),
    }));
    let request = expected.clone();
    let assigning = tokio::spawn(async move { store.admit_current_assignment(&request).await });
    let mut contender = None;
    let interleaving: Result<()> = async {
        expect_boundary(&mut events, Boundary::Validated, &id).await?;
        anyhow::ensure!(
            fixture.store(0).get_assignment(expected.assignment_id()).await?.is_none(),
            "barrier must precede INSERT"
        );
        let competing_store = fixture.store(2);
        let competing_id = id.clone();
        contender = Some(tokio::spawn(async move {
            kind.run(competing_store, competing_id).await
        }));
        fixture
            .prove_blocked(contender.as_ref().context("contender spawned")?, log)
            .await?;
        anyhow::ensure!(fixture.store(0).get(&id).await?.context("source")?.execution_epoch == 0);
        Ok(())
    }
    .await;
    release.notify_one();
    let admitted = finish(assigning).await;
    let competed = match contender {
        Some(task) => finish(task).await,
        None => Ok(Ok(())),
    };
    log.record(format!(
        "post-retirement {kind:?}: admitted={admitted:?}; competed={competed:?}; assignment_present={}; source={:?}",
        fixture.store(0).get_assignment(expected.assignment_id()).await?.is_some(),
        fixture.store(0).get(&id).await?.map(|row| (row.execution_epoch, row.desired_progress()))
    ));
    interleaving?;
    admitted??;
    competed??;
    anyhow::ensure!(
        fixture.store(0).get_assignment(expected.assignment_id()).await? == Some(expected)
    );
    log.record(format!(
        "{kind:?}: assignment committed before blocked competitor"
    ));
    Ok(())
}

async fn competitor_wins(fixture: &Connections, kind: Competitor, log: &TestLog) -> Result<()> {
    let activation = TestActivation::new()?;
    let id = unique("competitor-first");
    allocated(fixture, &activation, &id).await?;
    let stale = assignment(&id)?;
    kind.run(fixture.store(2), id.clone()).await?;
    let before = fixture.store(0).get(&id).await?;
    anyhow::ensure!(fixture.store(1).admit_current_assignment(&stale).await.is_err());
    anyhow::ensure!(fixture.store(0).get_assignment(stale.assignment_id()).await?.is_none());
    anyhow::ensure!(
        fixture.store(0).get(&id).await? == before,
        "stale admission must not alter winning source"
    );
    log.record(format!(
        "{kind:?}: opposite winner refused stale assignment without insertion"
    ));
    Ok(())
}

async fn race_test(kind: Competitor, name: &str) -> Result<()> {
    let log = TestLog::new(name);
    let result: Result<()> = async {
        // PostgreSQL first makes the negative control discriminate by actual
        // backend lock ownership, rather than SQLite's snapshot upgrade error.
        for postgres in [true, false] {
            let fixture = Connections::open(postgres, &log).await?;
            let case: Result<()> = async {
                assignment_wins(&fixture, kind, &log).await?;
                competitor_wins(&fixture, kind, &log).await
            }
            .await;
            fixture.close().await;
            case?;
        }
        Ok(())
    }
    .await;
    log.record(format!("result={result:#?}"));
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_assignment_admission_serializes_terminal() -> Result<()> {
    race_test(
        Competitor::Terminal,
        "test_assignment_admission_serializes_terminal",
    )
    .await
}

#[tokio::test]
async fn test_assignment_admission_serializes_claim() -> Result<()> {
    race_test(
        Competitor::Claim,
        "test_assignment_admission_serializes_claim",
    )
    .await
}

#[tokio::test]
async fn test_assignment_admission_binding_and_replay() -> Result<()> {
    let log = TestLog::new("test_assignment_admission_binding_and_replay");
    let result: Result<()> = async {
        for postgres in [true, false] {
            let fixture = Connections::open(postgres, &log).await?;
            let case: Result<()> = async {
                let activation = TestActivation::new()?;
                let id = unique("assignment-bindings");
                allocated(&fixture, &activation, &id).await?;
                let store = fixture.store(1);
                for (label, session, executor, generation, epoch) in [
                    ("missing", "missing-source", "executor-a", 3, 0),
                    ("executor", id.as_str(), "executor-b", 3, 0),
                    ("profile", id.as_str(), "executor-a", 4, 0),
                    ("epoch", id.as_str(), "executor-a", 3, 1),
                ] {
                    let invalid = ExecutorSessionAssignment::new(unique(label), session, executor, generation, epoch, vec![unique("intent")])?;
                    anyhow::ensure!(store.admit_current_assignment(&invalid).await.is_err(), "{label} must be rejected");
                    anyhow::ensure!(store.get_assignment(invalid.assignment_id()).await?.is_none());
                }
                let valid = assignment(&id)?;
                let foreign = SessionObligationStore::new(fixture.dbs[2].pool(),
                    &TenantContext::new(ah_local_db::TenantId::new("f76e4337-59bf-4c04-9a2a-c7c7029f441c")?));
                anyhow::ensure!(foreign.admit_current_assignment(&valid).await.is_err());
                anyhow::ensure!(store.get_assignment(valid.assignment_id()).await?.is_none());
                store.admit_current_assignment(&valid).await?;
                store.admit_current_assignment(&valid).await?;
                anyhow::ensure!(store.get_assignment(valid.assignment_id()).await? == Some(valid.clone()));
                let conflict = ExecutorSessionAssignment::new(valid.assignment_id(), &id, "executor-a", 3, 0, vec![unique("other-intent")])?;
                anyhow::ensure!(store.admit_current_assignment(&conflict).await.is_err(), "replay must match immutable resource binding");
                anyhow::ensure!(store.get_assignment(valid.assignment_id()).await? == Some(valid));
                log.record(format!("postgres={postgres}: missing/foreign/executor/profile/epoch refused; exact replay retained"));
                Ok(())
            }.await;
            fixture.close().await;
            case?;
        }
        Ok(())
    }.await;
    log.record(format!("result={result:#?}"));
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_checked_lifecycle_missing_lock_cannot_adopt_inserted_source() -> Result<()> {
    let log = TestLog::new("test_checked_lifecycle_missing_lock_cannot_adopt_inserted_source");
    // A missing SQLite no-op UPDATE already holds the database writer lock.
    // PostgreSQL READ COMMITTED is the case where a new source can appear
    // between a no-row FOR UPDATE result and the following SELECT.
    let result: Result<()> = async {
        let fixture = Connections::open(true, &log).await?;
        let case: Result<()> = async {
            let mut failures = Vec::new();
            for operation in [
                SessionObligationLifecycleOperation::AdmitAssignment,
                SessionObligationLifecycleOperation::PinPayloads,
                SessionObligationLifecycleOperation::AuthorizeStart,
            ] {
                let outcome: Result<()> = async {
                let activation = TestActivation::new()?;
                let id = unique("missing-lock");
                let mut launch = activation.bind(admission(
                    &id,
                    nonterminal_state(
                        &id,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ));
                if operation == SessionObligationLifecycleOperation::AuthorizeStart {
                    let artifact = fixture.directory.path().join(unique("source-artifact"));
                    let bytes = b"owned assignment-admission test artifact";
                    std::fs::write(&artifact, bytes)?;
                    let identity = format!("sha256:{:x}", sha2::Sha256::digest(bytes));
                    launch.launch_capsule.executable_identity = identity.clone();
                    launch.launch_capsule.runtime_payload =
                        RuntimePayloadClassification::DevelopmentSource {
                            executable_path: artifact.to_string_lossy().into_owned(),
                            artifact_identity: identity,
                        };
                    launch.launch_capsule.activation_payloads.clear();
                }
                let request = assignment(&id)?;
                let (events_tx, mut events) = mpsc::unbounded_channel();
                let release = Arc::new(Notify::new());
                let store = fixture.store(1).with_lifecycle_probe(Arc::new(AdmissionProbe {
                    boundary: Boundary::Missing,
                    operation,
                    events: events_tx,
                    release: release.clone(),
                }));
                let task_launch = launch.clone();
                let task_request = request.clone();
                let task_activation = activation.store.clone();
                let task_payloads = activation.payloads.clone();
                let provider_path =
                    fixture.directory.path().join(unique("forbidden-provider-effect"));
                let task_path = provider_path.clone();
                let pending = tokio::spawn(async move {
                    match operation {
                        SessionObligationLifecycleOperation::AdmitAssignment => {
                            store.admit_current_assignment(&task_request).await
                        }
                        SessionObligationLifecycleOperation::PinPayloads => store
                            .pin_persisted_payloads(
                                &task_activation,
                                &task_launch.session_id,
                                &task_payloads,
                            )
                            .await
                            .map(|_| ()),
                        SessionObligationLifecycleOperation::AuthorizeStart => {
                            // DevelopmentSource needs no receipt; otherwise
                            // an absent receipt could mask the missing-lock bug.
                            store
                                .authorize_first_allocation(
                                    &task_launch,
                                    None,
                                    |effect| async move {
                                        std::fs::create_dir(&task_path).map_err(|error| {
                                            ah_local_db::Error::generic(error.to_string())
                                        })?;
                                        Ok((
                                            AllocatedStart {
                                                execution_id: effect,
                                                executor_id: "executor-a".to_string(),
                                                vm_id: None,
                                                container_id: None,
                                            },
                                            (),
                                        ))
                                    },
                                )
                                .await
                                .map(|_| ())
                        }
                        _ => unreachable!("only checked read-following operations are tested"),
                    }
                });
                let mut before = None;
                let schedule: Result<()> = async {
                    expect_boundary(&mut events, Boundary::Missing, &id).await?;
                    if operation == SessionObligationLifecycleOperation::AdmitAssignment {
                        allocated(&fixture, &activation, &id).await?;
                    } else {
                        fixture.store(0).admit_start(&launch).await?;
                    }
                    before = fixture.store(0).get(&id).await?;
                    log.record(format!(
                        "{operation:?}: real source inserted after no-row lock result"
                    ));
                    Ok(())
                }
                .await;
                let pins_before = activation.store.live_references();
                release.notify_one();
                let completed = finish(pending).await;
                log.record(format!(
                    "{operation:?}: completed={completed:?}; assignment_present={}; provider_effect={}; pins={}",
                    fixture.store(0).get_assignment(request.assignment_id()).await?.is_some(),
                    provider_path.exists(), activation.store.live_references()?.len()
                ));
                schedule?;
                let error =
                    completed?.err().context("missing lock must reject newly inserted source")?;
                anyhow::ensure!(
                    error.to_string().contains("source obligation does not exist"),
                    "unexpected rejection: {error}"
                );
                anyhow::ensure!(
                    fixture.store(0).get(&id).await? == before,
                    "concurrently inserted source changed"
                );
                anyhow::ensure!(
                    fixture.store(0).get_assignment(request.assignment_id()).await?.is_none()
                );
                anyhow::ensure!(
                    activation.store.live_references()? == pins_before?,
                    "missing lock published filesystem pins"
                );
                anyhow::ensure!(
                    !provider_path.exists(),
                    "missing lock invoked the allocator"
                );
                Ok(())
                }.await;
                log.record(format!("{operation:?}: result={outcome:#?}"));
                if let Err(error) = outcome { failures.push(format!("{operation:?}: {error:#}")); }
            }
            anyhow::ensure!(failures.is_empty(), "checked missing-lock failures: {failures:?}");
            Ok(())
        }
        .await;
        fixture.close().await;
        case
    }
    .await;
    log.record(format!("result={result:#?}"));
    result.with_context(|| log.hint())
}
