// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI M29 unit **C2** — a session through the real relay.
//!
//! `platform/specs/Third-Party-Web-Integration.part7-M29.milestones.org` §Phase C:
//! *"The same, extended to a real relay attach and frames — the two planes that
//! are already `Covered`, so this verifies the vehicle against known-good planes
//! before it is pointed at new ones."*
//!
//! "The same" is C1's vehicle
//! (`tests/scenario_task_only_llm_mocked_m29.rs`): scenario-driven, real tools
//! on a real filesystem, real PostgreSQL carrying the platform's security
//! layer, against the locally stood-up REST server. What C2 adds is a real
//! relay attach and a real frame, and **one change to the vehicle itself** that
//! the plan's Phase C preamble requires of this row specifically.
//!
//! # WHICH LLM BOUNDARY THIS ROW USES, AND WHY IT IS NOT C1'S
//!
//! The preamble names two boundaries and assigns this row to one of them:
//!
//! - the **API boundary** is `llm-api-proxy test-server`; it stands in for the
//!   upstream LLM *endpoint*, and the agent still issues **real HTTP requests**
//!   that the proxy answers from the scenario file;
//! - the **agent boundary** is `AcpScenarioPlaybackAgent` (`mock-agent`); it
//!   stands in for the agent *process*, replaying scripted tool calls. **An
//!   agent that replays a script issues no LLM request at all.**
//!
//! C2 is one of only two rows the preamble says *"need the API boundary on its
//! real path and so cannot be driven by the playback agent alone"*, and it
//! gives the reason: *"the frames the relay carries have to originate from a
//! real request/response exchange."*
//!
//! **So this row uses the API boundary.** Its agent is the real
//! `opencode-local acp` process, configured to reach `llm-api-proxy
//! test-server` as its provider, and the figure that discriminates this row
//! from C1 is `llm_request_records`: C1 measured and asserts **0** in every arm
//! because the playback agent displaces the LLM, and
//! [`t_a_scenario_session_attaches_to_the_real_relay`] asserts it is
//! **non-zero** here. [`t_the_playback_agent_displaces_the_llm_and_so_carries_no_exchange`]
//! holds the other side of that reading on the identical stack and the
//! identical scenario file, so the non-zero figure is a discriminated
//! measurement rather than a number with nothing to be compared against.
//!
//! # WHICH RELAY, AND WHY (measured)
//!
//! "The real relay" is the relay the two planes name. `Plane::exercise`
//! (`platform/crates/ah-platform-api/src/third_party/real_plane/mod.rs:240-247`)
//! declares their production entry points, and this file drives exactly those:
//!
//! | Plane | Declared entry point | Driven here by |
//! | --- | --- | --- |
//! | `relay_attach` | `third_party::revocation::session::RelaySessionSupervisor::attach` | [`RelayCell::attach`] |
//! | `relay_frames` | `third_party::relay::wire::{render_relay_auth_frame, parse_relay_auth_frame}` over a real loopback socket, then `RelaySessionSupervisor::accept_frame` | [`RelayCell::carry_frame`] |
//!
//! The parent repository also has a crate called `ah-command-relay`, and it is
//! **not** this row's subject. Two measured reasons, stated because the name
//! invites the confusion: neither plane's `entry_point` names it (both name
//! `third_party::` paths inside the platform crate), and its production
//! installer is the TUI recorder — `ah_agents::RelayTakeover::bind` is reached
//! only from `crates/ah-tui/src/record.rs`, never from the REST server's task
//! executor, whose own comment at `crates/ah-rest-server/src/executor.rs:6688`
//! records that it starts its `CommandTraceBridge` with **no** anti-halting
//! monitor. It is the `auto_background` command-takeover transport
//! (`specs/Agent-Anti-Halting.md`), a different mechanism that happens to share
//! the words "attach" and "frame".
//!
//! # Mock justification (the repository's mock-justification rule)
//!
//! **One** stand-in, and it is the one the milestone permits:
//! `llm-api-proxy test-server` (`LlmMockServer`, `run_test_server` at
//! `crates/llm-api-proxy/src/main.rs:4872`), which *"returns scripted LLM
//! responses from scenario files instead of forwarding to a real LLM API"*
//! (`specs/Scenario-Format.md:28`). It is justified by the milestone's own two
//! reasons — a real upstream LLM makes the run non-deterministic and chargeable
//! — and, unlike in C1, it is on its **real path** here: the agent speaks HTTP
//! to it and the proxy answers, which is what makes this row's relay frames
//! originate from an exchange instead of from a script.
//!
//! Nothing else is substituted, per the preamble's *"not the database, not the
//! session store, not the relay, not the grantee resolver, not the task
//! controller"*. In particular the relay is the production
//! `RelaySessionSupervisor` over a real `GrantEpochLedger` through
//! `real_plane::harness::LedgerEpochAuthority` — the same in-process authority
//! the platform's own harness uses, and the only `GrantEpochAuthority`
//! implementation outside `cfg(test)` — not `revocation::test_support`'s
//! `ScriptedAuthority` or `LiveReplica`, which are doubles below the M12 seam
//! and would be a stand-in for the relay.
//!
//! # No feature flag, and no plane promotion
//!
//! The preamble says C1 and C2 *"are runnable **before** Phase D, because they
//! are not third-party sessions and so do not need the flag"*. This file reads
//! and resolves no `ThirdPartyFeatureFlags`, constructs no
//! `ThirdPartyFeatureFlagRequest`, and touches nothing under
//! `third_party/flags.rs`. It promotes no plane: `Plane::exercise` and
//! `assert_coverage_split_is_pinned` are unchanged, and the two planes it
//! drives were already `Covered`. Promotion is unit D3's.
//!
//! **Nothing here is a row-level-security claim**, for the same reason C1's
//! header gives: the serving identity is the migration-capable one, which
//! bypasses RLS. See C1's §"Why the serving identity is the migration
//! identity" and the issue it names; the restricted-role readings live in
//! `crates/ah-rest-server/tests/{hosted_rls_boot,draft_store_request_role_pg,hosted_boot_pg}.rs`.
//!
//! # The four arms, and why each is needed
//!
//! 1. [`t_a_scenario_session_attaches_to_the_real_relay`] — the vehicle. A real
//!    `opencode-local acp` session on real PostgreSQL, with a real HTTP
//!    exchange against the mock LLM endpoint, whose **own** facts are then
//!    carried through a real relay attach and a real frame.
//! 2. [`t_the_playback_agent_displaces_the_llm_and_so_carries_no_exchange`] —
//!    the control for arm 1's discriminating figure. The identical stack and
//!    the identical scenario file, driven by the `AcpScenarioPlaybackAgent`,
//!    must report `llm_request_records == 0`, so it has no exchange to put in a
//!    frame. Without this arm the non-zero figure in arm 1 is unanchored: a
//!    counter that is always non-zero would read the same.
//! 3. [`t_the_real_relay_refuses_an_attach_whose_key_does_not_match_the_token`]
//!    — the control for arm 1's **attach**. An attach that succeeded for any
//!    presented key would make arm 1's `relay_attach` reading a formality.
//! 4. [`t_the_real_relay_refuses_a_frame_whose_body_changed_after_signing`] —
//!    the control for arm 1's **frame**. A relay that admitted any body would
//!    make arm 1's `relay_frames` reading a formality. The single variable is
//!    one byte of the body, flipped after the envelope was signed, so the
//!    refusal is attributable to the body binding and to nothing else.
//!
//! Arms 3 and 4 open no database and no network beyond one loopback socket:
//! they are the relay alone. All four are in this one target, so
//! `just test-tpwi-m29-c2` runs them in one command and a green cannot be
//! reported without the controls.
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

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::config_gen;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::rest_task_harness::RestTaskHarnessBuilder;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use ah_domain_types::{AcpLaunchCommand, AgentSoftware};
use ah_local_db::{DEFAULT_TENANT_ID, DatabaseBackend};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use ah_platform_api::test_support::{self, HostedFixture};
use ah_platform_api::third_party::contract::frames::{
    CanonicalEnvelope, FrameType, PopProof, PublicJwk, body_sha256,
};
use ah_platform_api::third_party::grant::artifacts::{
    GrantEpoch, RelayTokenFacts, RelayTokenLedger,
};
use ah_platform_api::third_party::grant::lease::{
    ForegroundLease, ForegroundLeaseRequest, ReconnectPolicy,
};
use ah_platform_api::third_party::grant::pop::IncomingFrame;
use ah_platform_api::third_party::real_plane::harness::LedgerEpochAuthority;
use ah_platform_api::third_party::relay::wire::{
    RelayAuthWireFrame, parse_relay_auth_frame, render_relay_auth_frame,
};
use ah_platform_api::third_party::revocation::ledger::GrantEpochLedger;
use ah_platform_api::third_party::revocation::reconnect::ReconnectLedger;
use ah_platform_api::third_party::revocation::session::{
    AttachRequest, RelaySessionSupervisor, SessionRefusal,
};
use ah_rest_api_contract::{LlmApiStyle, LlmProviderConfig};
use anyhow::{Context, Result};
use p256::ecdsa::SigningKey;
use p256::ecdsa::signature::Signer as _;
use rand::rngs::OsRng;
use serial_test::serial;
use sha2::{Digest as _, Sha256};
use sqlx::AnyPool;
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use tempfile::TempDir;

