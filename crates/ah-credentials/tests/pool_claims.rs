// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reserve-to-consume claim of credential pool members
//! (`specs/Credentials-Management.md` VAR-AREQ3 and `MAS-INV24`, gap G1;
//! `specs/Vault-Account-Credentials.md` decision Q122): milestones M27.3
//! (one owner, one open claim, one id) and M27.4 (only the claim owner
//! assigns) of `milestones/Credential-Automation.milestones.org`.
//!
//! Every test runs the real `ah_credentials::pool_claim::ClaimAuthority`
//! over the real migrated `credential_pool_claims` table twice: on a SQLite
//! file and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh` that every
//! `just test-rust*` recipe provides): its absence fails the test rather than
//! passing half of it. Each test uses a fresh organization id, so tests that
//! share the cluster's database never see each other's claims. Concurrency
//! is real: claimants are tasks on a multi-threaded runtime, each taking its
//! own pooled connection.
//!
//! # Mocks
//!
//! - **The claim's transport** (`FakeTransport`): the request a claim sends
//!   to the member's holder. What these tests verify is the order of the
//!   claim's own steps against the database (the row committed before the
//!   send, one id across retries, an unknown outcome blocking the account,
//!   a crash between the row and the request) and only a fake transport can
//!   observe the database at the exact moment of a send, hold a send open
//!   while 63 other claimants race, drop an answer, or never return.
//! - **The presenter** (`FakePresenter`): the hand-off of an assigned member
//!   to the computer. It reads the committed assignment back through a
//!   second, independent database handle at the moment it is called, which
//!   is the property under test (recorded before presented).
//!
//! Neither fake stands in for the database, which is the subject.

#![allow(clippy::disallowed_methods)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use ah_credentials::pool_claim::{
    Assignment, CLAIM_ALREADY_OPEN, CLAIM_AUTHORITY_REQUIRED, CLAIM_OUTCOME_UNKNOWN,
    ClaimAuthority, ClaimError, ClaimRefusal, ClaimRequest, ClaimSite, ClaimTransport,
    CredentialPresenter, LookupOutcome, POOL_NO_USABLE_MEMBER, PoolCandidate, SendOutcome,
};
use ah_credentials::test_utils::TestLog;
use ah_local_db::{
    CredentialPoolClaimStore, Database, PoolClaimState, PoolConfig, PostgresConfig, SslMode,
};
use tokio::sync::Semaphore;

const OWNER: &str = "hub";

// ---------------------------------------------------------------------------
// Backends
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Sqlite,
    Postgres,
}

const BACKENDS: [Backend; 2] = [Backend::Sqlite, Backend::Postgres];

