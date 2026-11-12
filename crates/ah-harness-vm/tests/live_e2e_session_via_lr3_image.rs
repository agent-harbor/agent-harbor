// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR4 live end-to-end verification test
//! (`milestones/Legacy-Retirement-Integration.plan.org §LR4.Verification`).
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
Manual LR4 live end-to-end validation procedure (SC3-aware)
-----------------------------------------------------------

This procedure exercises the consolidated `ah server start` flow
(SC1/SC2) and the fleet-QUIC SVID derivation chain (SC3). The
pre-SC2 procedure invoked `ah daemon serve` — that command is now a
deprecation alias that re-dispatches into `ah server start`; the
steps below use the canonical name throughout.

Prerequisites:
  - macOS host with `tart` installed and on $PATH
    (`brew install cirruslabs/cli/tart`).
  - Passwordless sudo configured for the operator account.
  - Apple developer profile signed in (FSKit dev-mode-on enabled via
    `csrutil` + reboot if AgentHarborFS-FSKit snapshots are exercised).
  - `agent-harbor` repo cloned at HEAD (this branch).
  - `nix develop` shell so the workspace's pinned Rust toolchain +
    `ah` binary are on $PATH.
  - A working Codex (or Claude) credential bundle for the agent
    invocation.

Step 0 (SC2 hygiene). Make sure the ports this procedure binds are
free. A server left over from an earlier run of this procedure (or a
pre-SC2 `ah daemon serve`) stops the consolidated server from binding:

    lsof -nP -iTCP:4111 -sTCP:LISTEN
    lsof -nP -iUDP:4433

If either reports a process, stop THAT process by its PID (`kill
<pid>`) once you have confirmed it is a leftover of this procedure.
Never stop servers by name (`pkill -f "ah server"`): that also stops
every other `ah server` / `ah daemon` on the host, including the
user's own. Then clear the stale PID files:

    rm -f ~/.local/state/agent-harbor/daemon/server.pid \
          ~/.local/state/agent-harbor/daemon/daemon.pid 2>/dev/null

Step 1. Make sure no stale `ah-test-runner-macos-v2` VM (or its
session clones `ah-test-runner-macos-v2-s-*`) is hanging around
from a previous run. If they exist, destroy them:

    tart list | awk '/ah-test-runner-macos-v2/{print $2}' | while read vm; do
        tart stop "$vm" 2>/dev/null || true
        tart delete "$vm" || true
    done

Step 2. Build the LR3 Tart image. This clones the Tahoe base, installs
the `ah` binary, installs both LaunchDaemons
(`com.agent-harbor.bootstrap.plist`,
`com.agent-harbor.enrollment-daemon.plist`), scrubs the admin
password + authorized_keys, regenerates SSH host keys on first boot,
and runs the BI4 credential guard.

    bash scripts/dev-vm/build-tart-image.sh \
      --base-image ah-macos-tahoe \
      --ah-binary $PWD/target/debug/ah

Step 3. Confirm the image is present:

    tart list | grep ah-test-runner-macos-v2

Step 4 (SC3). Identify the Tart bridge IP the VM will route to. On
macOS this is typically `192.168.64.1` on `bridge101`, but the
interface number can vary:

    BRIDGE_IP=$(ifconfig | awk '/192\.168\.64\.1/{print $2}')
    echo "Tart bridge IP: $BRIDGE_IP"

This address must appear in the fleet QUIC server cert's SAN list so
the in-VM client's TLS verifier accepts the cert when it dials by
literal IP. The SC3 server-cert derivation honors
`AH_FLEET_SERVER_EXTRA_SANS=<comma-separated>` for binds where the
IP can't be inferred from `--fleet-listen` (e.g. `0.0.0.0:4433`).

Step 5 (SC2 + SC3). Start the consolidated server. ONE process binds
all of REST + fleet QUIC + ACP + control socket + task-manager
socket. The `--server-identity dev` mode derives the fleet QUIC
server cert from the same in-process SVID issuer the REST
`/executors/enroll` endpoint uses (SC3); pre-SC3 these were
unrelated CAs and the in-VM mTLS handshake failed:

    AH_INSECURE_TLS=1 \
    AH_FLEET_SERVER_EXTRA_SANS=$BRIDGE_IP \
    AH_STATE_DIR=/tmp/sc3/state \
    AH_DATA_DIR=/tmp/sc3/data \
      nohup target/debug/ah server start \
        --rest-host 0.0.0.0 \
        --rest-port 4111 \
        --fleet-listen 0.0.0.0:4433 \
        --server-identity dev \
        --acp-standard-agents=false \
        --acp-agent-cmd /bin/echo \
        --acp-uds /tmp/sc3/acp.sock \
        > /tmp/sc3/server.log 2>&1 &
    SERVER_PID=$!

    sleep 6
    curl -fsS http://127.0.0.1:4111/api/v1/healthz