// ─── the dimension one run of the vehicle varies over ────────────────────────

/// Which LLM boundary the arm's session is driven at. This is the **only**
/// difference between the two vehicle arms: same scenario file, same prompt,
/// same database preparation, same relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Boundary {
    /// The **API** boundary: the real `opencode-local acp` agent issues real
    /// HTTP requests and `llm-api-proxy test-server` answers them from the
    /// scenario file. This is the boundary C2's own text requires.
    RealAgentAgainstTheMockEndpoint,
    /// The **agent** boundary: `AcpScenarioPlaybackAgent` (`mock-agent`)
    /// replays the scenario's scripted tool calls, so no LLM request is issued
    /// at all. Arm 2's subject, and C1's boundary.
    PlaybackAgent,
}

impl Boundary {
    fn label(self) -> &'static str {
        match self {
            Self::RealAgentAgainstTheMockEndpoint => "api-boundary-real-agent",
            Self::PlaybackAgent => "agent-boundary-playback",
        }
    }
}

/// The scenario both vehicle arms drive. It carries **both** an `agentToolUse`
/// step (which the playback agent replays) and an `llmResponse` (which the mock
/// endpoint serves to a real agent), so one file serves both boundaries and the
/// arms differ in nothing else.
const SCENARIO_FILE: &str = "tool_write_file.yaml";

/// The artifact the scenario's real `writeFile` step leaves behind, as
/// (relative path, exact content), read from the scenario file's own
/// `agentToolUse` args.
const EXPECTED_ARTIFACT: (&str, &str) = ("output.txt", "Hello, World!");

/// The relay endpoint identity. The same value the platform's own harness uses
/// (`real_plane/harness.rs:1370`), because `aud` and `htu` are compared against
/// the socket URL the relay token was minted for and a different spelling would
/// be refused for the wrong reason.
fn ws_url(client_id: &str) -> String {
    format!("wss://embed.agent-harbor.com/tp/{client_id}/relay")
}

/// The embedding page's origin, as the platform's harness spells it
/// (`real_plane/harness.rs:97`).
const TOP_ORIGIN: &str = "https://app.example.com";

/// The fixed instant the relay arms run at (`real_plane/harness.rs:102`).
/// Fixed rather than `now` so the freshness arm of the epoch confirmation is
/// decided by [`OBSERVATION_LAG_MS`] and not by how long the session took.
const T0_MS: i64 = 1_760_000_000_000;

/// How stale the epoch view handed to the relay is. Non-zero so
/// `EpochUnconfirmable::Stale` is live rather than vacuously satisfied, and
/// inside the propagation budget so a well-formed frame is admitted
/// (`real_plane/harness.rs:125-135`).
const OBSERVATION_LAG_MS: i64 = 200;

// ─── what one run reports ────────────────────────────────────────────────────

/// The observable result of one vehicle run: the facts about the stack, the
/// facts about the LLM exchange, and the artifact the real tool step left.
#[derive(Debug)]
struct RunReport {
    /// One entry per event, in order, as `"<kind>:<detail>"`.
    executed_steps: Vec<String>,
    /// The artifact's content, or `None` when it is absent.
    artifact: Option<String>,
    /// The backend the REST server's own pool reported.
    database_backend: DatabaseBackend,
    /// `version()` as the REST server's own pool answered it.
    database_version: String,
    /// What the platform's own `current_org_id()` accessor answered **inside** a
    /// `begin_tenant_tx` transaction on the REST server's pool.
    signed_context_org_id: Option<String>,
    /// Whether a `sessions` row for this run's session id was found.
    session_row_persisted: bool,
    /// The session id the REST server assigned.
    session_id: String,
    /// Whether the mock LLM process was still serving when the run finished.
    llm_mock_alive_after_run: bool,
    /// **The discriminating figure of this unit.** How many request RECORDS the
    /// mock LLM endpoint actually wrote, i.e. how many real HTTP requests
    /// crossed the API boundary. Non-zero only when the session was driven by a
    /// real agent; C1 measured 0 in every arm because the playback agent
    /// displaces the LLM at the agent boundary.
    ///
    /// Counted by [`count_records`], not by counting lines, and the difference
    /// is load-bearing here in a way it is not in C1. `RequestRecordTee`
    /// serialises each record with `serde_json::to_string_pretty` unless
    /// `--minimize-logs` is passed, and the orchestrator does not pass it
    /// (`src/orchestrator.rs:416` passes only `--request-log`), so ONE record
    /// spans many lines: measured 2026-11-01, one `opencode-local acp` session
    /// wrote **9 records over 2825 lines**, and `grep -c '^{'` and
    /// `grep -c '^}'` over the preserved log both answered 9. A line count is a
    /// safe reading of C1's zero — no lines means no records either way — but
    /// it is not a count of requests, and this row asserts a non-zero one.
    llm_request_records: usize,
    /// Non-blank lines in the same log, kept beside the record count so the two
    /// can be compared in the log of a failing run rather than one being taken
    /// on trust.
    llm_request_log_lines: usize,
    /// Where the endpoint's request log was preserved, so the two counts above
    /// are auditable after the run. The log itself lives in a `TempDir` that is
    /// removed when the run ends.
    llm_request_log_copy: Option<PathBuf>,
    /// SHA-256 of the mock endpoint's request log, hex. The fingerprint of
    /// **this run's exchange**: it exists only because requests crossed the
    /// boundary, and it is what arm 1 carries through the relay. `None` when no
    /// record was written.
    exchange_digest: Option<String>,
}

// ─── arm 1: the vehicle, at the API boundary ─────────────────────────────────

