// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI M29 unit **C1** — a scenario task end to end, nothing mocked but the
//! LLM.
//!
//! `platform/specs/Third-Party-Web-Integration.part7-M29.milestones.org` §Phase C:
//! *"`AcpScenarioPlaybackAgent` against the locally stood-up REST server, real
//! tools on a real filesystem, real Postgres. Acceptance: the scenario's
//! expected artifacts appear and the run reports which steps executed."*
//!
//! # What runs for real
//!
//! | Component | This test |
//! | --------- | --------- |
//! | REST server | the production `ah_rest_server::Server` over `DefaultServerDependencies` — the real task executor, the real ACP bridge, the real session stores |
//! | Agent process | the real `mock-agent` binary, i.e. the **AcpScenarioPlaybackAgent** (`specs/Scenario-Format.md:21`) |
//! | Tools | real: each scripted `writeFile` is dispatched over ACP and executed by `ah_rest_server::acp_client`'s `write_text_file`, a real `tokio::fs::write` into the session's validated workspace |
//! | Filesystem | a real temporary directory, asserted on afterwards |
//! | Database | **real PostgreSQL in every arm** — a database created for the run inside the cluster `DATABASE_URL` names, migrated by the designated migrator (`ah_migrate::run_migration` with `platform_names`) so it carries the product catalog AND the platform's security layer |
//! | Org context | the production `ah_platform_api::security::OrgContextSigner`, threaded into `platform.org_context_signer`, established on every tenant transaction by the product's own `PlatformTenantTransactionContext`, and **read back from the platform's own `current_org_id()` accessor inside that transaction** |
//! | LLM API | **mocked** — `llm-api-proxy test-server` |
//!
//! # Mock justification (the repository's mock-justification rule)
//!
//! **One** stand-in is permitted by the milestone and there is exactly one
//! here: `llm-api-proxy test-server` (`LlmMockServer`,
//! `crates/llm-api-proxy/src/main.rs:1177`, `run_test_server` at `:4617`),
//! which *"returns scripted LLM responses from scenario files instead of
//! forwarding to a real LLM API"* (`specs/Scenario-Format.md:28`). It is
//! justified by the two reasons the milestone gives: a real upstream LLM makes
//! the run non-deterministic and chargeable, and the mock server is the
//! campaign's declared mocking boundary. It is configured as the session's LLM
//! provider and its liveness is asserted, so the stack runs against an endpoint
//! that is genuinely serving rather than a dead URL.
//!
//! **A second stand-in is present and it is the milestone's own choice, not a
//! deviation introduced here.** The AcpScenarioPlaybackAgent is a scripted
//! agent, so for a playback scenario the LLM is displaced at the *agent*
//! boundary rather than at the *API* boundary — which is precisely why C1's own
//! text names `AcpScenarioPlaybackAgent` as the thing to run. The measured
//! consequence is reported rather than assumed: see `llm_request_records` in
//! [`RunReport`], which records how many requests the mock LLM actually served.
//! The plan's Phase C preamble has been amended to distinguish the two
//! boundaries; see its §"Phase C — integration scenarios".
//!
//! **Nothing in the database boundary is substituted.** The org-context
//! authority this test configures is the production
//! `ah_platform_api::security::OrgContextSigner` and the product's own
//! `PlatformTenantTransactionContext` adapter — the identical construction a
//! hosted deployment uses (`crates/ah-rest-server/src/dependencies.rs`). Only
//! the 32 key bytes and the isolated security-schema name belong to the
//! fixture. Supplying that authority **satisfies** `begin_tenant_tx`'s
//! fail-closed demand for an explicit provider rather than bypassing it; arm 3
//! holds the other side of that guard. There is no `MockServerDependencies`, no
//! stub grantee resolver, no fake task controller and no in-memory database.
//!
//! # The four arms, and why they are all in one target
//!
//! 1. [`t_a_scenario_task_completes_with_only_the_llm_mocked`] — the vehicle, on
//!    real PostgreSQL. The scenario's two real `writeFile` steps must leave two
//!    real artifacts, and the run must report which steps executed.
//! 2. [`t_the_same_scenario_task_reports_the_artifacts_absent_when_the_steps_are_withheld`]
//!    — its **negative control**: the identical stack on an identically
//!    provisioned PostgreSQL database, driven by a scenario that differs only in
//!    that the two `writeFile` steps are withheld, required to report the
//!    artifacts *absent* and to name no write step. An artifact assertion
//!    observed only in its passing arm cannot be distinguished from one that
//!    asserts nothing, which is the artefact this campaign's Phase A exists to
//!    refuse. The control also asserts the session row reached the database,
//!    because absence of an artifact is evidence about the withheld step only if
//!    the run itself happened.
//! 3. [`t_a_postgres_backed_server_with_no_org_context_provider_is_refused`] —
//!    the **tripwire on the fail-closed guard** the first two arms satisfy. It
//!    is not a stand-in for missing coverage: it is the other side of the same
//!    contract, and it must keep failing closed while arms 1 and 2 pass.
//!
//! A fourth, [`t_the_hosted_plane_never_runs_a_session_locally`], pins the
//! disjointness that bounds the three above; it opens no database.
//!
//! All four are in this one target, so `just test-tpwi-m29-c1` runs them in one
//! command and a green cannot be reported without the control.
//!
//! # Why the server is NOT booted as the real-hosted cell (measured)
//!
//! The strongest reading of "the locally stood-up REST server" would be the
//! real-hosted branch of `DefaultServerDependencies::build`
//! (`deployment_mode == MultiTenant && platform.enabled &&
//! !platform.local_identity_fixtures_enabled`). **That configuration cannot run
//! this unit's scenario at all, and the reason is a deliberate product
//! contract rather than a gap.**
//!
//! `ah_rest_server::hosted_placement` decides where a session runs, and its
//! module doc is the contract: *"a hosted server never runs a tenant's
//! session"*. Read off `session_execution`:
//!
//! - `MultiTenant && platform.enabled && byo_executor_enabled` →
//!   `SessionExecution::OrgExecutor` — the session is placed on one of the
//!   organization's own executors, reached through an executor gateway.
//! - `MultiTenant && platform.enabled && !local_identity_fixtures_enabled` →
//!   `SessionExecution::Unavailable`, and `refuse_unavailable_execution`
//!   refuses the creating request outright.
//! - `local_execution_allowed` is `session_execution(config) ==
//!   SessionExecution::Local`, so it is **false for every real-hosted config**:
//!   the two predicates are disjoint by construction, because `real_hosted`
//!   requires `!local_identity_fixtures_enabled` and `Local` requires either
//!   `!platform.enabled` or `local_identity_fixtures_enabled`.
//!
//! C1 requires *"real tools on a real filesystem"*, which requires the server's
//! own `TaskExecutor` to run the session locally. A real-hosted server
//! deliberately refuses to. [`t_the_hosted_plane_never_runs_a_session_locally`]
//! pins that disjointness against the product's own functions rather than
//! leaving it as prose, so the day the contract changes this file says so.
//!
//! What the clause actually asks for — *real Postgres* — is therefore satisfied
//! the way the in-repo precedent `crates/ah-rest-server/tests/draft_store_request_role_pg.rs`
//! does the database half: the designated migrator installs the product catalog
//! and the real platform security layer, and the production `OrgContextSigner`
//! — threaded through the product's own `PlatformTenantTransactionContext` —
//! establishes the signed org context on every tenant transaction, which this
//! file reads back from the platform's own accessor.
//!
//! # Why the serving identity is the migration identity (measured)
//!
//! The precedent serves as the restricted `ah_request` role, and this unit
//! deliberately does not. **No single non-superuser login can serve a
//! deployment that runs the session itself**, and that was established by
//! running it rather than by reading the grants:
//!
//! 1. As the restricted request role (`test_support::prepare_request_login`),
//!    `POST /api/v1/tasks` answered `500` and the server logged
//!    `Database error: ... new row violates row-level security policy for table
//!    "sessions"`. The local/self-hosted session store writes on a bare pooled
//!    connection (`ah_local_db`'s `SessionStore::new`, whose `begin_operation`
//!    falls through to `pool.begin()`), so the `ah_tenant_isolation` policy's
//!    `WITH CHECK` compared the row's `org_id` against an org context that
//!    connection had never established. The same run also logged
//!    `audit-log reaper seed: ... row violates row-level security policy for
//!    table "scheduled_tasks"`.
//! 2. Flipping the request-side stores to the signed-transaction variant (the
//!    `SessionDatabaseAccess::Request` keying in
//!    `DefaultServerDependencies::build`) then refused the boot itself:
//!    `recover durable session delivery projections: operation not supported by
//!    this backend: session delivery recovery requires an explicit
//!    background-worker store`. A hosted deployment satisfies that with a
//!    SECOND pool on `platform.worker_database_url` under the worker login,
//!    because the platform's grant/policy split is deliberate: the request role
//!    holds the schema-wide DML and the worker role holds the
//!    `ah_worker_cross_org` policies. A deployment that performs both halves on
//!    one pool therefore needs a login that satisfies both, and the only such
//!    identity is the migration-capable one.
//!
//! That gap is the product's, not this test's, and it is recorded in
//! `issues/2026-10-31-a-postgresql-deployment-outside-the-hosted-plane-cannot-serve-under-a-least-privilege-login.org`.
//! Building the missing deployment shape — a non-hosted PostgreSQL server with
//! separate request and worker logins — is a new capability, not C1's subject.
//!
//! **What this arm therefore does and does not establish.** It establishes that
//! the production stack serves a scenario task end to end against real
//! PostgreSQL, on the production catalog including the platform security layer,
//! with a genuine signed organization context on its tenant transactions. It
//! does **not** establish that forced row-level security is what scopes a
//! tenant read — the serving identity bypasses RLS — and it does not claim to:
//! `crates/ah-rest-server/tests/{hosted_rls_boot,draft_store_request_role_pg,hosted_boot_pg}.rs`
//! own that claim and assert it under the restricted roles.
//!
//! # Logs
//!
//! Per `AGENTS.md` § Test writing guidelines each test writes its full output
//! to its own unique log file and prints the path and size **only on failure**.
//!
//! @tag tpwi-m29
//! @tag e2e
//! @spec platform/specs/Third-Party-Web-Integration.part7-M29.milestones.org
//! @spec specs/Scenario-Format.md
//! @spec specs/Testing-Architecture.md

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::rest_task_harness::RestTaskHarnessBuilder;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use ah_local_db::{DEFAULT_TENANT_ID, DatabaseBackend};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use ah_platform_api::test_support::{self, HostedFixture};
use ah_rest_api_contract::{LlmApiStyle, LlmProviderConfig};
use anyhow::{Context, Result};
use serial_test::serial;
use sqlx::AnyPool;
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use tempfile::TempDir;

