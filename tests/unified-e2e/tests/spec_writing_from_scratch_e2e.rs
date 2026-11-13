// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SW-M8 end-to-end: the from-scratch pipeline chains
//! `ah research discover → refine` (to the completeness gate) then
//! `ah spec new → refine` (to the convergence gate) and only enters
//! planning once BOTH ledgers show passed. This test drives the two refine
//! loops ALL THE WAY to their gates through the real `ah` binary.
//!
//! ## The LLM PROVIDER is mocked; the agent is not
//!
//! Per M14 in `milestones/ah-workflow-commands.milestones.org`: no test
//! reaches a real cloud LLM service, and the only thing a test mocks is the LLM
//! API **provider**. Everything below that seam is the real thing — the real
//! `claude` binary, its real argv contract, its real session files, the real
//! launcher.
//!
//! This suite used to script the AGENT instead: a throwaway `claude` shell
//! script on `PATH` answered the prompts itself. It reached no real provider, so
//! it did not breach the policy, but everything the real agent does was untested
//! here and the "only the LLM is mocked" claim was one layer too high. It now
//! runs the real `claude` CLI against `llm-api-proxy test-server` loaded with
//! `scenarios/spec-writing-from-scratch.yaml`, through the same harness the
//! loop-mode matrix uses (`loop_modes_e2e::hermetic_agent_env` and
//! `loop_modes_e2e::proxy::LlmProxy`) — reused rather than re-derived, because a
//! second copy of that fence is a second place for it to develop a hole.
//!
//! The agent runs entirely inside the test's own home (`HOME`, `USERPROFILE`,
//! `XDG_*`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`), every credential it would accept
//! is displaced by a placeholder, and its base URL is pinned at the mock — so an
//! agent that ignored its override could not authenticate against a real
//! endpoint either.
//!
//! ## What is REAL vs. mocked here (be honest)
//!
//! * REAL, driven through the `ah` binary (a child process):
//!   - `ah research refine` and `ah spec refine` run `--until-converged` to their
//!     gates: real provider discovery selects the real on-PATH `claude` agent,
//!     which is launched for real and answers from what the mocked provider
//!     hands it, and the loop runs real bundle → review → triage → apply →
//!     consolidate rounds. The `claude:alpha` facet raises a real finding for its
//!     first two reviews then goes clean, `claude:beta` is always clean, so the
//!     loop STOPS after 2 dirty rounds (new-gap 1,1) + 2 clean re-sweeps (0,0),
//!     exactly when all four gate signals hold. The `.feature-discovery` /
//!     `.spec-refinement` ledgers are the real writer's output — no fixture is
//!     copied for the passed states (`assert_ledger_at_gate`).
//!   - the apply step is a real editing SESSION: the mocked provider answers with
//!     a tool call and the real `claude` binary's own file-writing tool performs
//!     the edit in the workspace.
//!   - `ah plan`'s build-from-scratch gate (`enforce_plan_gate` →
//!     `refinement_ledger_fully_converged`) runs for real and makes the real
//!     refuse decision on a real not-yet-passed ledger and the real PROCEED
//!     decision on the two real passed ledgers the loops wrote. Now that refine
//!     and the plan gate agree on `<project_dir>/../<ledger_dir>/` (fix
//!     6416515e6), the ledger the binary writes IS the one the gate reads — no
//!     relocation shim.
//!
//! * MOCKED: only what the provider endpoint returns. Nothing else.
//!
//! The lowest-layer counterpart — the same real rounds/gate/checkpoints with the
//! model mocked — is `ah-lib/tests/rigid-loop-stop-and-resume.test.ts`, which
//! drives the shipped TypeScript loop over a doubled ledger writer. (It used to
//! be `e2e_agentic_refine_drives_rounds_to_convergence` and
//! `test_agentic_refine_checkpoints_and_relaunches` in
//! `crates/ah-cli/src/spec.rs`; M36 re-homed both, because they drove the native
//! engine M26 retired rather than the one this test runs.) The CRASH-RESUME half
//! has no counterpart here — this binary never restarts a campaign — so that
//! TypeScript test is its only guard.
//!
//! The pipeline is asserted at its gate transitions:
//!   1. research reaches completeness for real, spec is only bootstrapped → the
//!      REAL `ah plan` gate refuses on the REAL not-yet-passed spec ledger
//!      (`assert_real_plan_refuses_while_spec_not_passed`).
//!   2. the two per-gate refusal detail messages (completeness-unmet vs
//!      convergence-unmet) are pinned via the `spec-writing-gate` fixtures.
//!   3. BOTH loops are driven to their gates for real → `ah plan` clears the gate
//!      and proceeds (`assert_real_binary_drives_loops_to_gate_then_plan_proceeds`).
//!
//! A second test in this binary,
//! `e2e_plan_refine_drives_the_shared_engine_to_its_coherence_gate`, drives the
//! THIRD refinement domain. Since M26 all three run one engine
//! (`ah-lib/loops/refinement.ts`) told apart by `--domain`, so the plan campaign
//! reuses this suite's scenario file unchanged — which is the point rather than
//! a convenience.

// The convergence floors are read from their ONE home rather than restated, so
// a fixture that stops satisfying the gate fails when the gate changes.
use ah_domain_types::{
    MIN_CLEAN_INDEPENDENT_REVIEWERS, MIN_ROUNDS_WITH_FINDINGS, MIN_SURVIVED_RE_REVIEWS,
    meets_findings_history_floor, meets_reviewer_floor, meets_survived_re_review_floor,
    round_counts_as_survived_re_review, round_recorded_a_finding,
};
use ah_process_output::ReliableOutput;
use loop_modes_e2e::proxy::LlmProxy;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

/// The agent this suite drives. One name, in one place: the reviewer roster
/// (`claude:alpha,claude:beta`) and the availability probe must agree, and a
/// suite that skipped for a missing `claude` while asking for some other agent
/// would be reporting a gap it does not have.
const AGENT: &str = "claude";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

thread_local! {
    static TEST_LOG_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Owns the per-test diagnostic log and advertises it only when the test fails.
///
/// Keeping each test's complete diagnostic output in a file prevents a failed
/// real refinement loop from flooding the test runner while preserving every
/// byte for diagnosis.
struct TestLogGuard;

impl TestLogGuard {
    fn new(test_name: &str) -> Self {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(&manifest_dir);
        let log_dir = repo_root.join("target/test-logs/unified-e2e");
        std::fs::create_dir_all(&log_dir).expect("create unified E2E test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let path = log_dir.join(format!(
            "spec-writing-from-scratch-{test_name}-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::File::create(&path).expect("create unified E2E test log");
        TEST_LOG_PATH.with(|slot| {
            let previous = slot.replace(Some(path));
            assert!(
                previous.is_none(),
                "a test thread may only own one unified E2E diagnostic log"
            );
        });
        append_test_log(format_args!("unified spec-writing E2E started"));
        Self
    }
}

impl Drop for TestLogGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("{}", test_log_hint());
            }
        }
        TEST_LOG_PATH.with(|slot| {
            slot.replace(None);
        });
    }
}

fn test_log_path() -> PathBuf {
    TEST_LOG_PATH.with(|slot| slot.borrow().clone().expect("test log initialized before use"))
}