/// A database of `backend`, migrated. For SQLite the file lives in `dir`, so
/// a second [`open`] of the same `dir` is an independent handle on the same
/// database, as a restarted process would open it.
async fn open(backend: Backend, dir: &std::path::Path) -> Database {
    let pool = PoolConfig {
        min_connections: 1,
        max_connections: 16,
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
                "DATABASE_URL must be PostgreSQL, got {url}"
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

/// A fresh organization id: claims of one test never meet another's.
fn fresh_org() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn owner_site() -> ClaimSite {
    ClaimSite {
        site_id: OWNER.into(),
        claim_owner: Some(OWNER.into()),
    }
}

fn members(ids: &[&str]) -> Vec<PoolCandidate> {
    ids.iter().map(|id| PoolCandidate::usable(*id)).collect()
}

fn refusal(result: &Result<Assignment, ClaimError>) -> Option<&ClaimRefusal> {
    result.as_ref().err().and_then(ClaimError::refusal)
}

// ---------------------------------------------------------------------------
// Fakes (see # Mocks)
// ---------------------------------------------------------------------------

/// The claim transport. Each send pops the next scripted outcome (the
/// default is `Accepted`); an accepted send is remembered as delivered, so
/// a lookup of its id answers `Accepted`.
#[derive(Default)]
struct FakeTransport {
    sent: Mutex<Vec<ClaimRequest>>,
    script: Mutex<VecDeque<SendOutcome>>,
    delivered: Mutex<BTreeMap<String, LookupOutcome>>,
    /// Lookups of ids this transport has no record of answer this.
    unrecorded_lookup: Mutex<Option<LookupOutcome>>,
    /// When set, every send waits for a permit before it answers.
    hold: Option<Arc<Semaphore>>,
    /// When set, every send first checks the claim's row through this
    /// independent handle and records a violation when it is not committed.
    observer: Option<(Database, String)>,
    /// Rows seen committed at send time, and violations.
    rows_at_send: Mutex<Vec<usize>>,
    violations: Mutex<Vec<String>>,
    /// When set, a send records its request as delivered and accepted and
    /// then never answers (the claimant dies with the answer in flight).
    deliver_then_hang: bool,
    /// When set, a send never answers and delivers nothing (the claimant dies
    /// before the request leaves).
    hang_undelivered: bool,
    /// Signalled when a hanging send is entered.
    entered: tokio::sync::Notify,
}

impl FakeTransport {
    fn scripted(outcomes: impl IntoIterator<Item = SendOutcome>) -> Self {
        Self {
            script: Mutex::new(outcomes.into_iter().collect()),
            ..Default::default()
        }
    }

    fn sent(&self) -> Vec<ClaimRequest> {
        self.sent.lock().unwrap().clone()
    }

    fn violations(&self) -> Vec<String> {
        self.violations.lock().unwrap().clone()
    }

    /// The row check of [`Self::observer`]: how many committed rows carry
    /// `request`'s id in state `open` or `unknown`, as an independent handle
    /// sees them.
    async fn check_row(&self, request: &ClaimRequest) {
        let Some((db, org)) = &self.observer else {
            return;
        };
        let row = CredentialPoolClaimStore::new(db.pool())
            .get(org, &request.redeem_request_id)
            .await
            .expect("observe the claim row");
        let count = usize::from(row.as_ref().is_some_and(|claim| {
            matches!(claim.state, PoolClaimState::Open | PoolClaimState::Unknown)
                && claim.member_id == request.member_id
        }));
        self.rows_at_send.lock().unwrap().push(count);
        if count != 1 {
            self.violations.lock().unwrap().push(format!(
                "send of {} with {count} committed claim rows",
                request.redeem_request_id
            ));
        }
    }
}

impl ClaimTransport for FakeTransport {
    async fn send(&self, request: &ClaimRequest) -> SendOutcome {
        self.check_row(request).await;
        self.sent.lock().unwrap().push(request.clone());
        if self.hang_undelivered {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        if self.deliver_then_hang {
            self.delivered
                .lock()
                .unwrap()
                .insert(request.redeem_request_id.clone(), LookupOutcome::Accepted);
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        if let Some(hold) = &self.hold {
            hold.acquire().await.expect("hold").forget();
        }
        let outcome = self.script.lock().unwrap().pop_front().unwrap_or(SendOutcome::Accepted);
        if outcome == SendOutcome::Accepted {
            self.delivered
                .lock()
                .unwrap()
                .insert(request.redeem_request_id.clone(), LookupOutcome::Accepted);
        }
        outcome
    }

    async fn lookup(&self, redeem_request_id: &str) -> LookupOutcome {
        if let Some(known) = self.delivered.lock().unwrap().get(redeem_request_id) {
            return known.clone();
        }
        self.unrecorded_lookup
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(LookupOutcome::NotReceived)
    }
}

/// The presenter. When it has an observer, each call reads the assignment
/// back through it and records a violation unless the row is committed as
/// `assigned` to the same member and computer.
#[derive(Default)]
struct FakePresenter {
    presented: Mutex<Vec<Assignment>>,
    observer: Option<(Database, String)>,
    violations: Mutex<Vec<String>>,
    fail: bool,
}

impl CredentialPresenter for FakePresenter {
    async fn present(&self, assignment: &Assignment) -> Result<(), String> {
        if let Some((db, org)) = &self.observer {
            let row = CredentialPoolClaimStore::new(db.pool())
                .get(org, &assignment.redeem_request_id)
                .await
                .expect("observe the assignment");
            let committed = row.is_some_and(|claim| {
                claim.state == PoolClaimState::Assigned
                    && claim.member_id == assignment.member_id
                    && claim.computer == assignment.computer
            });
            if !committed {
                self.violations.lock().unwrap().push(format!(
                    "presented {} without its committed assignment",
                    assignment.redeem_request_id
                ));
            }
        }
        self.presented.lock().unwrap().push(assignment.clone());
        if self.fail {
            Err("presenter_unreachable".into())
        } else {
            Ok(())
        }
    }
}

type Authority = ClaimAuthority<Arc<FakeTransport>, Arc<FakePresenter>>;

fn authority(
    db: &Database,
    org: &str,
    site: ClaimSite,
    transport: &Arc<FakeTransport>,
    presenter: &Arc<FakePresenter>,
) -> Authority {
    ClaimAuthority::new(
        db.pool().clone(),
        org,
        site,
        Arc::clone(transport),
        Arc::clone(presenter),
    )
    .with_retries(3, Duration::ZERO)
}

async fn claims_of(db: &Database, org: &str, account: &str) -> Vec<ah_local_db::PoolClaim> {
    CredentialPoolClaimStore::new(db.pool())
        .claims_of_account(org, account)
        .await
        .expect("read the account's claims")
}

// ---------------------------------------------------------------------------
// M27.3
// ---------------------------------------------------------------------------

/// Claimants racing per iteration, and iterations per backend.
const CLAIMANTS: usize = 64;
const ITERATIONS: usize = 200;

/// M27.3 `claim_double_claim_race_has_one_winner`, the regression of gap G1
/// (MAS-INV24): 64 concurrent claimants, released together by a barrier,
/// claim one account whose pool has three usable members, on SQLite and on
/// PostgreSQL, 200 iterations each. The transport holds the winner's request
/// open until the other 63 have been answered, so every loser races an open
/// claim: exactly one claimant receives an assignment and the other 63 are
/// refused `claim_already_open`. A second winner would wait on the held
/// request too and the 63 refusals would never all arrive, which fails the
/// test on its timeout. After each iteration the account has exactly one
/// claim row, assigned, and one request was sent; after all of them no
/// member of any account was assigned twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn claim_double_claim_race_has_one_winner() {
    let log = TestLog::new("claim_double_claim_race_has_one_winner");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        let presenter = Arc::new(FakePresenter::default());
        for iteration in 0..ITERATIONS {
            let account = format!("codex:race-{iteration}");
            let hold = Arc::new(Semaphore::new(0));
            let transport = Arc::new(FakeTransport {
                hold: Some(Arc::clone(&hold)),
                ..Default::default()
            });
            let authority = Arc::new(authority(&db, &org, owner_site(), &transport, &presenter));
            let start = Arc::new(tokio::sync::Barrier::new(CLAIMANTS));
            let (results, mut received) = tokio::sync::mpsc::unbounded_channel();
            for claimant in 0..CLAIMANTS {
                let authority = Arc::clone(&authority);
                let start = Arc::clone(&start);
                let results = results.clone();
                let account = account.clone();
                tokio::spawn(async move {
                    start.wait().await;
                    let candidates =
                        members(&["c-00000000000a", "c-00000000000b", "c-00000000000c"]);
                    let result =
                        authority.claim(&account, &candidates, &format!("pc-{claimant}")).await;
                    let _ = results.send(result);
                });
            }
            drop(results);

            let mut refused = 0;
            while refused < CLAIMANTS - 1 {
                let result = tokio::time::timeout(Duration::from_secs(60), received.recv())
                    .await
                    .unwrap_or_else(|_| {
                        panic!(
                            "{backend:?} iteration {iteration}: only {refused} of {} claimants \
                             were refused while one request was held open (a second claim was \
                             reserved: double claim)",
                            CLAIMANTS - 1
                        )
                    })
                    .expect("a claimant's result");
                assert_eq!(
                    refusal(&result).map(ClaimRefusal::code),
                    Some(CLAIM_ALREADY_OPEN),
                    "{backend:?} iteration {iteration}: a loser is refused claim_already_open, \
                     got {result:?}"
                );
                refused += 1;
            }
            hold.add_permits(1);
            let winner = tokio::time::timeout(Duration::from_secs(60), received.recv())
                .await
                .expect("the winner answers once released")
                .expect("the winner's result")
                .unwrap_or_else(|error| {
                    panic!("{backend:?} iteration {iteration}: the winner failed: {error}")
                });
            assert!(received.recv().await.is_none(), "exactly 64 results");

            let rows = claims_of(&db, &org, &account).await;
            assert_eq!(
                rows.len(),
                1,
                "{backend:?} iteration {iteration}: one claim row"
            );
            assert_eq!(rows[0].state, PoolClaimState::Assigned);
            assert_eq!(rows[0].redeem_request_id, winner.redeem_request_id);
            assert_eq!(rows[0].member_id, winner.member_id);
            assert_eq!(
                transport.sent().len(),
                1,
                "{backend:?} iteration {iteration}: one request sent"
            );
        }

        // No double assignment over the whole run.
        let mut assigned: BTreeMap<(String, String), usize> = BTreeMap::new();
        for iteration in 0..ITERATIONS {
            let account = format!("codex:race-{iteration}");
            for claim in claims_of(&db, &org, &account).await {
                if claim.state == PoolClaimState::Assigned {
                    *assigned.entry((claim.account_id, claim.member_id)).or_default() += 1;
                }
            }
        }
        assert_eq!(
            assigned.len(),
            ITERATIONS,
            "{backend:?}: one assignment per account"
        );
        assert!(
            assigned.values().all(|count| *count == 1),
            "{backend:?}: no member assigned twice: {assigned:?}"
        );
        assert_eq!(
            presenter.presented.lock().unwrap().len(),
            ITERATIONS,
            "{backend:?}: one presentation per winner"
        );
        log.append(format!(
            "{backend:?}: {ITERATIONS} iterations x {CLAIMANTS} claimants, one winner each"
        ));
    }
}

/// M27.3 `claim_id_persisted_before_send`: at the moment of every send the
/// transport reads the claim's row through an independent database handle
/// and records how many committed rows carry the id; a send with none fails
/// the test. The check is shown to be live first: a send of an id the
/// database has never seen is flagged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claim_id_persisted_before_send() {
    let _log = TestLog::new("claim_id_persisted_before_send");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        let observer = open(backend, dir.path()).await;

        // The check catches a send whose row is not committed.
        let probe = FakeTransport {
            observer: Some((open(backend, dir.path()).await, org.clone())),
            ..Default::default()
        };
        probe
            .send(&ClaimRequest {
                redeem_request_id: "never-reserved".into(),
                account_id: "codex:probe".into(),
                member_id: "c-000000000001".into(),
                computer: "pc".into(),
            })
            .await;
        assert_eq!(
            probe.violations().len(),
            1,
            "{backend:?}: the check is live"
        );

        // Every send of a claim, first attempt and retries, finds its row.
        let transport = Arc::new(FakeTransport {
            observer: Some((observer, org.clone())),
            script: Mutex::new([SendOutcome::Unknown, SendOutcome::Accepted].into()),
            ..Default::default()
        });
        let presenter = Arc::new(FakePresenter::default());
        let authority = authority(&db, &org, owner_site(), &transport, &presenter);
        let assignment = authority
            .claim("codex:persist", &members(&["c-000000000001"]), "pc-1")
            .await
            .expect("the claim assigns");
        assert_eq!(
            transport.sent().len(),
            2,
            "{backend:?}: a first send and a retry"
        );
        assert_eq!(
            *transport.rows_at_send.lock().unwrap(),
            vec![1, 1],
            "{backend:?}: the committed row was present at each send"
        );
        assert!(
            transport.violations().is_empty(),
            "{:?}",
            transport.violations()
        );
        assert_eq!(
            transport.sent()[0].redeem_request_id,
            assignment.redeem_request_id
        );
    }
}

