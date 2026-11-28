// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proposal store (`ah_rest_server::proposal_store`) running the real
//! proposal state machine (`ah_extensions::proposal`) on both database
//! backends (`specs/Department-SaaS-Connectors.md` § Approval Proposals, "The
//! proposal store is what runs"; operator decision A of 2026-11-08).
//!
//! What it proves: concurrent approvals of one proposal claim its effect
//! exactly once, and concurrent take-overs of a lapsed claim produce exactly
//! one new claim; an executor whose claim was taken over cannot record its
//! outcome over the newer claim's, and its outcome is kept, superseded, in the
//! effect log; ids are validated, a duplicate is refused, and a stored
//! document that disagrees with its row is reported as corrupt rather than
//! executed; every proposal, claim and outcome is read back after the
//! database is opened again.
//!
//! # Mocks
//!
//! None. Proposals are held by the production `hold_write_gated_call` in a
//! temporary workspace, with the real connector manifests of
//! `ah_extensions::test_support`, and stored in the real migrated schema, on a
//! SQLite file and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`,
//! provided by the ephemeral cluster of `scripts/with-ephemeral-postgres.sh`):
//! its absence fails the test rather than skipping half of it. Each scenario
//! uses its own organization, so scenarios sharing the cluster's database
//! never see each other's rows. Nothing here sends an effect anywhere; the
//! REST tests (`connector_proposals.rs`) drive the executor.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::Path;

use ah_extensions::proposal::{
    Approver, DecisionError, EXECUTION_CLAIM_LEASE_SECONDS, ExecutionClaimError, ExecutionReceipt,
    ExecutionState, HoldContext, HoldRequest, ProposalRecord, ProposalStatus, Verdict,
    hold_write_gated_call,
};
use ah_extensions::test_support::{CMS_PUBLISHER_TOML, STRIPE_FINANCE_TOML, connector_policy};
use ah_local_db::{Database, PoolConfig, PostgresConfig, SslMode};
use ah_rest_server::proposal_store::{ProposalStore, ProposalStoreError};
use chrono::{DateTime, Duration, Utc};
use failure_log::FailureLog;
use serde_json::json;