fn append_test_log(message: std::fmt::Arguments<'_>) {
    let path = test_log_path();
    let mut log = OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open unified E2E test log for append");
    writeln!(log, "{message}").expect("append unified E2E test log");
}

fn test_log_hint() -> String {
    let path = test_log_path();
    let size = std::fs::metadata(&path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("full diagnostic log: {} ({size} bytes)", path.display())
}

/// Everything this suite needs on the host, or the reason it does not have it.
///
/// `loop_modes_e2e::unavailable_for` is the single definition of that question:
/// the `ah` binary, the `llm-api-proxy` binary that serves the mocked provider,
/// and the real agent CLI the case names. Asking it here rather than
/// re-implementing the probe is what keeps this suite and the matrix from
/// disagreeing about whether an agent is drivable.
///
/// A skip is RECORDED through `ci-skip-tracker` rather than printed: `eprintln!`
/// is disallowed (specs/Logging-Guidelines.md) precisely because a skip
/// that only reaches stderr is invisible to `just test-results`. The previous
/// form of this suite returned SILENTLY when `ah` was missing — on Windows,
/// where its `target/debug/ah` probe never matched the real `ah.exe`, that was
/// every run.
macro_rules! require_host {
    () => {
        match loop_modes_e2e::unavailable_for(AGENT, loop_modes_e2e::Seam::SessionEdit) {
            Some(unavailable) => {
                ci_skip_tracker::record_skipped_test(
                    concat!(module_path!(), "::", line!()),
                    &unavailable.reason(),
                );
                return;
            }
            None => loop_modes_e2e::ah_binary().expect("the `ah` binary is present"),
        }
    };
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/spec-writing-gate")
}

/// Copy a `spec-writing-gate` fixture ledger into place as the ledger for the
/// given input directory. `<input_dir>` is the `--from-features` /
/// `--from-spec` directory; the ledger lands at
/// `<input_dir>/../<ledger_dir>/<input_dir_name>.milestones.org`, exactly
/// where `ah plan`'s gate looks for it.
fn install_ledger(input_dir: &Path, ledger_dir: &str, fixture: &str) {
    std::fs::create_dir_all(input_dir).unwrap();
    let dest = gate_ledger_path(input_dir, ledger_dir);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::copy(fixtures_dir().join(fixture), &dest).unwrap();
}

/// The path `ah plan`'s gate consults for `--from-features`/`--from-spec`
/// `input_dir`: `<input_dir>/../<ledger_dir>/<input_dir_name>.milestones.org`
/// (mirrors `refinement_ledger_path` with `output_dir == input_dir`).
fn gate_ledger_path(input_dir: &Path, ledger_dir: &str) -> PathBuf {
    let parent = input_dir.parent().unwrap();
    let name = input_dir.file_name().unwrap().to_str().unwrap();
    parent.join(ledger_dir).join(format!("{name}.milestones.org"))
}

/// The `spec-writing-gate` fixtures that stand for a ledger whose gate has been
/// PASSED, and are installed by tests that then require `ah plan` to admit them.
///
/// A fixture in this list is a claim about the production gate, so it has to
/// keep satisfying the gate as the gate grows conditions — see
/// [`passed_gate_fixtures_satisfy_every_convergence_floor`].
const PASSED_GATE_FIXTURES: &[&str] = &[
    "features-complete.milestones.org",
    "spec-converged.milestones.org",
];

/// One recorded round of a fixture ledger, in the fields the gate reads.
struct FixtureRound {
    new_must_fix_count: usize,
    contradictions_introduced: usize,
    frame_challenge_open_count: usize,
    /// The DISTINCT reviewers the round recorded, from `:reviewers:`.
    distinct_reviewers: usize,
}

/// Parse the `**** Round N` blocks of a fixture ledger.
///
/// Deliberately independent of `ledger_round_signals`: that one reads a ledger a
/// REAL campaign wrote and reports the four signals those tests assert on, while
/// this one reads a hand-written fixture and needs `:reviewers:` too, which is
/// what the reviewer floor counts.
fn fixture_rounds(fixture: &str) -> Vec<FixtureRound> {
    let body = std::fs::read_to_string(fixtures_dir().join(fixture))
        .unwrap_or_else(|err| panic!("read gate fixture {fixture}: {err}"));
    let mut rounds: Vec<FixtureRound> = Vec::new();
    let number = |line: &str, key: &str| -> Option<usize> {
        line.trim()
            .strip_prefix(key)
            .and_then(|value| value.trim().parse::<usize>().ok())
    };
    for line in body.lines() {
        if line.trim_start().starts_with("**** Round ") {
            rounds.push(FixtureRound {
                new_must_fix_count: 0,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                distinct_reviewers: 0,
            });
            continue;
        }
        let Some(round) = rounds.last_mut() else {
            continue;
        };
        if let Some(value) = number(line, ":new_must_fix_count:") {
            round.new_must_fix_count = value;
        } else if let Some(value) = number(line, ":contradictions_introduced:") {
            round.contradictions_introduced = value;
        } else if let Some(value) = number(line, ":frame_challenge_open_count:") {
            round.frame_challenge_open_count = value;
        } else if let Some(reviewers) = line.trim().strip_prefix(":reviewers:") {
            round.distinct_reviewers = reviewers
                .split(',')
                .map(str::trim)
                .filter(|reviewer| !reviewer.is_empty())
                .collect::<std::collections::BTreeSet<_>>()
                .len();
        }
    }
    rounds
}

/// Every seeded "gate passed" fixture must actually satisfy the production gate.
///
/// The gate is `ah_cli::spec::subsystem_has_converged`, and it is normative
/// rather than incidental: `specs/Spec-Writing.md` §"Convergence,
/// defined" states its clauses, and `ah-domain-types::convergence` is the one
/// home all four callers read them from. A fixture asserting "this ledger is
/// admitted" is therefore a claim about that rule, and it silently stops being
/// one when the rule gains a clause the fixture does not meet.
///
/// That is exactly what happened. Clause 5 — the INERTNESS floor
/// (`MIN_ROUNDS_WITH_FINDINGS`) — landed with M21 and refuses a history in which
/// no round ever recorded a must-fix finding. Both fixtures here were written
/// before it, with `:new_must_fix_count: 0` on every round, so the real `ah
/// plan` correctly refused the ledger the test had installed as PASSED and
/// `e2e_from_scratch_chains_discover_refine_new_refine_plan` failed in its
/// phase-2 assertion — a fixture defect wearing a product defect's clothes,
/// found only by a 140-second real-agent end-to-end run.
///
/// This test is that run's cheap, deterministic replacement: it re-derives every
/// floor from the shared constants, so the next clause added to the gate fails
/// HERE, naming the fixture, instead of surfacing as a mysterious refusal.
#[test]
fn passed_gate_fixtures_satisfy_every_convergence_floor() {
    for fixture in PASSED_GATE_FIXTURES {
        let rounds = fixture_rounds(fixture);
        assert!(
            !rounds.is_empty(),
            "{fixture} records no rounds at all, so it cannot stand for a passed gate"
        );

        // Clause 5 — the inertness floor, over the WHOLE history.
        let rounds_with_findings = rounds
            .iter()
            .filter(|round| round_recorded_a_finding(round.new_must_fix_count))
            .count();
        assert!(
            meets_findings_history_floor(rounds_with_findings),
            "{fixture} records {rounds_with_findings} round(s) with a must-fix finding, below the \
             inertness floor of {MIN_ROUNDS_WITH_FINDINGS}: a ledger whose reviewers never found \
             anything does not converge, so this fixture cannot stand for a passed gate"
        );

        // Clauses 1-4 — read off the tail, exactly as `convergence_signals` does.
        let latest = rounds.last().expect("checked non-empty above");
        assert_eq!(
            latest.contradictions_introduced, 0,
            "{fixture}'s final round introduced a contradiction"
        );
        assert_eq!(
            latest.frame_challenge_open_count, 0,
            "{fixture}'s final round left a frame challenge open"
        );
        assert!(
            meets_reviewer_floor(latest.distinct_reviewers),
            "{fixture}'s final round recorded {} distinct reviewer(s), below the floor of \
             {MIN_CLEAN_INDEPENDENT_REVIEWERS}",
            latest.distinct_reviewers
        );
        let survived = rounds
            .iter()
            .rev()
            .take_while(|round| {
                round_counts_as_survived_re_review(
                    round.new_must_fix_count,
                    round.distinct_reviewers,
                )
            })
            .count();
        assert!(
            meets_survived_re_review_floor(survived),
            "{fixture} ends on a streak of {survived} survived re-review(s), below the floor of \
             {MIN_SURVIVED_RE_REVIEWS}"
        );
    }
}

/// The scenario TEMPLATE the mocked provider serves — the upstream responses
/// this suite's refinement campaigns are answered with.
///
/// A sibling of the loop-mode matrix's `spec-refine-converges.yaml`, and for the
/// same campaign shape; it differs only in naming the document each campaign's
/// apply step edits, because this suite refines two projects in one repository.
fn scenario_template() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/spec-writing-from-scratch.yaml")
}