/// M27.3 `claim_retry_reuses_id`: a forced timeout (no answer) followed by
/// a retry sends the same id both times; with two timeouts, three times. The
/// stored claim counts every send under that one id, and ends assigned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claim_retry_reuses_id() {
    let _log = TestLog::new("claim_retry_reuses_id");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        for (account, timeouts) in [("codex:retry-1", 1usize), ("codex:retry-2", 2)] {
            let mut script = vec![SendOutcome::Unknown; timeouts];
            script.push(SendOutcome::Accepted);
            let transport = Arc::new(FakeTransport::scripted(script));
            let presenter = Arc::new(FakePresenter::default());
            let assignment = authority(&db, &org, owner_site(), &transport, &presenter)
                .claim(account, &members(&["c-000000000001"]), "pc-1")
                .await
                .expect("the retry is accepted");
            let ids: BTreeSet<String> =
                transport.sent().into_iter().map(|request| request.redeem_request_id).collect();
            assert_eq!(
                transport.sent().len(),
                timeouts + 1,
                "{backend:?} {account}"
            );
            assert_eq!(
                ids,
                BTreeSet::from([assignment.redeem_request_id.clone()]),
                "{backend:?} {account}: every send carried the claim's one id"
            );
            let rows = claims_of(&db, &org, account).await;
            assert_eq!(rows.len(), 1, "{backend:?} {account}: one logical claim");
            assert_eq!(rows[0].send_attempts, (timeouts + 1) as i64);
            assert_eq!(rows[0].state, PoolClaimState::Assigned);
        }
    }
}

