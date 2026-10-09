// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Wave F production sandbox provisioner.
//!
//! Closes the F.13 verification points 38 (network egress allowlist
//! enforced) and 39 (filesystem isolation enforced) by driving the
//! production [`LinuxSandboxProvisioner`] (native sandbox-core
//! namespaces, Bwrap-Retirement M3) end-to-end:
//!
//! - Materialize a workspace under a fresh tempdir.
//! - Provision a sandbox handle for a hard-coded profile.
//! - Execute a probe command inside a sandbox of that handle through
//!   [`LinuxSandboxProvisioner::run`], the path a session's commands
//!   take.
//! - Assert the structural property the spec verification point
//!   requires, both from inside the sandbox and on the host.
//!
//! Nothing is mocked: every probe runs in a real sandbox (unprivileged
//! user, mount, PID, UTS, IPC and network namespaces, the read-only host
//! view, seccomp), and the host-side effects are read from the real
//! filesystem.  No external sandbox binary (`bwrap`) is involved.
//!
//! ## Why unprivileged user namespaces are a hard requirement here
//!
//! The Wave F deferral note in
//! `milestones/Delegated-Agent-Layer.milestones.org` § F.13
//! explicitly tracks the production sandbox provisioner as the
//! prerequisite for points 38 + 39 — the milestone status flips only
//! when the production path is verified end-to-end.  The native
//! provisioner needs unprivileged user namespaces (it has no setuid
//! fallback and fails closed without them); on a host without them
//! that prerequisite is unmet and these tests fail (CI regression)
//! instead of silently skipping.  NixOS, the canonical host for this
//! codebase, enables them by default.
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/ah-delegated-agent-session/` and names it on
//! failure.

#![cfg(target_os = "linux")]

#[macro_use]
mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_delegated_agent_session::{
    DEFAULT_TIGHT_PROFILE, LinuxSandboxProvisioner, MASTODON_EGRESS_PROFILE, SandboxHandle,
    SandboxOutput, SandboxProvisioner, SessionCommand,
};
use ah_delegated_agent_workspace::MaterializedWorkspace;
use support::{TestLog, unique_token};
use tempfile::TempDir;

/// Upper bound for one probe; a probe that hits it fails the test
/// rather than hanging it.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// Workspace fixture: a freshly-created tempdir treated as the
/// per-session workspace root.  The TempDir is kept alive by the
/// caller until the test ends.
fn fresh_workspace(tmp: &TempDir) -> MaterializedWorkspace {
    MaterializedWorkspace {
        root: tmp.path().to_path_buf(),
        ..MaterializedWorkspace::default()
    }
}

/// The path the provisioner binds the workspace at (and records in
/// the handle): the canonical workspace root.
fn canonical_root(ws: &MaterializedWorkspace) -> PathBuf {
    std::fs::canonicalize(&ws.root).expect("canonicalize workspace root")
}

/// A `/bin/sh -c` probe started in the workspace with the sandbox's
/// default environment (only the default `PATH`), the command shape
/// the bubblewrap version of this suite used.
fn probe(handle: &SandboxHandle, script: &str) -> SessionCommand {
    SessionCommand::new(["/bin/sh", "-c", script]).current_dir(&handle.workspace_path)
}

/// Run `command` in a sandbox of `handle`, record it in `log`, and
/// fail with an actionable message if the sandbox cannot start or the
/// probe times out.
async fn run_probe(
    provisioner: &LinuxSandboxProvisioner,
    handle: &SandboxHandle,
    command: &SessionCommand,
    label: &str,
    log: &mut TestLog,
) -> SandboxOutput {
    let output = match provisioner.run(handle, command, Some(PROBE_TIMEOUT)).await {
        Ok(output) => output,
        Err(e) => {
            log.note(format!("== {label}\nrun error: {e}"));
            panic!(
                "{label}: the native sandbox did not run ({e}); the F.13 sandbox-boundary \
                 verification points 38 + 39 require unprivileged user namespaces on the \
                 host; {}",
                log.hint()
            );
        }
    };
    log.record(label, &output);
    check!(log, !output.timed_out, "{label}: the probe timed out");
    output
}

// =====================================================================
// Spec verification point 38: network egress allowlist enforced.
// =====================================================================

#[tokio::test]
async fn sandbox_network_egress_allowlist_enforced() {
    let mut log = TestLog::new("sandbox_network_egress_allowlist_enforced");
    let provisioner = LinuxSandboxProvisioner::new();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    // Provision a session sandbox with the `mastodon-egress`
    // profile.  The handle records the profile by name; the
    // configuration was validated at `provision()` time and is held
    // by the provisioner for every command of the handle.
    let handle = provisioner.provision(MASTODON_EGRESS_PROFILE, &ws).await.expect("provision");
    assert_eq!(handle.kind, "linux-native:mastodon-egress");
    assert_eq!(handle.workspace_path, canonical_root(&ws));
    // The handle runs exactly the profile's configuration.
    assert_eq!(
        provisioner.config(&handle).expect("config of a live handle"),
        LinuxSandboxProvisioner::config_for_profile(MASTODON_EGRESS_PROFILE, &canonical_root(&ws))
            .expect("profile config")
    );

    // Allowlisted name (mastodon.social): should resolve.
    let allow = run_probe(
        &provisioner,
        &handle,
        &probe(&handle, "getent hosts mastodon.social"),
        "getent hosts mastodon.social",
        &mut log,
    )
    .await;
    check!(
        log,
        allow.success(),
        "mastodon.social should resolve inside the sandbox; exit={:?}",
        allow.code()
    );
    let stdout = allow.stdout_lossy();
    check!(
        log,
        stdout.contains("mastodon.social"),
        "expected getent stdout to mention mastodon.social; got {stdout:?}"
    );
    check!(
        log,
        stdout.contains("127.0.0.1"),
        "the synthesized /etc/hosts should map mastodon.social to 127.0.0.1; got {stdout:?}"
    );

    // Non-allowlisted name (example.com): must NOT resolve.
    let deny = run_probe(
        &provisioner,
        &handle,
        &probe(&handle, "getent hosts example.com"),
        "getent hosts example.com",
        &mut log,
    )
    .await;
    check!(
        log,
        !deny.success(),
        "example.com must not resolve inside the mastodon-egress sandbox; stdout={:?} exit={:?}",
        deny.stdout_lossy(),
        deny.code()
    );

    provisioner.teardown(&handle).await.expect("teardown");
}

// =====================================================================
// Spec verification point 39: filesystem isolation enforced.
// =====================================================================

#[tokio::test]
async fn sandbox_filesystem_isolation_enforced() {
    let mut log = TestLog::new("sandbox_filesystem_isolation_enforced");
    let provisioner = LinuxSandboxProvisioner::new();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    // Default-tight: no network, workspace RW, everything else RO.
    let handle = provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await.expect("provision");
    assert_eq!(handle.kind, "linux-native:default-tight");
    assert_eq!(handle.workspace_path, canonical_root(&ws));

    // Filesystem isolation: the enforced boundary is *write*
    // escalation.  Reads of the host view (`/nix`, `/etc`, ...) are
    // allowed because libc and the agent's tools need them.  The
    // structural test is "writes outside the workspace fail".
    //
    // We target `/nix`, the path agents would actually try to escalate
    // against on NixOS hosts: the whole host view is sealed read-only,
    // so the write fails with EROFS regardless of the in-sandbox uid
    // mapping (the caller's uid, who may own parts of the host tree).
    let write_attempt = run_probe(
        &provisioner,
        &handle,
        // `set -e` so the SHOULD_NOT_REACH echo only runs if the
        // redirection succeeded; we assert the shell exits non-zero
        // and the marker never prints.
        &probe(
            &handle,
            "set -e; echo evil > /nix/escape-marker; echo SHOULD_NOT_REACH",
        ),
        "write /nix/escape-marker",
        &mut log,
    )
    .await;
    check!(
        log,
        !write_attempt.success(),
        "writing to a read-only host path (/nix/escape-marker) from inside the sandbox must \
         fail; exit={:?}",
        write_attempt.code()
    );
    check!(
        log,
        !write_attempt.stdout_lossy().contains("SHOULD_NOT_REACH"),
        "the shell after `echo > /nix/escape-marker` should have aborted at the write"
    );
    // Either the shell reports "Read-only file system" (the typical
    // case) or "Permission denied".  Both are acceptable.  We assert
    // that *some* error message reaches stderr.
    check!(
        log,
        !write_attempt.stderr_lossy().trim().is_empty(),
        "the failed write should have surfaced a diagnostic on stderr; got empty stderr"
    );
    // And — the host's /nix is untouched: no escape-marker leaked
    // out.  This is the load-bearing assertion.
    check!(
        log,
        !Path::new("/nix/escape-marker").exists(),
        "the sandboxed write must not have leaked to the host /nix"
    );

    // Unlike the bubblewrap provider, which bound a synthesized,
    // writable `/etc` for allowlist profiles, the native sandbox keeps
    // the host `/etc` read-only too (only the resolver files are
    // replaced, by read-only binds).
    let etc_marker = PathBuf::from(format!("/etc/ah-escape-marker-{}", unique_token()));
    let etc_write = run_probe(
        &provisioner,
        &handle,
        &probe(
            &handle,
            &format!(
                "set -e; echo evil > {}; echo SHOULD_NOT_REACH",
                etc_marker.display()
            ),
        ),
        "write below /etc",
        &mut log,
    )
    .await;
    check!(
        log,
        !etc_write.success() && !etc_write.stdout_lossy().contains("SHOULD_NOT_REACH"),
        "writing below /etc from inside the sandbox must fail; exit={:?}",
        etc_write.code()
    );
    check!(
        log,
        !etc_marker.exists(),
        "the sandboxed write must not have leaked to the host /etc"
    );

    // Writes inside the workspace, by contrast, MUST succeed —
    // proving the RW path is actually writable — and the command
    // starts in the workspace at the path the handle names.
    let ws_write = run_probe(
        &provisioner,
        &handle,
        &probe(&handle, "echo ok > probe.txt && cat probe.txt && pwd -P"),
        "workspace write",
        &mut log,
    )
    .await;
    check!(
        log,
        ws_write.success(),
        "writing inside the workspace must succeed; exit={:?}",
        ws_write.code()
    );
    let stdout = ws_write.stdout_lossy();
    check!(
        log,
        stdout.lines().next() == Some("ok"),
        "expected `ok` first; got {stdout:?}"
    );
    check!(
        log,
        stdout.lines().nth(1).map(Path::new) == Some(handle.workspace_path.as_path()),
        "the probe must run in the workspace {}; got {stdout:?}",
        handle.workspace_path.display()
    );
    // The host can see the file too — proving the bind mount is
    // actually pointing at the workspace tempdir.
    let host_read = std::fs::read_to_string(ws.root.join("probe.txt")).expect("read probe");
    check!(log, host_read == "ok\n", "host sees {host_read:?}");

    provisioner.teardown(&handle).await.expect("teardown");
}

// =====================================================================
// Idempotent teardown.
// =====================================================================

#[tokio::test]
async fn sandbox_provisioner_teardown_is_idempotent() {
    let mut log = TestLog::new("sandbox_provisioner_teardown_is_idempotent");
    let provisioner = LinuxSandboxProvisioner::new();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    let handle = provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await.expect("provision");
    // The handle works before its teardown...
    let before = run_probe(
        &provisioner,
        &handle,
        &probe(&handle, "true"),
        "run before teardown",
        &mut log,
    )
    .await;
    check!(log, before.success(), "a live handle must run commands");

    provisioner.teardown(&handle).await.expect("first teardown");
    // ...and not after it.
    check!(
        log,
        !provisioner.is_live(&handle),
        "a torn-down handle must not be live"
    );
    let refused = provisioner.run(&handle, &probe(&handle, "true"), Some(PROBE_TIMEOUT)).await;
    log.note(format!("run after teardown: {refused:?}"));
    check!(
        log,
        refused.as_ref().is_err_and(|e| e.message.contains("not live")),
        "a torn-down handle must not run commands; got {refused:?}"
    );

    // Second teardown for the same handle must return Ok(()) per
    // the trait contract.
    provisioner.teardown(&handle).await.expect("second teardown");

    // Tearing down a never-provisioned handle is also Ok.
    let phantom = SandboxHandle {
        id: "never-existed".into(),
        workspace_path: PathBuf::from("/tmp/nope"),
        kind: "linux-native:default-tight".into(),
    };
    provisioner.teardown(&phantom).await.expect("phantom teardown");
}

// =====================================================================
// Provisioner rejects unknown profile ids.
// =====================================================================

#[tokio::test]
async fn sandbox_provisioner_rejects_unknown_profile() {
    let mut log = TestLog::new("sandbox_provisioner_rejects_unknown_profile");
    let provisioner = LinuxSandboxProvisioner::new();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    let err = provisioner.provision("does-not-exist", &ws).await.unwrap_err();
    let msg = err.to_string();
    log.note(format!("provision error: {msg}"));
    check!(
        log,
        msg.contains("does-not-exist") && msg.contains("unknown sandbox profile"),
        "expected actionable error for unknown profile id; got {msg:?}"
    );
}

// =====================================================================
// A sandbox that cannot start — clear, actionable error.
// =====================================================================

/// The native counterpart of the bubblewrap suite's "bwrap binary
/// missing" case: there is no external binary to lose, so the
/// operator-facing failure is a sandbox that cannot be set up when a
/// command runs.  `provision()` validates the workspace, but the
/// workspace is bind-mounted again at every launch; if it disappeared
/// in between (e.g. removed by an operator or a cleanup job), the
/// command must not run, and the failure must name what went wrong.
/// As with bubblewrap (`bwrap: Can't find source path ...`, exit 1), the
/// sandbox reports it as a failed run whose stderr carries the setup
/// diagnostic (`agent-harbor sandbox: ...`), naming the missing
/// workspace; without that line the run would be indistinguishable
/// from a command that exited 1 without output.  An empty command is
/// refused before anything is launched.
#[tokio::test]
async fn sandbox_launch_failure_surfaces_clear_error() {
    let mut log = TestLog::new("sandbox_launch_failure_surfaces_clear_error");
    let provisioner = LinuxSandboxProvisioner::new();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);
    let handle = provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await.expect("provision");

    let empty = provisioner.run(&handle, &SessionCommand::default(), Some(PROBE_TIMEOUT)).await;
    log.note(format!("empty command: {empty:?}"));
    check!(
        log,
        empty.as_ref().is_err_and(|e| e.message.contains("empty command")),
        "an empty command must be refused with an actionable error; got {empty:?}"
    );

    std::fs::remove_dir(&ws.root).expect("remove the workspace after provisioning");
    let command = SessionCommand::new(["/bin/sh", "-c", "echo SHOULD_NOT_RUN"]);
    // The setup failure happens inside the forked sandbox child, after
    // the launch itself succeeded, so it is reported as a failed run (as
    // bubblewrap's was), never as a launch error: that is the path whose
    // diagnostic this test pins down.
    let output = run_probe(
        &provisioner,
        &handle,
        &command,
        "run without a workspace",
        &mut log,
    )
    .await;
    check!(
        log,
        !output.success(),
        "a sandbox whose workspace is gone must fail its run; exit={:?}",
        output.code()
    );
    check!(
        log,
        !output.stdout_lossy().contains("SHOULD_NOT_RUN"),
        "the command must not have run"
    );
    let stderr = output.stderr_lossy();
    let workspace = handle.workspace_path.display().to_string();
    check!(
        log,
        stderr
            .lines()
            .any(|l| l.starts_with("agent-harbor sandbox: ") && l.contains(&workspace)),
        "stderr must carry the sandbox setup diagnostic naming the missing workspace {workspace}; \
         got {stderr:?}"
    );

    provisioner.teardown(&handle).await.expect("teardown");
}