async fn open_sqlite(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 16,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

fn fresh_org() -> String {
    format!("org-{}", uuid::Uuid::new_v4().simple())
}

fn owner() -> Approver {
    Approver {
        subject: "owner".to_string(),
        person: None,
    }
}

/// Hold a call of `tool` from `manifest` in `workspace` (a solo workspace).
fn held(workspace: &Path, manifest: &str, tool: &str, now: DateTime<Utc>) -> ProposalRecord {
    let policy = connector_policy(manifest);
    hold_write_gated_call(
        HoldRequest {
            extension: "stripe-finance",
            policy: &policy,
            tool,
            arguments: json!({ "amount_usd": 25, "charge": "ch_1" }),
            session_id: Some("session-1"),
            supporting_documents: Vec::new(),
            workspace_root: workspace,
        },
        &HoldContext {
            org: &ah_org_context::solo(),
            now,
        },
    )
    .expect("held")
    .record
}

fn refund(workspace: &Path, now: DateTime<Utc>) -> ProposalRecord {
    held(workspace, STRIPE_FINANCE_TOML, "stripe.refunds.create", now)
}

fn performed(id: &str, note: &str) -> ExecutionState {
    ExecutionState::Executed {
        receipt: ExecutionReceipt {
            outcome: "effect_performed".to_string(),
            idempotency_key: id.to_string(),
            status: Some(200),
            response: json!({ "by": note }),
            at: "2026-11-12T10:00:00Z".to_string(),
            attempts: 1,
        },
    }
}

/// Recording, reading and listing; bad ids, unknown ids and duplicates are
/// refused; a row whose document disagrees with it is corrupt, reported by
/// `get` and by `list`, never served as a proposal.
async fn records_reads_and_refuses(db: &Database, workspace: &Path) {
    let store = ProposalStore::new(db, fresh_org());
    let first = refund(workspace, Utc::now());
    let second = held(
        workspace,
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        Utc::now(),
    );
    store.insert(&first).await.expect("insert");
    store.insert(&second).await.expect("insert");
    assert_eq!(store.get(&first.id).await.expect("get"), first);
    assert!(matches!(
        store.insert(&first).await,
        Err(ProposalStoreError::Exists(_))
    ));
    assert!(matches!(
        store.get("../x").await,
        Err(ProposalStoreError::InvalidId(_))
    ));
    assert!(matches!(
        store.get("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B").await,
        Err(ProposalStoreError::NotFound(_))
    ));
    assert!(matches!(
        store.update("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B", |_| Ok::<(), ()>(())).await,
        Err(ProposalStoreError::NotFound(_))
    ));
    let finance: Vec<_> = store
        .list(None, Some("finance"))
        .await
        .expect("list")
        .into_iter()
        .map(|entry| entry.expect("valid").id)
        .collect();
    assert_eq!(finance, vec![first.id.clone()]);
    assert_eq!(
        store.list(Some(ProposalStatus::Approved), None).await.expect("list").len(),
        0
    );

    // A failing transition writes nothing.
    let refused: Result<(), &str> = store
        .update(&first.id, |record| {
            record.summary = "changed".to_string();
            Err("refused")
        })
        .await
        .expect("store");
    assert_eq!(refused, Err("refused"));
    assert_eq!(store.get(&first.id).await.expect("get"), first);

    // Another organization sees none of it.
    let other = ProposalStore::new(db, fresh_org());
    assert!(matches!(
        other.get(&first.id).await,
        Err(ProposalStoreError::NotFound(_))
    ));
    assert!(other.list(None, None).await.expect("list").is_empty());

    // A row whose document is another proposal's is corrupt.
    let forged = serde_json::to_string(&second).unwrap();
    let sql = ah_local_db::dialect::portable(
        db.pool(),
        "UPDATE connector_proposals SET document = ? WHERE id = ?",
    )
    .await
    .unwrap();
    sqlx::query(&sql)
        .bind(forged)
        .bind(&first.id)
        .execute(db.pool())
        .await
        .expect("tamper");
    assert!(matches!(
        store.get(&first.id).await,
        Err(ProposalStoreError::Corrupt { .. })
    ));
    let listed = store.list(None, None).await.expect("list");
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().any(Result::is_err), "reported, not skipped");
}

/// Many approvals of one pending proposal race: exactly one decides and
/// claims the effect, the others find it decided, and the effect log holds
/// one claim. Then, once that claim's lease has lapsed, many take-overs race:
/// exactly one takes a new claim.
async fn concurrent_approvals_claim_once(db: &Database, workspace: &Path) {
    let store = ProposalStore::new(db, fresh_org());
    let record = refund(workspace, Utc::now());
    store.insert(&record).await.expect("insert");
    let an_hour_ago = Utc::now() - Duration::hours(1);
    let mut approvals = Vec::new();
    for n in 0..16 {
        let (store, id) = (store.clone(), record.id.clone());
        approvals.push(tokio::spawn(async move {
            store
                .update(&id, |record| {
                    record.decide(
                        &owner(),
                        Verdict::Approve,
                        Some(&format!("approval {n}")),
                        an_hour_ago,
                        EXECUTION_CLAIM_LEASE_SECONDS,
                    )
                })
                .await
                .expect("store")
        }));
    }
    let mut won = 0;
    for approval in approvals {
        match approval.await.expect("task") {
            Ok(()) => won += 1,
            Err(DecisionError::AlreadyDecided { .. }) => {}
            Err(other) => panic!("unexpected refusal: {other}"),
        }
    }
    assert_eq!(won, 1, "exactly one approval decides");
    let decided = store.get(&record.id).await.expect("get");
    assert_eq!(decided.status, ProposalStatus::Approved);
    let first_claim = decided.execution_claim().expect("claimed").to_string();
    let effects = store.effects(&record.id).await.expect("effects");
    assert_eq!(effects.len(), 1, "{effects:#?}");
    assert_eq!(effects[0].claim_token, first_claim);

    let mut takeovers = Vec::new();
    for _ in 0..8 {
        let (store, id) = (store.clone(), record.id.clone());
        takeovers.push(tokio::spawn(async move {
            store
                .update(&id, |record| {
                    record.begin_execution(Utc::now(), EXECUTION_CLAIM_LEASE_SECONDS)
                })
                .await
                .expect("store")
        }));
    }
    let mut took = 0;
    for takeover in takeovers {
        match takeover.await.expect("task") {
            Ok(()) => took += 1,
            Err(ExecutionClaimError::InProgress(_)) => {}
            Err(other) => panic!("unexpected refusal: {other}"),
        }
    }
    assert_eq!(took, 1, "exactly one take-over claims the lapsed effect");
    let effects = store.effects(&record.id).await.expect("effects");
    assert_eq!(effects.len(), 2, "{effects:#?}");
    assert_ne!(
        store.get(&record.id).await.expect("get").execution_claim(),
        Some(first_claim.as_str())
    );
}

