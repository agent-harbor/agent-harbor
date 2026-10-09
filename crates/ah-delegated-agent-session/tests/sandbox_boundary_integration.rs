// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Wave F production sandbox provisioner.
//!
//! Closes the F.13 verification points 38 (network egress allowlist
//! enforced) and 39 (filesystem isolation enforced) by driving the
//! production [`LinuxBwrapSandboxProvisioner`] end-to-end:
//!
//! - Materialize a workspace under a fresh tempdir.
//! - Provision a sandbox handle for a hard-coded profile.
//! - Execute a probe command inside the resulting sandbox via the
//!   underlying [`BwrapSandboxProvider`] borrowed from the
//!   provisioner.
//! - Assert the bwrap-enforced structural property the spec
//!   verification point requires.
//!
//! ## Why "bwrap is available" is a hard requirement here
//!
//! The Wave F deferral note in
//! `milestones/Delegated-Agent-Layer.milestones.org` § F.13
//! explicitly tracks the production sandbox provisioner as the
//! prerequisite for points 38 + 39 — the milestone status flips only
//! when the production path is verified end-to-end.  If `bwrap` is
//! missing on the host, that prerequisite is unmet and the
//! integration tests fail (CI regression) instead of silently
//! skipping.
//!
//! On NixOS (the canonical host for this codebase) bubblewrap is
//! pulled into the dev shell; the tests are expected to pass without
//! manual intervention.

#![cfg(target_os = "linux")]
// This suite still drives the deprecated bwrap provisioner on purpose:
// Bwrap-Retirement M3 migrates it to `LinuxSandboxProvisioner`, and M4
// removes the bwrap provisioner.  Until then it keeps verifying bwrap.
#![allow(deprecated)]

use std::path::PathBuf;
use std::sync::Arc;

use ah_delegated_agent_session::{LinuxBwrapSandboxProvisioner, SandboxHandle, SandboxProvisioner};
use ah_delegated_agent_workspace::MaterializedWorkspace;
use ah_sandbox_linux::BwrapSandboxProvider;
use tempfile::TempDir;

/// Workspace fixture: a freshly-created tempdir treated as the
/// per-session workspace root.  The TempDir is kept alive by the
/// caller until the test ends.
fn fresh_workspace(tmp: &TempDir) -> MaterializedWorkspace {
    MaterializedWorkspace {
        root: tmp.path().to_path_buf(),
        ..MaterializedWorkspace::default()
    }
}

/// Construct a provisioner backed by the host's `bwrap`.  Panics
/// (fails the test) if `bwrap` is not on `PATH` — see the module
/// docs for rationale.
fn build_provisioner() -> Arc<LinuxBwrapSandboxProvisioner> {
    assert!(
        BwrapSandboxProvider::is_available(),
        "bwrap is required for the F.13 sandbox-boundary verification \
         points 38 + 39 — install bubblewrap on the host or run the \
         tests inside the project's nix dev shell"
    );
    let bwrap = BwrapSandboxProvider::new().expect("bwrap available");
    Arc::new(LinuxBwrapSandboxProvisioner::new(Arc::new(bwrap)))
}

// =====================================================================
// Spec verification point 38: network egress allowlist enforced.
// =====================================================================