// ─── the dimensions one run varies over ──────────────────────────────────────

/// Which scenario the arm drives, and therefore what it must observe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arm {
    /// The scenario carries both `writeFile` steps; the artifacts must appear.
    ArtifactsProduced,
    /// The scenario withholds them; the artifacts must be reported absent.
    ArtifactsWithheld,
}

impl Arm {
    /// The checked-in scenario file for this arm. The two files are identical
    /// apart from the two `agentToolUse` steps — see the header comment of
    /// either one.
    fn scenario_file_name(self) -> &'static str {
        match self {
            Arm::ArtifactsProduced => "m29_c1_scenario_task_writes_artifacts.yaml",
            Arm::ArtifactsWithheld => "m29_c1_scenario_task_withholds_artifacts.yaml",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Arm::ArtifactsProduced => "artifacts-produced",
            Arm::ArtifactsWithheld => "artifacts-withheld",
        }
    }
}

/// How the REST server reaches its database. **Both variants are real
/// PostgreSQL**; they differ in whether the server is given the org-context
/// authority that `Database::begin_tenant_tx` demands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Store {
    /// A PostgreSQL database created for this run, prepared by the designated
    /// migrator with the product catalog AND the platform's security layer, and
    /// served with the production [`OrgContextSigner`] attached so every tenant
    /// transaction carries a real signed organization context. This is what
    /// C1's "real Postgres" clause asks for.
    SignedPostgres,
    /// A PostgreSQL database with **no** org-context authority configured —
    /// arm 3's subject. The fail-closed guard must refuse it.
    PostgresWithoutOrgContextProvider,
}

/// The two artifacts the positive scenario writes, as (relative path, exact
/// content). Shared by both vehicle arms so the control looks for exactly the
/// files the positive arm requires, not for a paraphrase of them.
const EXPECTED_ARTIFACTS: &[(&str, &str)] = &[
    ("c1-artifact-one.txt", "c1 artifact one"),
    ("nested/c1-artifact-two.txt", "c1 artifact two"),
];

/// The prompt every arm sends. Identical, so the arms differ only in the
/// scenario's steps and the store.
const PROMPT: &str = "Write the two C1 artifacts";

/// The refusal a PostgreSQL server with no org-context authority answers every
/// tenant-store operation with. Quoted from
/// `crates/ah-local-db/src/connection.rs`'s `begin_tenant_tx`.
const ORG_CONTEXT_REFUSAL: &str = "no explicit org-context provider";

// ─── what one run of the stack reports ───────────────────────────────────────

/// The observable result of one run: the ordered ledger of steps the run
/// executed, the artifacts it did or did not leave behind, and the facts about
/// the stack that make those two readings meaningful.
///
/// "The run reports which steps executed" (C1's acceptance clause) is this
/// ledger: it is built from the events the REST server streamed back, in order,
/// so it is a record of what the production path *did* rather than a restatement
/// of the scenario file.
#[derive(Debug)]
struct RunReport {
    /// One entry per event, in order, as `"<kind>:<detail>"`.
    executed_steps: Vec<String>,
    /// For each entry of [`EXPECTED_ARTIFACTS`]: the content found on disk, or
    /// `None` when the file is absent.
    artifacts: Vec<(String, Option<String>)>,
    /// The backend the REST server's own pool reported.
    database_backend: DatabaseBackend,
    /// `version()` as the REST server's own pool answered it.
    database_version: String,
    /// `session_user` as the REST server's own pool answered it: the identity
    /// the request path actually served as, read from the live connection rather
    /// than inferred from the configured DSN.
    database_identity: String,
    /// The identity this run's fixture provisioned, i.e. the one
    /// [`Self::database_identity`] must equal. Carried rather than matched
    /// against a name pattern, so the assertion cannot drift away from what the
    /// fixture actually created.
    expected_database_identity: String,
    /// What the platform's own `current_org_id()` accessor answered **inside**
    /// a `begin_tenant_tx` transaction on the REST server's pool.
    ///
    /// This is the measurement that makes "the signed organization context is
    /// real" a fact rather than a configuration claim: it is read from the
    /// security schema's accessor, in the transaction the provider established,
    /// so it is `Some(org)` only if the signer actually signed and the catalog
    /// actually verified. `None` when the arm has no security schema to ask.
    signed_context_org_id: Option<String>,
    /// Whether the REST server's `Database` carries an org-context authority, as
    /// the product's own `Database::has_tenant_transaction_context` reports it.
    tenant_transaction_context_attached: bool,
    /// Whether a `sessions` row for this run's session id was found in the
    /// database the server used.
    session_row_persisted: bool,
    /// The `org_id` that row carries, read back through the server's own pool.
    session_row_org_id: Option<String>,
    /// The session id the REST server assigned.
    session_id: String,
    /// Whether the mock LLM process was still serving when the run finished.
    llm_mock_alive_after_run: bool,
    /// How many request records the mock LLM wrote. Reported, not asserted —
    /// see the mock-justification section of the module header.
    llm_request_records: usize,
}