/// An executor whose claim lapsed and was taken over cannot record its
/// outcome, even a success: the newer claim's record stands, and the late
/// outcome is kept, superseded, in the effect log. The newer claim records
/// once.
async fn a_stale_executor_is_refused(db: &Database, workspace: &Path) {
    let store = ProposalStore::new(db, fresh_org());
    let record = refund(workspace, Utc::now());
    store.insert(&record).await.expect("insert");
    let claim_a = store
        .update(&record.id, |record| {
            record.decide(
                &owner(),
                Verdict::Approve,
                None,
                Utc::now() - Duration::hours(1),
                EXECUTION_CLAIM_LEASE_SECONDS,
            )?;
            Ok::<_, DecisionError>(record.execution_claim().unwrap().to_string())
        })
        .await
        .expect("store")
        .expect("decided");
    let claim_b = store
        .update(&record.id, |record| {
            record.begin_execution(Utc::now(), EXECUTION_CLAIM_LEASE_SECONDS)?;
            Ok::<_, ExecutionClaimError>(record.execution_claim().unwrap().to_string())
        })
        .await
        .expect("store")
        .expect("taken over");

    let late = store
        .record_execution(&record.id, &claim_a, performed(&record.id, "a"))
        .await
        .expect("store");
    assert_eq!(
        late,
        Err(ExecutionClaimError::StaleClaim(record.id.clone()))
    );
    assert_eq!(
        store.get(&record.id).await.expect("get").execution_claim(),
        Some(claim_b.as_str()),
        "the newer claim is untouched"
    );
    let recorded = store
        .record_execution(&record.id, &claim_b, performed(&record.id, "b"))
        .await
        .expect("store")
        .expect("the live claim records");
    assert_eq!(recorded.execution, performed(&record.id, "b"));
    assert_eq!(
        store
            .record_execution(&record.id, &claim_b, performed(&record.id, "again"))
            .await
            .expect("store"),
        Err(ExecutionClaimError::StaleClaim(record.id.clone())),
        "an outcome is recorded once"
    );
    assert!(matches!(
        store.record_execution(&record.id, &claim_b, ExecutionState::NotStarted).await,
        Err(ProposalStoreError::NotAnOutcome("not_started"))
    ));
    assert_eq!(store.get(&record.id).await.expect("get"), recorded);

    let effects = store.effects(&record.id).await.expect("effects");
    assert_eq!(effects.len(), 2, "{effects:#?}");
    assert_eq!(effects[0].claim_token, claim_a);
    assert!(effects[0].superseded);
    assert_eq!(
        effects[0].outcome.as_ref().map(|outcome| outcome.outcome.as_str()),
        Some("executed")
    );
    assert_eq!(effects[1].claim_token, claim_b);
    assert!(!effects[1].superseded);
    assert_eq!(
        serde_json::from_str::<ExecutionState>(&effects[1].outcome.as_ref().unwrap().result)
            .unwrap(),
        performed(&record.id, "b")
    );
}