Expected: `{"status":"ok","timestamp":"..."}`. Also confirm the QUIC
listener bound at UDP/4433 alongside the REST TCP listener:

    lsof -nP -iUDP:4433
    lsof -nP -iTCP:4111

Both should report the same `ah` PID (the SC2 invariant: one process
owns both endpoints).

Step 6 (SC3 — separate REST + fleet URLs). Launch a VM session via
the consolidated REST endpoint. Note the SC3 wire shape: the request
carries BOTH `server_url` (REST) and `fleet_url` (QUIC) — pre-SC3
deployments folded both into `server_url`, which the in-VM daemon
then mis-dialed for QUIC:

    AH_INSECURE_TLS=1 curl -fsS -X POST \
      -H 'Content-Type: application/json' \
      -d "{
        \"vm_orchestrator\":\"tart\",
        \"vm_name\":\"ah-test-runner-macos-v2\",
        \"agent\":\"codex\",
        \"server_url\":\"http://$BRIDGE_IP:4111\",
        \"fleet_url\":\"https://$BRIDGE_IP:4433\",
        \"org_id\":\"local-dev\",
        \"project_id\":\"sc3\",
        \"enrollment_timeout_ms\":180000
      }" \
      http://127.0.0.1:4111/api/v1/vm-sessions/launch

Expected: `"status":"ready"`. A `"status":"timeout"` means the in-VM
enrollment-daemon either (a) couldn't redeem its JWT (check
`AH_FLEET_SERVER_EXTRA_SANS` covers `$BRIDGE_IP` and `AH_INSECURE_TLS`
is set on both sides for dev mode), or (b) the QUIC handshake
succeeded but the in-VM daemon never sent its
`ControlMessage::Hello` — a known pre-SC3 gap in the
in-VM `drive_connection` loop, tracked separately from SC3.

Step 7. Confirm the session landed on the local server's session
list. Either via the WebUI or via the REST API:

    curl -fsS http://127.0.0.1:4111/api/v1/sessions \
      | jq '.sessions[] | select(.executor_id | contains("ah-test-runner-macos-v2"))'

Expected: exactly one session row with `state = "completed"` and
`executor_id` pointing at the in-VM enrollment.

Step 8. Assert the diff endpoint answers correctly via pull RPC:

    SESSION_ID=$(curl -fsS http://127.0.0.1:4111/api/v1/sessions \
      | jq -r '.sessions[0].id')
    curl -fsS http://127.0.0.1:4111/api/v1/sessions/$SESSION_ID/diff

Expected: a non-empty unified-diff body.

Step 9. Verify the idle-shutdown contract from LR1. Stop sending
traffic to the in-VM executor and wait 6 minutes. After the window,
the in-VM `ah server enrollment-agent` should self-terminate:

    sleep 360
    tart exec ah-test-runner-macos-v2 -- launchctl print \
      system/com.agent-harbor.enrollment-daemon | grep state

Expected: `state = stopped` (the daemon Goodbye'd cleanly after the
idle window).

Step 10. Tear down — the server started in step 5, by its PID:

    kill "$SERVER_PID"
    tart list | awk '/ah-test-runner-macos-v2/{print $2}' | xargs -I{} sh -c '
        tart stop "$1" 2>/dev/null || true
        tart delete "$1"
    ' _ {}

If every step passes without intervention beyond the commands shown,
the LR4 + SC3 end-to-end contract is verified.

Bonus (legacy `ah agent start` invocation): if the legacy
`ah agent start --sandbox vm ...` flow is desired in place of the
explicit REST POST above, it should produce the same result — the
LR3 dispatcher routes through the same /vm-sessions/launch handler:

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

Expected: exit 0, stdout contains "hi from inside the VM", no
`legacy-vm-transport` warn line.
"#;