impl RunReport {
    /// Does the ledger contain a write step for `path`?
    ///
    /// Matched against both the tool-use entry and the file-edit entry, because
    /// the two carry the same fact at different points of the pipeline and a
    /// ledger that recorded only one of them would still be a true report of an
    /// executed write.
    fn has_write_step_for(&self, path: &str) -> bool {
        self.executed_steps.iter().any(|step| {
            (step.starts_with("file_edit:") || step.starts_with("tool_use:")) && step.contains(path)
        })
    }

    /// Any write step at all, regardless of path.
    fn has_any_write_step(&self) -> bool {
        self.executed_steps.iter().any(|step| {
            let lowered = step.to_ascii_lowercase();
            lowered.starts_with("file_edit:")
                || (lowered.starts_with("tool_use:") && lowered.contains("write"))
        })
    }
}

// ─── arm 1: the vehicle ──────────────────────────────────────────────────────

/// TPWI M29 C1. A scenario task completes against the local stack — on **real
/// PostgreSQL**, under the production signed org context — with
/// `llm-api-proxy test-server` as the only mock, and its real tool steps leave
/// real artifacts on a real filesystem.
///
/// The serving identity is the migration-capable one and not the restricted
/// request role, which is a measured product constraint rather than a shortcut
/// and is why this arm establishes nothing about forced-RLS read scoping; see
/// the module header's "Why the serving identity is the migration identity".
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn t_a_scenario_task_completes_with_only_the_llm_mocked() -> Result<()> {
    let mut log = FailureLog::new("c1-artifacts-produced");
    let report = run_scenario_task(Arm::ArtifactsProduced, Store::SignedPostgres, &mut log)
        .await
        .context("the vehicle arm must complete; see the log named above")?;
    log.record(format!("report={report:#?}"));

    assert_the_run_happened(&report, &log);

    // The acceptance clause, first half: the scenario's expected artifacts
    // appear. Unconditionally — the pre-existing M4 test over the neighbouring
    // fixture guards the same reading behind `if path.exists()`, which makes it
    // unable to fail, and that is the shape this unit exists to replace.
    for (relative_path, expected_content) in EXPECTED_ARTIFACTS {
        let inspected = report
            .artifacts
            .iter()
            .find(|(path, _)| path.as_str() == *relative_path)
            .map(|(_, content)| content.clone())
            .unwrap_or_else(|| panic!("artifact {relative_path} was not inspected; log: {log}"));
        let content = inspected.unwrap_or_else(|| {
            panic!(
                "the scenario's `writeFile` step for {relative_path} was dispatched to the real \
                 ACP client but the artifact is ABSENT from the session workspace. \
                 executed steps: {:?}; log: {log}",
                report.executed_steps
            )
        });
        assert_eq!(
            content.trim(),
            *expected_content,
            "artifact {relative_path} has the wrong content; log: {log}"
        );
    }

    // The acceptance clause, second half: the run reports which steps executed.
    assert!(
        !report.executed_steps.is_empty(),
        "the run reported no executed steps at all; log: {log}"
    );
    for (relative_path, _) in EXPECTED_ARTIFACTS {
        assert!(
            report.has_write_step_for(relative_path),
            "the executed-step ledger does not name the write of {relative_path}: {:?}; log: {log}",
            report.executed_steps
        );
    }

    Ok(())
}

// ─── arm 2: the negative control ─────────────────────────────────────────────

/// The negative control for
/// [`t_a_scenario_task_completes_with_only_the_llm_mocked`]: the identical
/// stack on an identically provisioned PostgreSQL database, driven by the
/// scenario that withholds the two `writeFile` steps, must report the artifacts
/// ABSENT and name no write step.
///
/// It asserts the same run facts as the vehicle arm — the serving identity, the
/// attached org-context authority, the session row persisted, the mock LLM alive
/// — so an absent artifact here is evidence about the withheld step rather than
/// about a stack that failed to start.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn t_the_same_scenario_task_reports_the_artifacts_absent_when_the_steps_are_withheld()
-> Result<()> {
    let mut log = FailureLog::new("c1-artifacts-withheld");
    let report = run_scenario_task(Arm::ArtifactsWithheld, Store::SignedPostgres, &mut log)
        .await
        .context("the control arm must complete; see the log named above")?;
    log.record(format!("report={report:#?}"));

    assert_the_run_happened(&report, &log);

    for (relative_path, content) in &report.artifacts {
        assert!(
            content.is_none(),
            "the control scenario withholds every `writeFile` step, so {relative_path} must be \
             absent, but it was found with {content:?}. Either a step leaked back into \
             `m29_c1_scenario_task_withholds_artifacts.yaml` — in which case it has stopped being \
             a control — or the artifact predicate is reading something other than this run's \
             workspace; log: {log}"
        );
    }

    assert!(
        !report.has_any_write_step(),
        "the control scenario has no write step, so the executed-step ledger must name none: \
         {:?}; log: {log}",
        report.executed_steps
    );

    Ok(())
}

// ─── arm 3: the tripwire on the fail-closed guard ────────────────────────────

/// The other side of the contract arms 1 and 2 satisfy: a PostgreSQL-backed
/// REST server with **no** org-context provider is refused.
///
/// `Database::begin_tenant_tx` *"always requires an explicit provider and fails
/// closed when it is absent"* on PostgreSQL
/// (`crates/ah-local-db/src/connection.rs`). Arms 1 and 2 satisfy that demand
/// with the production signer; this arm proves the demand is still real, by
/// standing up the same vehicle against a PostgreSQL database and withholding
/// only the authority.
///
/// Three readings, because a `500` on its own is not attributable:
///
/// 1. the run fails at `POST /api/v1/tasks`;
/// 2. the REST server's own pool really is PostgreSQL — asserted from the live
///    connection's `version()`, not only from the configured backend enum, so
///    the arm cannot pass against a server that quietly fell back to SQLite;
/// 3. `Database::begin_tenant_tx` on that same pool refuses **by name**, read
///    from the product API that raises it rather than scraped from a log.
///
/// It also asserts that the server's `Database` reports **no** attached
/// authority, which is the one configuration difference between this arm and
/// arm 1 — so the refusal is attributable to the withheld provider and not to
/// anything else about the database.
///
/// This arm failing is not a signal to delete it: it means the fail-closed guard
/// has been weakened and a PostgreSQL deployment with no org-context authority
/// now serves tenant data unscoped.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn t_a_postgres_backed_server_with_no_org_context_provider_is_refused() -> Result<()> {
    let mut log = FailureLog::new("c1-postgres-no-provider-refused");
    let outcome = run_scenario_task(
        Arm::ArtifactsProduced,
        Store::PostgresWithoutOrgContextProvider,
        &mut log,
    )
    .await;

    let refusal = match outcome {
        Ok(report) => panic!(
            "a PostgreSQL-backed REST server with NO org-context provider completed a scenario \
             task. The fail-closed guard in `Database::begin_tenant_tx` has been weakened: a \
             PostgreSQL deployment can now serve tenant-store operations with no signed \
             organization context, so forced-RLS scoping is no longer the only thing standing \
             between two tenants. Restore the guard rather than this arm. report: {report:#?}; \
             log: {log}"
        ),
        Err(error) => format!("{error:#}"),
    };
    log.record(format!("refusal={refusal}"));

    // Reading 1: the failure is the task creation, not something earlier.
    assert!(
        refusal.contains("500"),
        "the PostgreSQL run did not fail at `POST /api/v1/tasks` with a 500, so it failed before \
         reaching the path this arm measures: {refusal}; log: {log}"
    );
    // Reading 2: the server's pool really was PostgreSQL. Without this the arm
    // would pass against a server that quietly fell back to SQLite and failed
    // for an unrelated reason.
    assert!(
        refusal.contains("backend=Postgres"),
        "the REST server's own pool was not PostgreSQL, so whatever failed is not the guard this \
         arm pins: {refusal}; log: {log}"
    );
    // The one configuration difference from arm 1, asserted rather than assumed.
    assert!(
        refusal.contains("has_tenant_transaction_context=false"),
        "the server under this arm DID carry an org-context authority, so the refusal cannot be \
         attributed to the withheld provider: {refusal}; log: {log}"
    );
    // Reading 3: the cause, by name, from the product API that raises it.
    assert!(
        refusal.contains(ORG_CONTEXT_REFUSAL),
        "the PostgreSQL run failed for some reason OTHER than the org-context refusal this arm \
         pins, so it is measuring something else: {refusal}; log: {log}"
    );
    Ok(())
}