#[tokio::test]
async fn sandbox_network_egress_allowlist_enforced() {
    let provisioner = build_provisioner();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    // Provision a session sandbox with the `mastodon-egress`
    // profile.  The handle records the resolved policy by name; the
    // actual policy was validated at `provision()` time.
    let handle = provisioner.provision("mastodon-egress", &ws).await.expect("provision");
    assert_eq!(handle.kind, "linux-bwrap:mastodon-egress");
    assert_eq!(handle.workspace_path, ws.root);

    // Drive a probe command inside the same sandbox shape.  We
    // re-derive the policy from the same profile id (the
    // provisioner exposes the resolver so callers can shape
    // execute_in_sandbox calls without re-implementing the table).
    let policy = LinuxBwrapSandboxProvisioner::policy_for_profile("mastodon-egress", &ws.root)
        .expect("policy");

    // Allowlisted name (mastodon.social): should resolve.
    let allow = provisioner
        .bwrap()
        .execute_in_sandbox(
            &policy,
            &[
                "/bin/sh".into(),
                "-c".into(),
                "getent hosts mastodon.social".into(),
            ],
            Some(&ws.root),
            &[],
        )
        .await
        .expect("execute allow");
    assert!(
        allow.success(),
        "mastodon.social should resolve inside the sandbox; \
         stdout={:?} stderr={:?} exit={}",
        allow.stdout_lossy(),
        allow.stderr_lossy(),
        allow.exit_code
    );
    let stdout = allow.stdout_lossy();
    assert!(
        stdout.contains("mastodon.social"),
        "expected getent stdout to mention mastodon.social; got {stdout:?}"
    );
    assert!(
        stdout.contains("127.0.0.1"),
        "the bwrap /etc/hosts shim should map mastodon.social to 127.0.0.1; got {stdout:?}"
    );

    // Non-allowlisted name (example.com): must NOT resolve.
    let deny = provisioner
        .bwrap()
        .execute_in_sandbox(
            &policy,
            &[
                "/bin/sh".into(),
                "-c".into(),
                "getent hosts example.com".into(),
            ],
            Some(&ws.root),
            &[],
        )
        .await
        .expect("execute deny");
    assert!(
        !deny.success(),
        "example.com must not resolve inside the mastodon-egress \
         sandbox; stdout={:?} stderr={:?} exit={}",
        deny.stdout_lossy(),
        deny.stderr_lossy(),
        deny.exit_code
    );

    provisioner.teardown(&handle).await.expect("teardown");
}

// =====================================================================
// Spec verification point 39: filesystem isolation enforced.
// =====================================================================

#[tokio::test]
async fn sandbox_filesystem_isolation_enforced() {
    let provisioner = build_provisioner();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    // Default-tight: no network, workspace RW, everything else RO.
    let handle = provisioner.provision("default-tight", &ws).await.expect("provision");
    assert_eq!(handle.kind, "linux-bwrap:default-tight");

    let policy = LinuxBwrapSandboxProvisioner::policy_for_profile("default-tight", &ws.root)
        .expect("policy");

    // Filesystem isolation: the bwrap-enforced boundary is *write*
    // escalation.  Reads are not blocked because libc still needs
    // `/etc/passwd`, `/etc/nsswitch.conf` etc. to function.  The
    // structural test is "writes outside the workspace fail".
    //
    // Note: in `default-tight` (network allowlist = Some(empty)),
    // the provider synthesizes a fresh `/etc` tempdir to enforce the
    // egress allowlist — that synthesized `/etc` IS writable inside
    // the sandbox, but writes never leak to the host /etc.  So for
    // the canonical "writes outside the workspace fail" check we
    // target `/nix`, which is bind-mounted strictly read-only on
    // every profile and is the path agents would actually try to
    // escalate against on NixOS hosts.
    //
    // We attempt to write a marker file into /nix/store; the bwrap
    // `--ro-bind` for /nix forces EROFS regardless of the in-sandbox
    // uid mapping.
    let write_attempt = provisioner
        .bwrap()
        .execute_in_sandbox(
            &policy,
            &[
                "/bin/sh".into(),
                "-c".into(),
                // `set -e` so the SHOULD_NOT_REACH echo only runs
                // if the redirection succeeded; we assert the shell
                // exits non-zero and the marker never prints.
                "set -e; echo evil > /nix/escape-marker; echo SHOULD_NOT_REACH".into(),
            ],
            Some(&ws.root),
            &[],
        )
        .await
        .expect("execute write attempt");
    assert!(
        !write_attempt.success(),
        "writing to a read-only host path (/nix/escape-marker) from \
         inside the sandbox must fail; stdout={:?} stderr={:?} exit={}",
        write_attempt.stdout_lossy(),
        write_attempt.stderr_lossy(),
        write_attempt.exit_code,
    );
    assert!(
        !write_attempt.stdout_lossy().contains("SHOULD_NOT_REACH"),
        "the shell after `echo > /nix/escape-marker` should have aborted \
         at the write; stdout={:?}",
        write_attempt.stdout_lossy()
    );
    // Either the shell reports "Read-only file system" (the typical
    // case) or "Permission denied".  Both are acceptable.  We
    // assert that *some* error message reaches stderr.
    assert!(
        !write_attempt.stderr_lossy().trim().is_empty(),
        "the failed write should have surfaced a diagnostic on stderr; got empty stderr"
    );
    // And — the host's /nix is untouched: no escape-marker leaked
    // out.  This is the load-bearing assertion.
    assert!(
        !std::path::Path::new("/nix/escape-marker").exists(),
        "the sandboxed write must not have leaked to the host /nix"
    );

    // Writes inside the workspace, by contrast, MUST succeed —
    // proving the RW path is actually writable.
    let ws_write = provisioner
        .bwrap()
        .execute_in_sandbox(
            &policy,
            &[
                "/bin/sh".into(),
                "-c".into(),
                "echo ok > probe.txt && cat probe.txt".into(),
            ],
            Some(&ws.root),
            &[],
        )
        .await
        .expect("execute workspace write");
    assert!(
        ws_write.success(),
        "writing inside the workspace must succeed; \
         stdout={:?} stderr={:?} exit={}",
        ws_write.stdout_lossy(),
        ws_write.stderr_lossy(),
        ws_write.exit_code,
    );
    assert!(ws_write.stdout_lossy().contains("ok"));
    // The host can see the file too — proving the bind mount is
    // actually pointing at the workspace tempdir.
    let host_read = std::fs::read_to_string(ws.root.join("probe.txt")).expect("read probe");
    assert!(host_read.contains("ok"));

    provisioner.teardown(&handle).await.expect("teardown");
}

