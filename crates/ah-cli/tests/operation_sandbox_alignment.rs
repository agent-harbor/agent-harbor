// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An operation runs under the sandbox its task's agents run under (Sandbox
//! Profiles SBP-M4, decided 2026-12-02; `specs/Graph-Workflows.md`,
//! "Operation executions"): a task with no sandbox request runs its agents
//! under the launcher's default profile, `local`, and so its operations; a
//! task asking for `disabled` runs both on the host.
//!
//! Each cell runs a real operation execution through the executor's own
//! functions (`operation_execution::sandbox_for`, `start_run`): the program is
//! a shell script that writes, as its JSON result, the PID and user
//! namespaces it ran in. The `ah` launcher that wraps a sandboxed run is this
//! build's (`AH_BIN`), so the sandbox is the real Linux local one. Observed:
//! the run of a task with no request is in namespaces other than this test's
//! (confined), and the run of a `disabled` task is in this test's own (the
//! control, the opposite outcome). Vacuity guard: both runs exited 0 with a
//! result, so a confined verdict is not a run that never started.
//!
//! **Mocks, and why.** The session is the REST server's fleet fixture
//! (`mock_fleet::fleet_session`), a value with only the fields this decision
//! reads; no server, database or queue is involved, because what is measured
//! is the sandbox the executor wraps a run in, not the dispatch that leads to
//! it. The run is told `AH_FS_SNAPSHOTS=disable` through the run's own
//! environment: this host's snapshot provider needs a daemon the test does
//! not start, and the workspace snapshot is not what is measured.

#![cfg(target_os = "linux")]

use std::path::Path;
use std::time::Duration;

use ah_rest_server::operation_execution::{
    ExecutionPlan, RunIdentity, ScriptFile, sandbox_for, start_run,
};
use ah_rest_server::task_operations::ExecutionOutcome;
use serde_json::Value;

/// The script: the namespaces it runs in, as its result.
const PROBE: &str = r#"printf '{"pid":"%s","user":"%s"}' "$(readlink /proc/self/ns/pid)" "$(readlink /proc/self/ns/user)" > "$AH_OPERATION_OUTPUT""#;

fn session_requesting(profile: Option<&str>) -> ah_rest_api_contract::Session {
    let fleet: ah_scenario_format::FleetSession =
        serde_json::from_value(serde_json::json!({ "id": "op-sandbox" })).expect("fleet session");
    let agent = ah_rest_server::mock_fleet::fleet_agent(&fleet).expect("agent");
    let mut session = ah_rest_server::mock_fleet::fleet_session(&fleet, agent);
    session.sandbox = profile.map(|profile| ah_rest_api_contract::SandboxConfig {
        profile: Some(profile.to_string()),
        ..Default::default()
    });
    session
}

fn own_namespace(kind: &str) -> String {
    std::fs::read_link(format!("/proc/self/ns/{kind}"))
        .expect("own namespace")
        .to_string_lossy()
        .into_owned()
}

/// Run the probe as an operation of `session`, in `workspace`; its result.
async fn run_probe(session: &ah_rest_api_contract::Session, workspace: &Path) -> (bool, Value) {
    let wrap = sandbox_for(session, None).expect("the ah launcher is found");
    let sandboxed = wrap.is_some();
    let plan = ExecutionPlan {
        operation_key: "probe/1".into(),
        path: std::env::var("PATH").expect("PATH"),
        program: "sh".into(),
        args: vec!["{script}".into()],
        script: Some(ScriptFile {
            file_name: "probe.sh".into(),
            content: PROBE.into(),
        }),
        input: serde_json::json!({}),
        timeout: Some(Duration::from_secs(120)),
    };
    // Not under `/tmp`, which the sandbox replaces with its own.
    let run_root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("run root");
    let identity = RunIdentity {
        operation_id: "op_0123456789abcdef0123456789abcdef".into(),
        attempt: 1,
        task_id: "t-op-sandbox".into(),
    };
    let env = [("AH_FS_SNAPSHOTS".to_string(), "disable".to_string())];
    let (_handle, finished) = start_run(
        &plan,
        run_root.path(),
        &identity,
        workspace,
        wrap.as_ref(),
        &env,
    )
    .expect("the run starts");
    let finished = finished.await.expect("the run finishes");
    match finished.outcome {
        Some(ExecutionOutcome::Exited {
            result: Some(result),
        }) => (sandboxed, result),
        other => panic!(
            "the probe did not exit with a result: {other:?}\nstdout: {:?}\nstderr: {:?}",
            finished.stdout_tail, finished.stderr_tail
        ),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_operation_runs_under_the_sandbox_its_agents_run_under() {
    // SAFETY: set before any thread of this test reads the environment.
    unsafe { std::env::set_var("AH_BIN", env!("CARGO_BIN_EXE_ah")) };
    let workspace = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("workspace");
    let own = (own_namespace("pid"), own_namespace("user"));

    let (sandboxed, confined) = run_probe(&session_requesting(None), workspace.path()).await;
    assert!(
        sandboxed,
        "a task with no sandbox request wraps its run in ah sandbox"
    );
    let confined = (
        confined["pid"].as_str().expect("pid").to_string(),
        confined["user"].as_str().expect("user").to_string(),
    );
    assert_ne!(
        confined.0, own.0,
        "the run has its own PID namespace: {confined:?}"
    );
    assert_ne!(
        confined.1, own.1,
        "the run has its own user namespace: {confined:?}"
    );

    // The control: a task asking for no sandbox runs on the host.
    let (sandboxed, host) =
        run_probe(&session_requesting(Some("disabled")), workspace.path()).await;
    assert!(!sandboxed, "a disabled task's run is not wrapped");
    assert_eq!(host["pid"].as_str(), Some(own.0.as_str()), "{host}");
    assert_eq!(host["user"].as_str(), Some(own.1.as_str()), "{host}");
}