// ─── the disjointness that bounds the preferred route ────────────────────────

/// The hosted plane never runs a tenant session on the server's own filesystem,
/// so a real-hosted boot cannot be C1's vehicle.
///
/// This is the measured form of the module header's §"Why the server is NOT
/// booted as the real-hosted cell". It reads the product's own predicates rather
/// than quoting their source, so if the contract is ever changed — if a hosted
/// configuration becomes locally executable — this test fails and tells the next
/// reader that C1's vehicle could be moved onto the hosted boot.
///
/// No database and no network: these are pure functions of a `ServerConfig`.
#[test]
fn t_the_hosted_plane_never_runs_a_session_locally() {
    use ah_rest_server::config::{DeploymentMode, PlatformConfig, ServerConfig};
    use ah_rest_server::hosted_placement::{
        SessionExecution, local_execution_allowed, session_execution,
    };

    let mut log = FailureLog::new("c1-hosted-plane-is-not-locally-executable");

    // Both shapes a real-hosted deployment can take: with an executor gateway
    // (sessions go to the organization's own executors) and without one
    // (nothing may run a tenant session at all).
    for byo_executor_enabled in [false, true] {
        let config = ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            platform: PlatformConfig {
                enabled: true,
                local_identity_fixtures_enabled: false,
                byo_executor_enabled,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            config.is_real_hosted(),
            "the configuration under test must be the real-hosted one; log: {log}"
        );
        let execution = session_execution(&config);
        log.record(format!(
            "byo_executor_enabled={byo_executor_enabled} session_execution={execution:?} \
             local_execution_allowed={}",
            local_execution_allowed(&config)
        ));
        assert_ne!(
            execution,
            SessionExecution::Local,
            "a real-hosted deployment must never execute a session locally \
             (byo_executor_enabled={byo_executor_enabled}); log: {log}"
        );
        assert!(
            !local_execution_allowed(&config),
            "`local_execution_allowed` must be false for every real-hosted deployment \
             (byo_executor_enabled={byo_executor_enabled}); log: {log}"
        );
    }

    // And the converse, so the assertion above is not vacuous: the shape this
    // unit's vehicle arms actually boot IS locally executable.
    let vehicle = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        platform: PlatformConfig::default(),
        ..Default::default()
    };
    assert!(
        !vehicle.is_real_hosted(),
        "the vehicle configuration must not be the hosted plane; log: {log}"
    );
    assert_eq!(
        session_execution(&vehicle),
        SessionExecution::Local,
        "the vehicle configuration must run its sessions locally, or C1's `real tools on a real \
         filesystem` clause could not be met by it either; log: {log}"
    );
}

/// The facts that make either vehicle arm's artifact reading meaningful: the run
/// used the store it claimed to, it served as the identity this run's fixture
/// provisioned and under a real org-context authority, it actually persisted a
/// session there, and the one permitted mock was serving throughout.
///
/// None of them is a row-level-security claim. This unit's serving identity
/// bypasses RLS — see the module header's "Why the serving identity is the
/// migration identity" — so nothing asserted here depends on a policy binding.
fn assert_the_run_happened(report: &RunReport, log: &FailureLog) {
    assert_eq!(
        report.database_backend,
        DatabaseBackend::Postgres,
        "the REST server's own pool reported {:?}, not the PostgreSQL this arm asked for; \
         log: {log}",
        report.database_backend
    );
    assert!(
        report.database_version.contains("PostgreSQL"),
        "the REST server's own pool answered `version()` with {:?}, which does not look like \
         PostgreSQL — the backend enum alone is read from configuration, this is read from the \
         live connection; log: {log}",
        report.database_version
    );
    // The serving identity, read from the live connection rather than inferred
    // from the configured DSN. What this establishes is narrow, and worth
    // stating exactly rather than letting a reader round it up: the request
    // path authenticated as the identity THIS run's fixture provisioned, so
    // the server did not quietly fall back to some other login. (That the
    // server is on the database this arm PREPARED is established separately,
    // by the `signed_context_org_id` assertion below: it queries this run's
    // per-run-unique `<sec_schema>.current_org_id()`, a schema that exists in
    // no other database in the cluster.)
    //
    // It does NOT establish RLS scoping, and must not be read as doing so. The
    // identity this unit provisions is the migration-capable one, which
    // bypasses RLS; the module header's "Why the serving identity is the
    // migration identity" records why no least-privilege login can serve this
    // deployment shape, and names the filed issue. Forced-RLS scoping is owned
    // and asserted under the restricted roles by
    // `crates/ah-rest-server/tests/hosted_rls_boot.rs`,
    // `crates/ah-rest-server/tests/draft_store_request_role_pg.rs` and
    // `crates/ah-rest-server/tests/hosted_boot_pg.rs`.
    assert_eq!(
        report.database_identity, report.expected_database_identity,
        "the REST server served as {:?} rather than as the identity this run's fixture \
         provisioned, {:?}, so it is not the database this arm prepared; log: {log}",
        report.database_identity, report.expected_database_identity
    );
    // The signed organization context, read from the platform's OWN accessor
    // inside the transaction the provider established. Without this the arm
    // would be asserting only that a provider object was configured.
    assert_eq!(
        report.signed_context_org_id.as_deref(),
        Some(DEFAULT_TENANT_ID),
        "the platform's `current_org_id()` accessor did not report this run's organization inside \
         a `begin_tenant_tx` transaction, so the signed organization context was never actually \
         established on the server's own pool; log: {log}"
    );
    assert!(
        report.tenant_transaction_context_attached,
        "the REST server's `Database` carries no org-context authority, so its tenant \
         transactions were not signed — on PostgreSQL that cannot have served a task at all, so \
         this report is not describing the run it claims to; log: {log}"
    );
    assert!(
        report.session_row_persisted,
        "no `sessions` row for {} was found in the database the server used, so the run did not \
         reach the production session store; log: {log}",
        report.session_id
    );
    // The row carries THIS run's organization, read back inside the signed org
    // transaction the product opens for every tenant-store operation — so the
    // write went through the store layer under test carrying the context this
    // run established, and not some other organization's.
    //
    // It is not an RLS reading. This unit's serving identity bypasses RLS (see
    // the module header's "Why the serving identity is the migration
    // identity"), so what makes this assertion bite is the `org_id` the store
    // actually recorded, not a policy that would have hidden a foreign row.
    assert_eq!(
        report.session_row_org_id.as_deref(),
        Some(DEFAULT_TENANT_ID),
        "the `sessions` row's organization is not the one this run's signed org context names; \
         log: {log}"
    );
    assert!(
        report.llm_mock_alive_after_run,
        "`llm-api-proxy test-server` — the one permitted mock, and the endpoint this run's LLM \
         provider pointed at — was not running when the run finished, so the stack was pointed at \
         a dead URL rather than at a serving mock. It had served {} request record(s); log: {log}",
        report.llm_request_records
    );
}

// ─── the driver ──────────────────────────────────────────────────────────────

