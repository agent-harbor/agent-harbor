// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR4 live end-to-end verification test
//! (`specs/Public/Legacy-Retirement-Integration.plan.org §LR4.Verification`).
//!
//! This test gates the LR track by running the full
//! `ah agent start --sandbox vm` flow against a freshly built LR3 Tart
//! image and asserting that the new mint+enroll+QUIC-dispatch transport
//! replaces the legacy SSH-tunnel + cred-mount chain end-to-end.
//!
//! # Status: `#[ignore]`d for now
//!
//! Booting a real Tart VM requires a Mac with `tart` on `$PATH`,
//! passwordless sudo, an Apple developer environment for FSKit
//! entitlements, and the
//! [`scripts/dev-vm/build-tart-image.sh`](../../../../scripts/dev-vm/build-tart-image.sh)
//! preflight steps satisfied. CI does not have a Tart-capable worker
//! today, so the test stays `#[ignore]`d and is run manually on a
//! reviewer's macOS host.
//!
//! The manual procedure is captured in
//! [`MANUAL_VALIDATION_PROCEDURE`] below and pinned by a companion
//! unit test ([`manual_validation_procedure_is_non_empty`]) so the
//! step list doesn't drift unnoticed when the contract changes.
//!
//! Pattern mirrors `nixos_enrollment_activation.rs` (M12) and the
//! analogous LR3 dev-vm build-image gate.

/// Step-by-step manual procedure that validates the LR4 contract
/// end-to-end on a real macOS host with `tart`. Kept as a `const` so
/// it lives next to the `#[ignore]`d test and shows up under
/// `cargo doc`.
#[allow(dead_code)]
pub const MANUAL_VALIDATION_PROCEDURE: &str = r#"
Manual LR4 live end-to-end validation procedure
-----------------------------------------------

Prerequisites:
  - macOS host with `tart` installed and on $PATH
    (`brew install cirruslabs/cli/tart`).
  - Passwordless sudo configured for the operator account.
  - Apple developer profile signed in (FSKit dev-mode-on enabled via
    `csrutil` + reboot if AgentFS-FSKit snapshots are exercised).
  - `agent-harbor` repo cloned at HEAD (this branch).
  - `nix develop` shell so the workspace's pinned Rust toolchain +
    `ah` binary are on $PATH.
  - A working Codex (or Claude) credential bundle for the agent
    invocation.

Step 1. Make sure no stale `ah-test-runner-macos-v2` VM is hanging
around from a previous run. If it exists, destroy it:

    tart list | grep -q ah-test-runner-macos-v2 && \
      tart delete ah-test-runner-macos-v2

Step 2. Build the LR3 Tart image. This clones the Tahoe base, installs
the `ah` binary, installs both LaunchDaemons
(`com.agent-harbor.bootstrap.plist`,
`com.agent-harbor.enrollment-daemon.plist`), scrubs the admin
password + authorized_keys, regenerates SSH host keys on first boot,
and runs the BI4 credential guard.

    bash scripts/dev-vm/build-tart-image.sh

Step 3. Confirm the image is present:

    tart list | grep ah-test-runner-macos-v2

Step 4. Run the live agent invocation. The host daemon
(`ah server start`) and the enrollment daemon
(`ah server enrollment-agent`) should auto-daemonize per LR1:

    ah agent start \
      --sandbox \
      --sandbox-type vm \
      --vm-orchestrator tart \
      --vm-name ah-test-runner-macos-v2 \
      --agent codex \
      --prompt "echo hi from inside the VM" \
      --cwd /Users/admin/workspace \
      --no-record \
      --non-interactive

Expected outcome:
  - The command exits 0.
  - Stdout contains "hi from inside the VM" (forwarded from the
    in-VM agent process via `QuicExecuteAgentDispatcher::forward_streams`).
  - No `legacy-vm-transport` warn line in the log stream.

Step 5. Confirm the session landed on the local server's session
list. Either via the WebUI or via the REST API:

    curl -fsS http://127.0.0.1:$(cat ~/.local/state/agent-harbor/daemon/port)/api/v1/sessions \
      | jq '.sessions[] | select(.executor_id | contains("ah-test-runner-macos-v2"))'

Expected: exactly one session row with `state = "completed"` and
`executor_id` pointing at the in-VM enrollment.

Step 6. Assert the diff endpoint answers correctly via pull RPC:

    SESSION_ID=$(curl -fsS http://127.0.0.1:$PORT/api/v1/sessions \
      | jq -r '.sessions[0].id')
    curl -fsS http://127.0.0.1:$PORT/api/v1/sessions/$SESSION_ID/diff

Expected: a non-empty unified-diff body.

Step 7. Verify the idle-shutdown contract from LR1. Stop sending
traffic to the in-VM executor and wait 6 minutes. After the window,
the in-VM `ah server enrollment-agent` should self-terminate:

    sleep 360
    tart exec ah-test-runner-macos-v2 -- launchctl print \
      system/com.agent-harbor.enrollment-daemon | grep state

Expected: `state = stopped` (the daemon Goodbye'd cleanly after the
idle window).

Step 8. Tear down:

    tart stop ah-test-runner-macos-v2
    tart delete ah-test-runner-macos-v2

If every step passes without intervention beyond the commands shown,
the LR4 end-to-end contract is verified.
"#;

/// LR4 live end-to-end test placeholder. See module-level docs and
/// [`MANUAL_VALIDATION_PROCEDURE`] for why this is `#[ignore]`d and how
/// to validate the milestone manually on a Tart-capable host.
///
/// Once a Tart-capable CI worker is provisioned (or a `--real-tart`
/// feature gate is wired into the harness), this test should be
/// promoted from `#[ignore]` to a `#[cfg_attr(not(feature =
/// "real-tart"), ignore)]`-style gate.
#[test]
#[ignore = "requires a Tart-capable macOS host; see MANUAL_VALIDATION_PROCEDURE"]
fn live_e2e_session_runs_in_new_vm() {
    // Body intentionally panics: the `#[ignore]` keeps `cargo nextest
    // run` from tripping over it in regular CI, and anyone forcing
    // this test on without wiring it up first should fail loudly.
    panic!(
        "LR4 live_e2e_session_runs_in_new_vm is not yet automated; \
         follow MANUAL_VALIDATION_PROCEDURE (see crate-level docs) instead."
    );
}

#[cfg(test)]
mod docs {
    use super::MANUAL_VALIDATION_PROCEDURE;

    /// Keep the manual procedure referenced by the build so a cleanup
    /// pass cannot silently delete it. Asserts that the procedure
    /// stays substantive (non-empty, mentions the key invocation, and
    /// names the Tart backend).
    #[test]
    fn manual_validation_procedure_is_non_empty() {
        assert!(
            MANUAL_VALIDATION_PROCEDURE.len() > 500,
            "manual procedure must stay populated; got {} chars",
            MANUAL_VALIDATION_PROCEDURE.len()
        );
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("ah agent start"),
            "manual procedure must include the `ah agent start` invocation"
        );
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("tart"),
            "manual procedure must reference the `tart` backend / CLI"
        );
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("ah-test-runner-macos-v2"),
            "manual procedure must reference the LR3 image name"
        );
    }
}