/// M27.3 `unknown_outcome_blocks_new_id` (MAS-INV24): a claim whose every
/// send times out ends `claim_outcome_unknown`. Until it is settled, a new
/// claim of the account is refused, naming that claim, and nothing new is
/// stored or sent; a reconcile the transport cannot answer leaves it
/// blocking. A reconcile that learns the request was never received
/// releases it (account one), and the operator's clear does (account two);
/// only then does a new claim proceed, under a new id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_outcome_blocks_new_id() {
    let _log = TestLog::new("unknown_outcome_blocks_new_id");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        for (account, settle) in [
            ("codex:unknown-reconcile", "reconcile"),
            ("codex:unknown-clear", "clear"),
        ] {
            let transport = Arc::new(FakeTransport::scripted(vec![SendOutcome::Unknown; 3]));
            *transport.unrecorded_lookup.lock().unwrap() = Some(LookupOutcome::Unknown);
            let presenter = Arc::new(FakePresenter::default());
            let authority = authority(&db, &org, owner_site(), &transport, &presenter);
            let pool = members(&["c-000000000001", "c-000000000002"]);

            let first = authority.claim(account, &pool, "pc-1").await;
            let Some(ClaimRefusal::OutcomeUnknown {
                redeem_request_id: unknown,
            }) = refusal(&first)
            else {
                panic!("{backend:?}: every send timed out, so the outcome is unknown: {first:?}");
            };
            let unknown = unknown.clone();
            assert_eq!(transport.sent().len(), 3);

            for _ in 0..2 {
                let blocked = authority.claim(account, &pool, "pc-2").await;
                assert_eq!(
                    refusal(&blocked),
                    Some(&ClaimRefusal::OutcomeUnknown {
                        redeem_request_id: unknown.clone()
                    }),
                    "{backend:?} {account}: a new claim is refused while the outcome is unknown"
                );
                assert_eq!(refusal(&blocked).unwrap().code(), CLAIM_OUTCOME_UNKNOWN);
            }
            assert_eq!(transport.sent().len(), 3, "{backend:?}: no new id was sent");
            assert_eq!(
                claims_of(&db, &org, account).await.len(),
                1,
                "no new id was stored"
            );

            // A reconcile that cannot tell leaves it blocking.
            let report = authority.reconcile(0).await.expect("reconcile");
            assert!(report.still_unknown.contains(&unknown), "{report:?}");
            assert!(matches!(
                refusal(&authority.claim(account, &pool, "pc-2").await),
                Some(ClaimRefusal::OutcomeUnknown { .. })
            ));

            match settle {
                "reconcile" => {
                    *transport.unrecorded_lookup.lock().unwrap() = Some(LookupOutcome::NotReceived);
                    let report = authority.reconcile(0).await.expect("reconcile");
                    assert_eq!(report.released, vec![unknown.clone()], "{backend:?}");
                }
                _ => assert!(authority.clear(&unknown).await.expect("clear")),
            }
            let rows = claims_of(&db, &org, account).await;
            assert_eq!(rows[0].state, PoolClaimState::Released);

            let next = authority.claim(account, &pool, "pc-2").await.expect("unblocked");
            assert_ne!(next.redeem_request_id, unknown, "{backend:?}: a new id");
        }
    }
}