/// TPWI M29 C2. A scenario session runs against the local stack — real
/// PostgreSQL under the production signed org context, real tools on a real
/// filesystem — driven by the **real** `opencode-local acp` agent against
/// `llm-api-proxy test-server`, and the facts of that real exchange are then
/// carried through a real relay attach and a real relay frame.
///
/// Three readings, in the order that makes each one meaningful:
///
/// 1. the session ran on the vehicle: the database is PostgreSQL, the signed
///    organization context was established by the platform's own accessor, the
///    session row reached the store, and the scenario's real `writeFile` step
///    left a real artifact;
/// 2. **the exchange was real**: `llm_request_records` is non-zero, which is
///    the figure that distinguishes this row from C1 and the thing the Phase C
///    preamble requires of it;
/// 3. the relay carried it: `RelaySessionSupervisor::attach` returned a live
///    supervisor, `accept_frame` admitted a frame whose body carries this run's
///    exchange digest, that frame's real wire rendering survived a real
///    loopback socket byte for byte, and the bytes read at the far end parsed
///    back to the same frame.
///
/// Reading 3 without reading 2 would be the specific vacuous outcome this unit
/// exists to avoid: a relay frame whose body was invented by the test rather
/// than produced by an exchange.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn t_a_scenario_session_attaches_to_the_real_relay() -> Result<()> {
    // A tracked skip for the ONE condition no test can fix and no assertion can
    // distinguish: a machine-code agent binary that SIGILLs on this host's CPU.
    // The runner's own pre-flight sets this variable
    // (`scripts/run-test-suite.sh`'s `probe_agent_binary`), so the skip is
    // visible to the collect-skipped-tests reporter rather than silently green.
    // A binary that is merely MISSING fails instead — see
    // [`AgentUnderTest::prepare`].
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );

    let mut log = FailureLog::new("c2-api-boundary-real-agent");
    let report = run_scenario_session(Boundary::RealAgentAgainstTheMockEndpoint, &mut log)
        .await
        .context("the vehicle arm must complete; see the log named above")?;
    log.record(format!("report={report:#?}"));

    // Reading 1: the session ran on C1's vehicle.
    assert_the_session_happened(&report, &log);
    let content = report.artifact.clone().unwrap_or_else(|| {
        panic!(
            "the scenario's `writeFile` step was dispatched to the real ACP client but {} is \
             ABSENT from the session workspace. executed steps: {:?}; log: {log}",
            EXPECTED_ARTIFACT.0, report.executed_steps
        )
    });
    assert_eq!(
        content.trim(),
        EXPECTED_ARTIFACT.1,
        "the artifact {} has the wrong content; log: {log}",
        EXPECTED_ARTIFACT.0
    );

    // Reading 2: THE DISCRIMINATING FIGURE. The agent issued real HTTP requests
    // and the mock endpoint answered them, so the frames below originate from a
    // real request/response exchange rather than from a replayed script. C1
    // asserts this same counter is 0 in every one of its arms, for the reason
    // the plan's Phase C preamble records; arm 2 of this file holds that side.
    assert!(
        report.llm_request_records > 0,
        "the mock LLM endpoint served {} request records, so NO real request/response exchange \
         happened and this row would be reporting a relay frame whose body the test invented. \
         That is the vacuous outcome C2 exists to avoid: the Phase C preamble names this row as \
         one of the two that need the API boundary on its real path, because `the frames the \
         relay carries have to originate from a real request/response exchange`. Either the real \
         agent never reached the proxy (check the provider base URL and the generated OpenCode \
         configuration) or the session was driven by the playback agent, which displaces the LLM \
         at the agent boundary. executed steps: {:?}; log: {log}",
        report.llm_request_records,
        report.executed_steps
    );
    // The two counts must agree about the log having content, or one of them is
    // being computed from something other than the endpoint's record. A record
    // is at least one line, so the lines can never be fewer than the records.
    assert!(
        report.llm_request_log_lines >= report.llm_request_records,
        "the request log has {} non-blank lines but {} records, which is impossible for a \
         one-record-per-append writer — one of the two counts is reading the wrong thing; \
         log: {log}",
        report.llm_request_log_lines,
        report.llm_request_records
    );
    assert!(
        report.llm_request_log_copy.is_some(),
        "the endpoint's request log was not preserved beside the test log, so the figures above \
         cannot be re-derived from the bytes they were taken from; log: {log}"
    );
    let exchange_digest = report.exchange_digest.clone().unwrap_or_else(|| {
        panic!(
            "{} request record(s) were counted but the exchange digest is absent, so the two \
             readings disagree about whether the request log exists; log: {log}",
            report.llm_request_records
        )
    });

    // Reading 3: the two planes, driven with this run's own exchange.
    //
    // The body is built from values that exist only because this run happened:
    // the session id the REST server assigned, the number of requests the
    // endpoint actually served, and the digest of the exchange itself. A body
    // of constants would be admitted by the same relay and would prove nothing
    // about the vehicle, which is what this row is here to verify.
    let body = relay_frame_body(
        &report.session_id,
        report.llm_request_records,
        &exchange_digest,
    );
    log.record(format!("relay_frame_body={body}"));

    let mut cell =
        RelayCell::attach("tpwi-m29-c2-user", "tpwi-m29-c2-client").map_err(|refusal| {
            anyhow::anyhow!(
                "the production `RelaySessionSupervisor::attach` — the declared entry point of \
                 the `relay_attach` plane — refused the run's own socket: {refusal}. The plane is \
                 already `Covered`, so per this row's notes a failure here is a defect in the \
                 harness or the stack, never in the plane; log: {log}"
            )
        })?;
    log.record(format!(
        "attached socket_id={} authorized_epoch={}",
        cell.socket_id,
        cell.supervisor.authorized_epoch().get()
    ));

    let carried = cell.carry_frame(body.as_bytes()).map_err(|refusal| {
        anyhow::anyhow!(
            "the production relay refused, or failed to carry, a well-formed frame whose body is \
             this run's exchange: {refusal}. The `relay_frames` plane is already `Covered`, so \
             this is a defect in the harness or the stack; log: {log}"
        )
    })?;
    log.record(format!(
        "carried frames_admitted={} confirmations={} rendered_bytes={} returned_bytes={}",
        cell.supervisor.frames_admitted(),
        cell.supervisor.confirmations(),
        carried.rendered.len(),
        carried.returned.len()
    ));

    // The attach is not merely a constructed object: the supervisor confirmed
    // the epoch at least once per frame, which is the property
    // `RelaySessionSupervisor` exists for.
    assert!(
        cell.supervisor.frames_admitted() >= 1,
        "the relay reports {} admitted frames, so `accept_frame` returned `Ok` without counting \
         the frame it admitted; log: {log}",
        cell.supervisor.frames_admitted()
    );
    assert!(
        cell.supervisor.confirmations() >= 1,
        "the relay confirmed the grant epoch {} times, so the per-frame confirmation that \
         `relay_attach`/`relay_frames` rest on did not run; log: {log}",
        cell.supervisor.confirmations()
    );
    // The far end, read from the far end. The bytes left this process's address
    // space and came back through the kernel, so "the frame travelled" is a
    // measurement rather than a belief about what was written.
    assert_eq!(
        carried.returned, carried.rendered,
        "the frame bytes read at the far end of the real loopback socket differ from the bytes \
         written; log: {log}"
    );
    // And the frame the far end holds is about THIS run: its signed envelope
    // binds the body by digest, so a frame carrying any other exchange would
    // not match.
    assert_eq!(
        carried.parsed_body_sha256,
        body_sha256(body.as_bytes()),
        "the frame read back from the socket binds a different body than the one this run built, \
         so the relay did not carry this run's exchange; log: {log}"
    );
    assert!(
        body.contains(&exchange_digest),
        "the frame body does not name this run's exchange digest, so the assertion above is \
         about a body that is not tied to the exchange; log: {log}"
    );

    Ok(())
}

// ─── arm 2: the control for the discriminating figure ────────────────────────

/// The control for [`t_a_scenario_session_attaches_to_the_real_relay`]'s
/// `llm_request_records` reading: the identical stack, the identical scenario
/// file and the identical prompt, driven by the `AcpScenarioPlaybackAgent`
/// instead of a real agent, must report **zero** request records — and
/// therefore has no exchange to carry through the relay.
///
/// This is what makes arm 1's non-zero figure a measurement. A counter that
/// read non-zero whatever drove the session would be indistinguishable from the
/// one arm 1 asserts on, and the whole distinction the plan's Phase C preamble
/// draws between the two LLM boundaries would be unfalsifiable.
///
/// It asserts the same stack facts as arm 1 — PostgreSQL, the signed org
/// context, the session row, the mock endpoint alive — **and the artifact**, so
/// the zero is evidence about the displaced LLM rather than about a session that
/// ran without executing anything. The artifact is the load-bearing one of those:
/// the others hold for a session that emitted only `status:*` events, which is a
/// shape this unit has actually produced. It is
/// deliberately **not** a claim that the playback agent is broken: the preamble
/// records that zero as *"a true reading of this architecture rather than a
/// defect to fix"*.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn t_the_playback_agent_displaces_the_llm_and_so_carries_no_exchange() -> Result<()> {
    let mut log = FailureLog::new("c2-agent-boundary-playback");
    let report = run_scenario_session(Boundary::PlaybackAgent, &mut log)
        .await
        .context("the control arm must complete; see the log named above")?;
    log.record(format!("report={report:#?}"));

    assert_the_session_happened(&report, &log);

    // The artifact, ASSERTED and not merely logged. `assert_the_session_happened`
    // only requires `executed_steps` to be non-empty, and `ledger` maps every
    // event to a step — `TestEvent::Status` included — so a session that emitted
    // nothing but `status:*` satisfies it. That is not a hypothetical: it is what
    // this unit's own earlier runs did when the harness put the session on a
    // native wrapper instead of the ACP bridge (see the `agent_software` note in
    // `run_scenario_session`). Arm 1 catches that shape because arm 1 asserts its
    // artifact; without the same assertion here, a playback path that stopped
    // executing tools would keep THIS arm green and leave arm 1's non-zero figure
    // anchored to a control that no longer controls anything. The driver has
    // already refused a pre-existing `output.txt`, so this cannot pass vacuously.
    let content = report.artifact.clone().unwrap_or_else(|| {
        panic!(
            "the scenario's `writeFile` step was replayed by the playback agent but {} is ABSENT \
             from the session workspace, so this arm's zero is about a session that executed no \
             tool rather than about the displaced LLM — which is the reading arm 1 rests on. \
             executed steps: {:?}; log: {log}",
            EXPECTED_ARTIFACT.0, report.executed_steps
        )
    });
    assert_eq!(
        content.trim(),
        EXPECTED_ARTIFACT.1,
        "the artifact {} has the wrong content, so the replayed tool ran but did not do what the \
         scenario says; log: {log}",
        EXPECTED_ARTIFACT.0
    );

    assert_eq!(
        report.llm_request_records, 0,
        "the `AcpScenarioPlaybackAgent` replays scripted tool calls and issues no LLM request, so \
         the mock endpoint must serve none — but it served {}. If the playback agent has started \
         issuing requests, then arm 1's non-zero figure no longer discriminates the two LLM \
         boundaries and this file's central reading has to be re-derived rather than this \
         assertion relaxed; log: {log}",
        report.llm_request_records
    );
    // Both counts, because the record count alone could be zero for a log full
    // of lines that the record counter simply fails to recognise — which would
    // make arm 1's non-zero reading an artifact of the counter rather than of
    // the boundary.
    assert_eq!(
        report.llm_request_log_lines, 0,
        "the mock endpoint's request log holds {} non-blank lines even though no request crossed \
         the API boundary, so the record count of zero is not evidence about the boundary; \
         log: {log}",
        report.llm_request_log_lines
    );
    assert!(
        report.exchange_digest.is_none(),
        "no request crossed the API boundary, so there is no exchange to fingerprint — but a \
         digest was produced, which means the digest is being computed from something other than \
         the endpoint's request log; log: {log}"
    );

    Ok(())
}

// ─── arm 3: the control for the attach ───────────────────────────────────────

