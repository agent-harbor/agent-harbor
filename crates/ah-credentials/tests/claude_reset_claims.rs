// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claiming Claude's banked resets (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! CLD-AREQ17 and § "Design: banked resets (CLD-M10, CLD-M11)"): the named
//! tests of milestone CLD-M11.
//!
//! Every test runs the real `ah_credentials::claude_reset_claim::ResetClaimer`
//! over the real migrated `claude_reset_claims` table twice: on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, the ephemeral
//! cluster `scripts/with-ephemeral-postgres.sh` provides to every
//! `just test-rust*` recipe): its absence fails the test rather than passing
//! half of it. Each test uses a fresh organization id.
//!
//! # Mocks
//!
//! - **The provider's claim endpoint** (`FakeProvider`): `POST
//!   /api/organizations/<org>/reset_rate_limits`. A real claim spends a real,
//!   expiring reset of a real account and cannot be repeated, so no test may
//!   send one; the live check `live_first_claim` (run on m1-mini by
//!   `cloud-accounts@cloud-mgr`) covers the wire. The fake answers from a
//!   script and, during each send, reads the claim's row back from the real
//!   database, which is what `request_id_persisted_before_send` checks.

#![allow(clippy::disallowed_methods)]

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use ah_account_limits::ClaudeResetGrant;
use ah_credentials::claude_reset_claim::{
    ClaimContext, ClaimInput, ClaimSendOutcome, ClaimSkip, LimitWindowState, ResetClaimError,
    ResetClaimSend, ResetClaimTransport, ResetClaimer, SkipReason,
};
use ah_local_db::{
    AnyPool, Database, PoolConfig, PostgresConfig, ResetClaimRow, ResetClaimState, ResetClaimStore,
    ResetClaimTrigger, SslMode,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Sqlite,
    Postgres,
}

const BACKENDS: [Backend; 2] = [Backend::Sqlite, Backend::Postgres];
const HOUR: i64 = 3_600_000;
const ACCOUNT: &str = "zk-fixture-cloud";

async fn open(backend: Backend, dir: &std::path::Path) -> Database {
    let pool = PoolConfig {
        min_connections: 1,
        max_connections: 8,
        connect_timeout: 30,
        ..Default::default()
    };
    match backend {
        Backend::Sqlite => Database::open_sqlite_path(&dir.join("claims.db"), &pool)
            .await
            .expect("SQLite opens and migrates"),
        Backend::Postgres => {
            let url = std::env::var("DATABASE_URL").expect(
                "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide \
                 (scripts/with-ephemeral-postgres.sh); refusing a vacuous pass",
            );
            assert!(
                url.starts_with("postgres"),
                "DATABASE_URL must be PostgreSQL"
            );
            let config = PostgresConfig {
                pool,
                ssl_mode: SslMode::Prefer,
                require_ssl: false,
                ..Default::default()
            };
            Database::open_postgres(&url, &config)
                .await
                .expect("PostgreSQL opens and migrates")
        }
    }
}

fn fresh_org() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The live shape of 2026-12-10 (m1-mini, scrubbed): a `full` grant that
/// clears both windows, `use_requires_limit` false, and the weekly window
/// at 100 % with its natural reset two days away.
fn input(now: i64) -> ClaimInput {
    ClaimInput {
        account: ACCOUNT.into(),
        trigger: ResetClaimTrigger::Supervisor,
        context: ClaimContext {
            queued_work: 4,
            can_launch: true,
            windows: vec![
                LimitWindowState {
                    name: "five_hour".into(),
                    utilization: 0.0,
                    rejected: false,
                    resets_at_ms: None,
                },
                LimitWindowState {
                    name: "seven_day".into(),
                    utilization: 1.0,
                    rejected: true,
                    resets_at_ms: Some(now + 48 * HOUR),
                },
            ],
            grants: vec![ClaudeResetGrant {
                id: "full-reset-fixture".into(),
                kind: Some("full"),
                resets_left: 1,
                ends_at_ms: Some(now + 20 * HOUR),
                clears: vec!["five_hour", "seven_day"],
                usable_now: true,
                use_requires_limit: false,
                paused: false,
            }],
            now_ms: now,
        },
    }
}

fn answered(result: &str) -> ClaimSendOutcome {
    ClaimSendOutcome::Answered {
        result: result.into(),
        reason: None,
        resets_left: Some(0),
        cleared: vec!["seven_day".into()],
    }
}

fn unknown() -> ClaimSendOutcome {
    ClaimSendOutcome::Unknown {
        detail: "operation timed out".into(),
    }
}