// =====================================================================
// Idempotent teardown.
// =====================================================================

#[tokio::test]
async fn sandbox_provisioner_teardown_is_idempotent() {
    let provisioner = build_provisioner();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    let handle = provisioner.provision("default-tight", &ws).await.expect("provision");

    provisioner.teardown(&handle).await.expect("first teardown");
    // Second teardown for the same handle must return Ok(()) per
    // the trait contract.
    provisioner.teardown(&handle).await.expect("second teardown");

    // Tearing down a never-provisioned handle is also Ok.
    let phantom = SandboxHandle {
        id: "never-existed".into(),
        workspace_path: PathBuf::from("/tmp/nope"),
        kind: "linux-bwrap:default-tight".into(),
    };
    provisioner.teardown(&phantom).await.expect("phantom teardown");
}

// =====================================================================
// Provisioner rejects unknown profile ids.
// =====================================================================

#[tokio::test]
async fn sandbox_provisioner_rejects_unknown_profile() {
    let provisioner = build_provisioner();
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    let err = provisioner.provision("does-not-exist", &ws).await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("does-not-exist") && msg.contains("unknown sandbox profile"),
        "expected actionable error for unknown profile id; got {msg:?}"
    );
}

// =====================================================================
// bwrap binary missing — clear, actionable error.
// =====================================================================

#[tokio::test]
async fn sandbox_bwrap_not_available_surfaces_clear_error() {
    // Construct the provider with a bogus path; the provisioner
    // itself doesn't probe (it's the runtime sandbox that's
    // responsible for failing loudly), but
    // `execute_in_sandbox` does.
    let bogus_path = PathBuf::from("/definitely/does/not/exist/bwrap");
    let bwrap = BwrapSandboxProvider::with_bwrap_path(bogus_path.clone());
    let provisioner = Arc::new(LinuxBwrapSandboxProvisioner::new(Arc::new(bwrap)));
    let tmp = TempDir::new().expect("tempdir");
    let ws = fresh_workspace(&tmp);

    // provision() itself doesn't shell out, so it succeeds.
    let _handle = provisioner.provision("default-tight", &ws).await.expect("provision");

    // The actual error surfaces on the first execute_in_sandbox
    // call, and must mention the configured (bad) path so the
    // operator can see what's wrong.
    let policy = LinuxBwrapSandboxProvisioner::policy_for_profile("default-tight", &ws.root)
        .expect("policy");
    let err = provisioner
        .bwrap()
        .execute_in_sandbox(
            &policy,
            &["/bin/sh".into(), "-c".into(), "true".into()],
            Some(&ws.root),
            &[],
        )
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("/definitely/does/not/exist/bwrap"),
        "error message should mention the misconfigured bwrap path so \
         the operator can fix it; got {msg:?}"
    );
    assert!(
        msg.to_lowercase().contains("bwrap"),
        "error message should mention bwrap by name; got {msg:?}"
    );
}