/// Stand the stack up, drive one arm's scenario through it, and report what
/// happened. Every arm calls this with no difference other than [`Arm`] and
/// [`Store`], so a divergence between them cannot come from the harness.
async fn run_scenario_task(arm: Arm, store: Store, log: &mut FailureLog) -> Result<RunReport> {
    init_logging();
    log.record(format!("arm={} store={store:?}", arm.label()));

    // The AcpScenarioPlaybackAgent is a prerequisite, not a convenience. A
    // missing binary must fail rather than skip: a skip here is
    // indistinguishable from a pass and would hide the whole unit.
    let mock_agent =
        acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary("mock-agent")
            .context(
                "C1 drives the real AcpScenarioPlaybackAgent (`mock-agent`); build it with \
                 `cargo build -p mock-agent` or run this through `just test-tpwi-m29-c1`",
            )?;
    log.record(format!("mock_agent={}", mock_agent.display()));

    let scenario_path = scenarios_dir().join("e2e").join(arm.scenario_file_name());
    anyhow::ensure!(
        scenario_path.is_file(),
        "scenario fixture {} is missing",
        scenario_path.display()
    );
    log.record(format!("scenario={}", scenario_path.display()));

    let workspace = TempDir::new().context("create the session workspace")?;
    let diagnostics = TempDir::new().context("create the diagnostics directory")?;
    log.record(format!("workspace={}", workspace.path().display()));
    log.record(format!("diagnostics={}", diagnostics.path().display()));

    // ── the real PostgreSQL database, created for this run ───────────────────
    //
    // `just test-tpwi-m29-c1` wraps the run in
    // `scripts/with-ephemeral-postgres.sh`, which exports a superuser
    // `DATABASE_URL`. Refuse rather than skip: C1's subject IS the real
    // database, so a run without one proves nothing and must not be able to
    // report a pass.
    //
    // `_fixture` is bound for its `Drop`: it owns the database and the
    // cluster-global roles the migration creates and releases both when this
    // function returns, including on the error path arm 3 takes. See
    // `HostedFixture`'s own doc for why that teardown is part of the security
    // contract rather than housekeeping.
    let admin_url = admin_postgres_url().context(
        "DATABASE_URL must name a real PostgreSQL cluster. Run this through \
         `just test-tpwi-m29-c1`, which wraps the run in \
         `scripts/with-ephemeral-postgres.sh`; refusing a vacuous pass",
    )?;
    let prepared = PreparedDatabase::create(&admin_url, store, log).await?;
    let database_url = prepared.serving_url.clone();
    log.record(format!("database_url={database_url}"));

    // Nothing may pre-exist: an artifact assertion over a file that was already
    // there would pass without the tool step ever running.
    for (relative_path, _) in EXPECTED_ARTIFACTS {
        let path = workspace.path().join(relative_path);
        anyhow::ensure!(
            !path.exists(),
            "{} exists before the run; the artifact assertion would be vacuous",
            path.display()
        );
    }

    // ── the one permitted mock ───────────────────────────────────────────────
    //
    // `--agent-type` selects the API dialect the mock serves. `OpenCode` is the
    // orchestrator's default and matches `LlmApiStyle::OpenAi` below; it does
    // not name the agent this test runs, which is the AcpScenarioPlaybackAgent.
    let llm_request_log = diagnostics.path().join("llm-requests.jsonl");
    let mut orchestrator = TestOrchestrator::new().with_working_dir(diagnostics.path());
    let llm_mock = orchestrator
        .spawn_proxy_for_agent_with_options(
            &scenario_path,
            0,
            AgentType::OpenCode,
            None,
            Some(&llm_request_log),
        )
        .await
        .context("spawn `llm-api-proxy test-server`, the one permitted mock")?;
    let llm_base_url = llm_mock.base_url();
    log.record(format!(
        "llm_mock pid={} port={} base_url={llm_base_url}",
        llm_mock.pid(),
        llm_mock.port()
    ));
    anyhow::ensure!(
        llm_mock.is_running().await,
        "`llm-api-proxy test-server` was not running immediately after its health check"
    );

    // ── the real REST server, the real agent, the real tools ────────────────
    let provider = LlmProviderConfig {
        api_style: LlmApiStyle::OpenAi,
        base_url: llm_base_url.parse().context("the mock LLM base URL must be a URL")?,
        api_key: "m29-c1-mock-llm-key".to_string(),
        api_key_is_placeholder: false,
        // No model, deliberately — see the `.model("")` call below, which this
        // must not override.
        model: None,
    };

    // `.model("")` — an EMPTY model, not an unset one, and it is load-bearing.
    //
    // `RestTaskHarness::build_agent_choice` falls through an unset model to
    // `model_for_acp_launch_command`, which names `test-model`; the launch then
    // passes `--model test-model`, which makes the model EXPLICIT, and
    // `ah acp client` treats a rejected explicit model as fatal (agent-harbor
    // `2013cea4d`). The AcpScenarioPlaybackAgent implements no
    // `session/set_model` at all, so the session ends `failed` with
    // `ACP session/set_model rejected test-model: Method not found (JSON-RPC
    // code -32601)` before a single scripted step plays. That is the open
    // defect recorded in
    // `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`,
    // whose Expected section gives this exact remedy for a harness caller —
    // "the harnesses should stop naming a model the agent cannot select" — and
    // which `wa5_admission_e2e` already adopted.
    //
    // Measured here on 2026-10-31: with a named model the ledger ends
    // `["status:Pending", "workspace", "status:Running", …, "text:ACP
    // session/set_model rejected test-model: Method not found ",
    // "status:Failed"]` and neither artifact appears. An empty model emits no
    // `--model` argument (`normalize_model_id_for_launch`,
    // `crates/ah-core/src/agent_executor.rs:679`), which leaves the model
    // implicit and the `-32601` tolerated.
    //
    // This does NOT weaken the unit: the model is not part of what C1
    // verifies, and the strict behaviour for an explicitly named model is
    // intended and must stay.
    let mut builder = RestTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(workspace.path().to_path_buf())
        .log_dir(diagnostics.path().to_path_buf())
        .llm_provider(provider)
        .model("")
        .timeout(Duration::from_secs(120));
    builder = match prepared.signer.clone() {
        // Arms 1 and 2: the production org-context authority, which is what
        // satisfies `begin_tenant_tx`'s fail-closed demand.
        Some(signer) => builder.prepared_postgres(database_url.clone(), signer),
        // Arm 3: the same PostgreSQL database, authority withheld.
        None => builder.database_url(database_url.clone()),
    };
    let mut harness = builder.build().await.context("build the REST task harness")?;

    let events = match harness.send_prompt(PROMPT).await {
        Ok(events) => events,
        Err(error) => {
            // Attribute the failure before giving up. The REST API answers a
            // failed `create_task` with a deliberately opaque `500` whose body
            // says only "Internal server error", so an error returned as-is is
            // unattributable — and an arm that asserted on "500" alone would
            // pass for any server fault whatsoever. Read the facts that
            // identify the cause from the server's OWN pool: which backend it
            // really is, whether an org-context authority is attached, and what
            // `begin_tenant_tx` — the call the task path makes and the one that
            // fails closed on PostgreSQL without a provider — answers on it.
            let mut attribution = format!("{error:#}");
            if let Some(app_state) = harness.app_state() {
                let backend = app_state.db.backend();
                let version = sqlx::query_scalar::<_, String>(version_query(backend))
                    .fetch_one(app_state.db.pool())
                    .await
                    .unwrap_or_else(|error| format!("<version query failed: {error}>"));
                attribution.push_str(&format!(
                    "; backend={backend:?}; has_tenant_transaction_context={}; version={version}",
                    app_state.db.has_tenant_transaction_context()
                ));
                // The org id is immaterial: the refusal is decided by the
                // (backend, provider) pair before any organization is looked
                // up (`ah_local_db::connection::Database::begin_tenant_tx`).
                match app_state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await {
                    Ok(_) => attribution.push_str("; begin_tenant_tx=ok"),
                    Err(tx_error) => attribution.push_str(&format!("; begin_tenant_tx={tx_error}")),
                }
            } else {
                attribution.push_str("; app_state=absent");
            }
            log.record(format!("drive_failed {attribution}"));
            anyhow::bail!("drive the scenario through the REST server: {attribution}");
        }
    };
    log.record(format!("events={}", events.len()));

    let executed_steps = ledger(&events);
    for step in &executed_steps {
        log.record(format!("step {step}"));
    }

    // Read the database facts from the REST server's OWN pool — the one the
    // request path used — rather than from a second connection of our own,
    // which could be to a different database than the server ended up on.
    let app_state = harness
        .app_state()
        .context("the harness did not expose the REST server's application state")?;
    let database_backend = app_state.db.backend();
    let database_version: String = sqlx::query_scalar(version_query(database_backend))
        .fetch_one(app_state.db.pool())
        .await
        .context("read the database version from the REST server's own pool")?;
    let database_identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(app_state.db.pool())
        .await
        .context("read the serving identity from the REST server's own pool")?;
    let tenant_transaction_context_attached = app_state.db.has_tenant_transaction_context();
    let session_id = harness
        .session_id()
        .context("the REST server did not report a session id for this run")?
        .to_string();
    // Read the row back INSIDE the signed org transaction the product opens for
    // every tenant-store operation rather than on a bare pooled connection,
    // for two reasons — and the first is the one that holds under THIS unit's
    // serving identity. (1) `current_org_id()` reports a context only inside
    // the transaction whose provider established it, so the signed context can
    // be observed nowhere else at all. (2) This is the path the store layer
    // itself reads through, so what is read is what the product sees.
    //
    // What is NOT a reason here: RLS. The serving identity bypasses it (module
    // header, "Why the serving identity is the migration identity"), so a bare
    // connection in this fixture would in fact see the row. Under a restricted
    // login it would not, which is why those readings live in
    // `crates/ah-rest-server/tests/{hosted_rls_boot,draft_store_request_role_pg,hosted_boot_pg}.rs`.
    let (session_row_org_id, signed_context_org_id) = {
        let mut tx = app_state
            .db
            .begin_tenant_tx(DEFAULT_TENANT_ID)
            .await
            .context("open a signed org transaction on the REST server's own pool")?;
        // Ask the PLATFORM'S OWN accessor what organization this transaction is
        // scoped to. The identifier is the migration's own `PgNames` security
        // schema, which `isolated_names` derived and `HostedFixture` validated,
        // so there is no injection surface.
        let context = match prepared.security_schema.as_deref() {
            Some(security_schema) => sqlx::query_scalar::<_, Option<String>>(&format!(
                "SELECT {security_schema}.current_org_id()"
            ))
            .fetch_one(&mut *tx)
            .await
            .context("read the signed organization context from the platform's own accessor")?,
            None => None,
        };
        // The stores are authored with SQLite's `?` placeholders and rewritten
        // for PostgreSQL by `ah_local_db::dialect`; sqlx's `Any` driver does not
        // translate them, so this query goes through the same helper the product
        // does rather than hard-coding one dialect.
        // `CAST(... AS TEXT)` rather than a bare `org_id`, and it is required
        // rather than tidy: the column is `uuid` on the PostgreSQL catalog and
        // sqlx's `Any` driver refuses to decode it — measured 2026-10-31,
        // `error in Any driver mapping: Any driver does not support the Postgres
        // type PgTypeInfo(Uuid)`. `CAST` is spelled the same in both dialects,
        // so one query serves SQLite and PostgreSQL.
        let sql = portable(
            "SELECT CAST(org_id AS TEXT) FROM sessions WHERE id = ?",
            database_backend,
        );
        let found: Option<String> = sqlx::query_scalar(&sql)
            .bind(session_id.clone())
            .fetch_optional(&mut *tx)
            .await
            .context("read the run's `sessions` row in the database the server used")?;
        tx.commit().await.context("commit the read transaction")?;
        (found, context)
    };
    log.record(format!(
        "session_id={session_id} org_id={session_row_org_id:?} \
         signed_context_org_id={signed_context_org_id:?} backend={database_backend:?} \
         identity={database_identity} provider_attached={tenant_transaction_context_attached} \
         version={database_version}"
    ));

    let artifacts = EXPECTED_ARTIFACTS
        .iter()
        .map(|(relative_path, _)| {
            let path = workspace.path().join(relative_path);
            let content = match std::fs::read_to_string(&path) {
                Ok(content) => Some(content),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    panic!("reading the artifact at {} failed: {error}", path.display())
                }
            };
            ((*relative_path).to_string(), content)
        })
        .collect::<Vec<_>>();
    for (relative_path, content) in &artifacts {
        log.record(format!(
            "artifact {relative_path} present={} len={}",
            content.is_some(),
            content.as_ref().map(String::len).unwrap_or(0)
        ));
    }
    // The whole workspace tree, so an absent artifact is debuggable from the
    // log alone: it distinguishes "the write never happened" from "the write
    // landed somewhere else", which is the difference between a broken tool
    // path and a wrong expectation about where the session's workspace is.
    log.record(format!(
        "workspace_tree={:?}",
        walk(workspace.path(), workspace.path())
    ));
    if let Some(mount_path) = harness.mount_path() {
        log.record(format!("mount_path={}", mount_path.display()));
    }

    let llm_mock_alive_after_run = llm_mock.is_running().await;
    let llm_request_records = count_lines(&llm_request_log);
    log.record(format!(
        "llm_mock_alive_after_run={llm_mock_alive_after_run} \
         llm_request_records={llm_request_records}"
    ));

    harness.cleanup().await.context("tear the REST stack down")?;
    orchestrator.cleanup().await.context("tear the mock LLM down")?;

    Ok(RunReport {
        executed_steps,
        artifacts,
        database_backend,
        database_version,
        database_identity,
        expected_database_identity: prepared.serving_identity.clone(),
        tenant_transaction_context_attached,
        signed_context_org_id,
        session_row_persisted: session_row_org_id.is_some(),
        session_row_org_id,
        session_id,
        llm_mock_alive_after_run,
        llm_request_records,
    })
}