/// A policy rejection of an unsent call (`ProposalStore::reject_unsent`,
/// APR-AREQ10 "Held steps") is taken only under the live claim: a claim taken
/// over is refused, the proposal untouched, and its effect-log entry closed
/// as superseded (so it does not read as a claim that may still send); the
/// live claim's rejection closes its entry `failed` with the
/// `rejected_unsent` result, and the proposal, now rejected, cannot be
/// claimed or rejected again.
async fn a_policy_rejection_needs_the_live_claim(db: &Database, workspace: &Path) {
    use ah_rest_server::proposal_store::REJECTED_UNSENT_OUTCOME;
    let store = ProposalStore::new(db, fresh_org());
    let record = refund(workspace, Utc::now());
    store.insert(&record).await.expect("insert");
    let claim_a = store
        .update(&record.id, |record| {
            record.decide(
                &owner(),
                Verdict::Approve,
                None,
                Utc::now() - Duration::hours(1),
                EXECUTION_CLAIM_LEASE_SECONDS,
            )?;
            Ok::<_, DecisionError>(record.execution_claim().unwrap().to_string())
        })
        .await
        .expect("store")
        .expect("decided");
    let claim_b = store
        .update(&record.id, |record| {
            record.begin_execution(Utc::now(), EXECUTION_CLAIM_LEASE_SECONDS)?;
            Ok::<_, ExecutionClaimError>(record.execution_claim().unwrap().to_string())
        })
        .await
        .expect("store")
        .expect("taken over");
    let policy = Approver {
        subject: "policy:default@3".to_string(),
        person: None,
    };
    let note = "denied by policy, revision 3";

    let stale = store.reject_unsent(&record.id, &claim_a, &policy, note).await.expect("store");
    assert_eq!(
        stale,
        Err(ExecutionClaimError::StaleClaim(record.id.clone()))
    );
    let unchanged = store.get(&record.id).await.expect("get");
    assert_eq!(unchanged.status, ProposalStatus::Approved);
    assert_eq!(unchanged.execution_claim(), Some(claim_b.as_str()));

    let rejected = store
        .reject_unsent(&record.id, &claim_b, &policy, note)
        .await
        .expect("store")
        .expect("the live claim rejects");
    assert_eq!(rejected.status, ProposalStatus::Rejected);
    assert_eq!(rejected.execution, ExecutionState::NotStarted);
    let decision = rejected.decision.as_ref().expect("decided");
    assert_eq!(decision.subject, policy.subject);
    assert_eq!(decision.note.as_deref(), Some(note));
    assert_eq!(store.get(&record.id).await.expect("get"), rejected);
    assert!(matches!(
        store.reject_unsent(&record.id, &claim_b, &policy, note).await.expect("store"),
        Err(ExecutionClaimError::NotApproved { .. })
    ));
    assert!(matches!(
        store
            .update(&record.id, |record| record
                .begin_execution(Utc::now(), EXECUTION_CLAIM_LEASE_SECONDS))
            .await
            .expect("store"),
        Err(ExecutionClaimError::NotApproved { .. })
    ));

    let effects = store.effects(&record.id).await.expect("effects");
    assert_eq!(effects.len(), 2, "{effects:#?}");
    for (effect, claim, superseded) in [
        (&effects[0], &claim_a, true),
        (&effects[1], &claim_b, false),
    ] {
        assert_eq!(&effect.claim_token, claim);
        assert_eq!(effect.superseded, superseded, "{effect:#?}");
        let outcome = effect.outcome.as_ref().expect("closed");
        assert_eq!(outcome.outcome, "failed");
        let result: serde_json::Value = serde_json::from_str(&outcome.result).unwrap();
        assert_eq!(result["outcome"], REJECTED_UNSENT_OUTCOME);
        assert_eq!(result["subject"], policy.subject.as_str());
    }
}