/// The provider's claim endpoint (see # Mocks). Each send pops the next
/// scripted outcome (default: `reset`) and records the request and the
/// claim's row as the database held it at that moment.
struct FakeProvider {
    pool: AnyPool,
    org_id: String,
    script: Mutex<VecDeque<ClaimSendOutcome>>,
    sent: Mutex<Vec<(ResetClaimSend, Option<ResetClaimRow>)>>,
}

impl FakeProvider {
    fn new(database: &Database, org_id: &str, script: Vec<ClaimSendOutcome>) -> Self {
        Self {
            pool: database.pool().clone(),
            org_id: org_id.to_owned(),
            script: Mutex::new(script.into()),
            sent: Mutex::new(Vec::new()),
        }
    }

    fn sent(&self) -> Vec<(ResetClaimSend, Option<ResetClaimRow>)> {
        self.sent.lock().unwrap().clone()
    }
}

impl ResetClaimTransport for FakeProvider {
    async fn send(&self, request: &ResetClaimSend) -> ClaimSendOutcome {
        let row = ResetClaimStore::new(&self.pool)
            .get(&self.org_id, &request.request_id)
            .await
            .expect("the claim log reads");
        self.sent.lock().unwrap().push((request.clone(), row));
        self.script.lock().unwrap().pop_front().unwrap_or_else(|| answered("reset"))
    }
}

fn claimer<'a>(
    database: &Database,
    org_id: &str,
    provider: &'a FakeProvider,
) -> ResetClaimer<&'a FakeProvider> {
    ResetClaimer::new(database.pool().clone(), org_id, "m1-mini", provider)
        .with_retries(3, Duration::ZERO)
}

impl ResetClaimTransport for &FakeProvider {
    async fn send(&self, request: &ResetClaimSend) -> ClaimSendOutcome {
        FakeProvider::send(self, request).await
    }
}

async fn log(database: &Database, org_id: &str) -> Vec<ResetClaimRow> {
    ResetClaimStore::new(database.pool())
        .list(org_id, Some(ACCOUNT), 50)
        .await
        .expect("lists")
}

/// The claim's row is committed, `open`, with the id the request carries,
/// before the request leaves; every retry of one claim carries the same id.
/// Falsifying mutation: sending before `reserve` (or reserving in a
/// transaction committed after the send) makes the row the provider reads
/// `None`; minting an id per attempt makes the ids differ.
#[tokio::test(flavor = "multi_thread")]
async fn request_id_persisted_before_send() {
    for backend in BACKENDS {
        let dir = tempfile::tempdir().unwrap();
        let database = open(backend, dir.path()).await;
        let org = fresh_org();
        let provider = FakeProvider::new(&database, &org, vec![unknown(), answered("reset")]);
        let row = claimer(&database, &org, &provider)
            .claim(&input(now_ms()))
            .await
            .expect("claimed");
        let sent = provider.sent();
        assert_eq!(
            sent.len(),
            2,
            "{backend:?}: one retry after the unknown send"
        );
        for (request, seen) in &sent {
            let seen = seen.as_ref().expect("the row exists while the request is in flight");
            assert_eq!(seen.request_id, request.request_id, "{backend:?}");
            assert_eq!(seen.state, ResetClaimState::Open, "{backend:?}");
            assert_eq!(request.grant_id, "full-reset-fixture");
        }
        assert_eq!(
            sent[0].0.request_id, sent[1].0.request_id,
            "{backend:?}: one id"
        );
        assert_eq!(sent[0].1.as_ref().unwrap().send_attempts, 1);
        assert_eq!(sent[1].1.as_ref().unwrap().send_attempts, 2);
        assert_eq!(row.request_id, sent[0].0.request_id);
        assert_eq!(row.state, ResetClaimState::Settled);
        assert_eq!(row.result.as_deref(), Some("reset"));
        assert!(uuid::Uuid::parse_str(&row.request_id).is_ok());
    }
}

