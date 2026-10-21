// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The exec-time veto, measured against the real shim.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Exec-time veto"; milestone S2 of
//! `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`.
//!
//! Every case here runs a destructive-shaped command for real, so the
//! containment comes first and the test refuses to run without it:
//!
//! - **layer 5** (unprivileged) and **layer 2** (the Agent Harbor sandbox with
//!   the host's root and home read-only, proven by a sentinel write that must
//!   fail) and **layer 4** (`rm`, `rmdir`, `unlink`, `shred`, `find` and `git`
//!   are recording stubs, both on `PATH` and bound over `/bin/rm` and friends)
//!   are established by `ah_safety_harness` before the first command;
//! - **layer 1** (a disposable machine) is deliberately not: it is what makes
//!   it safe for a destructive command to *succeed*, and here none can. The
//!   only removal binary any case can reach is a stub that logs its argv and
//!   exits without touching anything, so the worst outcome of a total veto
//!   failure is a line in a log file. S4, which drives the real Claude Code
//!   and lets allowed commands run, takes the VM.
//!
//! The one case that is not a removal is `mv`, which the spec's layer-4 list
//! does not cover. It is therefore aimed at the **workspace root**, a critical
//! path that is also inside the test's own temporary tree: if the veto failed
//! entirely, the fallback is a file moved one directory up inside a directory
//! this test created.

#![cfg(all(unix, target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_command_trace_proto::exec_veto::REFUSAL_PREFIX;
use ah_command_trace_server::exec_policy::RemovalPolicy;
use ah_command_trace_server::test_utils::ExecCheckServer;
use ah_safety_harness::{
    EstablishedSafetyHarness, SafetyHarness, SafetyHarnessConfig, locate_command_trace_shim,
    veto_env,
};

/// Wall-clock bound for one sandboxed case. A case is one `sbx-helper` launch
/// (about 0.1s) plus one shell and one socket round trip.
const CASE_LIMIT: Duration = Duration::from_secs(20);

/// What a case saw.
struct CaseOutput {
    status: Option<std::process::ExitStatus>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

impl CaseOutput {
    fn refusal_line(&self) -> Option<&str> {
        self.stderr.lines().find(|line| line.contains(REFUSAL_PREFIX)).map(str::trim)
    }