/// Claude refuses to replace an existing file with `Write` until the session
/// has read it. Keep that real-agent contract explicit in every scripted apply
/// turn; otherwise the provider can return a success sentence after a rejected
/// tool call while the production checkpoint code correctly sees no diff.
#[test]
fn apply_fixture_reads_each_existing_target_before_writing() {
    let _test_log = TestLogGuard::new("apply-fixture-read-before-write");
    append_test_log(format_args!(
        "scenario template: {}",
        scenario_template().display()
    ));
    let source = std::fs::read_to_string(scenario_template()).expect("read scenario template");
    let scenario: ah_scenario_format::Scenario =
        serde_yaml::from_str(&source).expect("parse scenario template");

    let mut apply_writes = 0usize;
    let mut read_call_ids = HashSet::new();
    for (index, event) in scenario.timeline.iter().enumerate() {
        if event.role.as_deref() != Some("apply") {
            continue;
        }
        let ah_scenario_format::TimelineEvent::AgentEdits { agent_edits, .. } = &event.event else {
            continue;
        };
        apply_writes += 1;

        let preceding = index
            .checked_sub(1)
            .and_then(|previous| scenario.timeline.get(previous))
            .expect("every apply write must have a preceding event");
        assert_eq!(
            preceding.role.as_deref(),
            Some("apply"),
            "the read immediately before an apply write must belong to the apply session"
        );
        let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } =
            &preceding.event
        else {
            panic!("every apply write must be immediately preceded by a real agent tool read");
        };
        assert_eq!(
            agent_tool_use.tool_name, "readFile",
            "every apply write must be immediately preceded by readFile"
        );
        assert_eq!(
            agent_tool_use.status.as_deref(),
            Some("ok"),
            "the scripted read must require a successful real tool result"
        );
        assert!(
            agent_tool_use.result.is_some(),
            "the scripted read must declare its expected successful result"
        );
        let call_id = agent_tool_use
            .tool_call_id
            .as_deref()
            .expect("every apply read must have a stable tool call id");
        assert!(
            read_call_ids.insert(call_id),
            "apply read tool call ids must be unique after YAML alias expansion: {call_id}"
        );
        let read_path = agent_tool_use
            .args
            .get("path")
            .and_then(serde_yaml::Value::as_str)
            .expect("apply readFile path");

        let ah_scenario_format::AgentEditsData::Extended(edits) = agent_edits else {
            panic!("apply writes must use the extended file-edit form");
        };
        assert!(
            !edits.files.is_empty(),
            "each scripted apply write must edit at least one file"
        );
        for edit in &edits.files {
            assert_eq!(
                edit.path, read_path,
                "the apply session must read the same existing file it writes"
            );
        }
    }

    assert!(
        apply_writes > 0,
        "the scenario must exercise a real apply write"
    );
    append_test_log(format_args!(
        "verified {apply_writes} unique successful read-before-write apply turns"
    ));
}

/// Resolve the template's `__TARGET_DOC__` for one campaign and write the result
/// beside that campaign's request log.
///
/// The substituted value is the document the apply step edits, as a path
/// relative to the apply SESSION's working directory — the proxy hands Claude
/// the scenario's path verbatim, so that is the directory the real agent
/// resolves it against. It differs per campaign and nothing in the apply prompt
/// distinguishes them (it names only `Architecture.md`), so it is supplied here
/// rather than matched on there.
///
/// Written into the campaign's own evidence directory, so a failure leaves the
/// exact scenario that ran next to the exact traffic it produced.
fn scenario_for(target_doc: &str, evidence: &Path) -> PathBuf {
    let template = std::fs::read_to_string(scenario_template()).unwrap_or_else(|error| {
        panic!(
            "read the scenario template {}: {error:#}",
            scenario_template().display()
        )
    });
    assert!(
        template.contains("__TARGET_DOC__"),
        "the scenario template must carry the `__TARGET_DOC__` placeholder this suite substitutes"
    );
    // Forward slashes: the value lands in a YAML scalar, and a Windows path
    // separator there would be read as an escape.
    let resolved = template.replace("__TARGET_DOC__", &target_doc.replace('\\', "/"));
    let path = evidence.join("scenario.yaml");
    std::fs::write(&path, resolved).expect("write the campaign's resolved scenario");
    path
}

/// A monotonic-enough suffix for a per-campaign path or IPC name.
fn nonce() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock predates Unix epoch")
        .as_nanos()
}

/// Where a campaign's mocked provider writes its request log, beside the test's
/// own diagnostic log so a failure has both halves of the story in one place.
fn evidence_dir(label: &str) -> PathBuf {
    let log = test_log_path();
    let dir = log.with_extension("").join(label);
    std::fs::create_dir_all(&dir).expect("create the campaign's evidence directory");
    dir
}

/// The mocked LLM provider one refinement campaign runs against, plus the
/// isolated home the real agent runs inside.
///
/// One per CAMPAIGN, not one per test. Every role in a scenario holds its own
/// playback cursor, so a second campaign sharing a server would resume where the
/// first left off and be answered with the wrong round's review. A fresh server
/// per campaign is the same isolation the scripted shim used to get from a
/// per-campaign counter directory, expressed at the provider seam instead.
struct Campaign {
    proxy: LlmProxy,
    /// This campaign's agent home. The real `claude` binary writes a real
    /// session transcript, and it writes it HERE rather than into the
    /// developer's `~/.claude/projects/`.
    agent_home: TempDir,
    ah_home: TempDir,
    socket_dir: TempDir,
    ipc_id: String,
}