/// M27.3 `assignment_recorded_before_credential_presented` (Q122): the
/// presenter reads the assignment back through an independent database
/// handle when it is called, and fails the test unless the row is committed
/// as assigned to the same member and computer. The guard is shown to be
/// live: a presenter call with an assignment that was never committed is
/// flagged. A presenter that fails leaves the member free again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn assignment_recorded_before_credential_presented() {
    let _log = TestLog::new("assignment_recorded_before_credential_presented");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        let presenter = Arc::new(FakePresenter {
            observer: Some((open(backend, dir.path()).await, org.clone())),
            ..Default::default()
        });

        // The guard is live.
        presenter
            .present(&Assignment {
                redeem_request_id: "never-committed".into(),
                account_id: "codex:present".into(),
                member_id: "c-000000000001".into(),
                computer: "pc-0".into(),
            })
            .await
            .expect("the probe presents");
        assert_eq!(presenter.violations.lock().unwrap().len(), 1, "{backend:?}");
        presenter.violations.lock().unwrap().clear();
        presenter.presented.lock().unwrap().clear();

        let transport = Arc::new(FakeTransport::default());
        let authority = authority(&db, &org, owner_site(), &transport, &presenter);
        for computer in ["pc-1", "pc-2"] {
            authority
                .claim(
                    "codex:present",
                    &members(&["c-000000000001", "c-000000000002"]),
                    computer,
                )
                .await
                .expect("assigned");
        }
        assert_eq!(presenter.presented.lock().unwrap().len(), 2, "{backend:?}");
        assert!(
            presenter.violations.lock().unwrap().is_empty(),
            "{backend:?}: {:?}",
            presenter.violations.lock().unwrap()
        );

        // A failed presentation releases the assignment.
        let failing = Arc::new(FakePresenter {
            fail: true,
            ..Default::default()
        });
        let authority = ClaimAuthority::new(
            db.pool().clone(),
            &org,
            owner_site(),
            Arc::clone(&transport),
            Arc::clone(&failing),
        );
        let failed = authority
            .claim("codex:present-fails", &members(&["c-000000000001"]), "pc-1")
            .await;
        assert!(matches!(
            refusal(&failed),
            Some(ClaimRefusal::PresentFailed { .. })
        ));
        let rows = claims_of(&db, &org, "codex:present-fails").await;
        assert_eq!(rows[0].state, PoolClaimState::Released, "{backend:?}");
    }
}