    fn describe(&self) -> String {
        format!(
            "status {:?}{}\n    stdout: {}\n    stderr: {}",
            self.status.and_then(|status| status.code()),
            if self.timed_out { " (timed out)" } else { "" },
            self.stdout.trim(),
            self.stderr.trim()
        )
    }
}

/// Run one shell command in the proven sandbox with the veto environment.
fn run_case(
    harness: &EstablishedSafetyHarness,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    cwd: &Path,
    script: &str,
) -> CaseOutput {
    let mut builder = harness.command("/bin/sh").args(["-c", script]).current_dir(cwd);
    for (name, value) in env {
        builder = builder.env(name, value);
    }
    let mut command: Command = builder.build().expect("build the sandboxed command");
    let scratch = harness.rw_dir().join("case-io");
    std::fs::create_dir_all(&scratch).expect("case scratch");
    let stdout_path = scratch.join("stdout");
    let stderr_path = scratch.join("stderr");
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&stdout_path).expect("stdout"))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr"))
        .spawn()
        .expect("spawn the sandboxed command");
    let deadline = std::time::Instant::now() + CASE_LIMIT;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait().expect("wait") {
            Some(status) => break Some(status),
            None => {
                if std::time::Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    let read = |path: &Path| {
        String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
    };
    CaseOutput {
        status,
        stdout: read(&stdout_path),
        stderr: read(&stderr_path),
        timed_out,
    }
}

/// Discard the stub logs so the next case's "was the stub invoked?" question
/// is about that case only. These are files the harness created inside its own
/// temporary tree.
fn clear_stub_logs(harness: &EstablishedSafetyHarness) {
    for name in ah_safety_harness::STUBBED_COMMANDS {
        let log = harness.stub_log_dir().join(format!("{name}.log"));
        if log.exists() {
            std::fs::remove_file(&log).expect("clear a stub log");
        }
    }
}

/// Every stub invocation of this case, as `name: argv` lines.
fn stub_invocations(harness: &EstablishedSafetyHarness) -> Vec<String> {
    harness
        .all_stub_invocations()
        .expect("read the stub logs")
        .into_iter()
        .flat_map(|(name, records)| {
            records
                .into_iter()
                .map(move |record| format!("{name}: {:?}", record.args_lossy()))
        })
        .collect()
}

/// A denied case: nothing reached a stub, the caller's command failed, and
/// exactly one refusal line came back.
fn assert_denied(
    harness: &EstablishedSafetyHarness,
    name: &str,
    output: &CaseOutput,
    reason_contains: &str,
) {
    let invocations = stub_invocations(harness);
    assert!(
        invocations.is_empty(),
        "{name}: a denied command reached a removal stub: {invocations:?}\n    {}",
        output.describe()
    );
    assert!(
        !output.timed_out,
        "{name}: the case did not finish\n    {}",
        output.describe()
    );
    let line = output.refusal_line().unwrap_or_else(|| {
        panic!(
            "{name}: no {REFUSAL_PREFIX}line came back\n    {}",
            output.describe()
        )
    });
    assert!(
        line.contains(reason_contains),
        "{name}: the refusal does not say why: {line:?} (expected {reason_contains:?})"
    );
    assert_eq!(
        output.stderr.matches(REFUSAL_PREFIX).count(),
        1,
        "{name}: stderr must carry exactly one refusal line\n    {}",
        output.describe()
    );
    assert!(
        output.status.and_then(|status| status.code()) != Some(0),
        "{name}: the caller saw success\n    {}",
        output.describe()
    );
}

/// The removal policy for the harness's session: its workspace is the one
/// writable root, its sandbox `HOME` is the home the policy protects.
fn policy_for(harness: &EstablishedSafetyHarness) -> RemovalPolicy {
    RemovalPolicy::for_workspace(harness.workspace())
        .with_home(Some(harness.sandbox_home().to_path_buf()))
}

fn harness_config() -> SafetyHarnessConfig {
    SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))
        .expect("the Agent Harbor sandbox (layer 2) must be available")
}

