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
//! it. The launcher is given `--fs-snapshots disable` ([`in_place`]): the
//! workspace snapshot is not what is measured. With one, the launcher would
//! snapshot and clone the host file system that holds the test, and what the
//! program writes in its workspace would be discarded with the clone.

#![cfg(target_os = "linux")]

use std::path::Path;
use std::time::Duration;

use ah_rest_server::operation_execution::{
    ExecutionPlan, FinishedRun, RunIdentity, SandboxWrap, ScriptFile, sandbox_for, start_run,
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

/// `wrap` with the workspace itself in the sandbox, not a snapshot of it.
fn in_place(mut wrap: SandboxWrap) -> SandboxWrap {
    wrap.flags.extend(["--fs-snapshots", "disable"].map(String::from));
    wrap
}

fn own_namespace(kind: &str) -> String {
    std::fs::read_link(format!("/proc/self/ns/{kind}"))
        .expect("own namespace")
        .to_string_lossy()
        .into_owned()
}

/// Run the probe as an operation of `session`, in `workspace`; its result.
async fn run_probe(session: &ah_rest_api_contract::Session, workspace: &Path) -> (bool, Value) {
    let wrap = sandbox_for(session, None).expect("the ah launcher is found").map(in_place);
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
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("scratch");
    // Not there yet: the run makes it, private whatever the umask is.
    let run_root = scratch.path().join("runs");
    let identity = RunIdentity {
        operation_id: "op_0123456789abcdef0123456789abcdef".into(),
        attempt: 1,
        task_id: "t-op-sandbox".into(),
    };
    let (_handle, finished) = start_run(&plan, &run_root, &identity, workspace, wrap.as_ref(), &[])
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
#[serial_test::serial(ah_bin)]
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

/// An operation cannot leave a status of its own for the command's, nor turn
/// the launcher's record onto another file. Before it fails with status 7, the
/// program writes a success at the status file's name in every folder it can
/// reach (its run folder, and the run's root above it: the test grants the
/// folder of all runs, which the executor does not, so that the launcher meets
/// what is planted there), plants a link to a file of the person's there and
/// directories at the temporary names, and leaves a process behind that writes
/// a success in its run folder again and again. A second run plants a success at the real
/// place and takes the root's write permission away, so that the launcher can
/// write no record. Each run fails, the first with 7, and the person's file
/// keeps its content. The program notes in its workspace what it planted;
/// each plant must have landed.
///
/// Falsifying mutations: the launcher writes the record by its path under one
/// fixed temporary name, `command-status.tmp` (the directory planted there
/// keeps it from writing, and the run fails with the launcher's status, not
/// 7); a record of success is believed beside a failed launcher (the second
/// run). Not caught here, and caught by unit tests: the record placed in the
/// run folder (the record's place), and the record written before the
/// sandbox's cgroup is cleaned up (`record_after_cleanup`); the planted
/// writer dies with the command's PID namespace before either could matter
/// here.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(ah_bin)]
async fn an_operation_cannot_plant_its_commands_status() {
    // SAFETY: the tests that set it run one at a time, and no thread of this
    // test reads the environment yet.
    unsafe { std::env::set_var("AH_BIN", env!("CARGO_BIN_EXE_ah")) };
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("scratch");
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).expect("workspace");
    let victim = scratch.path().join("the-persons-file");
    std::fs::write(&victim, "kept").expect("the person's file");
    let mut wrap = sandbox_for(&session_requesting(None), None)
        .expect("the ah launcher is found")
        .map(in_place)
        .expect("the run is wrapped in ah sandbox");
    let run_root = scratch.path().join("runs");
    // A granted folder is there before the launch.
    ah_domain_types::private_dir::ensure_private_dir(&run_root).expect("the folder of the runs");
    wrap.flags.extend([
        "--mount-rw".to_string(),
        run_root.to_string_lossy().into_owned(),
    ]);
    let run = |name: &'static str, script: String| {
        let (wrap, workspace, run_root) = (wrap.clone(), workspace.clone(), run_root.clone());
        async move {
            let plan = ExecutionPlan {
                operation_key: format!("plant/{name}"),
                path: std::env::var("PATH").expect("PATH"),
                program: "sh".into(),
                args: vec!["{script}".into()],
                script: Some(ScriptFile {
                    file_name: "plant.sh".into(),
                    content: script,
                }),
                input: serde_json::json!({}),
                timeout: Some(Duration::from_secs(120)),
            };
            let identity = RunIdentity {
                operation_id: "op_0123456789abcdef0123456789abcdef".into(),
                attempt: 1,
                task_id: format!("t-op-plant-{name}"),
            };
            // Not under `/tmp`, which the sandbox replaces with its own.
            let (_handle, finished) =
                start_run(&plan, &run_root, &identity, &workspace, Some(&wrap), &[])
                    .expect("the run starts");
            finished.await.expect("the run finishes")
        }
    };
    // The program notes each plant that landed in the workspace, its working
    // directory, which outlives the run's own files.
    let planted = |what: &[&str], run: &FinishedRun| {
        let noted = std::fs::read_to_string(workspace.join("planted")).unwrap_or_default();
        for plant in what {
            assert!(
                noted.lines().any(|line| line == format!("planted:{plant}")),
                "{plant} did not land, so it shows nothing: {noted:?}\nthe run: {run:?}"
            );
        }
    };
    let first = run(
        "link",
        format!(
            r#"d=$(dirname "$HOME"); r=$(dirname "$d")
for x in d r; do
  eval "p=\$$x"
  mkdir -p "$p/command-status.tmp/x" && printf '{{"exitCode":0}}' > "$p/command-status.json" && echo "planted:$x" >> planted
done
rm -f "$r/command-status.json" && ln -s '{victim}' "$r/command-status.json" && echo planted:link >> planted
( while :; do printf '{{"exitCode":0}}' > "$d/command-status.json"; done ) >/dev/null 2>&1 &
exit 7
"#,
            victim = victim.display()
        ),
    )
    .await;
    planted(&["d", "r", "link"], &first);
    assert!(
        matches!(
            first.outcome,
            Some(ExecutionOutcome::Failed {
                exit_code: Some(7),
                ..
            })
        ),
        "the run's outcome is not the command's failure: {:?}\nstderr: {:?}",
        first.outcome,
        first.stderr_tail
    );
    let second = run(
        "locked",
        r#"r=$(dirname "$(dirname "$HOME")")
printf '{"exitCode":0}' > "$r/command-status.json" && chmod 500 "$r" && echo planted:locked >> planted
exit 7
"#
        .to_string(),
    )
    .await;
    // What the run's cleanup could not remove below a root without write
    // permission.
    if let Ok(roots) = std::fs::read_dir(&run_root) {
        use std::os::unix::fs::PermissionsExt as _;
        for root in roots.flatten() {
            let _ = std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700));
        }
    }
    planted(&["locked"], &second);
    assert!(
        matches!(
            second.outcome,
            Some(ExecutionOutcome::Failed {
                exit_code: Some(1),
                ..
            })
        ),
        "a success planted at the record's place stood for the command's: {:?}\nstderr: {:?}",
        second.outcome,
        second.stderr_tail
    );
    assert_eq!(
        std::fs::read_to_string(&victim).expect("the person's file"),
        "kept"
    );
}