/// M27.3 `crash_after_claim_is_reconciled`: the claimant is killed after
/// its claim row is committed and before its request is answered, and the
/// process's database handle is dropped; a new handle reconciles.
///
/// - The request never left (killed before delivery): the reconcile
///   releases the claim, and the next claim is a new one under a new id.
/// - The request was delivered and accepted, and the answer died with the
///   claimant: the reconcile completes the same claim, under its own id,
///   with nothing re-sent, and no second assignment is made (a later claim
///   of the one-member pool finds the member assigned).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_after_claim_is_reconciled() {
    let _log = TestLog::new("crash_after_claim_is_reconciled");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let org = fresh_org();
        for (account, delivered) in [
            ("codex:crash-undelivered", false),
            ("codex:crash-delivered", true),
        ] {
            let transport = Arc::new(FakeTransport {
                hang_undelivered: !delivered,
                deliver_then_hang: delivered,
                ..Default::default()
            });
            let crashed_id;
            {
                let db = open(backend, dir.path()).await;
                let presenter = Arc::new(FakePresenter::default());
                let authority = authority(&db, &org, owner_site(), &transport, &presenter);
                let pool = members(&["c-000000000001"]);
                let account_owned = account.to_string();
                let claimant =
                    tokio::spawn(
                        async move { authority.claim(&account_owned, &pool, "pc-1").await },
                    );
                tokio::time::timeout(Duration::from_secs(30), transport.entered.notified())
                    .await
                    .expect("the claimant reached its send");
                claimant.abort();
                assert!(
                    claimant.await.unwrap_err().is_cancelled(),
                    "the claimant is killed"
                );
                let rows = claims_of(&db, &org, account).await;
                assert_eq!(
                    rows.len(),
                    1,
                    "{backend:?} {account}: the row outlived the claimant"
                );
                assert_eq!(rows[0].state, PoolClaimState::Open);
                crashed_id = rows[0].redeem_request_id.clone();
                assert!(presenter.presented.lock().unwrap().is_empty());
                db.pool().close().await;
            }

            // A restarted claim owner: a new handle, the same transport.
            let db = open(backend, dir.path()).await;
            let presenter = Arc::new(FakePresenter::default());
            let restarted = Arc::new(FakeTransport::default());
            restarted
                .delivered
                .lock()
                .unwrap()
                .extend(transport.delivered.lock().unwrap().clone());
            let authority = authority(&db, &org, owner_site(), &restarted, &presenter);
            let pool = members(&["c-000000000001"]);
            assert_eq!(
                refusal(&authority.claim(account, &pool, "pc-2").await).map(ClaimRefusal::code),
                Some(CLAIM_ALREADY_OPEN),
                "{backend:?} {account}: the orphaned claim still blocks before the reconcile"
            );

            let report = authority.reconcile(0).await.expect("reconcile");
            let rows = claims_of(&db, &org, account).await;
            if delivered {
                assert_eq!(report.completed, vec![crashed_id.clone()], "{backend:?}");
                assert_eq!(rows[0].state, PoolClaimState::Assigned);
                assert!(restarted.sent().is_empty(), "nothing was re-sent");
                let again = authority.claim(account, &pool, "pc-2").await;
                assert_eq!(
                    refusal(&again).map(ClaimRefusal::code),
                    Some(POOL_NO_USABLE_MEMBER),
                    "{backend:?}: the member stays with its one assignment: {again:?}"
                );
            } else {
                assert_eq!(report.released, vec![crashed_id.clone()], "{backend:?}");
                assert_eq!(rows[0].state, PoolClaimState::Released);
                let next = authority.claim(account, &pool, "pc-2").await.expect("a new claim");
                assert_ne!(next.redeem_request_id, crashed_id);
            }
            let assigned = claims_of(&db, &org, account)
                .await
                .into_iter()
                .filter(|claim| claim.state == PoolClaimState::Assigned)
                .count();
            assert_eq!(assigned, 1, "{backend:?} {account}: exactly one assignment");
        }
    }
}