async fn all(log: &mut FailureLog, db: &Database, workspace: &Path) {
    log.record(format_args!("records, reads and refuses"));
    records_reads_and_refuses(db, workspace).await;
    log.record(format_args!(
        "concurrent approvals and take-overs claim once"
    ));
    concurrent_approvals_claim_once(db, workspace).await;
    log.record(format_args!("a stale executor is refused"));
    a_stale_executor_is_refused(db, workspace).await;
    log.record(format_args!("a policy rejection needs the live claim"));
    a_policy_rejection_needs_the_live_claim(db, workspace).await;
}

/// Hold and approve one proposal (its claim open) before the database is
/// closed; [`read_back`] checks it after it is opened again.
async fn claim_before_closing(db: &Database, org: &str, workspace: &Path) -> ProposalRecord {
    let store = ProposalStore::new(db, org);
    let record = refund(workspace, Utc::now());
    store.insert(&record).await.expect("insert");
    store
        .update(&record.id, |record| {
            record.decide(
                &owner(),
                Verdict::Approve,
                Some("before the restart"),
                Utc::now(),
                EXECUTION_CLAIM_LEASE_SECONDS,
            )
        })
        .await
        .expect("store")
        .expect("decided");
    store.get(&record.id).await.expect("get")
}

/// After the database is opened again, the proposal, its live claim (still
/// within its lease, so not taken over) and its effect-log entry are as they
/// were, and the claim's holder can still record the outcome.
async fn read_back(db: &Database, org: &str, expected: &ProposalRecord) {
    let store = ProposalStore::new(db, org);
    assert_eq!(&store.get(&expected.id).await.expect("get"), expected);
    let claim = expected.execution_claim().expect("claimed").to_string();
    let retried = store
        .update(&expected.id, |record| {
            record.begin_execution(Utc::now(), EXECUTION_CLAIM_LEASE_SECONDS)
        })
        .await
        .expect("store");
    assert_eq!(
        retried,
        Err(ExecutionClaimError::InProgress(expected.id.clone())),
        "a live claim is not taken over after the restart"
    );
    let effects = store.effects(&expected.id).await.expect("effects");
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].claim_token, claim);
    assert_eq!(effects[0].outcome, None);
    store
        .record_execution(&expected.id, &claim, performed(&expected.id, "after"))
        .await
        .expect("store")
        .expect("the holder records");
}

#[tokio::test]
async fn proposal_store_on_sqlite() {
    let mut log = FailureLog::new("connector_proposal_store", "proposal_store_on_sqlite");
    let workspace = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server.sqlite");
    log.record(format_args!("database: {}", path.display()));
    let db = open_sqlite(&path).await;
    all(&mut log, &db, workspace.path()).await;
    let org = fresh_org();
    let claimed = claim_before_closing(&db, &org, workspace.path()).await;
    log.record(format_args!("claimed {} before closing", claimed.id));
    db.pool().close().await;
    drop(db);
    read_back(&open_sqlite(&path).await, &org, &claimed).await;
    log.record(format_args!("read back after reopening"));
}

#[tokio::test]
async fn proposal_store_on_postgres() {
    let mut log = FailureLog::new("connector_proposal_store", "proposal_store_on_postgres");
    let workspace = tempfile::tempdir().unwrap();
    let db = open_postgres().await;
    all(&mut log, &db, workspace.path()).await;
    let org = fresh_org();
    let claimed = claim_before_closing(&db, &org, workspace.path()).await;
    log.record(format_args!("claimed {} before closing", claimed.id));
    db.pool().close().await;
    drop(db);
    read_back(&open_postgres().await, &org, &claimed).await;
    log.record(format_args!("read back after reopening"));
}