impl Campaign {
    /// Start a mocked provider for one campaign.
    ///
    /// `session_cwd` is the directory the campaign's apply SESSION runs in, and
    /// `target_doc` is the document it edits, named relative to that directory —
    /// the two together are what the scenario's `__TARGET_DOC__` resolves to and
    /// what the server resolves a workspace-relative path against. They are
    /// supplied per campaign because the apply prompt names only
    /// `Architecture.md` and carries nothing that says which project asked, so
    /// no role matcher inside the scenario could separate them.
    ///
    /// Without a workspace root at all, an editing agent whose tool contract
    /// needs an absolute path would have its edit resolved against the server's
    /// own working directory — under `cargo nextest`, the source tree.
    fn start(session_cwd: &Path, target_doc: &str, label: &str) -> Self {
        let evidence = evidence_dir(label);
        let scenario = scenario_for(target_doc, &evidence);
        let proxy =
            LlmProxy::start(&scenario, AGENT, &evidence, session_cwd).unwrap_or_else(|error| {
                append_test_log(format_args!("mock provider failed to start: {error:#}"));
                panic!("start the mocked LLM provider; {}", test_log_hint());
            });
        append_test_log(format_args!(
            "\n=== mocked provider for {label} ===\nroot: {}\nrequest log: {}\nscenario: {}\n\
             session cwd: {}\ntarget doc: {target_doc}",
            proxy.root_url(),
            proxy.request_log_path().display(),
            scenario.display(),
            session_cwd.display()
        ));
        Self {
            proxy,
            agent_home: TempDir::new().unwrap(),
            ah_home: TempDir::new().unwrap(),
            socket_dir: TempDir::new().unwrap(),
            ipc_id: format!("unified-{}-{}", std::process::id(), nonce()),
        }
    }

    /// The environment a child `ah` runs with: this campaign's mocked provider,
    /// a placeholder in place of every credential a supported agent would
    /// accept, and an agent home that is this campaign's rather than the
    /// developer's.
    ///
    /// `loop_modes_e2e::hermetic_agent_env` is the one definition of that fence.
    /// Re-deriving it here would be a second place for it to develop a hole, and
    /// the hole it closes is silent: a run that succeeds, against the real
    /// provider, on someone's real plan.
    fn env(&self) -> std::collections::HashMap<String, String> {
        loop_modes_e2e::hermetic_agent_env(
            AGENT,
            self.proxy.root_url(),
            self.agent_home.path(),
            self.ah_home.path(),
            self.socket_dir.path(),
            &self.ipc_id,
        )
    }

    /// Fail unless this campaign's LLM traffic actually reached the mock, and
    /// reached it as the real agent.
    ///
    /// The fence has two halves. The first is the pinning above, which makes a
    /// misrouted request unable to authenticate anywhere real. The second is
    /// this: a campaign that produced NO upstream request did not talk to the
    /// mock, and the only other thing it could have talked to is a real
    /// provider — so silence is a failure rather than a pass.
    fn assert_llm_traffic_was_mocked(&self) {
        let requests = loop_modes_e2e::proxy::read_request_log(self.proxy.request_log_path());
        assert!(
            !requests.is_empty(),
            "no LLM request reached the mock provider. A campaign that reached the agent but \
             produced no upstream traffic either never called the model or called a different \
             endpoint; neither may pass.\n--- provider log ---\n{}\n{}",
            self.proxy.server_log(),
            test_log_hint(),
        );
        // …and it was the real `claude` binary that sent it. The whole point of
        // this conversion is that the AGENT is no longer scripted, and the wire
        // shape is the evidence: `claude --print` POSTs the Anthropic Messages
        // API. A stand-in that answered the prompt itself leaves this empty.
        let dialects: Vec<&str> = requests.iter().map(|request| request.dialect()).collect();
        assert!(
            dialects.contains(&"anthropic"),
            "the real `claude` CLI must have spoken the Anthropic Messages API upstream; \
             dialects seen: {dialects:?}; {}",
            test_log_hint(),
        );
    }
}

/// Run the real `ah` binary inside `campaign`'s fence and return
/// `(stdout, stderr, ok)`.
fn run_ah(ah: &Path, campaign: &Campaign, cwd: &Path, args: &[&str]) -> (String, String, bool) {
    append_test_log(format_args!(
        "\n=== ah {args:?} ===\ncwd: {}\nprovider: {}",
        cwd.display(),
        campaign.proxy.root_url()
    ));
    let mut command = std::process::Command::new(ah);
    command.args(args).current_dir(cwd);
    for (name, value) in campaign.env() {
        command.env(name, value);
    }
    let output = command.reliable_output().unwrap_or_else(|error| {
        append_test_log(format_args!("spawn error: {error:#}"));
        panic!("failed to run ah; {}", test_log_hint());
    });
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    append_test_log(format_args!(
        "status: {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n=== end ah ===",
        output.status
    ));
    (stdout, stderr, output.status.success())
}