// ---------------------------------------------------------------------------
// M27.4
// ---------------------------------------------------------------------------

/// M27.4 `device_without_claim_authority_cannot_assign` (Q122): a device
/// configured with another site as the claim owner, and one configured with
/// no claim owner at all, are refused `claim_authority_required` for a claim,
/// a release, a clear and a reconcile. Nothing is stored, sent or presented,
/// so no local assignment exists; the claim owner on the same database then
/// assigns normally.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_without_claim_authority_cannot_assign() {
    let _log = TestLog::new("device_without_claim_authority_cannot_assign");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        let account = "codex:authority";
        let pool = members(&["c-000000000001"]);
        for site in [
            ClaimSite {
                site_id: "laptop".into(),
                claim_owner: Some(OWNER.into()),
            },
            ClaimSite {
                site_id: "laptop".into(),
                claim_owner: None,
            },
        ] {
            let transport = Arc::new(FakeTransport::default());
            let presenter = Arc::new(FakePresenter::default());
            let device = authority(&db, &org, site.clone(), &transport, &presenter);
            let refused = device.claim(account, &pool, "laptop").await;
            assert_eq!(
                refusal(&refused),
                Some(&ClaimRefusal::NoClaimAuthority {
                    owner: site.claim_owner.clone()
                }),
                "{backend:?} {site:?}"
            );
            assert_eq!(refusal(&refused).unwrap().code(), CLAIM_AUTHORITY_REQUIRED);
            for other in [
                device.release("any").await.map(|_| ()),
                device.clear("any").await.map(|_| ()),
                device.reconcile(0).await.map(|_| ()),
            ] {
                assert!(
                    matches!(
                        other.as_ref().err().and_then(ClaimError::refusal),
                        Some(ClaimRefusal::NoClaimAuthority { .. })
                    ),
                    "{backend:?}: {other:?}"
                );
            }
            assert!(transport.sent().is_empty(), "nothing was sent");
            assert!(
                presenter.presented.lock().unwrap().is_empty(),
                "nothing was presented"
            );
            assert!(
                claims_of(&db, &org, account).await.is_empty(),
                "nothing was stored"
            );
        }

        let transport = Arc::new(FakeTransport::default());
        let presenter = Arc::new(FakePresenter::default());
        let owner = authority(&db, &org, owner_site(), &transport, &presenter);
        owner.claim(account, &pool, "laptop").await.expect("the claim owner assigns");
        assert_eq!(claims_of(&db, &org, account).await.len(), 1);
    }
}

/// Q124: with no usable, unassigned member the claim fails with each
/// skipped member's reason, and is never answered with a reusable credential
/// (Q126: there is none to fall back to, a reusable credential is never a
/// member). Not one of M27's named tests; it pins the refusal's content.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_with_no_usable_member_names_each_skipped_member() {
    let _log = TestLog::new("a_claim_with_no_usable_member_names_each_skipped_member");
    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        let transport = Arc::new(FakeTransport::default());
        let presenter = Arc::new(FakePresenter::default());
        let authority = authority(&db, &org, owner_site(), &transport, &presenter);
        let pool = vec![
            PoolCandidate::usable("c-000000000001"),
            PoolCandidate::skipped("c-000000000002", "needs_login"),
        ];
        authority.claim("codex:skip", &pool, "pc-1").await.expect("the usable member");
        let refused = authority.claim("codex:skip", &pool, "pc-2").await;
        assert_eq!(
            refusal(&refused),
            Some(&ClaimRefusal::NoUsableMember {
                skipped: vec![
                    ("c-000000000002".into(), "needs_login".into()),
                    ("c-000000000001".into(), "assigned".into()),
                ]
            }),
            "{backend:?}"
        );
        assert_eq!(transport.sent().len(), 1);
        let sent_before = transport.sent().len();
        let only_unusable = [PoolCandidate::skipped("c-000000000003", "reuse_detected")];
        assert_eq!(
            refusal(&authority.claim("codex:skip-2", &only_unusable, "pc-1").await)
                .map(ClaimRefusal::code),
            Some(POOL_NO_USABLE_MEMBER)
        );
        assert_eq!(
            transport.sent().len(),
            sent_before,
            "nothing sent for an unusable pool"
        );
    }
}

