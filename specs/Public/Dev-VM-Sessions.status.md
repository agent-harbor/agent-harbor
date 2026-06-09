<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---
title: Dev-VM-Sessions — Implementation status
last_updated: 2026-06-09
---

Status of each milestone defined in
[Dev-VM-Sessions.md](Dev-VM-Sessions.md) §Path-forward. Each
implementation agent is responsible for updating its own milestone's
section here when work lands; the review agent verifies the update
before commit.

## M1 — Wire Tart into `VmOrchestrator` backends — **Completed (2026-06-09)**

- **Goal**: `ah agent start --sandbox --sandbox-type vm --vm-orchestrator tart`
  works on macOS hosts. On `--vm-orchestrator auto` Tart is preferred
  over Lima for macOS guests (Lima still wins for `goLinux` guests on
  macOS hosts).
- **State (2026-06-09)**:
  - [x] `crates/ah-vm/src/backends/tart.rs` exists (1041 lines, full
        `VmOrchestrator` impl mirroring vm-harness/tart.nim).
  - [x] `crates/ah-vm/tests/tart_integration.rs` exists (300 lines).
  - [x] `create_vm_orchestrator` in `crates/ah-cli/src/agent/start.rs`
        now registers Tart and auto-detects it via `is_available()`,
        with macOS-guest and Linux-ARM variants.
  - [x] `--vm-orchestrator` clap help and CLI.md updated to advertise
        `tart`; new `--vm-guest-os {auto,macos,linux}` flag added.
  - [x] Integration tests assert auto-detection prefers Tart over
        Lima for macOS guests (and Lima over Tart for Linux guests on
        macOS), and validate `--vm-orchestrator` / `--vm-guest-os`.
        Targeted nextest run (6 tests): all PASS.
- **Verification**:
  - `ah agent start --sandbox --sandbox-type vm --vm-orchestrator tart
    --vm-name <existing> --agent claude-code --prompt "echo hi" --dry-run`
    must succeed (dry-run flag may need adding if it doesn't exist).
  - `cargo nextest run -p ah-vm tart_integration` green in CI.
  - Auto-detect test: on macOS, `create_vm_orchestrator` with
    `--vm-orchestrator auto` returns a Tart orchestrator when Tart is
    available, falls back to Lima otherwise.

## M2 — `ah_daemon::current_port()` primitive — **Pending**

- **Goal**: Programmatic accessor that returns the per-user AH
  daemon's REST port. Spawns the daemon if absent (per
  Auto-Daemonization.md lazy-start rules).
- **Verification**:
  - Unit test: with daemon stopped, `current_port()` spawns + returns
    a port; second call returns the same port.
  - Unit test: with stale PID file, recovers cleanly.

## M3 — AHR streaming endpoints in `ah-rest-server` — **Pending**

- **Goal**: Implement `POST /api/v1/sessions/{id}/recording/append`
  and `POST /api/v1/sessions/{id}/recording/finalize` per
  Auto-Daemonization.md §AHR-streaming-upstream. Optionally the WS
  variant.
- **Verification**:
  - REST contract tests: POST with valid SSZ-framed batch persists to
    `recordings_dir/{id}/events.ahr`. Finalize marks index entry
    complete.
  - Idempotency: re-posting the same offset succeeds (per spec's
    "diff-recovery").
  - Failure modes: bad framing → 400; unknown session id → 404.

## M4 — Rewrite `run_vm_task` to host-daemon model — **Pending**

- **Goal**: Replace the bootstrap-`ah webui`-in-VM flow with:
  - Auto-spawn host daemon via `ah_daemon::current_port()` (M2).
  - SSH `-R` reverse-tunnel the daemon port into the VM.
  - Run `ah agent start [args]` directly in the VM with
    `AH_DAEMON_URL=http://127.0.0.1:${port}`.
- **Verification**:
  - Integration test with a stub VM: `run_vm_task` returns when the
    in-VM agent exits; AHR records reach the host daemon's
    recordings_dir.
  - Old `bootstrap_vm_access_point` + `create_task_via_rest_url` +
    `stream_task_output_url` code paths are removed (not just
    unused — actually deleted).

## M5 — Mount manifest + `ah-vm-cred-bootstrap` — **Pending**

- **Goal**:
  - Extend `VmCreateOptions::mounts` with the manifest entries from
    [Dev-VM-Sessions.md §Credential-propagation](Dev-VM-Sessions.md).
  - Add `ensure_credential_mounts(orchestrator, vm_id)` helper.
  - Ship `/usr/local/libexec/ah/ah-vm-cred-bootstrap` shell script
    that normalizes orchestrator-specific mount paths to the standard
    ah-agents source paths. The script source lives in
    `crates/ah-cli/scripts/` and gets copied into the base image via
    the metacraft Packer pipeline (or to a temp path + scp'd at VM
    start if the base image is not yet updated).
- **Verification**:
  - Integration test mounts a test-credentials dir into a stub VM,
    runs the bootstrap, asserts `~/.codex/` etc. are symlinks to the
    mount target.
  - End-to-end: launching an agent in the VM reads the host's
    accounts.toml and resolves to the correct account.

## M6 — Smoke test — **Pending**

- **Goal**: `ah agent start --sandbox --sandbox-type vm
  --vm-orchestrator tart --vm-name ah-test-runner-macos --agent
  claude-code --prompt "echo hello > /tmp/hello"` succeeds end-to-end.
- **Verification**:
  - AHR file appears at
    `~/Library/Caches/agent-harbor/sessions/<id>/events.ahr` on host.
  - PTY + LLM proxy + cmd-trace + session-file event types are all
    present in the AHR file.
  - `ah session view <id>` opens the TUI dashboard with all observers
    populated.

## M7 — Dogfood: Interpose `mode_t` fix — **Pending**

- **Goal**: `ah agent start --sandbox --sandbox-type vm
  --vm-name ah-test-runner-macos --agent claude-code --prompt
  "fix the Interpose mode_t reading bug in
  crates/agentfs-interpose-shim on darwin-aarch64; run
  'cargo nextest run -p agentfs --test shared_fs_tests
  test_basic_open::case_1_interpose' until green"`.
- **Verification**:
  - The named nextest invocation passes after the agent's session
    completes.
  - Host operator sees the full agent trajectory in
    `ah session view <id>` (file edits, tool calls, LLM rounds).
  - The fix is reviewed by a human before merging.