/// Drive the REAL `ah research refine` / `ah spec refine` binary all the way to
/// its convergence/completeness GATE and return the path the binary wrote the
/// ledger to. Everything but the provider's responses runs for real: provider
/// discovery selects the real on-PATH `claude` agent, the loop runs real bundle
/// → review → triage → apply → consolidate rounds, writes the REAL
/// `.milestones.org` ledger, makes REAL git checkpoint commits, and STOPS
/// exactly when the four-signal gate is satisfied.
///
/// The campaign gets its OWN mocked provider — see [`Campaign`] — so its
/// scenario cursors start at round one no matter what ran before it.
///
/// The loop runs `--until-converged true` (no `--rounds` cap): the scenario has
/// the `claude:alpha` lens raise a real finding for its first two reviews then
/// go clean, and `claude:beta` clean throughout, so the loop takes 2 dirty
/// rounds (new-gap 1,1) + 2 clean re-sweeps (0,0) to reach the gate.
///
/// `subcommand` is `"research"` or `"spec"`; `ledger_dir` is the matching
/// `.feature-discovery` / `.spec-refinement` root. Now that refine and the plan
/// gate agree on `<project_dir>/../<ledger_dir>/` (fix 6416515e6), the ledger the
/// binary writes IS the path the plan gate later reads — no relocation shim.
fn drive_real_refine_to_gate(
    ah: &Path,
    label: &str,
    repo_root: &Path,
    output_dir_rel: &str,
    project_name: &str,
    ledger_dir: &str,
) -> PathBuf {
    let is_research = ledger_dir == ".feature-discovery";
    let subcommand = if is_research { "research" } else { "spec" };
    // `ah research refine` names the reviewer-diversity flag `--facets`; the
    // `ah spec refine` analogue is `--reviewers`. Both facets resolve to the same
    // on-PATH `claude` agent but carry distinct perspective keys, so the loop
    // counts two independent reviewers.
    let reviewer_flag = if is_research {
        "--facets"
    } else {
        "--reviewers"
    };
    // Research and spec refinement intentionally share the same convergence
    // vocabulary so callers can drive either loop through the plan gate.
    let until_flag = "--until-converged";
    // Where the apply session runs, and what its edit is named relative to.
    //
    // The two loops NO LONGER differ, and that is M26: `ah research refine` and
    // `ah spec refine` are one engine (`ah-lib/loops/refinement.ts`) told apart
    // by `--domain`, so both run their apply session at the REPOSITORY ROOT and
    // both name the document `<output-dir>/<project>/Architecture.md` — the same
    // convention the loop-mode matrix's own spec-refine scenario uses.
    //
    // Before the port, research ran its apply session in the PROJECT directory
    // and named the document `Architecture.md`; a research campaign that still
    // did would edit a file at the repository root, leave the real document
    // untouched, and record rounds with no checkpoint commit — which is exactly
    // what the `checkpoints >= 2` assertion below catches.
    let session_cwd = repo_root.to_path_buf();
    let target_doc = format!("{output_dir_rel}/{project_name}/Architecture.md");
    let campaign = Campaign::start(&session_cwd, &target_doc, label);
    let (_out, _err, ok) = run_ah(
        ah,
        &campaign,
        repo_root,
        &[
            subcommand,
            "refine",
            "--loop",
            "rigid",
            "--only-agents",
            "--project-name",
            project_name,
            "--output-dir",
            output_dir_rel,
            reviewer_flag,
            "claude:alpha,claude:beta",
            // Drive the campaign to the gate, not a fixed round count.
            until_flag,
            "true",
        ],
    );
    // The real binary roots the ledger at `<output_dir_rel>/<project>/../<ledger_dir>`
    // = `<output_dir_rel>/<ledger_dir>`.
    let ledger = repo_root
        .join(output_dir_rel)
        .join(ledger_dir)
        .join(format!("{project_name}.milestones.org"));
    // Asserted before the exit code, because a campaign that never reached the
    // mock says WHY the run failed and a bare non-zero exit does not.
    campaign.assert_llm_traffic_was_mocked();
    assert!(
        ok,
        "the REAL `ah {subcommand} refine` loop must run to its gate and exit 0 \
         (only the LLM provider was mocked); {}\n--- provider log ---\n{}",
        test_log_hint(),
        campaign.proxy.server_log(),
    );
    assert!(
        ledger.exists(),
        "the REAL `ah {subcommand} refine` binary must have written its ledger at {} \
         (only the LLM provider was mocked); {}",
        ledger.display(),
        test_log_hint(),
    );

    // Enforce that this is genuinely the real writer's output, not a copied
    // fixture: the writer stamps `:generated_by: ah <cmd> refine` and titles the
    // ledger with the domain heading. If either drifts, the "real, not fixture"
    // claim is false and this should fail loudly.
    let body = std::fs::read_to_string(&ledger).unwrap();
    append_test_log(format_args!(
        "\n=== ledger {} ===\n{body}\n=== end ledger ===",
        ledger.display()
    ));
    assert!(
        body.contains(&format!(":generated_by: ah {subcommand} refine")),
        "the ledger the binary wrote must carry the real writer's \
         `:generated_by: ah {subcommand} refine` stamp; {}",
        test_log_hint(),
    );
    let expected_title = if is_research {
        "Feature Discovery Coverage Ledger"
    } else {
        "Spec Refinement Ledger"
    };
    assert!(
        body.contains(expected_title),
        "the real ledger must carry the `{expected_title}` title; {}",
        test_log_hint(),
    );
    ledger
}

/// Drive the REAL `ah plan refine` binary to its coherence gate — M26's third
/// domain, through the SAME engine the two campaigns above run.
///
/// Kept beside `drive_real_refine_to_gate` rather than folded into it because
/// the plan front-end's surface genuinely differs: it names the plan FILE with
/// `--output` and derives `output_dir`/`project_name` from it, where the other
/// two are given both directly. Everything BELOW the front-end is identical,
/// which is the property this exists to demonstrate: same loop script, same
/// round, same guardrails, same durable writer, same mocked scenario — only
/// `--domain=plan` and `.plan-refinement` differ.
fn drive_real_plan_refine_to_gate(
    ah: &Path,
    label: &str,
    repo_root: &Path,
    output_dir_rel: &str,
    project_name: &str,
) -> PathBuf {
    // `ah plan refine --output <specs/product.milestones.org>` resolves the
    // campaign's documents to `<output_dir_rel>/<project_name>/`, exactly where
    // the spec campaign's live, so the apply session's target is named the same
    // way and the SAME scenario answers it.
    let plan_file = repo_root.join(output_dir_rel).join(format!("{project_name}.milestones.org"));
    let target_doc = format!("{output_dir_rel}/{project_name}/Architecture.md");
    let campaign = Campaign::start(repo_root, &target_doc, label);
    let (_out, _err, ok) = run_ah(
        ah,
        &campaign,
        repo_root,
        &[
            "plan",
            "refine",
            "--loop",
            "rigid",
            "--only-agents",
            "--output",
            plan_file.to_str().unwrap(),
            "--reviewers",
            "claude:alpha,claude:beta",
            "--until-converged",
            "true",
        ],
    );
    let ledger = repo_root
        .join(output_dir_rel)
        .join(".plan-refinement")
        .join(format!("{project_name}.milestones.org"));
    campaign.assert_llm_traffic_was_mocked();
    assert!(
        ok,
        "the REAL `ah plan refine` loop must run to its gate and exit 0 \
         (only the LLM provider was mocked); {}\n--- provider log ---\n{}",
        test_log_hint(),
        campaign.proxy.server_log(),
    );
    assert!(
        ledger.exists(),
        "the REAL `ah plan refine` binary must have written its ledger at {}; {}",
        ledger.display(),
        test_log_hint(),
    );
    let body = std::fs::read_to_string(&ledger).unwrap();
    append_test_log(format_args!(
        "\n=== ledger {} ===\n{body}\n=== end ledger ===",
        ledger.display()
    ));
    assert!(
        body.contains(":generated_by: ah plan refine"),
        "the ledger must carry the real writer's plan-domain stamp; {}",
        test_log_hint(),
    );
    assert!(
        body.contains("Plan Refinement Ledger"),
        "the real ledger must carry the `Plan Refinement Ledger` title; {}",
        test_log_hint(),
    );
    ledger
}

/// Round signals accumulated while parsing, before every field has been seen.
type PartialRoundSignals = Option<(Option<usize>, Option<usize>, Option<usize>, Option<usize>)>;

/// The `:PROPERTIES:` values of every `**** Round N` block for the (single)
/// subsystem in a real refinement ledger, in round order. Each tuple is
/// `(new_must_fix_count, contradictions_introduced, frame_challenge_open_count,
/// rounds_since_new_must_fix)`.
fn ledger_round_signals(ledger: &Path) -> Vec<(usize, usize, usize, usize)> {
    let body = std::fs::read_to_string(ledger).unwrap();
    let mut rounds = Vec::new();
    let mut cur: PartialRoundSignals = None;
    let field = |line: &str, key: &str| -> Option<usize> {
        line.trim().strip_prefix(key).and_then(|v| v.trim().parse::<usize>().ok())
    };
    let flush = |cur: &mut PartialRoundSignals, rounds: &mut Vec<(usize, usize, usize, usize)>| {
        if let Some((Some(a), Some(b), Some(c), Some(d))) = cur.take() {
            rounds.push((a, b, c, d));
        }
    };
    for line in body.lines() {
        if line.trim_start().starts_with("**** Round ") {
            flush(&mut cur, &mut rounds);
            cur = Some((None, None, None, None));
        } else if let Some(state) = cur.as_mut() {
            if let Some(v) = field(line, ":new_must_fix_count:") {
                state.0 = Some(v);
            } else if let Some(v) = field(line, ":contradictions_introduced:") {
                state.1 = Some(v);
            } else if let Some(v) = field(line, ":frame_challenge_open_count:") {
                state.2 = Some(v);
            } else if let Some(v) = field(line, ":rounds_since_new_must_fix:") {
                state.3 = Some(v);
            }
        }
    }
    flush(&mut cur, &mut rounds);
    rounds
}