/// The server's own version string, in each backend's spelling. PostgreSQL's
/// `version()` names the product; SQLite's `sqlite_version()` is the bare
/// library version, so the two spellings differ. Both are kept because the
/// attribution path runs before the backend has been asserted.
fn version_query(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Postgres => "SELECT version()",
        _ => "SELECT sqlite_version()",
    }
}

/// `sql` in the dialect `backend` speaks, through the product's own rewriter.
fn portable(sql: &str, backend: DatabaseBackend) -> String {
    match backend {
        DatabaseBackend::Postgres => ah_local_db::dialect::to_pg_placeholders(sql),
        _ => sql.to_string(),
    }
}

/// Turn the events the run streamed back into the ordered executed-step ledger
/// C1's acceptance clause asks for.
fn ledger(events: &[TestEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            TestEvent::ToolUse { name, args, .. } => {
                // The arguments carry the destination path, which is what makes
                // the ledger entry identify the step rather than merely its
                // kind.
                format!("tool_use:{name}:{args}")
            }
            TestEvent::ToolResult { name, .. } => format!("tool_result:{name}"),
            TestEvent::FileEdit { path, .. } => format!("file_edit:{path}"),
            TestEvent::FileRead { path, .. } => format!("file_read:{path}"),
            TestEvent::Status { state, .. } => format!("status:{state:?}"),
            TestEvent::Text { content, .. } => {
                format!("text:{}", content.chars().take(60).collect::<String>())
            }
            other => other.event_type().to_string(),
        })
        .collect()
}