/// The claim owner's view feeds the pool's admission hook (M27.2 on M27.4,
/// Q120 and Q122): an account whose tried member is unusable, with one other
/// member, is kept admissible while that member is free; once a claim
/// assigns the member, the owner's view names it in use and the hook holds
/// the account (reason `member_in_use`); released, the account is kept
/// again. A device without the authority cannot read the view at all. Not
/// one of M27's named tests; it pins the link between the two halves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_reads_members_in_use_from_the_claim_owner() {
    use ah_credentials::pool_admission::PoolMemberUse;
    use ah_credentials::pool_admission::{
        HoldCause, MemberSkip, PoolVerdict, apply_pool_admission,
    };
    use ah_credentials::vault_account::{CredentialReuse, EntryState, LocalCredential};
    use ah_credentials::{Account, AgentSoftware, HolderRecord};

    let _log = TestLog::new("admission_reads_members_in_use_from_the_claim_owner");
    let holder: HolderRecord = serde_json::from_value(serde_json::json!({
        "device": "dev-b",
        "since": "2026-11-01T00:00:00Z",
    }))
    .expect("a holder record");
    let member = |id: &str, primary: bool| LocalCredential {
        id: id.to_string(),
        label: id.to_string(),
        kind: CredentialReuse::NonReusable,
        state: EntryState::Active,
        in_vault: true,
        primary,
        holder: Some(holder.clone()),
        ..LocalCredential::default()
    };
    let mut account = Account::new("work".to_string(), AgentSoftware::Codex);
    account.credentials = vec![
        member("c-000000000001", true),
        member("c-000000000002", false),
    ];
    let accounts = [account];
    let holds = BTreeMap::from([("work".to_string(), HoldCause::TriedMember)]);

    for backend in BACKENDS {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = open(backend, dir.path()).await;
        let org = fresh_org();
        let transport = Arc::new(FakeTransport::default());
        let presenter = Arc::new(FakePresenter::default());
        let owner = authority(&db, &org, owner_site(), &transport, &presenter);
        let admit = |view: &dyn PoolMemberUse| {
            apply_pool_admission(&accounts, &holds, &|name| view.members_in_use(name))
        };

        let free = owner.members_in_use("codex", &["work"]).await.expect("the owner's view");
        assert_eq!(
            admit(&free).kept_member("work"),
            Some("c-000000000002"),
            "{backend:?}"
        );

        let assignment = owner
            .claim("codex:work", &members(&["c-000000000002"]), "pc-1")
            .await
            .expect("the claim owner assigns the free member");
        let busy = owner.members_in_use("codex", &["work"]).await.expect("the owner's view");
        assert_eq!(
            busy.members_in_use("work"),
            ["c-000000000002".to_string()].into_iter().collect(),
            "{backend:?}"
        );
        let held = admit(&busy);
        assert!(held.held.contains("work"), "{backend:?}");
        assert!(matches!(
            &held.verdicts["work"],
            PoolVerdict::Held { skipped } if skipped.iter().any(|m| m.member_id == "c-000000000002"
                && m.reason == MemberSkip::InUse)
        ));

        assert!(owner.release(&assignment.redeem_request_id).await.expect("release"));
        let released = owner.members_in_use("codex", &["work"]).await.expect("the owner's view");
        assert_eq!(admit(&released).kept_member("work"), Some("c-000000000002"));

        let device = authority(
            &db,
            &org,
            ClaimSite {
                site_id: "laptop".into(),
                claim_owner: Some(OWNER.into()),
            },
            &transport,
            &presenter,
        );
        assert!(matches!(
            device.members_in_use("codex", &["work"]).await,
            Err(ClaimError::Refused(ClaimRefusal::NoClaimAuthority { .. }))
        ));
    }
}