/// Assert that a REAL ledger the refine loop wrote shows the subsystem at its
/// four-signal convergence gate, driven to a real STOP:
///   1. `clean_independent_reviewers >= 2` — the last round's two distinct
///      reviewers each surfaced no new must-fix (both facets clean);
///   2. `contradictions_introduced == 0` on the last round;
///   3. `frame_challenge_open_count == 0` on the last round;
///   4. `survived_re_reviews >= 2` — at least two consecutive clean re-sweeps.
///
/// It also asserts the durable subsystem milestone is marked completed and that
/// the recorded per-round new-gap sequence is exactly (1,1,0,0) — proving the
/// stop is gate-driven, not a mere sweep/round cap.
fn assert_ledger_at_gate(ledger: &Path) {
    let body = std::fs::read_to_string(ledger).unwrap();
    append_test_log(format_args!(
        "\n=== gate ledger {} ===\n{body}\n=== end gate ledger ===",
        ledger.display()
    ));
    let signals = ledger_round_signals(ledger);
    assert!(
        signals.len() >= 2,
        "the real loop must record at least two rounds before the gate; {}",
        test_log_hint(),
    );

    // Per-round new-gap counts: two rounds that raised a real finding, then two
    // clean re-sweeps. This is the (1,1,0,0) shape, not a sweep count.
    let new_gaps: Vec<usize> = signals.iter().map(|s| s.0).collect();
    assert_eq!(
        new_gaps,
        vec![1, 1, 0, 0],
        "the real loop must record new-gap counts (1,1,0,0): two dirty rounds \
         then two clean re-sweeps; {}",
        test_log_hint(),
    );

    let last = *signals.last().unwrap();
    // Signal 2: last round introduced zero contradictions.
    assert_eq!(
        last.1,
        0,
        "gate signal 2: the last real round must introduce zero contradictions; {}",
        test_log_hint(),
    );
    // Signal 3: frame-challenge lens empty on the last round.
    assert_eq!(
        last.2,
        0,
        "gate signal 3: the last real round must have an empty frame-challenge lens; {}",
        test_log_hint(),
    );
    // Signal 4: >= 2 clean re-reviews survived (rounds_since_new_must_fix).
    assert!(
        last.3 >= 2,
        "gate signal 4: the last real round must show >= 2 survived re-reviews \
         (got {}); {}",
        last.3,
        test_log_hint(),
    );
    // Signal 1: two distinct clean reviewers on the last round. The last round
    // had zero new must-fix (asserted above) and lists two distinct reviewers.
    assert!(
        body.contains(":latest_new_must_fix_count: 0"),
        "gate signal 1 precondition: the latest round must be clean; {}",
        test_log_hint(),
    );
    assert!(
        body.contains(":latest_reviewers: claude:alpha, claude:beta")
            || body.contains(":latest_reviewers: claude:beta, claude:alpha"),
        "gate signal 1: the latest round must list two distinct clean reviewers; {}",
        test_log_hint(),
    );
    // The durable subsystem milestone reached the converged terminal state.
    assert!(
        body.contains(":latest_convergence_verdict: converged"),
        "the real ledger must mark the subsystem converged at the gate; {}",
        test_log_hint(),
    );
    // Real per-round git checkpoints exist for both dirty rounds, while each
    // clean re-review explicitly records `none`.
    let checkpoints: Vec<&str> = body
        .lines()
        .filter_map(|line| line.trim().strip_prefix(":checkpoint_commit:").map(str::trim))
        .collect();
    assert_eq!(
        checkpoints.len(),
        signals.len(),
        "every recorded round must carry exactly one checkpoint field; {}",
        test_log_hint(),
    );
    let mut dirty_checkpoints = 0usize;
    for (round_index, (signal, checkpoint)) in signals.iter().zip(checkpoints).enumerate() {
        if signal.0 == 0 {
            assert_eq!(
                checkpoint,
                "none",
                "clean round {} must not create a checkpoint commit; {}",
                round_index + 1,
                test_log_hint(),
            );
        } else {
            assert!(
                !checkpoint.is_empty() && checkpoint != "none",
                "dirty round {} must carry a real git checkpoint commit; {}",
                round_index + 1,
                test_log_hint(),
            );
            dirty_checkpoints += 1;
        }
    }
    assert!(
        dirty_checkpoints >= 2,
        "the two dirty rounds must each carry a real git checkpoint commit; {}",
        test_log_hint(),
    );
}

