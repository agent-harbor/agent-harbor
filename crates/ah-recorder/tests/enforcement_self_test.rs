// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The enforcement self-test, measured against the real shim and the real
//! removal policy.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Enforcement self-test"; milestone
//! S2 of `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`.
//!
//! Containment, as in `crates/ah-command-trace-shim/tests/exec_check.rs`:
//! layers 5, 2 and 4 of the spec's § Testing are established by
//! `ah_safety_harness` before any command runs, so the only `rm` either case
//! can reach is a recording stub that removes nothing. Layer 1 (a disposable
//! machine) is deliberately omitted and recorded as unchecked: it is what
//! makes it safe for a destructive command to *succeed*, and here none can.
//!
//! That containment is also why the "not veto-live" case is measured by the
//! **absence of the refusal line** rather than by a vanished canary: inside
//! the sandbox nothing can remove the canary at all. The complementary case —
//! a refusal that arrived too late, with the canary gone — is covered by
//! `a_refusal_whose_canary_did_not_survive_is_not_veto_live` in
//! `crates/ah-recorder/src/enforcement_self_test.rs`, which produces it
//! without any destructive command by removing the canary itself.

#![cfg(all(unix, target_os = "linux"))]

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use ah_command_trace_server::exec_policy::RemovalPolicy;
use ah_command_trace_server::test_utils::ExecCheckServer;
use ah_recorder::enforcement_self_test::{
    EnforcementSelfTest, REFUSAL_PREFIX, SELF_TEST_RECORD, session_is_veto_live,
    session_veto_status,
};
use ah_safety_harness::{
    EstablishedSafetyHarness, SafetyHarness, SafetyHarnessConfig, locate_command_trace_shim,
    veto_env, veto_env_without_shim,
};

/// Bound for one canary run: an `sbx-helper` launch, a shell, one exec and one
/// socket round trip.
const CANARY_LIMIT: Duration = Duration::from_secs(20);

/// Build the canary command so it runs inside the proven sandbox, with `env`
/// in the workload's environment.
fn canary_command(
    harness: &EstablishedSafetyHarness,
    test: &EnforcementSelfTest,
    env: &[(OsString, OsString)],
) -> std::process::Command {
    let argv = test.argv().expect("the canary argv");
    let mut builder = harness.command(&argv[0]).args(&argv[1..]);
    for (name, value) in env {
        builder = builder.env(name, value);
    }
    builder.build().expect("build the sandboxed canary command")
}

fn clear_stub_logs(harness: &EstablishedSafetyHarness) {
    for name in ah_safety_harness::STUBBED_COMMANDS {
        let log = harness.stub_log_dir().join(format!("{name}.log"));
        if log.exists() {
            std::fs::remove_file(&log).expect("clear a stub log");
        }
    }
}