/// Route the stack's own `tracing` output to the test writer, so nextest shows
/// it when an arm fails.
///
/// This is load-bearing rather than cosmetic: the REST API answers a failed
/// `create_task` with a deliberately opaque `500 Internal Server Error`
/// (`ProblemDetails { detail: "Internal server error" }`) and puts the cause in
/// an `error!` record. Without a subscriber installed that record is dropped
/// and the failure is unattributable.
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new(
                    "warn,ah_rest_server=debug,ah_local_db=debug,ah_core=debug",
                )
            }),
        )
        .with_test_writer()
        .try_init();
}

/// Every file under `root`, as a path relative to `base`. Best effort: a
/// directory this process cannot read contributes nothing rather than failing
/// the run, because this is diagnostic output, not an assertion.
fn walk(root: &Path, base: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path, base));
        } else {
            found.push(path.strip_prefix(base).unwrap_or(&path).display().to_string());
        }
    }
    found.sort();
    found
}

/// Count the lines of a file that may not exist (the mock LLM writes its
/// request log lazily, so an absent file means zero records rather than an
/// error).
fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|contents| contents.lines().filter(|line| !line.trim().is_empty()).count())
        .unwrap_or(0)
}

/// `tests/scenarios/`, from this crate's manifest directory.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("<root>/tests/e2e-tests")
        .parent()
        .expect("<root>/tests")
        .parent()
        .expect("<root>")
        .join("tests")
        .join("scenarios")
}

// ─── the per-test PostgreSQL database ────────────────────────────────────────

/// One run's PostgreSQL database, prepared for the [`Store`] the arm asked for,
/// together with everything needed to serve from it.
///
/// The `HostedFixture` guard it holds owns the database AND the cluster-global
/// roles the platform migration creates, and releases both in `Drop` — the only
/// teardown that still runs when an arm panics or nextest kills it. That matters
/// beyond tidiness: the shared `ah_crypto_executor` role admits exactly one
/// member, so a leaked fixture makes every later hosted test in the same cluster
/// fail with the same misleading migration error.
struct PreparedDatabase {
    /// The DSN the REST server is configured with.
    serving_url: String,
    /// The database identity `serving_url` authenticates as, which the run then
    /// reads back from the server's own live connection and compares.
    serving_identity: String,
    /// The production org-context authority, or `None` for the arm whose
    /// subject is its absence.
    signer: Option<OrgContextSigner>,
    /// The security schema the platform migration installed, when this store
    /// has one. The run reads `<schema>.current_org_id()` from it inside a
    /// signed transaction, which is how "the context was established" becomes a
    /// measurement instead of a configuration claim.
    security_schema: Option<String>,
    /// Arms 1 and 2 only: the platform migration's seven cluster-global roles
    /// AND the private database, released by `HostedFixture`'s `Drop` — the
    /// only teardown that still runs when an arm panics or nextest kills it.
    /// Bound for that `Drop` and never read, which is why it is `_`-prefixed.
    _platform_fixture: Option<HostedFixture>,
    /// Arm 3 only: a private database and nothing else. It carries no platform
    /// security layer, because its subject is the fail-closed guard rather than
    /// tenant isolation, and `Database::open` — the production path a
    /// PostgreSQL `database_path` without an authority takes — recreates and
    /// migrates the database itself. Also bound only for its `Drop`.
    _plain_database: Option<PlainDatabase>,
}

/// A PostgreSQL database created for one test and dropped when this is.
///
/// `Drop` rather than a trailing call for the same reason `HostedFixture` uses
/// it: a trailing call is skipped by every abort, and arm 3's expected outcome
/// is an error return, which a trailing call would skip.
struct PlainDatabase {
    admin_url: String,
    name: String,
}

impl Drop for PlainDatabase {
    fn drop(&mut self) {
        let admin_url = self.admin_url.clone();
        let name = self.name.clone();
        // A nested runtime cannot be driven from inside the test's own runtime,
        // so the drop runs on its own thread with its own runtime. Failures are
        // reported, never panicked: a panic here during an unwind aborts the
        // process and would replace the real failure with a teardown one.
        let joined = std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    note(format!("could not build a runtime to drop {name}: {error}"));
                    return;
                }
            };
            runtime.block_on(async {
                let admin = match admin_pool(&admin_url).await {
                    Ok(admin) => admin,
                    Err(error) => {
                        note(format!("could not connect to drop {name}: {error}"));
                        return;
                    }
                };
                // FORCE terminates connections the server's pool may still hold.
                let statement = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                if let Err(error) = sqlx::raw_sql(&statement).execute(&admin).await {
                    note(format!("DROP DATABASE {name} failed: {error}"));
                }
                admin.close().await;
            });
        })
        .join();
        if joined.is_err() {
            note(format!("the teardown thread for {} panicked", self.name));
        }
    }
}