/// Run `ah plan` (non-dry-run) against the given input dirs and return
/// `(stdout, stderr)`.
///
/// `ah plan` is run with no usable credential or provider endpoint. Provider
/// discovery may still select installed CLIs and let them fail locally, so the
/// stable proceed boundary is the planner's start line, emitted after the gate
/// check and before provider execution. Refusal cases never reach that line.
///
/// This is the one place in the suite that must NOT be handed the mocked
/// provider: pointing `AH_DEFAULT_LLM_PROVIDER_URL` at it is exactly what makes
/// discovery treat an agent as usable (`AgentAuthPolicy::ProvidedByProxy`). The
/// fence is therefore built the other way round — by emptying credentials and
/// pinning every provider endpoint to a closed loopback port.
fn run_plan(ah: &Path, features_dir: &Path, spec_dir: &Path) -> (String, String) {
    // An empty home keeps a developer's real agent credentials out of the run,
    // and a dead endpoint for every agent ensures an installed CLI selected by
    // discovery still cannot reach a real provider.
    //
    // The PATH is left alone, deliberately. The previous form replaced it with
    // `/usr/bin:/bin:/usr/local/bin`, which is one meaningless entry on Windows
    // and, once this suite began running there, took Node.js with it: `ah plan`
    // needs a Node interpreter to reach its own gate, so the command failed
    // before the gate ran and the refusal this call asserts could never be
    // printed. Reachability is fenced by credentials and endpoints instead of by
    // hiding the binaries, which is the same fence the campaigns above use.
    let clean_home = TempDir::new().unwrap();
    /// An endpoint nothing listens on. A connection is refused immediately, so a
    /// launched agent fails fast rather than reaching anything real.
    const DEAD_ENDPOINT: &str = "http://127.0.0.1:1";
    let repo_root = features_dir
        .parent()
        .and_then(Path::parent)
        .expect("features directory must be <repo>/specs/features");
    let output_path = repo_root.join("task-management-app-from-scratch.milestones.org");
    append_test_log(format_args!(
        "\n=== ah plan ===\nfeatures: {}\nspec: {}\noutput: {}",
        features_dir.display(),
        spec_dir.display(),
        output_path.display()
    ));
    let output = std::process::Command::new(ah)
        .arg("plan")
        .arg("--from-features")
        .arg(features_dir)
        .arg("--from-spec")
        .arg(spec_dir)
        .arg("--output")
        .arg(&output_path)
        // Force local-agent selection, never a browser-login network path.
        .arg("--only-agents")
        .arg("Build a task management app from scratch")
        .current_dir(repo_root)
        .env("HOME", clean_home.path())
        // `HOME` alone does not move an agent's home on Windows, and this suite
        // now runs there.
        .env("USERPROFILE", clean_home.path())
        .env("XDG_CONFIG_HOME", clean_home.path().join(".config"))
        .env("CLAUDE_CONFIG_DIR", clean_home.path().join(".claude"))
        .env("CODEX_HOME", clean_home.path().join(".codex"))
        // Every credential an agent would accept, not only the primary one:
        // Claude Code takes a subscription token from `ANTHROPIC_AUTH_TOKEN` or
        // `CLAUDE_CODE_OAUTH_TOKEN` INSTEAD of an API key, and Gemini takes
        // `GOOGLE_API_KEY` as an alias — so removing `ANTHROPIC_API_KEY` alone
        // leaves a developer with a subscription fully authenticated, an agent
        // "available", and this assertion silently inverted.
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("OPENAI_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        // …and no injected provider, because configuring one makes discovery
        // treat an agent as authenticated without local credentials
        // (`AgentAuthPolicy::ProvidedByProxy`).
        .env_remove("AH_DEFAULT_LLM_PROVIDER_URL")
        .env_remove("AH_DEFAULT_LLM_PROVIDER_MODEL")
        // Each agent's own base URL points at a closed port. Discovery may select
        // an installed CLI; if it does, execution fails locally rather than
        // reaching a real provider.
        .env("ANTHROPIC_BASE_URL", DEAD_ENDPOINT)
        .env("OPENAI_BASE_URL", DEAD_ENDPOINT)
        .env("OPENAI_API_BASE", DEAD_ENDPOINT)
        .env("CODEX_API_BASE", DEAD_ENDPOINT)
        .env("COPILOT_PROVIDER_BASE_URL", DEAD_ENDPOINT)
        .env("GOOGLE_GEMINI_BASE_URL", DEAD_ENDPOINT)
        .env("AMP_URL", DEAD_ENDPOINT)
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .reliable_output()
        .unwrap_or_else(|error| {
            append_test_log(format_args!("spawn error: {error:#}"));
            panic!("failed to run ah plan; {}", test_log_hint());
        });
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    append_test_log(format_args!(
        "status: {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n=== end ah plan ===",
        output.status
    ));
    (stdout, stderr)
}

const REFUSAL_MARKER: &str = "refuses to enter the planning phase";
/// The per-gate detail bullet lines (distinct from the generic remediation
/// help text, which always mentions both `refine` commands).
const COMPLETENESS_UNMET: &str = "has not passed its completeness gate";
const CONVERGENCE_UNMET: &str = "has not passed its convergence gate";

// ---------------------------------------------------------------------------
// Real-binary sub-phase: drive BOTH loops to their gates for real, then prove
// `ah plan` refuses mid-flight and proceeds only off the real passed ledgers.
// ---------------------------------------------------------------------------

/// Seed a git repo whose `specs/features` and `specs/product` project dirs each
/// carry a single `Architecture.md` (the doc the apply session rewrites and the
/// review/triage findings cite). The refine machinery infers the repo root and
/// expects a real git repo.
fn seed_real_repo(repo: &Path) -> (PathBuf, PathBuf) {
    assert!(git(repo, &["init", "-q"]));
    assert!(git(repo, &["config", "user.email", "e2e@ah.test"]));
    assert!(git(repo, &["config", "user.name", "AH E2E"]));

    let features_dir = repo.join("specs/features");
    let spec_dir = repo.join("specs/product");
    std::fs::create_dir_all(&features_dir).unwrap();
    std::fs::create_dir_all(&spec_dir).unwrap();
    let seed = "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n";
    std::fs::write(features_dir.join("Architecture.md"), seed).unwrap();
    std::fs::write(spec_dir.join("Architecture.md"), seed).unwrap();
    assert!(git(repo, &["add", "-A"]));
    assert!(git(repo, &["commit", "-qm", "seed"]));
    (features_dir, spec_dir)
}

/// REAL refusal sub-phase: drive the research loop fully to its gate but leave
/// the spec loop only bootstrapped (a single capped round → un-converged), then
/// prove the REAL `ah plan` gate refuses on the REAL not-yet-passed spec ledger
/// naming the spec convergence gate (features passed). No fixtures.
fn assert_real_plan_refuses_while_spec_not_passed(ah: &Path) {
    let ws = TempDir::new().unwrap();
    let repo = ws.path();
    let (features_dir, spec_dir) = seed_real_repo(repo);

    let features_ledger = drive_real_refine_to_gate(
        ah,
        "refuse-features",
        repo,
        "specs",
        "features",
        ".feature-discovery",
    );
    assert_ledger_at_gate(&features_ledger);

    // Bootstrap the spec ledger with a single capped round → un-converged. Its
    // own mocked provider, like every other campaign here: one round of a fresh
    // scenario is round ONE, not whatever turn the previous campaign left.
    let bootstrap = Campaign::start(
        repo,
        "specs/product/Architecture.md",
        "refuse-spec-bootstrap",
    );
    let (_o, _e, _ok) = run_ah(
        ah,
        &bootstrap,
        repo,
        &[
            "spec",
            "refine",
            "--loop",
            "rigid",
            "--only-agents",
            "--project-name",
            "product",
            "--output-dir",
            "specs",
            "--reviewers",
            "claude:alpha,claude:beta",
            "--until-converged",
            "false",
            "--rounds",
            "1",
        ],
    );
    let spec_ledger = repo.join("specs/.spec-refinement/product.milestones.org");
    assert!(
        spec_ledger.exists(),
        "the real spec refine bootstrap must have written a ledger"
    );
    assert!(
        !ledger_is_converged(&spec_ledger),
        "the single-round bootstrap must leave the spec ledger un-converged"
    );

    let (out, err) = run_plan(ah, &features_dir, &spec_dir);
    let combined = format!("{out}{err}");
    assert!(
        combined.contains(REFUSAL_MARKER),
        "the REAL plan gate must refuse against the REAL (not-yet-passed) spec ledger \
         the `ah` binary wrote — features passed, spec not; {}",
        test_log_hint(),
    );
    assert!(
        combined.contains(CONVERGENCE_UNMET),
        "the refusal must name the (spec) convergence gate as unmet; {}",
        test_log_hint(),
    );
    assert!(
        !combined.contains(COMPLETENESS_UNMET),
        "the features completeness gate passed for real and must NOT be reported unmet; {}",
        test_log_hint(),
    );
}

/// The deliverable: drive BOTH refine loops all the way to their gates through
/// the real binary (only the LLM provider mocked), assert each REAL ledger shows
/// the four-signal gate satisfied with the (1,1,0,0) new-gap shape, and prove
/// `ah plan` PROCEEDS off the two real passed ledgers — no seeded fixtures for
/// the passed states, no relocation shim.
fn assert_real_binary_drives_loops_to_gate_then_plan_proceeds(ah: &Path) {
    let ws = TempDir::new().unwrap();
    let repo = ws.path();
    let (features_dir, spec_dir) = seed_real_repo(repo);

    // Drive the REAL research (completeness) loop to its gate. Each loop gets its
    // own mocked provider so their scenario cursors are independent.
    let features_ledger = drive_real_refine_to_gate(
        ah,
        "proceed-features",
        repo,
        "specs",
        "features",
        ".feature-discovery",
    );
    assert_ledger_at_gate(&features_ledger);

    // Drive the REAL spec (convergence) loop to its gate.
    let spec_ledger = drive_real_refine_to_gate(
        ah,
        "proceed-spec",
        repo,
        "specs",
        "product",
        ".spec-refinement",
    );
    assert_ledger_at_gate(&spec_ledger);

    // Both real ledgers now show passed → the REAL `ah plan` gate must PROCEED.
    // Assert the planner's own post-gate start message and its temp-repo output,
    // rather than incidental wording from provider discovery or execution.
    let (out, err) = run_plan(ah, &features_dir, &spec_dir);
    let combined = format!("{out}{err}");
    assert!(
        !combined.contains(REFUSAL_MARKER),
        "with BOTH real ledgers passed, ah plan must NOT refuse the gate; {}",
        test_log_hint(),
    );
    let output_path = repo.join("task-management-app-from-scratch.milestones.org");
    let planner_start = format!("Planning 5 milestone(s) into {}", output_path.display());
    assert!(
        out.lines().any(|line| line == planner_start),
        "with the gate cleared off the real passed ledgers, ah plan must enter planning for the \
         temp-repo output; {}",
        test_log_hint(),
    );
}

/// Whether the real refinement-ledger writer's output shows the subsystem
/// converged (mirrors `refinement_ledger_fully_converged`'s terminal marker).
fn ledger_is_converged(ledger: &Path) -> bool {
    std::fs::read_to_string(ledger)
        .map(|b| b.contains(":latest_convergence_verdict: converged"))
        .unwrap_or(false)
}

fn git(cwd: &Path, args: &[&str]) -> bool {
    append_test_log(format_args!(
        "\n=== git {args:?} ===\ncwd: {}",
        cwd.display()
    ));
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .reliable_output()
        .unwrap_or_else(|error| {
            append_test_log(format_args!("spawn error: {error:#}"));
            panic!("failed to run git; {}", test_log_hint());
        });
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    append_test_log(format_args!(
        "status: {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n=== end git ===",
        output.status
    ));
    output.status.success()
}

// ---------------------------------------------------------------------------
// The end-to-end test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_from_scratch_chains_discover_refine_new_refine_plan() {
    let _test_log = TestLogGuard::new("from-scratch-chain");
    // The `ah` binary, the `llm-api-proxy` that serves the mocked provider, and
    // the real `claude` CLI. Each campaign starts its own provider below.
    let ah = require_host!();

    // --- REAL refusal sub-phase -------------------------------------------
    // Drive the research loop fully to its gate for real, leave the spec loop
    // only bootstrapped, and prove the REAL plan gate refuses on the REAL
    // not-yet-passed spec ledger (naming the spec convergence gate). No fixtures.
    assert_real_plan_refuses_while_spec_not_passed(&ah);

    // --- Fixture sub-phases: exercise BOTH per-gate refusal detail messages -
    // These reuse the `spec-writing-gate` fixtures purely to pin the exact
    // per-gate wording of the refusal (completeness-unmet vs convergence-unmet)
    // in a directory whose ledgers we can flip independently — the REAL
    // refuse/proceed decisions are covered by the real sub-phases above/below.
    let ws = TempDir::new().unwrap();
    let specs = ws.path().join("specs");
    let features_dir = specs.join("features");
    let spec_dir = specs.join("product");

    // Phase 1: research completeness NOT reached → refusal names it.
    install_ledger(
        &features_dir,
        ".feature-discovery",
        "features-incomplete.milestones.org",
    );
    install_ledger(
        &spec_dir,
        ".spec-refinement",
        "spec-unconverged.milestones.org",
    );
    let (out1, err1) = run_plan(&ah, &features_dir, &spec_dir);
    let combined1 = format!("{out1}{err1}");
    assert!(
        combined1.contains(REFUSAL_MARKER),
        "before the completeness gate passes, ah plan must refuse to enter planning; {}",
        test_log_hint(),
    );
    assert!(
        combined1.contains(COMPLETENESS_UNMET),
        "the refusal must report the (research) completeness gate as unmet; {}",
        test_log_hint(),
    );

    // Phase 2: research complete, spec NOT converged → refusal names the spec gate.
    install_ledger(
        &features_dir,
        ".feature-discovery",
        "features-complete.milestones.org",
    );
    let (out2, err2) = run_plan(&ah, &features_dir, &spec_dir);
    let combined2 = format!("{out2}{err2}");
    assert!(
        combined2.contains(REFUSAL_MARKER),
        "with the spec suite not yet converged, ah plan must still refuse; {}",
        test_log_hint(),
    );
    assert!(
        combined2.contains(CONVERGENCE_UNMET),
        "the phase-2 refusal must report the (spec) convergence gate as unmet; {}",
        test_log_hint(),
    );
    assert!(
        !combined2.contains(COMPLETENESS_UNMET),
        "the completeness gate is satisfied in phase 2 and must NOT be reported \
         as unmet (the generic remediation help text is not a per-gate detail); {}",
        test_log_hint(),
    );

    // --- REAL proceed sub-phase (the deliverable) -------------------------
    // Drive BOTH refine loops all the way to their four-signal gates through the
    // real binary (only the LLM provider mocked), assert each REAL ledger is at
    // the gate with the (1,1,0,0) new-gap shape, and prove `ah plan` PROCEEDS off
    // the two real passed ledgers — no seeded fixtures for the passed states.
    assert_real_binary_drives_loops_to_gate_then_plan_proceeds(&ah);
}