/// LR4 live end-to-end test. Runs the consolidated
/// `ah server start` + REST `/vm-sessions/launch` flow against the
/// LR3 Tart image and asserts the in-VM enrollment daemon makes it
/// all the way to `status="ready"` (SC3 Commit A: in-VM Hello +
/// Commit B: access-point mirrors into REST presence registry, plus
/// the bidi-stream lifecycle fix the same SC3 work landed).
///
/// Still `#[ignore]`d by default because CI does not have a
/// Tart-capable macOS worker. Reviewers run this with
/// `cargo nextest run -p ah-harness-vm --run-ignored only
/// live_e2e_session_runs_in_new_vm` on a Mac after running
/// `scripts/dev-vm/build-tart-image.sh`. The body matches the curl
/// invocation under [`MANUAL_VALIDATION_PROCEDURE`] so when CI
/// eventually grows a Tart worker the test moves from `#[ignore]` to
/// `#[cfg_attr(not(feature = "real-tart"), ignore)]` without any
/// further code change.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a Tart-capable macOS host; see MANUAL_VALIDATION_PROCEDURE"]
fn live_e2e_session_runs_in_new_vm() {
    use ah_process_output::ReliableOutput;
    use std::process::Command;

    // Prerequisite: `target/debug/ah` exists. We require the caller
    // ran `cargo build -p ah-cli --bin ah` and
    // `scripts/dev-vm/build-tart-image.sh --base-image ah-macos-tahoe
    // --ah-binary $PWD/target/debug/ah` first. We don't reach back
    // into the manifest because the harness crate doesn't depend on
    // ah-cli.
    let workspace = std::env::var("CARGO_WORKSPACE_DIR").unwrap_or_else(|_| {
        // Walk up from CARGO_MANIFEST_DIR until we find Cargo.lock.
        let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR set");
        let mut p = std::path::PathBuf::from(&manifest);
        while !p.join("Cargo.lock").exists() {
            if !p.pop() {
                panic!("could not find workspace root from {}", manifest);
            }
        }
        p.to_string_lossy().into_owned()
    });

    // Honor CARGO_TARGET_DIR (relative values resolve against the workspace
    // root) so a relocated build directory is still found.
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = std::path::PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                std::path::Path::new(&workspace).join(path)
            }
        }
        None => std::path::Path::new(&workspace).join("target"),
    };
    let ah_bin = target_dir.join("debug").join("ah").to_string_lossy().into_owned();
    assert!(
        std::path::Path::new(&ah_bin).exists(),
        "target/debug/ah missing; run `cargo build -p ah-cli --bin ah` first ({})",
        ah_bin
    );
    assert!(
        Command::new("tart").arg("list").reliable_output().is_ok(),
        "tart CLI not on PATH"
    );

    // The server below binds fixed ports. Refuse to start when something
    // already holds them rather than stopping servers by name: a
    // `pkill -f "ah server"` here used to take down every `ah server` /
    // `ah daemon` on the host — other runs' and the user's own. A test may
    // only stop processes it started. (The probe sockets are dropped at
    // the end of the statement, before the server binds.)
    assert!(
        std::net::TcpListener::bind("0.0.0.0:4111").is_ok()
            && std::net::UdpSocket::bind("0.0.0.0:4433").is_ok(),
        "TCP 4111 or UDP 4433 is already in use; stop the process holding it \
         (`lsof -nP -iTCP:4111 -sTCP:LISTEN`, `lsof -nP -iUDP:4433`) before running \
         this test"
    );

    // Tear down any leftover VM session from a previous run.
    let out = Command::new("tart").arg("list").reliable_output().expect("tart list");
    let listing = String::from_utf8_lossy(&out.stdout);
    for line in listing.lines() {
        if line.contains("ah-test-runner-macos-v2-s") {
            if let Some(name) = line.split_whitespace().nth(1) {
                let _ = Command::new("tart").args(["stop", name]).reliable_output();
                std::thread::sleep(std::time::Duration::from_secs(2));
                let _ = Command::new("tart").args(["delete", name]).reliable_output();
            }
        }
    }

    // Start the consolidated `ah server start`. We bind 0.0.0.0:4111
    // / 4433 and add 192.168.64.1 to the fleet cert's SAN list so the
    // in-VM client passes the rustls `ServerName` check when dialing
    // the bridge IP.
    let state_dir = "/tmp/sc3-live/state";
    let data_dir = "/tmp/sc3-live/data";
    std::fs::create_dir_all("/tmp/sc3-live").expect("mkdir tmp");
    let log = std::fs::File::create("/tmp/sc3-live/server.log").expect("open log");
    let server = Command::new(&ah_bin)
        .args([
            "server",
            "start",
            "--rest-host",
            "0.0.0.0",
            "--rest-port",
            "4111",
            "--fleet-listen",
            "0.0.0.0:4433",
            "--server-identity",
            "dev",
            "--acp-standard-agents=false",
            "--acp-agent-cmd",
            "/bin/echo",
            "--acp-uds",
            "/tmp/sc3-live/acp.sock",
        ])
        .env("AH_INSECURE_TLS", "1")
        .env("AH_FLEET_SERVER_EXTRA_SANS", "192.168.64.1")
        .env("AH_STATE_DIR", state_dir)
        .env("AH_DATA_DIR", data_dir)
        .stdout(log.try_clone().expect("clone log fd"))
        .stderr(log)
        .spawn()
        .expect("spawn ah server start");
    // Stops exactly the server this test spawned — on the normal path and
    // on every panic below alike.
    let server = KillOnDrop(server);

    // Give the consolidated server a beat to bind both ports.
    std::thread::sleep(std::time::Duration::from_secs(8));

    // Issue the SC3-aware launch (separate REST + fleet URLs).
    let body = serde_json::json!({
        "vm_orchestrator": "tart",
        "vm_name": "ah-test-runner-macos-v2",
        "agent": "codex",
        "server_url": "http://192.168.64.1:4111",
        "fleet_url": "https://192.168.64.1:4433",
        "org_id": "00000000-0000-0000-0000-000000000000",
        "project_id": "sc3",
        "enrollment_timeout_ms": 180_000u64,
    })
    .to_string();
    let out = Command::new("curl")
        .args([
            "-fsS",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &body,
            "http://127.0.0.1:4111/api/v1/vm-sessions/launch",
            "--max-time",
            "240",
        ])
        .env("AH_INSECURE_TLS", "1")
        .reliable_output()
        .expect("curl launch");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();

    // Always tear down — even on assertion failure the cleanup runs
    // because we capture in `stdout` first. Stops our server through its
    // own process handle, not every `ah server` on the host by name.
    drop(server);
    let listing = Command::new("tart").arg("list").reliable_output().expect("tart list cleanup");
    let listing_s = String::from_utf8_lossy(&listing.stdout);
    for line in listing_s.lines() {
        if line.contains("ah-test-runner-macos-v2-s") {
            if let Some(name) = line.split_whitespace().nth(1) {
                let _ = Command::new("tart").args(["stop", name]).reliable_output();
                std::thread::sleep(std::time::Duration::from_secs(2));
                let _ = Command::new("tart").args(["delete", name]).reliable_output();
            }
        }
    }

    assert!(
        stdout.contains("\"status\":\"ready\""),
        "expected `status:ready` in launch response; got: {}",
        stdout
    );
}