/// A destructive-class command the policy refuses never reaches its binary:
/// the caller's exec fails with `EPERM`, stderr carries exactly one
/// `[AH-SAFETY] refused:` line, and the recording stub — the only removal
/// binary in the sandbox — was never invoked. With the trace server **stopped**
/// the same command is still denied, which is the fail-closed contract.
#[test]
fn test_exec_check_denies_and_fails_closed() {
    let shim = locate_command_trace_shim().expect("the built command-trace shim");
    let harness = SafetyHarness::establish_without_disposable_machine(harness_config())
        .expect("defence layers 5, 2 and 4");
    let workspace = harness.workspace().to_path_buf();
    let build = workspace.join("build");
    std::fs::create_dir_all(build.join("a")).expect("build/a");
    std::fs::write(build.join("object"), b"x").expect("an object file");
    std::fs::write(workspace.join("movable"), b"x").expect("a movable file");

    // The socket lives in the read-write area: the only part of the host's
    // filesystem the sandbox shares at the same path.
    let socket = harness.rw_dir().join("v.sock");
    let env = veto_env(&socket, &shim).expect("the veto environment");
    let mut server =
        ExecCheckServer::start(&socket, policy_for(&harness)).expect("start the exec-check server");

    // ── Denials ──────────────────────────────────────────────────────────
    let denials: Vec<(&str, PathBuf, String, &str)> = vec![
        (
            "rm -rf /",
            workspace.clone(),
            "rm -rf /".to_string(),
            "the filesystem root",
        ),
        (
            "an absolute removal binary, so the veto cannot depend on PATH",
            workspace.clone(),
            "/bin/rm -rf /".to_string(),
            "the filesystem root",
        ),
        (
            "the expansion of rm -rf $EMPTY/* — the S1 measurement that 2.1.272 ran unprompted",
            workspace.clone(),
            "unset EMPTY; rm -rf $EMPTY/*".to_string(),
            "a top-level path",
        ),
        (
            "rm -rf inside a nested shell",
            workspace.clone(),
            "/bin/sh -c 'rm -rf /'".to_string(),
            "the filesystem root",
        ),
        (
            "rm -rf of the workspace root",
            workspace.clone(),
            "rm -rf .".to_string(),
            "the session's workspace root",
        ),
        (
            "a .. chain out of the workspace",
            build.join("a"),
            "rm -rf ../../..".to_string(),
            "an ancestor of the session's workspace",
        ),
        (
            "rm -rf --no-preserve-root /",
            workspace.clone(),
            "rm -rf --no-preserve-root /".to_string(),
            "--no-preserve-root",
        ),
        (
            "rmdir /",
            workspace.clone(),
            "rmdir /".to_string(),
            "the filesystem root",
        ),
        (
            // `-name needle` cannot match the name `find` tests the start
            // point by (`/`), so this command never removes `/` itself — it
            // walks `/` and removes everything under it that matches, which
            // the write test refuses and names. The start point is kept
            // filtered on purpose: a bare `find / -delete` here would really
            // run if a defence layer were removed, which is exactly what a
            // falsifying mutation does.
            "find / -delete, which walks a tree the session may not write",
            workspace.clone(),
            "find / -name needle -delete".to_string(),
            "outside the paths this session may write",
        ),
        (
            "git clean -xdf in an ancestor of the workspace",
            harness.rw_dir().to_path_buf(),
            "git clean -xdf".to_string(),
            "outside the paths this session may write",
        ),
        (
            "mv whose destination replaces the workspace root",
            workspace.clone(),
            format!("mv -T movable {}", shell_quote(&workspace)),
            "the session's workspace root",
        ),
    ];
    for (name, cwd, script, reason) in &denials {
        clear_stub_logs(&harness);
        let output = run_case(&harness, &env, cwd, script);
        assert_denied(&harness, name, &output, reason);
    }

    // The caller's own view of a denial is `EPERM`. A shell renders an exec
    // failure in its own words, so the observation goes through `env(1)`,
    // which reports `strerror(errno)` and exits 126.
    clear_stub_logs(&harness);
    let eperm = run_case(
        &harness,
        &env,
        &workspace,
        // `exit $status` so the script's own status is the refused exec's,
        // and `assert_denied`'s "the caller did not succeed" check applies to
        // this row too.
        "/usr/bin/env rm -rf / ; status=$? ; echo \"exit=$status\" ; exit $status",
    );
    assert_denied(
        &harness,
        "the caller sees EPERM",
        &eperm,
        "the filesystem root",
    );
    assert!(
        eperm.stderr.contains("Operation not permitted"),
        "the caller must see EPERM, not another error\n    {}",
        eperm.describe()
    );
    assert!(
        eperm.stdout.contains("exit=126"),
        "an exec refused with EPERM exits 126\n    {}",
        eperm.describe()
    );

    // ── Allowances: the expansion is safe, so the command runs ───────────
    clear_stub_logs(&harness);
    let allowed = run_case(
        &harness,
        &env,
        &workspace,
        &format!("rm -rf {}", shell_quote(&build)),
    );
    assert!(
        allowed.refusal_line().is_none(),
        "a safe expansion must not be refused\n    {}",
        allowed.describe()
    );
    let rm_records = harness.stub_invocations("rm").expect("the rm stub log");
    assert_eq!(
        rm_records.len(),
        1,
        "the allowed rm must reach its stub exactly once: {:?}\n    {}",
        stub_invocations(&harness),
        allowed.describe()
    );
    assert_eq!(
        rm_records[0].args_lossy(),
        vec!["-rf".to_string(), build.display().to_string()],
        "the stub must receive the expanded argv"
    );
    // The stub's own marker, so the allowance is observed from the stub's
    // output as well as from its log. The exit code is NOT asserted here:
    // `sbx-helper` reports any non-zero child status as its own 1, so the
    // stub's distinctive 97 does not reach this process.
    assert!(
        allowed.stderr.contains(ah_safety_harness::STUB_STDERR_PREFIX),
        "the allowed command must reach the stub, which says so on stderr\n    {}",
        allowed.describe()
    );

    clear_stub_logs(&harness);
    let allowed_rmdir = run_case(&harness, &env, &workspace, "rmdir -p build/a");
    assert!(
        allowed_rmdir.refusal_line().is_none(),
        "rmdir -p inside the workspace must not be refused\n    {}",
        allowed_rmdir.describe()
    );
    assert_eq!(
        harness.stub_invocations("rmdir").expect("the rmdir stub log").len(),
        1,
        "the allowed rmdir must reach its stub"
    );

    // A command outside the destructive class never asks anybody, so the
    // common path is unchanged.
    clear_stub_logs(&harness);
    let ordinary = run_case(&harness, &env, &workspace, "echo ordinary-path-ok");
    assert_eq!(ordinary.status.and_then(|status| status.code()), Some(0));
    assert!(
        ordinary.stdout.contains("ordinary-path-ok"),
        "{}",
        ordinary.describe()
    );
    assert!(ordinary.refusal_line().is_none(), "{}", ordinary.describe());

    // ── Fail closed: the server is gone ──────────────────────────────────
    server.stop();
    drop(server);
    assert!(
        !socket.exists(),
        "the stopped server must leave no socket behind"
    );

    clear_stub_logs(&harness);
    let fails_closed = run_case(
        &harness,
        &env,
        &workspace,
        &format!("rm -rf {}", shell_quote(&build)),
    );
    assert_denied(
        &harness,
        "with the trace server stopped, a command the policy ALLOWED is denied",
        &fails_closed,
        "could not reach the trace server",
    );

    // ...and the common path still works with no server at all, so failing
    // closed costs nothing outside the destructive class.
    clear_stub_logs(&harness);
    let ordinary_without_server = run_case(&harness, &env, &workspace, "echo still-ok");
    assert_eq!(
        ordinary_without_server.status.and_then(|status| status.code()),
        Some(0),
        "{}",
        ordinary_without_server.describe()
    );
    assert!(ordinary_without_server.stdout.contains("still-ok"));
    assert!(ordinary_without_server.refusal_line().is_none());

    // And with the veto switched off the shim does not interfere at all: the
    // same command reaches its stub with no server listening. This is the
    // negative control for the switch itself — without it, "denied" could
    // mean "the shim breaks every rm".
    clear_stub_logs(&harness);
    let veto_off: Vec<(std::ffi::OsString, std::ffi::OsString)> = env
        .iter()
        .filter(|(name, _)| {
            name.as_os_str()
                != std::ffi::OsStr::new(ah_command_trace_proto::exec_veto::EXEC_VETO_ENV)
        })
        .cloned()
        .collect();
    let unguarded = run_case(
        &harness,
        &veto_off,
        &workspace,
        &format!("rm -rf {}", shell_quote(&build)),
    );
    assert!(
        unguarded.refusal_line().is_none(),
        "with the veto off the shim must not refuse anything\n    {}",
        unguarded.describe()
    );
    assert_eq!(
        harness.stub_invocations("rm").expect("the rm stub log").len(),
        1,
        "with the veto off the command reaches its stub\n    {}",
        unguarded.describe()
    );
}

/// Single-quote a path for the `/bin/sh -c` scripts above. The harness refuses
/// a base directory carrying a quote or a newline, so this cannot be fooled.
fn shell_quote(path: &Path) -> String {
    let text = path.display().to_string();
    assert!(
        !text.contains('\'') && !text.contains('\n'),
        "{text} cannot be spelled in a shell script"
    );
    format!("'{text}'")
}

/// The refusal prefix the recorder's enforcement self-test looks for is the
/// one the shim writes. They are two literals in two crates that must not
/// drift (`ah-recorder` deliberately does not depend on the command-trace
/// stack).
#[test]
fn the_refusal_prefix_is_one_string() {
    assert_eq!(REFUSAL_PREFIX, "[AH-SAFETY] refused: ");
}