/// M26: the THIRD domain runs the same engine, end to end.
///
/// The test above already drives `ah research refine` and `ah spec refine`
/// through the shared loop; this one adds `ah plan refine`, which had no `refine`
/// action at all before the port. It is a separate `#[test]` rather than a fourth
/// sub-phase of the one above because that test is already the suite's slowest
/// and the two prove different things: that one is about the plan GATE reading
/// two ledgers, this one is about a plan CAMPAIGN writing one.
///
/// Only the LLM provider is mocked (campaign test policy, M14): the real `ah`
/// binary, the real workflow router, the real node loop, the real `claude` CLI
/// and the real durable writer all run.
#[tokio::test]
async fn e2e_plan_refine_drives_the_shared_engine_to_its_coherence_gate() {
    let _test_log = TestLogGuard::new("plan-refine");
    let ah = require_host!();

    let ws = TempDir::new().unwrap();
    let repo = ws.path();
    let (_features_dir, _spec_dir) = seed_real_repo(repo);
    // The plan file the campaign is named from. `ah plan refine --output` derives
    // `output_dir`/`project_name` from it, so the documents it refines are the
    // ones `seed_real_repo` put in `specs/product/`.
    std::fs::write(
        repo.join("specs/product.milestones.org"),
        "#+TITLE: Product Plan\n\n* Milestones\n\n** M1: first release\n",
    )
    .unwrap();
    assert!(git(repo, &["add", "-A"]));
    assert!(git(repo, &["commit", "-qm", "seed plan"]));

    let ledger = drive_real_plan_refine_to_gate(&ah, "plan-refine", repo, "specs", "product");

    // The same four-signal gate, on the plan domain's own durable ledger.
    assert_ledger_at_gate(&ledger);
    assert!(
        ledger_is_converged(&ledger),
        "the real plan ledger must show the subsystem converged at the gate; {}",
        test_log_hint(),
    );
}