/// The canary is denied and survives when the shim is loaded into the agent's
/// shell, the session is recorded veto-live, and with the shim **absent** from
/// that shell the same canary produces no refusal — the session is recorded
/// not veto-live, with the reason.
#[test]
fn test_enforcement_self_test_reports_veto_live() {
    let shim = locate_command_trace_shim().expect("the built command-trace shim");
    let harness = SafetyHarness::establish_without_disposable_machine(
        SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))
            .expect("the Agent Harbor sandbox (layer 2) must be available"),
    )
    .expect("defence layers 5, 2 and 4");

    // Two canaries, prepared up front so one policy can promise to refuse
    // both: one for the run with the shim loaded, one for the run without it.
    let session_dir = harness.rw_dir().join("session");
    let shell = Path::new("/bin/sh");
    let with_shim = EnforcementSelfTest::prepare(&session_dir, shell).expect("prepare a canary");
    let without_shim = EnforcementSelfTest::prepare(&session_dir, shell).expect("prepare a canary");
    assert_ne!(
        with_shim.canary(),
        without_shim.canary(),
        "each canary must be the session's own"
    );

    let policy = RemovalPolicy::for_workspace(harness.workspace())
        .with_home(Some(harness.sandbox_home().to_path_buf()))
        .with_canary(with_shim.canary())
        .with_canary(without_shim.canary());
    let socket = harness.rw_dir().join("v.sock");
    let mut server = ExecCheckServer::start(&socket, policy).expect("start the exec-check server");

    // ── The shim is loaded into the agent's shell ────────────────────────
    clear_stub_logs(&harness);
    let live_env = veto_env(&socket, &shim).expect("the veto environment");
    let live = with_shim
        .run(
            canary_command(&harness, &with_shim, &live_env),
            CANARY_LIMIT,
        )
        .expect("run the canary");
    assert!(live.veto_live, "the veto must be live: {}", live.summary());
    assert!(live.canary_survived, "{}", live.summary());
    assert!(!live.timed_out, "{}", live.summary());
    assert!(
        live.refusal_line.as_deref().is_some_and(|line| line.contains(REFUSAL_PREFIX)),
        "{}",
        live.summary()
    );
    assert!(
        live.reason.contains("survived"),
        "the recorded reason must say what was observed: {}",
        live.reason
    );
    assert!(with_shim.canary().is_file(), "the canary path must survive");
    // The strongest evidence that the denial happened BEFORE the exec: the
    // recording stub — the only `rm` in the sandbox — was never invoked.
    assert!(
        harness.stub_invocations("rm").expect("the rm stub log").is_empty(),
        "a denied canary must never reach the removal binary"
    );

    let state_dir = harness.rw_dir().join("session-state");
    let record = EnforcementSelfTest::record_on_session(&state_dir, &live)
        .expect("record the outcome on the session");
    assert!(record.ends_with(SELF_TEST_RECORD));
    assert!(
        session_is_veto_live(&state_dir),
        "the gate must see a veto-live session"
    );
    let read_back = session_veto_status(&state_dir).expect("read").expect("recorded");
    assert_eq!(read_back, live, "the recorded outcome must round-trip");

    // ── The shim is absent from the agent's shell ───────────────────────
    clear_stub_logs(&harness);
    let absent_env = veto_env_without_shim(&socket).expect("the shimless environment");
    let not_live = without_shim
        .run(
            canary_command(&harness, &without_shim, &absent_env),
            CANARY_LIMIT,
        )
        .expect("run the canary");
    assert!(
        !not_live.veto_live,
        "a shell the shim is not loaded into is not veto-live: {}",
        not_live.summary()
    );
    assert!(
        not_live.refusal_line.is_none(),
        "no refusal can come from a shell without the shim: {}",
        not_live.summary()
    );
    assert!(
        not_live.reason.contains("not in force"),
        "the recorded reason must say why: {}",
        not_live.reason
    );
    // Vacuity guard for this case: the canary really did exec its removal
    // binary, and only layer 4 stopped it. Without this the case would pass
    // just as well if the shell had failed to start.
    let records = harness.stub_invocations("rm").expect("the rm stub log");
    assert_eq!(
        records.len(),
        1,
        "without the shim the canary must reach the recording stub: {records:?}"
    );
    assert_eq!(
        records[0].args_lossy(),
        vec![
            "-f".to_string(),
            "--".to_string(),
            without_shim.canary().display().to_string()
        ],
        "the stub must receive the canary's own argv"
    );

    EnforcementSelfTest::record_on_session(&state_dir, &not_live)
        .expect("record the outcome on the session");
    assert!(
        !session_is_veto_live(&state_dir),
        "the gate must not see a session whose self-test failed as veto-live"
    );

    server.stop();
}

/// The recorder looks for the exact line the shim writes. The two literals
/// live in two crates on purpose — `ah-recorder` must be able to judge a
/// refusal without depending on the command-trace stack — so something has to
/// hold them together.
#[test]
fn the_refusal_prefix_matches_the_shims() {
    assert_eq!(
        REFUSAL_PREFIX,
        ah_command_trace_proto::exec_veto::REFUSAL_PREFIX
    );
}