/// When no answer says whether a reset was spent (every send unknown, or an
/// answer whose `result` is not one the bundle knows), the claim is
/// `unknown` and the account is frozen: a later claim sends nothing and is
/// refused `account_frozen`, until the operator clears it. Falsifying
/// mutation: settling an exhausted claim as `refused` (or releasing it)
/// lets the second claim send.
#[tokio::test(flavor = "multi_thread")]
async fn unknown_outcome_freezes_the_account() {
    for backend in BACKENDS {
        for script in [
            vec![unknown(), unknown(), unknown()],
            vec![answered("spent_maybe")],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let database = open(backend, dir.path()).await;
            let org = fresh_org();
            let provider = FakeProvider::new(&database, &org, script.clone());
            let claimer = claimer(&database, &org, &provider);
            let first = claimer.claim(&input(now_ms())).await;
            let Err(ResetClaimError::Skipped(ClaimSkip::OutcomeUnknown { request_id })) = first
            else {
                panic!("{backend:?} {script:?}: frozen, got {first:?}");
            };
            let sends = provider.sent().len();
            let second = claimer.claim(&input(now_ms())).await;
            assert!(
                matches!(
                    &second,
                    Err(ResetClaimError::Skipped(ClaimSkip::AccountFrozen { request_id: id }))
                        if *id == request_id
                ),
                "{backend:?}: still frozen, got {second:?}"
            );
            assert_eq!(
                provider.sent().len(),
                sends,
                "{backend:?}: nothing sent while frozen"
            );
            let rows = log(&database, &org).await;
            assert_eq!(
                rows.len(),
                1,
                "{backend:?}: the refused claim reserved nothing"
            );
            assert_eq!(rows[0].state, ResetClaimState::Unknown);
            assert!(rows[0].detail.is_some());

            // The operator clears it; claims resume.
            assert_eq!(
                claimer.clear(ACCOUNT, "resets_left fell to 0: it was spent").await.unwrap(),
                Some(request_id)
            );
            let third = claimer.claim(&input(now_ms())).await.expect("claims again");
            assert_eq!(third.state, ResetClaimState::Settled, "{backend:?}");
        }
    }
}

/// Every claim attempt is a row of the claim log with the account, the
/// grant, the trigger, the queue depth, the limited window and its natural
/// reset, the sends and the answer, whatever the answer; and a decision the
/// gate refuses sends nothing and stores nothing. Falsifying mutation:
/// recording only `reset` answers leaves the `not_limited` and refused
/// attempts out of the log.
#[tokio::test(flavor = "multi_thread")]
async fn every_claim_attempt_is_recorded() {
    for backend in BACKENDS {
        let dir = tempfile::tempdir().unwrap();
        let database = open(backend, dir.path()).await;
        let org = fresh_org();
        let provider = FakeProvider::new(
            &database,
            &org,
            vec![
                answered("reset"),
                answered("not_limited"),
                ClaimSendOutcome::Refused {
                    status: 403,
                    message: "forbidden".into(),
                },
                answered("already_used"),
            ],
        );
        let claimer = claimer(&database, &org, &provider);
        let now = now_ms();
        for _ in 0..4 {
            claimer.claim(&input(now)).await.expect("answered");
        }
        // The gate refuses: nothing sent, nothing stored.
        let mut idle = input(now);
        idle.context.queued_work = 0;
        let refused = claimer.claim(&idle).await;
        assert!(matches!(
            refused,
            Err(ResetClaimError::Skipped(ClaimSkip::Gate(
                SkipReason::NoQueuedWork
            )))
        ));
        assert_eq!(provider.sent().len(), 4, "{backend:?}");

        let rows = log(&database, &org).await;
        assert_eq!(rows.len(), 4, "{backend:?}: one row per attempt");
        let mut results: Vec<&str> = rows.iter().filter_map(|r| r.result.as_deref()).collect();
        results.sort_unstable();
        assert_eq!(results, ["already_used", "not_limited", "refused", "reset"]);
        for row in &rows {
            assert_eq!(row.state, ResetClaimState::Settled);
            assert_eq!(row.account, ACCOUNT);
            assert_eq!(row.grant_id, "full-reset-fixture");
            assert_eq!(row.grant_kind.as_deref(), Some("full"));
            assert_eq!(row.grant_ends_at_ms, Some(now + 20 * HOUR));
            assert_eq!(row.trigger, ResetClaimTrigger::Supervisor);
            assert_eq!(row.queue_depth, 4);
            assert_eq!(row.limited_window.as_deref(), Some("seven_day"));
            assert_eq!(row.natural_reset_at_ms, Some(now + 48 * HOUR));
            assert_eq!(row.host, "m1-mini");
            assert_eq!(row.send_attempts, 1);
        }
        let refused = rows.iter().find(|r| r.result.as_deref() == Some("refused")).unwrap();
        assert_eq!(refused.detail.as_deref(), Some("HTTP 403: forbidden"));
        let reset = rows.iter().find(|r| r.result.as_deref() == Some("reset")).unwrap();
        assert_eq!(reset.cleared.as_deref(), Some("seven_day"));
        assert_eq!(reset.resets_left, Some(0));
    }
}