/// The control for arm 1's `relay_attach` reading: the production
/// `RelaySessionSupervisor::attach` refuses a socket that presents a key the
/// relay token was not bound to.
///
/// Without this, arm 1's successful attach is indistinguishable from an attach
/// that accepts anything. The single variable is the presented thumbprint: the
/// token, the ledger, the lease and the request are the ones arm 1 attaches
/// with, so the refusal is attributable to the key binding alone.
///
/// This arm failing means the relay token's `cnf` binding has stopped being
/// enforced, which is a far larger finding than this unit — restore the binding
/// rather than this arm.
#[test]
fn t_the_real_relay_refuses_an_attach_whose_key_does_not_match_the_token() {
    let mut log = FailureLog::new("c2-relay-attach-wrong-key-refused");

    // The positive control first, so a refusal below cannot be explained by a
    // fixture that could never attach at all.
    let admitted = RelayCell::attach("tpwi-m29-c2-control-user", "tpwi-m29-c2-control-client");
    assert!(
        admitted.is_ok(),
        "the positive control for this arm did not attach, so its refusal would not be evidence \
         about the key binding: {:?}; log: {log}",
        admitted.err()
    );

    let refusal = RelayCell::attach_with_foreign_key(
        "tpwi-m29-c2-control-user",
        "tpwi-m29-c2-control-client",
    )
    .err()
    .unwrap_or_else(|| {
        panic!(
            "`RelaySessionSupervisor::attach` ADMITTED a socket presenting a key the relay token \
             was never bound to. The `cnf` thumbprint binding is what makes a relay token \
             sender-constrained, so a stolen token is now replayable from any key; log: {log}"
        )
    });
    log.record(format!("attach_refusal={refusal}"));
    assert!(
        refusal.contains("Token"),
        "the attach was refused for some reason OTHER than the token binding, so this arm is \
         measuring something else: {refusal}; log: {log}"
    );
}

// ─── arm 4: the control for the frame ────────────────────────────────────────

/// The control for arm 1's `relay_frames` reading: the production relay refuses
/// a frame whose body changed after its envelope was signed.
///
/// Without this, arm 1's admitted frame is indistinguishable from a relay that
/// admits any body, and "the frames the relay carries originate from a real
/// exchange" would be unenforceable — any body, including one the test made up,
/// would travel.
///
/// The single variable is one byte of the body. The envelope, the nonce, the
/// signature, the epoch and the clock are all the ones that were just admitted,
/// so the refusal is attributable to the body binding.
#[test]
fn t_the_real_relay_refuses_a_frame_whose_body_changed_after_signing() {
    let mut log = FailureLog::new("c2-relay-frame-tampered-body-refused");

    let mut cell = RelayCell::attach("tpwi-m29-c2-frame-user", "tpwi-m29-c2-frame-client")
        .unwrap_or_else(|error| panic!("the control cell must attach: {error}; log: {log}"));

    // The positive control: the untampered body is admitted. Measured first, so
    // the refusal below is about the tampering and not about a body this relay
    // would never have taken.
    let body = relay_frame_body("c2-control-session", 1, &hex_digest(b"c2-control-exchange"));
    let admitted = cell.carry_frame(body.as_bytes());
    assert!(
        admitted.is_ok(),
        "the positive control for this arm was refused, so the refusal below would not be \
         evidence about the body binding: {:?}; log: {log}",
        admitted.err()
    );
    log.record(format!(
        "positive control admitted; frames_admitted={}",
        cell.supervisor.frames_admitted()
    ));

    let refusal = cell.carry_frame_with_tampered_body(body.as_bytes()).err().unwrap_or_else(|| {
        panic!(
            "`RelaySessionSupervisor::accept_frame` ADMITTED a frame whose body changed after the \
             envelope was signed. The body digest is what binds a frame to its payload, so the \
             relay would now carry any payload under a valid signature — and arm 1's frame \
             assertion would hold for a body the test invented, which is precisely the vacuous \
             outcome this unit exists to avoid; log: {log}"
        )
    });
    log.record(format!("frame_refusal={refusal}"));
    assert!(
        refusal.contains("Frame") || refusal.contains("Proof") || refusal.contains("Body"),
        "the frame was refused for some reason OTHER than the proof over its body, so this arm is \
         measuring something else: {refusal}; log: {log}"
    );
    assert_eq!(
        cell.supervisor.frames_admitted(),
        1,
        "the refused frame was nevertheless counted as admitted, so the counter arm 1 reads is \
         not a count of admitted frames; log: {log}"
    );
}

// ─── the facts that make either vehicle arm's reading meaningful ─────────────

/// The session ran on C1's vehicle: real PostgreSQL, a real signed organization
/// context established by the platform's own accessor, a session row in the
/// store, and the one permitted mock serving throughout.
///
/// None of them is a row-level-security claim — see the module header.
fn assert_the_session_happened(report: &RunReport, log: &FailureLog) {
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
         PostgreSQL — the backend enum is read from configuration, this is read from the live \
         connection; log: {log}",
        report.database_version
    );
    assert_eq!(
        report.signed_context_org_id.as_deref(),
        Some(DEFAULT_TENANT_ID),
        "the platform's `current_org_id()` accessor did not report this run's organization inside \
         a `begin_tenant_tx` transaction, so the signed organization context was never actually \
         established on the server's own pool; log: {log}"
    );
    assert!(
        report.session_row_persisted,
        "no `sessions` row for {} was found in the database the server used, so the run did not \
         reach the production session store; log: {log}",
        report.session_id
    );
    assert!(
        !report.executed_steps.is_empty(),
        "the run reported no executed steps at all; log: {log}"
    );
    assert!(
        report.llm_mock_alive_after_run,
        "`llm-api-proxy test-server` — the one permitted mock, and the endpoint this run's LLM \
         provider pointed at — was not running when the run finished, so the stack was pointed at \
         a dead URL rather than at a serving endpoint. It had served {} request record(s); \
         log: {log}",
        report.llm_request_records
    );
}

// ─── the driver ──────────────────────────────────────────────────────────────

