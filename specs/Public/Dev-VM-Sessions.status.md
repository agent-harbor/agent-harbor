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

## M2 — `ah_daemon::current_port()` primitive — **Completed (2026-06-09)**

- **Goal**: Programmatic accessor that returns the per-user AH
  daemon's REST port. Spawns the daemon if absent (per
  Auto-Daemonization.md lazy-start rules).
- **State (2026-06-09)**:
  - [x] `crates/ah-daemon/src/port.rs` adds `current_port()`,
        `current_port_with_options()`, the `CurrentPortOptions` struct
        (paths + spawn argv/env + timeout), and a `#[doc(hidden)]`
        `current_port_with_options_for_tests()` entry that swaps the
        fork+exec spawn for an in-process closure. The primitive is a
        thin layer over the existing
        `ah_daemon::client::ensure_daemon_running` (same discovery loop,
        same per-PID-file advisory lock that already converges
        concurrent spawns) plus a final PID-file → REST-port projection.
        `from_env()` builds the standard `ah daemon serve
        --daemon-child` argv from `std::env::current_exe()`, matching
        the existing `acp.rs::ensure_unified_daemon` and
        `webui.rs::run_thin` call sites so no other crate (e.g.
        `ah-logging`) needs to be pulled into `ah-daemon`.
  - [x] `crates/ah-daemon/src/lib.rs` exposes the new module and
        re-exports `current_port`, `current_port_with_options`,
        `CurrentPortOptions` at the crate root, so M4's `run_vm_task`
        can call `ah_daemon::current_port()` as planned in the status
        file's M2 wording.
  - [x] `crates/ah-daemon/tests/current_port.rs` (4 tests, all PASS in
        the targeted nextest run below):
        - `cold_start_spawns_daemon_and_returns_port` — no PID file →
          one spawn → PID file written at the configured path → port
          returned matches `pid.rest.port` and the recorded pid matches
          the in-proc spawner's `std::process::id()`.
        - `warm_hit_returns_same_port_without_respawn` — second call
          reuses the existing daemon (spawn count stays at 1, returned
          port and recorded pid are unchanged).
        - `stale_pid_file_triggers_respawn` — plants a PID file
          pointing at `u32::MAX - 1` (dead pid) and a bogus stale REST
          port; primitive detects stale, cleans up, spawns once, and
          returns a fresh non-stale port.
        - `concurrent_callers_converge_on_single_spawn` — two
          `tokio::join!`ed callers under the same options observe the
          same port; exactly one spawn occurred (file-lock semantics
          inherited from `ensure_daemon_running`).
  - [x] No new tests are `#[ignore]`d or env-gated; each test sets up
        its own tempdir + in-proc spawner and produces real PASS/FAIL
        based on the primitive's observable behaviour.
- **Verification**:
  - `cargo nextest run -p ah-daemon --test current_port` →
    `Summary [   0.243s] 4 tests run: 4 passed, 0 skipped`.
  - `cargo nextest run -p ah-daemon` (full daemon-crate regression) →
    `Summary [   1.328s] 36 tests run: 36 passed (1 leaky), 0 skipped`.
  - Targeted `cargo nextest run -p ah-cli -p ah-vm` regression →
    `Summary [ 248.143s] 1573 tests run: 1550 passed, 23 failed, 7
    skipped` — exactly the documented 23-failure baseline (env-setup
    and pre-existing Interpose/ACP issues; none in `ah-daemon` or
    introduced by M2).
  - Review re-run (2026-06-09, review-agent-M2):
    `cargo nextest run -p ah-daemon --no-fail-fast cold_start_… warm_hit_…
    stale_pid_file_… concurrent_callers_…` → `Summary [   0.247s] 4
    tests run: 4 passed, 32 skipped`; full `-p ah-daemon` → `Summary
    [   1.346s] 36 tests run: 36 passed, 0 skipped`; full `-p ah-cli -p
    ah-vm` → `Summary [ 250.740s] 1573 tests run: 1550 passed, 23
    failed, 7 skipped` (same 23-failure baseline, no new categories).
- **Notes for M3/M4**:
  - The primitive uses the existing `EnsureDaemonOptions` shape
    unchanged; any future flag the daemon learns (`--rest-port`,
    `--idle-timeout`, `--remote-server`) can be threaded by callers
    via `CurrentPortOptions::spawn_args` without touching `port.rs`.
  - The spawn target binary in production is the same `ah` executable
    re-invoking itself as `ah daemon serve --daemon-child`; the test
    harness substitutes an in-process closure that binds the control
    UDS and writes a PID file carrying an ephemeral TCP port. When
    `ah daemon serve` grows further M3/M4 functionality, the
    in-process scaffold remains the right test substrate — it
    exercises the primitive's I/O surface (PID file + control sock +
    REST port) without depending on the full daemon's startup time.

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