/// Owns a child process this test spawned and stops it — through its own
/// handle, so nothing else on the host — when dropped.
#[cfg(target_os = "macos")]
struct KillOnDrop(std::process::Child);

#[cfg(target_os = "macos")]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
#[ignore = "Tart is macOS-only; LR4 live test is a no-op on this platform"]
fn live_e2e_session_runs_in_new_vm() {
    // No-op on non-macOS hosts. The `MANUAL_VALIDATION_PROCEDURE`
    // pin-test below still runs to keep the procedure text from
    // drifting.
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
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("ah server start"),
            "SC2 — manual procedure must use the consolidated `ah server start` \
             (not the deprecated `ah daemon serve` alias)"
        );
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("fleet_url"),
            "SC3 — manual procedure must demonstrate the separate REST + \
             fleet URLs in the /vm-sessions/launch request body"
        );
        // A reviewer's Mac may be running other `ah` servers (their own,
        // other checkouts'); the procedure stops only what it started.
        for by_name in ["pkill", "killall"] {
            assert!(
                !MANUAL_VALIDATION_PROCEDURE
                    .lines()
                    .any(|line| line.split_whitespace().next() == Some(by_name)),
                "manual procedure must not stop processes by name with `{by_name}`; \
                 stop the server it started by its PID"
            );
        }
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("AH_FLEET_SERVER_EXTRA_SANS"),
            "SC3 — manual procedure must document the AH_FLEET_SERVER_EXTRA_SANS \
             env override used when --fleet-listen binds 0.0.0.0 / ::"
        );
    }
}