/// Write one teardown diagnostic to stderr.
///
/// `eprintln!` is a disallowed method in this workspace
/// (`specs/Logging-Guidelines.md`, enforced by `clippy::disallowed_methods`),
/// and a teardown note has nowhere else to go: it happens in `Drop`, after the
/// test's own log handle may already have been dropped, and it must never
/// panic. Writing through a locked `stderr` handle and discarding the result is
/// the same shape `FailureLog::drop` below uses.
fn note(message: String) {
    use std::io::Write as _;

    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

impl PreparedDatabase {
    async fn create(admin_url: &str, store: Store, log: &mut FailureLog) -> Result<Self> {
        ensure_drivers();
        let suffix = uniq();
        let database_name = format!("m29c1_{suffix}");
        let url = url_with_database(admin_url, &database_name);
        let names = isolated_names(&suffix);
        log.record(format!(
            "database={database_name} store={store:?} catalog_request_role={} sec_schema={}",
            names.request, names.sec_schema
        ));

        let cluster_admin = admin_pool(admin_url).await?;
        // `CREATE DATABASE` cannot run inside a transaction; `execute` on a
        // pooled connection runs it in autocommit. The name is built from a
        // timestamp and an atomic counter, so there is no injection surface —
        // and `HostedFixture::with_database` re-validates it as a bare
        // identifier before it will accept responsibility for dropping it.
        sqlx::raw_sql(&format!("CREATE DATABASE {database_name}"))
            .execute(&cluster_admin)
            .await
            .with_context(|| format!("CREATE DATABASE {database_name}"))?;
        cluster_admin.close().await;

        if store == Store::PostgresWithoutOrgContextProvider {
            // Arm 3 installs NO platform security layer. Its subject is the
            // fail-closed org-context guard, which `begin_tenant_tx` decides
            // from the (backend, provider) pair alone, before any organization
            // is looked up — so a forced-RLS catalog would add nothing it
            // asserts, and the production path a PostgreSQL `database_path`
            // without an authority takes (`Database::open` →
            // `recreate_and_migrate_postgres`) migrates this database itself.
            // It therefore serves as the cluster's migration-capable identity,
            // the only one that path can run as.
            let probe = admin_pool(&url).await?;
            let identity: String = sqlx::query_scalar("SELECT session_user::text")
                .fetch_one(&probe)
                .await
                .context("read the admin identity of the plain arm-3 database")?;
            probe.close().await;
            log.record(format!("plain database identity={identity}"));
            return Ok(Self {
                serving_url: url,
                serving_identity: identity,
                signer: None,
                security_schema: None,
                _platform_fixture: None,
                _plain_database: Some(PlainDatabase {
                    admin_url: admin_url.to_string(),
                    name: database_name,
                }),
            });
        }

        // Guard the cluster-global footprint from here on: the migration below
        // creates it, and an abort after this point must still release it.
        let fixture =
            HostedFixture::with_database(&test_log_dir(), admin_url, &database_name, &names);

        // The designated migrator installs the product catalog AND the real
        // platform security layer (forced RLS, the four deployment roles, the
        // signed org-context accessor). This is the production migrator, not a
        // stub: `hosted_migrator_for_tests` returns
        // `ah_platform_api::hosted_boot::PlatformHostedMigrator` itself, because
        // a stubbed migrator would let this fixture assert tenant isolation
        // against a catalog that was never migrated.
        run_migration(MigrationConfig {
            migration_database_url: url.clone(),
            org_context_key: test_support::org_context_key_for_tests(),
            hosted_migrator: test_support::hosted_migrator_for_tests(),
            phase: MigrationPhase::FullCurrent,
            platform_names: Some(names.clone()),
        })
        .await
        .context("install the product catalog and the platform security layer")?;

        let owner = admin_pool(&url).await?;
        // The organization every store operation in this run is scoped to.
        // `sessions.org_id` has a foreign key to `orgs(id)` in the PostgreSQL
        // catalog (`crates/ah-local-db/migrations/postgres/..._genesis.up.sql`),
        // so the row has to exist before the session can be written. The id is
        // `ah_local_db`'s own default tenant, which is what a `SingleUser`
        // deployment resolves every request to — this is the product's default
        // organization, not one invented here.
        ensure_default_org(&owner, &database_name).await?;

        // THE SERVING IDENTITY IS THE CLUSTER'S MIGRATION-CAPABLE IDENTITY, and
        // that is a measured constraint rather than a shortcut. See the module
        // header's §"Why the serving identity is the migration identity": no
        // single non-superuser login can serve a deployment that runs the
        // session itself, because the platform's grant/policy split gives the
        // request role the schema-wide DML and the worker role the
        // `ah_worker_cross_org` policies, and a co-resident deployment performs
        // both halves on one pool. Measured 2026-10-31 by running this arm as
        // the restricted request role: the session insert was refused with
        // `new row violates row-level security policy for table "sessions"`,
        // and flipping the request-side stores to the signed-transaction
        // variant then refused the boot itself with `session delivery recovery
        // requires an explicit background-worker store`.
        let serving_identity: String = sqlx::query_scalar("SELECT session_user::text")
            .fetch_one(&owner)
            .await
            .context("read the migration identity of the prepared database")?;
        owner.close().await;

        Ok(Self {
            serving_url: url,
            serving_identity,
            // The PRODUCTION org-context authority, bound to this database's
            // security schema. Threading it is what satisfies
            // `begin_tenant_tx`'s demand for an explicit provider.
            signer: Some(test_support::org_context_signer_for_names(&names)),
            security_schema: Some(names.sec_schema.clone()),
            _platform_fixture: Some(fixture),
            _plain_database: None,
        })
    }
}

/// Per-run-unique platform names in the `public` data schema.
///
/// The data schema is `public` rather than an isolated one — matching
/// `crates/ah-rest-server/tests/{draft_store_request_role_pg,hosted_boot_pg}.rs`
/// — because the product's own stores are authored against unqualified table
/// names. Isolation comes from the dedicated DATABASE instead; the security
/// schema and the four roles are still per-run, so two concurrent fixtures never
/// share them.
///
/// The roles must come from `PgNames::with_suffix` and not be spelled by hand.
/// `HostedFixture`'s teardown re-derives the fixture's footprint from
/// `names.owner` and REFUSES a set it cannot prove is one of its own
/// (`test_support::release_isolated_pg_roles` → `isolated_pg_names_suffix`:
/// *"refusing to clean PostgreSQL names outside PgNames::with_suffix"*). A
/// hand-spelled set therefore leaks seven cluster-global roles, one of which is
/// the singleton `ah_crypto_executor` membership that makes every later hosted
/// test in the cluster fail. Measured here: with `m29c1_owner_*` names the
/// release failed for exactly that reason.
fn isolated_names(suffix: &str) -> PgNames {
    let mut names = PgNames::with_suffix(suffix);
    names.schema = "public".to_string();
    names
}

/// Establish that the default organization exists, seeding it if the migration
/// did not.
///
/// Measured 2026-10-31: `run_migration` with `platform_names` already creates
/// the `00000000-0000-0000-0000-000000000000` row, so an unconditional insert
/// fails with `duplicate key value violates unique constraint "orgs_pkey"` — the
/// first measurement this fixture produced. The insert is therefore
/// `ON CONFLICT DO NOTHING` and the **precondition is then asserted**, rather
/// than being assumed from either direction: `sessions.org_id` has a foreign key
/// to `orgs(id)` in the PostgreSQL catalog
/// (`crates/ah-local-db/migrations/postgres/..._genesis.up.sql`), so if the row
/// ever stops existing the session write would fail with an unattributable
/// constraint error far from here.
async fn ensure_default_org(owner: &AnyPool, database_name: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(DEFAULT_TENANT_ID)
    .bind(format!("TPWI M29 C1 {database_name}"))
    .bind(database_name.replace('_', "-"))
    .execute(owner)
    .await
    .context("ensure the default organization through the migration identity")?;
    let present: i64 = sqlx::query_scalar("SELECT count(*) FROM orgs WHERE id = $1::uuid")
        .bind(DEFAULT_TENANT_ID)
        .fetch_one(owner)
        .await
        .context("read back the default organization")?;
    anyhow::ensure!(
        present == 1,
        "the default organization {DEFAULT_TENANT_ID} must exist before a session can reference \
         it, but `orgs` holds {present} such rows"
    );
    Ok(())
}

fn ensure_drivers() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(install_default_drivers);
}

/// The admin PostgreSQL URL, or an error naming what is wrong with it.
fn admin_postgres_url() -> Result<String> {
    let url = std::env::var("DATABASE_URL").context("DATABASE_URL is not set")?;
    anyhow::ensure!(
        url.starts_with("postgres:") || url.starts_with("postgresql:"),
        "DATABASE_URL is {url}, which is not a PostgreSQL URL"
    );
    Ok(url)
}

async fn admin_pool(url: &str) -> Result<AnyPool> {
    ensure_drivers();
    AnyPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await
        .with_context(|| format!("connect to the admin database at {url}"))
}

/// Rewrite the database name (the URL's path segment) so the result points at
/// `name` on the same host and credentials as `admin_url`.
fn url_with_database(admin_url: &str, name: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("the URL has a scheme");
    // rest = [userinfo@]host[:port]/dbname[?params]
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (rest, None),
    };
    let authority = authority_and_path
        .rsplit_once('/')
        .map(|(authority, _)| authority)
        .unwrap_or(authority_and_path);
    match query {
        Some(query) => format!("{scheme}://{authority}/{name}?{query}"),
        None => format!("{scheme}://{authority}/{name}"),
    }
}

/// Process-and-test-unique suffix, matching the convention of the other
/// PostgreSQL suites in this workspace. Lower-case alphanumerics and
/// underscores only, so it is safe to interpolate into an identifier.
fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

// ─── the unique per-test log ─────────────────────────────────────────────────

/// This target's log directory, shared with the `HostedFixture` release log so
/// one unit keeps one log location.
fn test_log_dir() -> PathBuf {
    PathBuf::from("target/test-logs/acp-client-runs-scenario/tpwi-m29-c1")
}

/// A unique log file per test, whose path and size are printed to stderr **only
/// when the test is failing** (`AGENTS.md` § Test writing guidelines: full
/// fidelity in files, minimal output on success, so a green run does not flood
/// an agent's context).
///
/// It is `Display`, so every assertion message in this file can name the log
/// without the call sites repeating `log.path().display()`.
struct FailureLog {
    path: PathBuf,
    file: std::fs::File,
}

impl FailureLog {
    fn new(name: &str) -> Self {
        use std::io::Write as _;

        let directory = test_log_dir();
        std::fs::create_dir_all(&directory).expect("create the C1 test log directory");
        let path = directory.join(format!("{name}-{}-{}.log", std::process::id(), uniq()));
        let mut file = std::fs::File::create(&path).expect("create the unique C1 test log");
        writeln!(file, "test={name}").expect("initialize the C1 test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        use std::io::Write as _;

        writeln!(self.file, "{message}").expect("append to the C1 test log");
    }
}

impl std::fmt::Display for FailureLog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.path.display())
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        use std::io::Write as _;

        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}