/// Stand the stack up, drive one arm's session through it, and report what
/// happened. Both vehicle arms call this with no difference other than
/// [`Boundary`], so a divergence between them cannot come from the harness.
async fn run_scenario_session(boundary: Boundary, log: &mut FailureLog) -> Result<RunReport> {
    init_logging();
    log.record(format!("boundary={}", boundary.label()));

    let scenario_path = scenarios_dir().join("e2e").join(SCENARIO_FILE);
    anyhow::ensure!(
        scenario_path.is_file(),
        "scenario fixture {} is missing",
        scenario_path.display()
    );
    let scenario = ah_scenario_format::Scenario::from_file(&scenario_path)
        .with_context(|| format!("parse {}", scenario_path.display()))?;
    let prompt = scenario.effective_initial_prompt().with_context(|| {
        format!(
            "{} declares no initial prompt, so neither boundary has anything to drive",
            scenario_path.display()
        )
    })?;
    log.record(format!(
        "scenario={} prompt={prompt}",
        scenario_path.display()
    ));

    let workspace = TempDir::new().context("create the session workspace")?;
    let diagnostics = TempDir::new().context("create the diagnostics directory")?;
    // Both paths, because a real agent resolves a RELATIVE tool path against
    // its own working directory and the two directories are different places.
    // Measured 2026-11-01: the first ACP run's tool result named a third
    // temporary directory entirely, and with only the workspace logged there
    // was no way to tell which one it was.
    log.record(format!("workspace={}", workspace.path().display()));
    log.record(format!("diagnostics={}", diagnostics.path().display()));

    // Nothing may pre-exist: an artifact assertion over a file that was already
    // there would pass without the tool step ever running.
    let artifact_path = workspace.path().join(EXPECTED_ARTIFACT.0);
    anyhow::ensure!(
        !artifact_path.exists(),
        "{} exists before the run; the artifact assertion would be vacuous",
        artifact_path.display()
    );

    // ── the real PostgreSQL database, created for this run ───────────────────
    //
    // Prepared exactly as C1 prepares it: the designated migrator installs the
    // product catalog AND the platform security layer, and the production
    // `OrgContextSigner` is threaded in so every tenant transaction carries a
    // real signed organization context. Refuse rather than skip: this row
    // inherits C1's "real Postgres" clause, so a run without a cluster proves
    // nothing and must not be able to report a pass.
    let admin_url = admin_postgres_url().context(
        "DATABASE_URL must name a real PostgreSQL cluster. Run this through \
         `just test-tpwi-m29-c2`, which wraps the run in \
         `scripts/with-ephemeral-postgres.sh`; refusing a vacuous pass",
    )?;
    let prepared = PreparedDatabase::create(&admin_url, log).await?;
    let database_url = prepared.serving_url.clone();

    // ── the one permitted mock, on its REAL path for the API boundary ────────
    let llm_request_log = diagnostics.path().join("llm-requests.jsonl");
    // `with_working_dir` MUST be the session workspace, and that is a measured
    // constraint rather than a convenience. The orchestrator passes it to the
    // endpoint as `--scenario-define workspace_root=<dir>`
    // (`src/orchestrator.rs:385-386`), and that define is *"the root a
    // workspace-relative tool path resolves against"* — so the scripted
    // `writeFile` step's relative `output.txt` is served to the agent as
    // `<dir>/output.txt`. Measured 2026-11-01 with the diagnostics directory
    // here instead: the real agent wrote the file, the ledger carried
    // `tool_use:write` and a `tool_result` naming
    // `<diagnostics>/output.txt`, `diagnostics_tree` listed `output.txt`, and
    // the session workspace was EMPTY — a real tool call landing outside the
    // workspace the arm then asserted on. The in-repo precedent
    // (`tests/rest_harness_real_agent.rs`'s `test_opencode_real_agent`) passes
    // one directory for both and so never sees it.
    //
    // The endpoint therefore writes its own incidental files into the workspace
    // (`agent-runtime.log`, an `llm-api-proxy-agent-requests-*` capture
    // directory, and its HOME). That is why `workspace_tree` is logged in full
    // and why the artifact assertion names one exact path rather than asserting
    // the tree's shape. The request log stays in the diagnostics directory,
    // because its path is passed explicitly.
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(workspace.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    // `--agent-type` selects the API dialect the endpoint serves. `OpenCode`
    // matches `LlmApiStyle::OpenAi` below and, for the API-boundary arm, names
    // the agent that actually speaks to it.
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
    let llm_port = llm_mock.port();
    let llm_base_url = llm_mock.base_url();
    log.record(format!(
        "llm_mock pid={} port={llm_port} base_url={llm_base_url}",
        llm_mock.pid()
    ));
    anyhow::ensure!(
        llm_mock.is_running().await,
        "`llm-api-proxy test-server` was not running immediately after its health check"
    );

    // ── the agent, at the boundary this arm measures ─────────────────────────
    let agent = AgentUnderTest::prepare(boundary, llm_port, workspace.path(), log).await?;

    let provider = LlmProviderConfig {
        api_style: LlmApiStyle::OpenAi,
        base_url: llm_base_url.parse().context("the mock LLM base URL must be a URL")?,
        api_key: "m29-c2-mock-llm-key".to_string(),
        api_key_is_placeholder: false,
        model: agent.provider_model.clone(),
    };

    let mut builder = RestTaskHarnessBuilder::new_real_agent(agent.launch_command.clone())
        .working_dir(workspace.path().to_path_buf())
        .log_dir(diagnostics.path().to_path_buf())
        .prompt(prompt.clone())
        .llm_provider(provider)
        .model(agent.launch_model.clone())
        .timeout(Duration::from_secs(180))
        .prepared_postgres(database_url.clone(), prepared.signer.clone());
    // NOTE: `agent_software` is deliberately NOT set, and that is a measured
    // decision rather than an omission. Setting it is what makes the session a
    // NATIVE one: `RestTaskHarnessBuilder::build_agent_choice` supplies
    // `acp_stdio_launch_command` only for `AgentSoftware::Acp`
    // (`src/rest_task_harness.rs:1200`), and gates the operator-pinned
    // server-side injection the same way (`:1096`), so
    // `.agent_software(AgentSoftware::Opencode)` removes this arm's ACP launch
    // command rather than being carried alongside it. The builder says so
    // itself — *"Select a native production agent instead of an ACP launch
    // command"* (`:2414`). The REST executor then behaves correctly on what it
    // was handed: `executor.rs:5676` selects the `acp` agent type only when a
    // launch command is present, so with none it launches the native wrapper.
    //
    // Measured 2026-11-01 with the call in place: the recorded command was
    // `ah agent record … -- ah opencode --no-record … --llm-api <proxy>`, the
    // agent DID issue real requests to the mock endpoint (1345 request-log
    // lines) but no tool event reached the session — the ledger carried only
    // `status:*` entries and the artifact was absent — so the run crossed the
    // API boundary without exercising a real tool. That is the harness's
    // documented design and not a defect in the executor.
    //
    // The in-repo precedent for a real OpenCode ACP session,
    // `tests/rest_harness_real_agent.rs`'s `test_opencode_real_agent`, does not
    // set it either. `AgentUnderTest::software` is therefore `None` for both
    // boundaries and the field is kept only so a future agent that needs the
    // identity can supply it.
    //
    // `src/sandboxed_matrix_runner.rs:2279-2283` reads the other way — *"Keep
    // the concrete software identity even when the session supplies an ACP
    // launch command. AgentExecutor still selects the ACP bridge from that
    // command"* — which the gate above makes impossible for any non-`Acp`
    // software. Filed as `agent-harbor-pm`
    // `issues/2026-11-01-sandboxed-matrix-runners-comment-claims-an-acp-launch-command-that-setting-agent-software-suppresses.md`;
    // whether that matrix is only mis-commented or also misses the ACP
    // tool-event path is its owner's call, not this unit's.
    if let Some(software) = agent.software {
        builder = builder.agent_software(software);
    }
    for (name, value) in agent.env_overrides.clone() {
        builder = builder.agent_env_override(name, value);
    }
    let mut harness = builder.build().await.context("build the REST task harness")?;

    let events = match harness.send_prompt(&prompt).await {
        Ok(events) => events,
        Err(error) => {
            // Attribute the failure before giving up, for the reason C1's
            // driver gives: `create_task` answers a deliberately opaque `500`,
            // so an error returned as-is is unattributable.
            let mut attribution = format!("{error:#}");
            if let Some(app_state) = harness.app_state() {
                let backend = app_state.db.backend();
                attribution.push_str(&format!(
                    "; backend={backend:?}; has_tenant_transaction_context={}",
                    app_state.db.has_tenant_transaction_context()
                ));
            } else {
                attribution.push_str("; app_state=absent");
            }
            attribution.push_str(&format!(
                "; llm_request_records={}",
                count_lines(&llm_request_log)
            ));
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
    // request path used — rather than from a second connection of our own.
    let app_state = harness
        .app_state()
        .context("the harness did not expose the REST server's application state")?;
    let database_backend = app_state.db.backend();
    let database_version: String = sqlx::query_scalar(version_query(database_backend))
        .fetch_one(app_state.db.pool())
        .await
        .context("read the database version from the REST server's own pool")?;
    let session_id = harness
        .session_id()
        .context("the REST server did not report a session id for this run")?
        .to_string();
    let (session_row_org_id, signed_context_org_id) = {
        let mut tx = app_state
            .db
            .begin_tenant_tx(DEFAULT_TENANT_ID)
            .await
            .context("open a signed org transaction on the REST server's own pool")?;
        // The PLATFORM'S OWN accessor, in the transaction the provider
        // established. The identifier comes from the migration's own `PgNames`,
        // so there is no injection surface.
        let security_schema = prepared.security_schema.clone();
        let context = sqlx::query_scalar::<_, Option<String>>(&format!(
            "SELECT {security_schema}.current_org_id()"
        ))
        .fetch_one(&mut *tx)
        .await
        .context("read the signed organization context from the platform's own accessor")?;
        // `CAST(... AS TEXT)` because `org_id` is `uuid` on the PostgreSQL
        // catalog and sqlx's `Any` driver refuses to decode it; `CAST` is
        // spelled the same in both dialects. Placeholders go through the
        // product's own rewriter rather than being hard-coded.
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

    let artifact = match std::fs::read_to_string(&artifact_path) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => anyhow::bail!("reading {} failed: {error}", artifact_path.display()),
    };
    // The whole workspace tree, so an absent artifact is debuggable from the
    // log alone: it distinguishes "the write never happened" from "the write
    // landed somewhere else".
    log.record(format!(
        "workspace_tree={:?}",
        walk(workspace.path(), workspace.path())
    ));
    log.record(format!(
        "diagnostics_tree={:?}",
        walk(diagnostics.path(), diagnostics.path())
    ));
    if let Some(mount_path) = harness.mount_path() {
        log.record(format!("mount_path={}", mount_path.display()));
    }
    if let Some(source) = harness.source_path() {
        log.record(format!("source_path={}", source.display()));
    }
    if let Some(worktree) = harness.worktree_path() {
        log.record(format!("worktree_path={}", worktree.display()));
    }
    log.record(format!(
        "effective_working_dir={}",
        harness.effective_working_dir().display()
    ));

    let llm_mock_alive_after_run = llm_mock.is_running().await;
    let llm_request_records = count_records(&llm_request_log);
    let llm_request_log_lines = count_lines(&llm_request_log);
    // The fingerprint of the exchange, taken from the endpoint's own record of
    // it. `None` when nothing was recorded, which is the control arm's case and
    // must be distinguishable from "an empty digest".
    let log_bytes = std::fs::read(&llm_request_log).ok().filter(|bytes| !bytes.is_empty());
    let exchange_digest = log_bytes.as_deref().map(hex_digest);
    // Preserve the endpoint's log beside the test log, so both counts above can
    // be re-derived from the bytes they were taken from. Without this the
    // figures die with the run's `TempDir` and the only record of them is the
    // report, which is the shape this campaign refuses.
    let llm_request_log_copy = log_bytes.as_ref().and_then(|bytes| {
        let destination = test_log_dir().join(format!("{}-llm-requests.jsonl", log.stem()));
        std::fs::write(&destination, bytes).ok().map(|()| destination)
    });
    log.record(format!(
        "llm_mock_alive_after_run={llm_mock_alive_after_run} \
         llm_request_records={llm_request_records} \
         llm_request_log_lines={llm_request_log_lines} \
         llm_request_log_bytes={} llm_request_log_copy={llm_request_log_copy:?} \
         exchange_digest={exchange_digest:?} \
         session_id={session_id} org_id={session_row_org_id:?} \
         signed_context_org_id={signed_context_org_id:?} backend={database_backend:?} \
         version={database_version}",
        log_bytes.as_ref().map(Vec::len).unwrap_or(0)
    ));

    harness.cleanup().await.context("tear the REST stack down")?;
    orchestrator.cleanup().await.context("tear the mock LLM down")?;

    Ok(RunReport {
        executed_steps,
        artifact,
        database_backend,
        database_version,
        signed_context_org_id,
        session_row_persisted: session_row_org_id.is_some(),
        session_id,
        llm_mock_alive_after_run,
        llm_request_records,
        llm_request_log_lines,
        llm_request_log_copy,
        exchange_digest,
    })
}

// ─── the agent, per boundary ─────────────────────────────────────────────────

/// Everything one boundary needs to put an agent in front of the mock endpoint.
struct AgentUnderTest {
    /// The ACP launch command the REST session is created with.
    launch_command: String,
    /// The model the harness passes to the ACP launch, and why it differs per
    /// boundary — see [`Self::prepare`].
    launch_model: String,
    /// The model named in the session's `LlmProviderConfig`.
    provider_model: Option<String>,
    /// The production software identity, when the agent has one.
    software: Option<AgentSoftware>,
    /// Extra environment for the launched agent.
    env_overrides: Vec<(String, String)>,
    /// Held for its `Drop`: the agent's isolated HOME and configuration.
    _home: Option<TempDir>,
}

impl AgentUnderTest {
    async fn prepare(
        boundary: Boundary,
        llm_port: u16,
        workspace: &Path,
        log: &mut FailureLog,
    ) -> Result<Self> {
        match boundary {
            Boundary::RealAgentAgainstTheMockEndpoint => {
                // A MISSING binary fails rather than skips: this row's whole
                // subject is the real agent, so a skip here would be
                // indistinguishable from a pass.
                which::which("opencode-local").context(
                    "C2 drives the REAL `opencode-local acp` agent, because the Phase C preamble \
                     requires the API boundary on its real path for this row. Enter the dev shell \
                     (`nix develop`) or run this through `just test-tpwi-m29-c2`",
                )?;

                let home = TempDir::new().context("create the agent's isolated HOME")?;
                let config_dir = home.path().join("opencode-config");
                let session_id = format!("tpwi-m29-c2-{}", uniq());
                let config_path =
                    config_gen::generate_opencode_config(&config_dir, llm_port, &session_id)
                        .context("generate the OpenCode configuration for the mock endpoint")?;
                log.record(format!(
                    "opencode home={} config={}",
                    home.path().display(),
                    config_path.display()
                ));
                // Prewarm so the session's own timeout is not spent on the
                // agent's first-run plugin resolution. The precedent is
                // `tests/rest_harness_real_agent.rs`'s `prewarm_opencode`.
                prewarm_opencode(&config_path, home.path(), workspace)
                    .await
                    .context("prewarm `opencode-local acp` before the session's clock starts")?;

                Ok(Self {
                    launch_command: opencode_acp_command(&config_path, home.path()),
                    // A REAL model id, deliberately. OpenCode selects a model
                    // and the generated configuration declares this one, so the
                    // explicit `--model` the launch passes is one the agent can
                    // accept. (C1 passes an EMPTY model for the opposite
                    // reason: `AcpScenarioPlaybackAgent` implements no
                    // `session/set_model` at all, so any explicit model is
                    // fatal — see the control arm below and
                    // `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`.)
                    launch_model: config_gen::OPENCODE_TEST_MODEL_ID.to_string(),
                    provider_model: Some(config_gen::OPENCODE_TEST_MODEL_ID.to_string()),
                    // See the `agent_software` note in `run_scenario_session`:
                    // naming the software makes the executor launch its own
                    // non-ACP wrapper instead of this ACP command.
                    software: None,
                    env_overrides: vec![
                        // The default auth plugin downloads take ~20s and are
                        // pointless against a local endpoint.
                        (
                            "OPENCODE_DISABLE_DEFAULT_PLUGINS".to_string(),
                            "true".to_string(),
                        ),
                    ],
                    _home: Some(home),
                })
            }
            Boundary::PlaybackAgent => {
                let mock_agent =
                    acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary(
                        "mock-agent",
                    )
                    .context(
                        "the control arm drives the real AcpScenarioPlaybackAgent \
                         (`mock-agent`); build it with `cargo build -p mock-agent` or run this \
                         through `just test-tpwi-m29-c2`",
                    )?;
                let scenario_path = scenarios_dir().join("e2e").join(SCENARIO_FILE);
                log.record(format!("mock_agent={}", mock_agent.display()));
                Ok(Self {
                    launch_command: format!(
                        "{} --scenario {}",
                        mock_agent.display(),
                        scenario_path.display()
                    ),
                    // An EMPTY model, not an unset one, and it is load-bearing.
                    // `RestTaskHarness::build_agent_choice` falls through an
                    // unset model to `test-model`, which makes the model
                    // EXPLICIT, and `ah acp client` treats a rejected explicit
                    // model as fatal (`crates/ah-core/src/agent_executor.rs:679`
                    // gates `--model` on a non-empty model). The
                    // AcpScenarioPlaybackAgent implements no
                    // `session/set_model`, so the session would end `failed`
                    // with `Method not found (JSON-RPC code -32601)` before a
                    // single scripted step played. The remedy is the one
                    // `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`
                    // prescribes for a harness caller, and C1 adopted it at
                    // `scenario_task_only_llm_mocked_m29.rs:838`.
                    launch_model: String::new(),
                    provider_model: None,
                    software: None,
                    env_overrides: Vec::new(),
                    _home: None,
                })
            }
        }
    }
}

/// The `env`-prefixed launch command that starts `opencode-local acp` with an
/// isolated HOME and the generated configuration, following
/// `tests/rest_harness_real_agent.rs`.
fn opencode_acp_command(config_path: &Path, home: &Path) -> String {
    let mut args = vec![format!("HOME={}", home.to_string_lossy())];
    args.push(format!(
        "XDG_CONFIG_HOME={}",
        home.join(".config").to_string_lossy()
    ));
    args.push(format!(
        "XDG_DATA_HOME={}",
        home.join(".local").join("share").to_string_lossy()
    ));
    args.push(format!(
        "XDG_STATE_HOME={}",
        home.join(".local").join("state").to_string_lossy()
    ));
    args.extend(
        config_gen::opencode_test_env(config_path)
            .into_iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    args.extend([
        "opencode-local".to_string(),
        "acp".to_string(),
        "--print-logs".to_string(),
    ]);

    AcpLaunchCommand {
        binary: PathBuf::from("env"),
        args,
    }
    .to_command_string()
}

/// Run `opencode-local acp` once so its first-run work happens outside the
/// session's timeout.
async fn prewarm_opencode(config_path: &Path, home: &Path, cwd: &Path) -> Result<()> {
    use tokio::process::Command;

    tokio::fs::create_dir_all(home).await?;
    // Resolved through `which` so a platform shim is found the way
    // `Command::new` would not find it.
    let opencode = which::which("opencode-local").context("opencode-local not on PATH")?;
    let mut command = Command::new(opencode);
    command
        .arg("acp")
        .arg("--print-logs")
        .arg("--cwd")
        .arg(cwd)
        .env("HOME", home)
        .env("OPENCODE_DISABLE_DEFAULT_PLUGINS", "true")
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local").join("share"))
        .env("XDG_STATE_HOME", home.join(".local").join("state"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for (key, value) in config_gen::opencode_test_env(config_path) {
        command.env(key, value);
    }

    let mut child = command.spawn().context("spawn the prewarm run")?;
    let status = match tokio::time::timeout(Duration::from_secs(30), child.wait()).await {
        Ok(status) => status.context("await the prewarm run")?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            anyhow::bail!("timed out prewarming `opencode-local acp`");
        }
    };
    anyhow::ensure!(status.success(), "the prewarm run exited {status}");
    Ok(())
}

// ─── the real relay ──────────────────────────────────────────────────────────

/// What carrying one frame produced, read at both ends.
struct CarriedFrame {
    /// The frame's real wire rendering, as the production renderer produced it.
    rendered: Vec<u8>,
    /// The same bytes, read at the far end of a real loopback socket.
    returned: Vec<u8>,
    /// The body digest the frame read back from the socket binds.
    parsed_body_sha256: String,
}

/// One isolated `(user, client, grant)` cell with its own **real** relay
/// session: a real relay-token ledger, a real grant-epoch ledger, and the
/// production [`RelaySessionSupervisor`].
///
/// This is the platform's own construction (`real_plane/harness.rs`'s
/// `spin_cells` and `send_frame`) reproduced here rather than reached through
/// `RealPlaneHarness::run`, for one reason: `run` drives all eleven planes and
/// returns `Err` today because five of them have no production writer, so it
/// cannot be called from a row that must not depend on Phase D. The *entry
/// points* it exercises for these two planes are the ones this cell calls, and
/// they are the ones `Plane::exercise` declares.
///
/// Nothing in it is a double. The epoch authority is
/// `real_plane::harness::LedgerEpochAuthority` over a real `GrantEpochLedger` —
/// the only `GrantEpochAuthority` implementation outside `cfg(test)` — and not
/// `revocation::test_support`'s `ScriptedAuthority` or `LiveReplica`, which
/// would be a stand-in for the relay and so forbidden by the Phase C preamble.
struct RelayCell {
    client_id: String,
    session_id: String,
    grant_id: String,
    channel_id: String,
    socket_id: String,
    jti: String,
    key: SigningKey,
    jwk: PublicJwk,
    epochs: GrantEpochLedger,
    supervisor: RelaySessionSupervisor,
    seq: u64,
}

impl RelayCell {
    /// Attach a real relay session through the production
    /// `RelaySessionSupervisor::attach` — the declared entry point of the
    /// `relay_attach` plane.
    fn attach(user_id: &str, client_id: &str) -> Result<Self, String> {
        Self::attach_inner(user_id, client_id, false)
    }

    /// The same, presenting a key the relay token was **not** bound to. Arm 3's
    /// subject; the only difference from [`Self::attach`] is the thumbprint.
    fn attach_with_foreign_key(user_id: &str, client_id: &str) -> Result<Self, String> {
        Self::attach_inner(user_id, client_id, true)
    }

    fn attach_inner(
        user_id: &str,
        client_id: &str,
        present_a_foreign_key: bool,
    ) -> Result<Self, String> {
        let suffix = uniq();
        let grant_id = format!("tpwi-m29-c2-grant-{suffix}");
        let session_id = format!("tpwi-m29-c2-session-{suffix}");
        let channel_id = format!("tpwi-m29-c2-channel-{suffix}");
        let socket_id = format!("tpwi-m29-c2-socket-{suffix}");
        let jti = format!("tpwi-m29-c2-jti-{suffix}");

        let key = SigningKey::random(&mut OsRng);
        let jwk = PublicJwk::from_verifying_key(key.verifying_key());
        let bound_thumbprint = jwk.thumbprint();
        // The key the socket PRESENTS. Arm 3 presents a different one; every
        // other input is identical, so its refusal is attributable to the
        // binding and to nothing else.
        let presented_thumbprint = if present_a_foreign_key {
            let foreign = SigningKey::random(&mut OsRng);
            PublicJwk::from_verifying_key(foreign.verifying_key()).thumbprint()
        } else {
            bound_thumbprint.clone()
        };

        let mut tokens = RelayTokenLedger::new();
        tokens.mint(
            RelayTokenFacts {
                jti: &jti,
                cnf_thumbprint: &bound_thumbprint,
                session_id: &session_id,
                grant_id: &grant_id,
                epoch: GrantEpoch::INITIAL,
                channel_id: &channel_id,
                top_origin: TOP_ORIGIN,
                now: T0_MS.div_euclid(1_000),
            },
            &mut OsRng,
        );

        let mut epochs = GrantEpochLedger::new();
        // Checked, not discarded: a failed seed would leave the ledger empty,
        // the confirmation below would read `GrantGone`, and the attach would be
        // refused for a missing grant rather than admitted or refused on the
        // property each arm is about.
        epochs.record_initial(&grant_id, user_id, client_id, T0_MS).map_err(|refusal| {
            format!("the real epoch ledger refused to seed {grant_id}: {refusal:?}")
        })?;
        // The view is taken BEFORE the check's clock, so the freshness arm of
        // the confirmation is live rather than vacuously satisfied.
        let authority = LedgerEpochAuthority::observed_at(&epochs, T0_MS - OBSERVATION_LAG_MS);

        let supervisor = RelaySessionSupervisor::attach(
            &authority,
            &mut tokens,
            &ReconnectLedger::new(),
            &jti,
            &presented_thumbprint,
            public_client_lease(),
            AttachRequest {
                aud: &ws_url(client_id),
                ws_url: &ws_url(client_id),
                socket_id: &socket_id,
                clock_skew_secs: 60,
                now_ms: T0_MS,
            },
        )
        .map_err(|refusal| format!("{refusal:?}"))?;

        Ok(Self {
            client_id: client_id.to_string(),
            session_id,
            grant_id,
            channel_id,
            socket_id,
            jti,
            key,
            jwk,
            epochs,
            supervisor,
            seq: 0,
        })
    }

    /// Carry one frame whose body is `body` through the relay, then over a real
    /// loopback socket and back: the declared entry point of the `relay_frames`
    /// plane, in the order the plane names it.
    fn carry_frame(&mut self, body: &[u8]) -> Result<CarriedFrame, String> {
        self.carry(body, body)
    }

    /// The same, except that the body the relay is handed differs by one byte
    /// from the body the envelope was signed over. Arm 4's subject.
    fn carry_frame_with_tampered_body(&mut self, body: &[u8]) -> Result<CarriedFrame, String> {
        let mut tampered = body.to_vec();
        let last = tampered.len().checked_sub(1).ok_or("the body is empty")?;
        // `^= 1` rather than a rewrite: exactly one bit of one byte differs, so
        // nothing about the body's shape, length or JSON validity changes.
        tampered[last] ^= 1;
        self.carry(body, &tampered)
    }

    /// Sign an envelope over `signed_body` and hand the relay `presented_body`.
    fn carry(&mut self, signed_body: &[u8], presented_body: &[u8]) -> Result<CarriedFrame, String> {
        self.seq += 1;
        let seq = self.seq;
        let now = T0_MS.div_euclid(1_000);
        let issued = self.supervisor.authority_mut().issue_nonce(
            FrameType::ToolCall,
            signed_body,
            &mut OsRng,
            now,
        );
        let envelope = CanonicalEnvelope {
            aud: ws_url(&self.client_id),
            htu: ws_url(&self.client_id),
            frame_type: FrameType::ToolCall,
            request_id: format!("request-{seq}"),
            nonce: issued.nonce().to_string(),
            nonce_context: issued.context().to_string(),
            token_jti: self.jti.clone(),
            cnf_thumbprint: self.jwk.thumbprint(),
            session_id: self.session_id.clone(),
            grant_id: self.grant_id.clone(),
            epoch: GrantEpoch::INITIAL.get(),
            channel_id: self.channel_id.clone(),
            top_origin: TOP_ORIGIN.to_string(),
            page_attestation_jti: None,
            seq,
            call_id: Some(format!("call-{seq}")),
            body_sha256: body_sha256(signed_body),
            iat: now - 1,
            exp: now + 60,
        };
        let signature: p256::ecdsa::Signature = self.key.sign(&envelope.signing_input(&self.jwk));
        let proof = PopProof {
            envelope,
            jwk: self.jwk.clone(),
            signature: signature.to_bytes().to_vec(),
        };

        let epochs = LedgerEpochAuthority::observed_at(&self.epochs, T0_MS - OBSERVATION_LAG_MS);
        self.supervisor
            .accept_frame(
                &epochs,
                &IncomingFrame {
                    frame_type: FrameType::ToolCall,
                    proof: Some(&proof),
                    body: presented_body,
                    provider_calls: 1,
                    result_bytes: presented_body.len() as u64,
                    foreground_observed: true,
                    now,
                },
                T0_MS,
            )
            .map_err(|refusal: SessionRefusal| format!("{refusal:?}"))?;

        // The real wire rendering of the proof the relay just ADMITTED, over a
        // real socket, read at the far end.
        let frame = RelayAuthWireFrame {
            relay_token: format!("relay-token-{}", self.socket_id),
            ws_nonce: proof.envelope.nonce.clone(),
            page_attestation: None,
            proof,
        };
        let rendered = render_relay_auth_frame(&frame).into_bytes();
        let returned = loopback_round_trip(&rendered)?;
        let parsed = parse_relay_auth_frame(&returned).map_err(|refusal| format!("{refusal}"))?;
        Ok(CarriedFrame {
            parsed_body_sha256: parsed.proof.envelope.body_sha256.clone(),
            rendered,
            returned,
        })
    }
}

/// A foreground lease inside the public-client ceilings, matching the
/// platform's own harness (`real_plane/harness.rs:1379`).
///
/// `strict_foreground_required` is false and every frame here declares
/// `foreground_observed: true` anyway, so the lease is not what admits or
/// refuses a frame: the epoch and the proof are.
fn public_client_lease() -> ForegroundLease {
    ForegroundLease::for_public_client(ForegroundLeaseRequest {
        foreground_lease_ttl_secs: 1_800,
        idle_timeout_secs: 300,
        max_tool_calls: 20,
        max_provider_calls: 10,
        max_result_bytes: 65_536,
        reconnect_policy: ReconnectPolicy::Bounded {
            max_reconnects: 2,
            within_secs: 300,
        },
        strict_foreground_required: false,
    })
    .expect("this lease is inside the public-client ceilings")
}

/// Write `bytes` to a real loopback TCP socket and read them back at the far
/// end.
///
/// A real socket rather than an in-process copy for the reason the platform's
/// harness gives: it makes the far end a different place, so the bytes leave
/// this process's address space and come back through the kernel. The WebSocket
/// **framing** layer is not present — nothing in either repository speaks it —
/// and that is disclosed rather than papered over.
fn loopback_round_trip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Write as _};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("bind a loopback listener: {error}"))?;
    let addr = listener
        .local_addr()
        .map_err(|error| format!("read the listener's address: {error}"))?;
    let payload = bytes.to_vec();
    let writer = std::thread::spawn(move || -> Result<(), String> {
        let mut stream = std::net::TcpStream::connect(addr)
            .map_err(|error| format!("connect to the loopback listener: {error}"))?;
        stream
            .write_all(&payload)
            .map_err(|error| format!("write the frame: {error}"))?;
        stream
            .shutdown(std::net::Shutdown::Write)
            .map_err(|error| format!("shut down the write half: {error}"))
    });
    let (mut accepted, _) = listener
        .accept()
        .map_err(|error| format!("accept the loopback socket: {error}"))?;
    let mut received = Vec::new();
    accepted
        .read_to_end(&mut received)
        .map_err(|error| format!("read the frame at the far end: {error}"))?;
    writer.join().map_err(|_| "the loopback writer thread panicked".to_string())??;
    Ok(received)
}

/// The body one relay frame carries: the facts of **this run's** exchange.
///
/// Every field is per-run: the session id the REST server assigned, the number
/// of requests the mock endpoint actually served, and the digest of the
/// endpoint's own record of the exchange. A body of constants would be admitted
/// by the same relay and would say nothing about the vehicle, which is what
/// this row exists to verify.
fn relay_frame_body(session_id: &str, llm_request_records: usize, exchange_digest: &str) -> String {
    format!(
        r#"{{"tool":"writeFile","session_id":"{session_id}","llm_request_records":{llm_request_records},"exchange_sha256":"{exchange_digest}"}}"#
    )
}

// ─── the per-test PostgreSQL database ────────────────────────────────────────

/// One run's PostgreSQL database, prepared the way C1 prepares its vehicle
/// arms: the designated migrator installs the product catalog AND the
/// platform's security layer, and the production [`OrgContextSigner`] is bound
/// to this database's security schema.
///
/// The `HostedFixture` guard owns the database AND the cluster-global roles the
/// platform migration creates, and releases both in `Drop` — the only teardown
/// that still runs when an arm panics or nextest kills it. That matters beyond
/// tidiness: the shared `ah_crypto_executor` role admits exactly one member, so
/// a leaked fixture makes every later hosted test in the same cluster fail with
/// the same misleading migration error.
struct PreparedDatabase {
    serving_url: String,
    signer: OrgContextSigner,
    security_schema: String,
    /// Bound for its `Drop` and never read, which is why it is `_`-prefixed.
    _platform_fixture: HostedFixture,
}

impl PreparedDatabase {
    async fn create(admin_url: &str, log: &mut FailureLog) -> Result<Self> {
        ensure_drivers();
        let suffix = uniq();
        let database_name = format!("m29c2_{suffix}");
        let url = url_with_database(admin_url, &database_name);
        let names = isolated_names(&suffix);
        log.record(format!(
            "database={database_name} sec_schema={} catalog_request_role={}",
            names.sec_schema, names.request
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

        // Guard the cluster-global footprint from here on: the migration below
        // creates it, and an abort after this point must still release it.
        let fixture =
            HostedFixture::with_database(&test_log_dir(), admin_url, &database_name, &names);

        // The PRODUCTION migrator, not a stub: `hosted_migrator_for_tests`
        // returns `ah_platform_api::hosted_boot::PlatformHostedMigrator` itself.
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
        ensure_default_org(&owner, &database_name).await?;
        owner.close().await;

        Ok(Self {
            serving_url: url,
            signer: test_support::org_context_signer_for_names(&names),
            security_schema: names.sec_schema.clone(),
            _platform_fixture: fixture,
        })
    }
}

/// Per-run-unique platform names in the `public` data schema.
///
/// The data schema is `public` rather than an isolated one — matching
/// `crates/ah-rest-server/tests/{draft_store_request_role_pg,hosted_boot_pg}.rs`
/// and C1 — because the product's own stores are authored against unqualified
/// table names. Isolation comes from the dedicated DATABASE instead.
///
/// The roles must come from `PgNames::with_suffix` and not be spelled by hand:
/// `HostedFixture`'s teardown re-derives the fixture's footprint from
/// `names.owner` and REFUSES a set it cannot prove is one of its own, so a
/// hand-spelled set leaks seven cluster-global roles, one of which is the
/// singleton `ah_crypto_executor` membership.
fn isolated_names(suffix: &str) -> PgNames {
    let mut names = PgNames::with_suffix(suffix);
    names.schema = "public".to_string();
    names
}

/// Establish that the default organization exists, seeding it if the migration
/// did not.
///
/// `run_migration` with `platform_names` already creates the
/// `00000000-0000-0000-0000-000000000000` row (measured by C1, 2026-10-31), so
/// the insert is `ON CONFLICT DO NOTHING` and the **precondition is then
/// asserted**: `sessions.org_id` has a foreign key to `orgs(id)` on the
/// PostgreSQL catalog, so if the row ever stops existing the session write would
/// fail with an unattributable constraint error far from here.
async fn ensure_default_org(owner: &AnyPool, database_name: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(DEFAULT_TENANT_ID)
    .bind(format!("TPWI M29 C2 {database_name}"))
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

// ─── small shared helpers ────────────────────────────────────────────────────

/// The server's own version string, in each backend's spelling.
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

/// Turn the events the run streamed back into an ordered executed-step ledger,
/// as C1 does, so a failure names what the production path actually did.
fn ledger(events: &[TestEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            TestEvent::ToolUse { name, args, .. } => format!("tool_use:{name}:{args}"),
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

/// Route the stack's own `tracing` output to the test writer.
///
/// Load-bearing rather than cosmetic: the REST API answers a failed
/// `create_task` with a deliberately opaque `500 Internal Server Error` and
/// puts the cause in an `error!` record. Without a subscriber installed that
/// record is dropped and the failure is unattributable.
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

/// Count the non-blank lines of a file that may not exist (the mock endpoint
/// writes its request log lazily, so an absent file means zero rather than an
/// error).
fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|contents| contents.lines().filter(|line| !line.trim().is_empty()).count())
        .unwrap_or(0)
}

/// Count the RECORDS in the mock endpoint's request log.
///
/// `RequestRecordTee::record` appends one serialised record per request and
/// terminates it with a newline, but it uses `to_string_pretty` unless
/// `--minimize-logs` is passed — and the orchestrator does not pass it. So a
/// record is **many lines**, of which exactly one is at column zero: the
/// top-level `{`. Every nested line the pretty-printer emits is indented, and
/// the closing brace of a nested object is indented too, so counting lines
/// whose first byte is `{` counts records exactly. The same count is correct in
/// the compact spelling, where the whole record is one line beginning `{`.
///
/// A missing file is zero records, for the same reason as [`count_lines`].
fn count_records(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|contents| contents.lines().filter(|line| line.starts_with('{')).count())
        .unwrap_or(0)
}

/// SHA-256 of `bytes`, lower-case hex.
///
/// Hand-rolled rather than through a `hex` dependency: one digest is the only
/// hex this file needs, and `sha2` is already a dependency of this crate.
fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        // `write!` into a `String` is infallible; the result is bound to satisfy
        // `-D warnings` without an `unwrap` in a test helper.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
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

/// Process-and-test-unique suffix. Lower-case alphanumerics and underscores
/// only, so it is safe to interpolate into an identifier.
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
    PathBuf::from("target/test-logs/acp-client-runs-scenario/tpwi-m29-c2")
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
        std::fs::create_dir_all(&directory).expect("create the C2 test log directory");
        let path = directory.join(format!("{name}-{}-{}.log", std::process::id(), uniq()));
        let mut file = std::fs::File::create(&path).expect("create the unique C2 test log");
        writeln!(file, "test={name}").expect("initialize the C2 test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        use std::io::Write as _;

        writeln!(self.file, "{message}").expect("append to the C2 test log");
    }

    /// This log's file name without its extension, so a companion artifact —
    /// the preserved request log — lands beside it under the same unique stem.
    fn stem(&self) -> String {
        self.path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "c2".to_string())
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
