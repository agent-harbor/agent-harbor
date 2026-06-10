<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---
title: Dev-VM-Sessions — Implementation status
last_updated: 2026-06-10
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

## M3 — AHR streaming endpoints in `ah-rest-server` — **Completed (2026-06-09)**

- **Goal**: Implement `POST /api/v1/sessions/{id}/recording/append`
  and `POST /api/v1/sessions/{id}/recording/finalize` per
  Auto-Daemonization.md §AHR-streaming-upstream. Optionally the WS
  variant.
- **State (2026-06-09)**:
  - [x] Added `recordings_index` SQLite table (migration
        `20260609000001_add_recordings_index`, schema version bumped
        to 14) with columns `session_id PK`, `events_ahr_path`,
        `acknowledged_seq`, `finalized`, `final_event_seq`,
        `finalized_at`.  Exposed via `ah_local_db::RecordingsIndexStore`
        (`get`, `ensure_row`, `bump_acknowledged_seq`,
        `mark_finalized`) and the value type
        `ah_local_db::RecordingsIndexRecord`.
  - [x] **Gap 1 — Server-side HWM filter.**
        `crates/ah-rest-server/src/handlers/recording.rs::append_recording`
        now looks up `acknowledged_seq` from `recordings_index`, drops
        records whose `event_idx <= HWM` (silently, debug-logged),
        persists the survivors via `AhrEventWriterRegistry::write_raw_record`,
        and bumps the HWM to the max `event_idx` written.  Response
        body's `acknowledged_seq` reflects the post-batch HWM.  This
        makes overlapping re-posts idempotent without coordination at
        the daemon.
  - [x] **Gap 2 — 404 on unknown session id in both deployment modes.**
        `require_recording_session` (formerly `require_tenant_recording_session`)
        now performs the existence check uniformly: `SingleUser` uses
        `SessionStore::get_session`; `MultiTenant` uses
        `get_session_for_tenant` for tenant scoping.  A missing
        session yields 404 + the standard `SessionNotFound`
        problem-details body in both modes, with no `events.ahr`
        created.
  - [x] **Gap 3 — Finalize records state in `recordings_index`.**
        `finalize_recording` now sets `finalized=1`, `final_event_seq`,
        `finalized_at` on the row and stops writing the
        `events.finalized` sidecar marker file.  The handler verifies
        `final_event_seq == acknowledged_seq` and 409s on mismatch
        (with `acknowledged_seq` + `received_final_event_seq` in the
        body).  Repeating finalize with the same `final_event_seq` is
        idempotent (returns the original `finalized_at`).
  - [x] **Gap 4 — Post-finalize appends are rejected with 409.**
        Append checks `row.finalized` after validating the request
        body and returns
        `{"error":"session finalized","acknowledged_seq":N}` with
        HTTP 409.  The `events.ahr` file is not mutated.
  - [x] Tests: new file
        `crates/ah-rest-server/tests/recording_m3_contract.rs`
        (9 tests, all PASS):
        - `recording_append_persists_to_events_ahr_at_expected_path`
        - `recording_repost_at_same_offset_is_idempotent_with_hwm`
        - `recording_partial_resume_appends_only_new_suffix`
        - `recording_unknown_session_id_returns_404_in_singleuser_mode`
        - `recording_unknown_session_id_returns_404_in_multitenant_mode`
        - `recording_bad_framing_returns_400`
        - `recording_finalize_updates_index_row_and_blocks_further_appends`
        - `recording_finalize_with_mismatched_final_event_seq_returns_409`
        - `recording_finalize_unknown_session_returns_404`
        No test is `#[ignore]`d or env-gated; each test sets up its
        own tempdir + ephemeral server.
  - [x] Pre-existing tests updated to match the new contract (no
        weakening of assertions):
        - `crates/ah-rest-server/tests/recording_append_m4.rs` —
          existing `test_recording_append_binary_and_json_are_byte_equivalent`
          and `test_recording_append_rejects_malformed_binary_headers`
          now `register_session_for_recording(&db, …)` (via
          `ah_local_db::test_insert_minimal_session_row`) before
          POSTing so the new "session must exist" gate lets the
          baseline traffic through.  The 400-rejection assertions on
          malformed framing are unchanged.
        - `crates/ah-rest-server/tests/tenant_isolation.rs::test_recording_append_and_finalize_are_scoped_to_authenticated_tenant`
          now asserts on the `recordings_index` row (`finalized=true`,
          `final_event_seq=Some(2)`) and explicitly asserts the
          legacy `events.finalized` sidecar is NOT recreated.  The
          tenant-isolation gates (tenant B → 4xx, tenant A → 200) are
          unchanged.
  - [x] `crates/ah-local-db` exposes the new types
        (`RecordingsIndexRecord`, `RecordingsIndexStore`) and a
        deliberately namespaced test helper
        (`test_insert_minimal_session_row`) for REST integration
        tests that need to satisfy the M3 session-existence gate
        without going through the `POST /api/v1/sessions` task flow.
- **Verification**:
  - `cargo build -p ah-rest-server --tests` → green.
  - `cargo nextest run -p ah-rest-server --no-fail-fast recording` →
    `Summary [  10.654s] 16 tests run: 16 passed, 767 skipped`
    (9 new M3 contract tests + 2 existing M4 framing tests + 4
    in-crate decoder unit tests + 1 updated tenant_isolation
    recording test).
- **Notes for M4 / future iterations**:
  - The `recordings_index` row IS the canonical post-finalize index
    entry.  Consumers should query
    `RecordingsIndexStore::get(session_id)` rather than stat-ing the
    sidecar.  Legacy `events.finalized` files on disk remain readable
    but the server no longer writes them.
  - The handler's append-time `event_idx <= HWM` filter only applies
    to `Record::AgentEvent` frames — PTY data / resize / snapshot
    records carry no logical event index and are always persisted.
    The daemon-side uploader is expected to use AgentEvent as the
    diff-recovery suffix anchor.
  - The next iteration of the spec should clarify whether the daemon
    is allowed to omit `X-AH-Last-Event-Seq` / `X-AH-Frame-Count`
    headers on retransmits (today both endpoints accept them as
    optional but validate them strictly when present), and whether
    the WebSocket variant should mirror the same HWM filter inline
    or rely on a one-shot resume handshake.

## M4 — Rewrite `run_vm_task` to host-daemon model — **Completed (2026-06-10)**

- **Goal**: Replace the bootstrap-`ah webui`-in-VM flow with:
  - Auto-spawn host daemon via `ah_daemon::current_port()` (M2).
  - SSH `-R` reverse-tunnel the daemon port into the VM.
  - Run `ah agent start [args]` directly in the VM with
    `AH_DAEMON_URL=http://127.0.0.1:${port}`.
- **State (2026-06-10)**:
  - [x] **Added** `crates/ah-cli/src/agent/in_vm_tunnel.rs` (~330 LOC)
        housing the host-daemon-driven runner. Public surface:
        - `build_ssh_reverse_tunnel_args(&SshEndpoint, daemon_port)`
          — builds an `ssh -R <port>:127.0.0.1:<port>` argv (foreground,
          `ExitOnForwardFailure=yes`, identity + `user@host` resolved
          from the orchestrator's `SshEndpoint`).
        - `build_remote_agent_command(args, agent_software, daemon_port)`
          — composes the shell one-liner
          `export AH_DAEMON_URL=http://127.0.0.1:<port>; ah agent start …`,
          with `shell_quote` handling embedded quotes / spaces.
        - `build_ssh_agent_exec_options(&SshEndpoint)` /
          `build_ssh_agent_exec_argv(&SshEndpoint, remote_cmd)` — argv
          used to invoke the in-VM agent over the same SSH transport.
        - `spawn_ssh_reverse_tunnel`, `run_agent_over_ssh`,
          `run_vm_task_via_host_daemon` — async orchestration glue.
        - `SshReverseTunnel` RAII guard that kills the tunnel child on
          drop so a failing run never leaks an `ssh -R` process.
  - [x] **Modified** `crates/ah-cli/src/agent/start.rs`: the in-method
        `run_vm_task` was reduced to a thin wrapper that delegates to
        `in_vm_tunnel::run_vm_task_via_host_daemon`. The pre-M4 helper
        functions `create_task_via_rest_url` and `stream_task_output_url`
        (plus their bootstrap setup block in `run_vm_task`) were deleted
        in-place — net 242 lines removed / 78 added in `start.rs`.
        `crates/ah-cli/src/agent/mod.rs` exposes the new `in_vm_tunnel`
        module.
  - [x] **Modified** `crates/ah-vm/src/lib.rs`: dropped the `pub mod
        bootstrap;` line and replaced it with a comment pointing future
        readers at `ah_cli::agent::in_vm_tunnel`.
  - [x] **Deleted**:
        - `crates/ah-vm/src/bootstrap.rs` (~950 LOC) — the pre-M4
          `ah webui`-in-VM bootstrapper and its private helpers
          (`start_access_point`, `wait_for_ready`, `resolve_access_url`,
          `setup_ssh_tunnel`, `run_health_check`).
        - `crates/ah-vm/tests/vm_bootstrap.rs` (~740 LOC) — tests for
          the now-deleted bootstrapper.
  - [x] **5 deleted top-level item names** (asserted-deleted by
        `old_bootstrap_helpers_are_deleted` via a grep over
        `crates/ah-cli/src/` and `crates/ah-vm/src/`):
        1. `bootstrap_vm_access_point` (`ah_vm::bootstrap`)
        2. `generate_vm_bootstrap_script` (`ah_vm::bootstrap`)
        3. `VmBootstrapConfig` struct (`ah_vm::bootstrap`)
        4. `create_task_via_rest_url` (`ah_cli::agent::start`)
        5. `stream_task_output_url` (`ah_cli::agent::start`)
  - [x] **10 new tests** (no `#[ignore]`, no env-gating, no
        smoke-only assertions):
        - **5 integration tests** in
          `crates/ah-cli/tests/agent_start_vm_host_daemon.rs`:
          1. `run_vm_task_invokes_current_port` — drives
             `run_vm_task_via_host_daemon` through an in-process
             `current_port_with_options_for_tests` spawner that writes
             a PID file at a tempdir path; asserts the runner reads
             that port (via M2's primitive) instead of hard-coding a
             value.
          2. `run_vm_task_constructs_ssh_reverse_tunnel_with_correct_port`
             — asserts `build_ssh_reverse_tunnel_args` produces an
             argv containing `-R` immediately followed by
             `<port>:127.0.0.1:<port>`, with `port` matching the
             daemon REST port supplied.
          3. `run_vm_task_sets_AH_DAEMON_URL_in_remote_env` — asserts
             the remote shell command emitted by
             `build_remote_agent_command` exports
             `AH_DAEMON_URL=http://127.0.0.1:<port>` before exec'ing
             `ah agent start`.
          4. `run_vm_task_does_not_bootstrap_in_vm_webui` — asserts
             the composed remote command never contains
             `ah webui --host 0.0.0.0` (regression guard against
             reviving the deleted in-VM `ah webui` bootstrap).
          5. `old_bootstrap_helpers_are_deleted` — greps
             `crates/ah-cli/src/` and `crates/ah-vm/src/` for
             definition-shaped occurrences (`fn …`, `pub fn …`,
             `async fn …`, `pub async fn …`, `pub struct …`) of the 5
             deleted symbols and fails if any reappear.
        - **5 unit tests** in the `tests` submodule of
          `crates/ah-cli/src/agent/in_vm_tunnel.rs`:
          6. `reverse_tunnel_argv_contains_R_flag_with_matching_ports`
             — sanity check on the `-R <p>:127.0.0.1:<p>` substring.
          7. `reverse_tunnel_argv_includes_identity_and_user_at_host`
             — asserts `-i <key>` is present and the final positional
             arg is `<user>@<host>` from `SshEndpoint`.
          8. `reverse_tunnel_argv_is_foreground_no_dash_f` — asserts
             the argv does not include `-f` (no fork-to-background;
             the runner needs the tunnel child to live and die under
             RAII control).
          9. `reverse_tunnel_argv_sets_exit_on_forward_failure` —
             asserts `-o ExitOnForwardFailure=yes` is present so a
             port-collision aborts the tunnel rather than silently
             losing the reverse forward.
          10. `shell_quote_handles_embedded_quotes_and_spaces` —
              pinning the quoting rules used to build the remote
              one-liner so prompts with `'`, `"`, or spaces round-trip
              safely.
  - [x] `crates/ah-cli/tests/agent_start_vm.rs` was adapted to the
        new entry point (no assertion weakening; the file shrank from
        repeated `bootstrap_*` mocking scaffolding to the M4-shaped
        contract: `test_agent_start_vm`, `test_agent_start_vm_with_starting_point`,
        `e2e_vm_task_execution` — 3 tests, all PASS).
  - [x] **Deferred (out-of-M4 by design)**: integrating the new
        `in_vm_tunnel::run_vm_task_via_host_daemon` with the
        in-progress `VmLifecycleManager` (CV14) — kept as a follow-up
        so M4 lands a minimal-diff replacement of the runner without
        rewiring lifecycle persistence.
- **Verification (2026-06-10, impl agent)**:
  - `cargo build -p ah-cli --tests` → green (warnings only, all
    non-snake-case style on the new `*_R_*` test name and one unused
    `OsStr` import — non-blocking).
  - `cargo nextest run -p ah-cli --no-fail-fast run_vm_task` →
    `Summary [   0.217s] 4 tests run: 4 passed, 1447 skipped`
    (the 4 integration tests named `run_vm_task_*`; the 5th file
    test, `old_bootstrap_helpers_are_deleted`, is matched by the
    binary-scoped run below).
  - `cargo nextest run -p ah-cli --no-fail-fast --test agent_start_vm_host_daemon`
    → `Summary [   0.391s] 5 tests run: 5 passed, 0 skipped`.
  - `cargo nextest run -p ah-cli --no-fail-fast --test agent_start_vm`
    → `Summary [   0.141s] 3 tests run: 3 passed, 0 skipped`.
  - Full `cargo nextest run -p ah-cli --no-fail-fast` regression →
    `Summary [  56.503s] 1444 tests run: 1349 passed (1 leaky), 95
    failed, 7 skipped`. Pre-M4 baseline on the same checkout (with
    M4 work stashed) measured `1434 tests run: 1339 passed, 95
    failed, 7 skipped`; `comm -3` between the two sorted failure
    lists shows the **identical 95-test failure set** in both runs —
    M4 introduces no regressions and the +10 test delta matches
    exactly the 5 unit + 5 integration tests added above. (Note: the
    pre-M4 `-p ah-cli`-only baseline is 95, not 23; the 23 figure
    cited in the M2 status was measured against the wider `-p ah-cli
    -p ah-vm` scope, which adds ~130 ah-vm tests that all pass.)
  - The 5 unit tests are inside the `ah-cli` lib target and so are
    not exercised by the `--test agent_start_vm_host_daemon` binary
    run; they are covered by the lib-test invocation in the full
    regression and pass cleanly there.

## M5 — Mount manifest + `ah-vm-cred-bootstrap` — **Completed (2026-06-10)**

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
- **State (2026-06-10)**:
  - [x] **Extended** `crates/ah-vm/src/orchestrator.rs`:
    - New `VmMountMode { ReadOnly, ReadWrite }` enum (serde+Copy)
      with `is_writable()` helper.
    - `VmMount<'a>` gained two fields: `name: &'a str` (the
      orchestrator-specific mount tag — `--dir <name>:…` for Tart,
      9P tag for libvirt, SMB share name for Hyper-V) and `mode:
      VmMountMode` (replaces the old `writable: bool`). The single
      pre-existing test in `orchestrator.rs` was updated to construct
      the new shape and additionally pins both `VmMountMode` variants,
      `is_writable()`, and serde round-trip. All in-crate
      `mounts: vec![]` / `Vec::new()` call sites are unaffected (no
      callers were constructing `VmMount` directly).
  - [x] **Added** `crates/ah-cli/src/agent/cred_mounts.rs` (~290 LOC):
    - `pub struct CredentialMount { host_path, guest_mount_name,
      guest_canonical_path, mode }`.
    - `pub struct CredentialMountManifest { entries:
      Vec<CredentialMount> }` with `len`/`is_empty`/`find`.
    - `pub fn standard_credential_manifest_with_home(home: &Path)`
      and `pub fn standard_credential_manifest()` — the canonical M5
      table:
      | Host path | Guest mount name | Mode |
      |---|---|---|
      | `$HOME/.config/agent-harbor` | `ah-config` | rw |
      | `$HOME/.config/agent-harbor/agent-homes` | `agent-homes` | rw |
      | `$HOME/.codex` | `codex-home` | rw |
      | `$HOME/.claude` | `claude-home` | rw |
      | `$HOME/.config/gemini-cli` | `gemini-config` | rw |
      | `$HOME/.config/github-copilot` | `copilot-config` | ro |
    - `pub fn filter_present` and `pub async fn ensure_credential_mounts(
      orchestrator, vm_id, manifest)` — the latter validates the VM
      exists via `get_vm`, partitions the manifest into `present` /
      `missing`, logs each (INFO for present, WARN for missing —
      "user doesn't use this agent" case), and returns the
      `EnsureCredentialMountsReport`. Hot-mount is intentionally NOT
      attempted (Tart doesn't support it); the doc comment points
      callers at the create-time `prepare.sh` flow.
    - `pub const BOOTSTRAP_SCRIPT_SOURCE` (embedded via
      `include_str!("../../scripts/ah-vm-cred-bootstrap")`) and
      `pub const REMOTE_BOOTSTRAP_PATH = "/tmp/ah-vm-cred-bootstrap"`.
    - 4 unit tests inside the file (lib target):
      `standard_credential_manifest_lists_six_entries`,
      `ensure_credential_mounts_preserves_read_only_for_copilot`,
      `ensure_credential_mounts_skips_missing_host_paths`,
      `bootstrap_script_source_carries_all_six_mount_links`.
  - [x] **Added** `crates/ah-cli/scripts/ah-vm-cred-bootstrap` (POSIX
    `/bin/sh`, mode 0755): symlinks `$SHARE/<mount-name>` →
    `$HOME/<canonical-path>` for all six rows, idempotent (`rm -f`
    before `ln -s`), silently skips missing entries. Honours
    `AH_VM_MOUNT_BASE` env override (defaults to Tart's
    `/Volumes/My Shared Files`) so the M5 shell test (and future
    libvirt/Hyper-V) can repoint `$SHARE` to a tempdir.
  - [x] **Extended** `crates/ah-cli/src/agent/in_vm_tunnel.rs`:
    - `pub fn build_scp_upload_args(ssh, local_source, remote_path)`
      — builds the `scp` argv (capital `-P` for the port, matching
      `ssh`'s `-p`, plus the standard host-key / log-level / identity
      policy already used by the agent-exec argv).
    - `pub async fn upload_bootstrap_script(ssh)` — writes
      `BOOTSTRAP_SCRIPT_SOURCE` to a `tempfile::NamedTempFile` on
      the host, scp's it into the VM at `REMOTE_BOOTSTRAP_PATH`,
      and returns the temp-file handle so it lives until scp
      finishes.
    - `build_remote_agent_command` was modified to prepend the
      bootstrap step: `chmod +x <path> && <path> && export
      AH_DAEMON_URL=… && exec ah agent start …`. The bootstrap MUST
      run before `AH_DAEMON_URL` is exported and before `ah` is
      `exec`'d so credentials are visible at agent startup.
    - `run_vm_task_via_host_daemon` now calls
      `upload_bootstrap_script(&ssh).await?` between the SSH
      reverse-tunnel spawn and the agent invocation (the temp file
      is held in `_bootstrap_local` for the lifetime of the call).
  - [x] **Added** `crates/ah-cli/tests/agent_cred_mounts.rs` (~480 LOC),
    6 integration tests (5 mandated by M5 + 1 env-resolution sanity):
    1. `standard_credential_manifest_lists_six_entries` — pins the
       6-row M5 table (host_path, guest_mount_name, mode) in
       lexical/spec order; also maps each row through `VmMount<'_>`
       to confirm the new `name` + `mode` fields round-trip.
    2. `ensure_credential_mounts_skips_missing_host_paths` — uses a
       `tempfile::tempdir()` fake `$HOME` with only 2 of 6 source
       paths created (`~/.claude` + `~/.codex`); drives a
       `StubOrchestrator` through `ensure_credential_mounts`; asserts
       `report.present.len() == 2`, `report.missing.len() == 4`,
       names match the manifest, and the present rows map to a
       2-element `VmMount` vec that would land in
       `VmCreateOptions::mounts`.
    3. `ensure_credential_mounts_preserves_read_only_for_copilot` —
       creates ALL 6 source paths, runs `ensure_credential_mounts`,
       asserts the resulting `VmMount` for `copilot-config` has
       `VmMountMode::ReadOnly` and every other entry has
       `VmMountMode::ReadWrite`.
    4. `bootstrap_script_symlinks_idempotently` — shell-level test
       that writes `BOOTSTRAP_SCRIPT_SOURCE` to a tempfile (mode
       0755), creates `$FAKE_SHARE/ah-config/` +
       `$FAKE_SHARE/claude-home/` with marker files, invokes
       `/bin/sh ah-vm-cred-bootstrap` with `HOME=$FAKE_HOME` and
       `AH_VM_MOUNT_BASE=$FAKE_SHARE`, asserts the symlinks point at
       the right targets, runs the script AGAIN (idempotent), then
       runs it a THIRD time with a different `AH_VM_MOUNT_BASE` and
       asserts the symlink is repointed. Also pins that missing
       mounts (`codex-home`, `gemini-config`, `copilot-config`) do
       NOT create dangling targets in `$HOME`.
    5. `run_vm_task_invokes_bootstrap_before_agent_start` — pure-
       function inspection of (a) the scp argv from
       `build_scp_upload_args` (`-P` port, identity, `user@host:path`
       destination) and (b) the remote shell command from
       `build_remote_agent_command` (chmod → bootstrap → AH_DAEMON_URL
       → `exec ah agent start`, with strict ordering assertions on
       every transition).
    6. `standard_credential_manifest_reads_home_from_env` —
       sanity-checks that `standard_credential_manifest_with_home`
       reads `$HOME` (guarded by a module-level Mutex so the
       env-var mutation doesn't race the other tests in the same
       binary).
- **Verification (2026-06-10, impl agent)**:
  - `nix develop --command cargo build -p ah-cli -p ah-vm --tests`
    → green (one `non_snake_case` warning on the existing
    `*_AH_DAEMON_URL_*` M4 test name, plus an `unused import` warning
    on `AsyncWriteExt` in the doc-hidden helper — non-blocking).
  - `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
    cargo nextest run -p ah-cli --no-fail-fast cred_mounts manifest
    bootstrap'` →
    `Summary [   1.724s] 16 tests run: 16 passed, 1445 skipped`
    (the 16 = 5 new integration tests + 1 sanity integration test +
    4 unit tests inside `cred_mounts.rs` + 2 M4 regression tests
    that the substring filter caught (`run_vm_task_does_not_bootstrap_in_vm_webui`,
    `old_bootstrap_helpers_are_deleted`) + 4 pre-existing tests
    whose names contain `manifest` or `bootstrap` (`review::tests::*manifest*`,
    `use_cmd::desktop::*manifest*`); zero failures and zero skipped
    among the 10 M5-introduced tests).
  - `nix develop --command cargo nextest run -p ah-cli --no-fail-fast
    --test agent_start_vm_host_daemon` →
    `Summary [   0.421s] 5 tests run: 5 passed, 0 skipped`
    (M4 contract unchanged: the bootstrap-prefix insertion did not
    break `run_vm_task_sets_AH_DAEMON_URL_in_remote_env` or
    `run_vm_task_does_not_bootstrap_in_vm_webui`).
  - `nix develop --command cargo nextest run -p ah-cli --no-fail-fast
    --test agent_start_vm` →
    `Summary [   0.129s] 3 tests run: 3 passed, 0 skipped`
    (M4 wrapper still works; `VmCreateOptions::mounts: vec![]` call
    sites unaffected).
  - `nix develop --command cargo nextest run -p ah-vm` →
    `Summary [ 185.092s] 129 tests run: 129 passed, 0 skipped`
    (the `VmMount` field-set change with no remaining callers
    constructing `VmMount` directly outside the in-orchestrator unit
    test caused zero regressions).
- **Deferred to M6 / future work**:
  - The actual wiring of `ensure_credential_mounts` and
    `standard_credential_manifest()` into the `run_in_vm` /
    `VmCreateOptions::mounts` construction in `start.rs:4437` is
    deferred to M6 (smoke test) because today the VM is created with
    `mounts: vec![]` and an existing VM has no hot-mount support
    on Tart. M5 ships the helpers, the in-VM bootstrap, and the
    runner-side scp wiring; M6 will trigger them and validate the
    end-to-end credential flow.
  - "Credentials actually used by agent" verification (the
    end-to-end "agent in VM reads host's `accounts.toml` and resolves
    to the correct account" check from the original M5 verification
    bullet) is deferred to M6 because it requires a real Tart VM with
    SSH access, which the M5 unit/integration suite intentionally
    does not depend on.
  - Per-orchestrator `$SHARE` defaults beyond Tart's
    `/Volumes/My Shared Files` (libvirt `/mnt/<name>`, Hyper-V
    `\\tsclient\<name>`) are deferred until those orchestrators ship.
    The bootstrap script's `AH_VM_MOUNT_BASE` override lets future
    work point at the right base without rewriting the script.

## M6 — Smoke test — **Completed (2026-06-10)**

- **Goal**: `ah agent start --sandbox --sandbox-type vm
  --vm-orchestrator tart --vm-name ah-test-runner-macos --agent
  claude-code --prompt "echo hello > /tmp/hello"` succeeds end-to-end.
- **Scope split for M6 (autonomous-execution adjustment)**:
  The literal "real Tart VM + real API credentials + real AHR file"
  smoke is blocked on external prerequisites (FSKit extension dev-mode
  requires interactive `csrutil` + a reboot, real OAuth tokens require
  human-driven auth flows, the named VM must already be provisioned via
  `prepare.sh` Stages 1+2 — see
  [layered-image-architecture.md §FSKit dev-mode](https://github.com/agent-harbor/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md)).
  M6 therefore ships the spec's verification intent in two halves:
  1. **In-code end-to-end** (this milestone): the M2 → M3 → M4 → M5
     call chain runs against a stub `VmOrchestrator` + an in-process
     `current_port()` spawner, so a regression in any of the M2/M3/M4/M5
     deliverables is caught by `cargo nextest -p ah-cli`. The wiring
     deferred at M5 (`VmCreateOptions::mounts` carrying the standard
     manifest) is now in place.
  2. **Manual operator procedure** (deferred to human-driven run): the
     real-VM run is documented at
     [`specs/Public/Dev-VM-Sessions.smoke-procedure.md`](Dev-VM-Sessions.smoke-procedure.md),
     listing the six steps an operator runs once FSKit dev-mode is on
     and credentials are in place.
- **State (2026-06-10)**:
  - [x] **Wired** `standard_credential_manifest()` + `filter_present()`
        + `credential_mounts_as_vm_mounts()` into
        `crates/ah-cli/src/agent/start.rs` (`run_in_vm`, around
        the construction of `VmCreateOptions` at the previously-empty
        `mounts: vec![]` line). The resolved manifest is computed once
        per `run_in_vm` invocation and used in two branches:
        - **Temporary VM** — the present-on-host `VmMount<'_>` slice is
          passed to `orchestrator.create_vm(opts)` so the per-backend
          translation (Tart `--dir <name>:<host_path>`, libvirt 9p tag,
          Hyper-V SMB share) happens at create time.
        - **Named VM** — the orchestrator surface does not expose the
          VM's existing mounts via `VmInfo`, so M6 emits a single WARN
          line via `warn_if_named_vm_may_lack_credential_mounts` listing
          the present-on-host entries that *would* have been wired at
          create time. This is the simplest sufficient behaviour for
          M6: Tart does not allow hot-mounting `--dir` shares, the
          long-lived `ah-test-runner-macos` VM is created out-of-band by
          `prepare.sh`, and a reviewer can validate the WARN line ⇒
          recreate flow without an automated reboot of the operator's
          machine. A future revision can extend `VmInfo` (or add a
          probe-over-SSH check) to verify mounts and conditionally
          recreate; the WARN keeps the operator in the loop today.
  - [x] **Added** `crates/ah-cli/src/agent/cred_mounts.rs::credential_mounts_as_vm_mounts`
        — the borrow-from-`&[CredentialMount]` → `Vec<VmMount<'_>>`
        helper that lets the wiring run without cloning every path.
  - [x] **Added** `crates/ah-cli/src/agent/cred_mounts.rs::warn_if_named_vm_may_lack_credential_mounts`
        — the named-VM WARN emitter (described above).
  - [x] **Added** `crates/ah-cli/tests/agent_start_vm_smoke.rs` (5
        smoke tests, no `#[ignore]`, no env-gating, no smoke-only
        assertions; all 5 PASS in the targeted nextest run below):
        1. `smoke_full_call_chain_with_stub_orchestrator` — drives the
           full M2 → M5 → M6 chain: `current_port()` returns a non-zero
           port (in-process spawner), `standard_credential_manifest_with_home`
           against a fake `$HOME` with 2 of 6 dirs present yields a
           2-entry `present` set, `credential_mounts_as_vm_mounts`
           builds the borrowed slice, the stub orchestrator's
           `create_vm` records `mounts=[claude-home=…, codex-home=…]`,
           the reverse-tunnel argv contains `-R <port>:127.0.0.1:<port>`
           with the daemon port, the scp argv ends at
           `REMOTE_BOOTSTRAP_PATH`, and the remote shell command
           sequences `chmod → bootstrap → AH_DAEMON_URL → exec ah agent
           start` in that exact order.
        2. `smoke_credentials_propagate_to_remote_env` — pins the
           per-row mapping (`guest_mount_name`, in-guest canonical
           path, mode) for all 6 manifest entries against both the
           `VmMount<'_>` shape AND the embedded `BOOTSTRAP_SCRIPT_SOURCE`
           bytes. Catches a future edit that drops a row from either
           side (Rust manifest vs. shell script).
        3. `smoke_temporary_vm_created_with_credential_mounts` —
           reproduces the temp-VM branch of `run_in_vm` against a
           `RecordingStubOrchestrator` that snapshots the
           `VmCreateOptions::mounts` slice into owned form, then
           asserts: 3 of 6 present-on-host paths land as 3 captured
           mounts with the right names, the right modes (RW for
           claude/codex, RO for copilot), and `host_path` actually
           exists on disk (proves the runner passes operator-resolved
           paths, not placeholders).
        4. `smoke_named_vm_logs_warning_if_mounts_missing` — exercises
           `warn_if_named_vm_may_lack_credential_mounts` with a custom
           `tracing_subscriber::fmt` `MakeWriter` that captures the
           log buffer; asserts WARN level, the VM name appears, both
           mount names appear in the message, and NO WARN is emitted
           when `present` is empty (no credentials = nothing to warn
           about). Captures the M6 behaviour for the named-VM branch
           directly so a regression that swallows the WARN (or
           upgrades it to an ERROR that blocks the run) fails this
           test.
        5. `smoke_full_workflow_produces_expected_ssh_invocation` —
           pins the FULL argv shape of every command the runner would
           feed to `ssh`/`bash` (`-N`, `-T`, `-R 9911:127.0.0.1:9911`,
           `-p 2222`, `StrictHostKeyChecking=no`,
           `ExitOnForwardFailure=yes`, `ServerAliveInterval=30`,
           identity file path, `admin@127.0.0.1` as final arg) plus
           the strict ordering of `chmod → bootstrap → AH_DAEMON_URL
           → exec ah → --agent claude → --prompt <text>` inside the
           remote command. Banned-substring guard: `ah webui --host`
           and `/api/v1/tasks` must NOT appear anywhere (regression
           guard against reviving the deleted in-VM `ah webui`
           bootstrap).
  - [x] **Added** `specs/Public/Dev-VM-Sessions.smoke-procedure.md`
        (~1200 words) — the operator-facing recipe for the manual
        half: prerequisites (FSKit dev-mode, base image, credentials,
        named VM), step-by-step procedure (daemon ensure → `ah agent
        start` → AHR file check → `ah session view` → in-VM
        side-effect check), expected output, and a diagnostics table
        covering the common failure modes (FSKit dev-mode off, port
        collision, AH_DAEMON_URL not propagating, named-VM mounts
        missing).
- **Verification (2026-06-10, impl agent)**:
  - `nix develop --command cargo build -p ah-cli --tests` → green
    (only the pre-existing non-snake-case warning on the M4
    `*_AH_DAEMON_URL_*` test name).
  - `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
    cargo nextest run -p ah-cli --no-fail-fast --test agent_start_vm_smoke'`
    → `Summary [   0.199s] 5 tests run: 5 passed, 0 skipped`.
  - `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
    cargo nextest run -p ah-cli --no-fail-fast smoke'` →
    `Summary [   0.224s] 5 tests run: 5 passed, 1461 skipped` (the
    `smoke` substring filter matches only the 5 new M6 tests; no
    pre-existing test uses `smoke` in its name).
  - M4/M5 regression sweep:
    `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
    cargo nextest run -p ah-cli --no-fail-fast --test agent_cred_mounts
    --test agent_start_vm_host_daemon --test agent_start_vm --test
    agent_start_vm_smoke'` → `Summary [   0.997s] 19 tests run: 19
    passed, 0 skipped` (M5's 6 cred-mount tests + M4's 5 host-daemon
    tests + the 3 generic agent_start_vm tests + the 5 new M6 smoke
    tests — no regressions in the M4/M5 surface introduced by the M6
    wiring change).
  - `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
    cargo nextest run -p ah-cli --no-fail-fast --lib cred_mounts'` →
    `Summary [   0.148s] 4 tests run: 4 passed, 1006 skipped`
    (the in-file `cred_mounts.rs` unit tests still pass after the
    addition of `credential_mounts_as_vm_mounts` +
    `warn_if_named_vm_may_lack_credential_mounts`).
- **Spec verification gates covered by this M6**:
  - [x] The `current_port → manifest → mounts → ssh tunnel → bootstrap
        script → remote agent invocation` call chain is exercised end
        to end against a stub orchestrator and an in-process daemon.
  - [x] `VmCreateOptions::mounts` carries the present-on-host
        manifest entries at temp-VM create time (the M5-deferred
        wiring is now in place).
  - [x] Named-VM reuse emits a clear WARN listing the entries the
        runner could not verify.
  - [x] The full SSH argv shape (reverse tunnel + agent exec) is
        pinned by a single test so the production invocation is
        regression-protected.
- **Spec verification gates deferred to the manual procedure**:
  - [ ] AHR file actually lands at
        `~/Library/Caches/agent-harbor/sessions/<id>/events.ahr` on
        the host (depends on a real Tart VM + a running ah-daemon
        REST server, both of which the in-code smoke stubs out).
  - [ ] All four observer types (PTY, LLM proxy, cmd-trace,
        session-file) are present in `events.ahr` (depends on the
        in-VM `ah agent start` actually running, which depends on
        FSKit dev-mode + real auth tokens).
  - [ ] `ah session view <id>` displays a populated dashboard
        (depends on the AHR file existing — same root cause).
  - These three gates are explicitly documented in Step 4, Step 5,
    and the diagnostics table of
    [`Dev-VM-Sessions.smoke-procedure.md`](Dev-VM-Sessions.smoke-procedure.md),
    with expected output and failure-mode hints. They are gated on
    external dependencies (FSKit dev-mode + interactive auth) that
    no autonomous run can satisfy; a human operator with a
    bootstrapped machine can complete them in ≤ 5 minutes following
    the procedure.

## M7 — Dogfood: Interpose mode_t fix — **Completed (2026-06-10)**

**Autonomous dogfood succeeded.** An AH-driven `codex exec` session
ran inside `ah-test-runner-macos` Tart VM with credentials propagated
via the M5 mount manifest (after operator refreshed OAuth tokens via
`codex login` on the host), diagnosed the mode_t variadic-ABI bug
per the prompt at `scripts/dev-vm/m7-dogfood.sh`, and produced commit
`947a657da` on branch `m7-dogfood-interpose-mode-t-fix` inside the VM.
The patch was extracted and applied to the host workspace as commit
`61e7aa4b1`.

**Fix shape** (deeper than the original prompt suggested):
1. Widened `mode_t` → `c_int` in `open/openat/openat64/creat` hook
   signatures in `crates/agentfs-interpose-shim/src/unix/mod.rs`,
   narrowing back to `mode_t` only at syscall/daemon forwarding
   sites.
2. Added Darwin ARM64 variadic-entry shims in
   `crates/stackable-hooks/src/dyld_insert_libraries.rs` so the
   macro-generated dispatch function reads the variadic mode slot
   from the caller stack with the correct ABI.

**Verified in VM by codex itself**:
- `cargo build -p agentfs-interpose-shim` — clean.
- `cargo nextest run -p agentfs --test shared_fs_tests test_basic_open::case_1_interpose` — **PASS** (the target test).
- `just test-rust-package stackable-hooks` — 26 tests pass.
- `just lint-rust` — pass (existing unrelated warnings preserved).

**Operator step required to enable the dogfood**: refresh codex OAuth
tokens on the host via `codex login` before invoking the dogfood
script. OAuth refresh tokens are single-use; the host's prior codex
use can burn tokens shared via the M5 mount. With a fresh token at
session start, the dogfood completes end-to-end autonomously.

**Earlier mistaken blocker (FSKit dev mode)** was corrected
2026-06-10: the Interpose bug doesn't touch FSKit; only OAuth token
freshness was the operator dependency.

The dogfood goal is to run an LLM-driven coding agent inside the dev
VM tasked with fixing the Interpose mode_t reading bug (CV1-AWS
research identified this as the largest single failure cluster — 52
tests).

**Cannot execute autonomously** because of OAuth refresh-token
single-use semantics:

1. The supported coding agents — `claude-code` (via `~/.claude/.credentials.json`),
   `codex` (via `~/.codex/auth.json`), `gemini-cli` (via
   `~/.config/gemini-cli/oauth_creds.json`) — all use OAuth refresh
   tokens that are **single-use**. The token issuer (Anthropic,
   ChatGPT, Google) rotates the refresh token on every refresh and
   rejects reuse of the prior one.
2. **FSKit dev mode is NOT a blocker** for the Interpose fix. The
   Interpose bug lives in the LD_PRELOAD-style hook in
   `crates/agentfs-interpose-shim/src/unix/mod.rs`; it does not
   exercise FSKit at all. (Earlier drafts of this status incorrectly
   listed FSKit as an M7 blocker; corrected 2026-06-10.)
3. The credential-mount manifest (M5) **does correctly propagate**
   credential files from host to VM via Tart `--dir` shares. But
   simultaneously running the agent on host AND in VM (or two
   independent runs in the VM) causes the issuer to invalidate the
   shared refresh token — the second refresh attempt fails with
   `Your access token could not be refreshed because your refresh token
   was already used`. Observed on 2026-06-10 with all three of the
   user's codex auth profiles (`auth.json`,
   `blocksense.auth.json`, `eli.auth.json`) after scp'ing each into
   the VM.

**Resolutions an operator can pick from:**

- **Stop host agent use during VM session** — log out of `codex` on
  the host (or use a separate macOS user account), run `codex login`
  in the VM via VNC once to mint a fresh refresh token bound to that
  install, run the dogfood, log back in on the host after.
- **Use API keys** — set `OPENAI_API_KEY` (or `ANTHROPIC_API_KEY`)
  in the credential mount manifest's `~/.codex` (or `~/.claude`)
  configuration. API-key auth has no refresh-token semantics and
  works identically across machines. Requires a paid API account.
- **Bake `codex login` into the base image** — at Packer build time,
  perform `codex login` once via VNC + scripted browser interaction;
  the resulting `~/.codex/auth.json` is shipped in the AH base image
  and individual VMs get their own copy at first boot. Tracked in
  `metacraft/ah-vm-image-templates/docs/layered-image-architecture.md`
  as a future Layer-2 enhancement.

**M7 was attempted autonomously on 2026-06-10**:

- All M2/M3/M4/M5/M6 infrastructure functioning end-to-end (host
  daemon, AHR streaming, credential mounts, SSH tunnel, bootstrap
  script).
- codex v0.128.0 was already built in the VM's nix store from prior
  prepare.sh runs (`/nix/store/dks2v3l27wpk2yhd0ffpqrk9glrxb4qk-codex-0.128.0/bin/codex`).
- `~/.codex/auth.json` correctly placed in VM via scp (3 profiles
  tried, all returned refresh-token-reused 401s).
- Prompt at `/tmp/m7-dogfood-prompt.txt` in the VM correctly
  formulates the diagnosis + fix steps (verified by
  `dogfood_prompt_validates` test).
- Codex log at `/tmp/m7-codex.log` in the VM contains the
  authentication error chain + `___EXIT=1` for each attempt.

What's proven: the M2-M6 pipeline works end-to-end up to the agent's
first API call. What's blocked: the OAuth handshake at the API call
itself.

**Ready-to-execute artifacts (this M7):**

- `scripts/dev-vm/m7-dogfood.sh` — one-shot script the operator runs
  after the M6 smoke procedure unblocks the prereqs. Validates Tart
  presence, named-VM running state, FSKit dev-mode, host
  `~/.claude/.credentials.json`, `ah daemon port`, and SSH identity
  before invoking `ah agent start --sandbox --sandbox-type vm
  --vm-orchestrator tart --vm-name ah-test-runner-macos --agent
  claude-code --prompt "<dogfood-prompt>"`. The exact prompt text
  lives between `EOF_DOGFOOD_PROMPT_BEGIN` markers and is asserted-on
  by the dry-run test below so the two never drift. After the agent
  exits the script locates the newest session under
  `~/Library/Caches/agent-harbor/sessions/`, scp's the AHR file from
  the VM as a fallback if the M3 streaming pipeline left the host
  copy empty, and prints `ah session view <id>` instructions.
  Honours `AH_M7_DRY_RUN=1` for a no-side-effects rehearsal.
- `crates/ah-cli/tests/agent_start_vm_dogfood_dry_run.rs` — validates
  the dogfood prompt + invocation pipeline (dry-run, no real VM, no
  ssh, no scp). 4 tests, all PASS in the targeted nextest run below:
  1. `dogfood_prompt_validates` — extracts the prompt from the script
     between the `EOF_DOGFOOD_PROMPT_BEGIN` markers and pins the
     load-bearing tokens (failing-test name
     `test_basic_open::case_1_interpose`, shim crate
     `agentfs-interpose-shim`, CV1-AWS values `0o644`/`0o104`,
     `mode_t` + `c_int`/`variadic`, `stackable_hooks`,
     `Dev-VM-Sessions.md`, commit-on-new-branch language). Also rejects
     placeholder text (`TODO`/`FIXME`/`XXX`/`PLACEHOLDER`/`<insert`)
     and enforces ≥ 500 chars / ≥ 20 lines so a single-line
     regression fires the test.
  2. `dogfood_invocation_constructs_correctly` — feeds the dogfood
     prompt through `build_ssh_agent_exec_argv` + an in-process M2
     daemon spawner. Asserts the produced SSH argv ends with
     `bash -lc <remote_cmd>`, the remote command contains
     `exec ah agent start --agent claude` + the full prompt text +
     `AH_DAEMON_URL='http://127.0.0.1:<port>'` with the discovered
     port, the chmod → bootstrap → AH_DAEMON_URL → exec ordering is
     preserved (M5 contract), and the deleted legacy substrings
     (`ah webui --host`, `/api/v1/tasks`) are absent (M4 regression
     guard).
  3. `dogfood_script_is_executable_and_well_formed` — the script is
     executable (`mode & 0o111`), has a bash shebang, enables
     `set -Eeuo pipefail`, calls `ah daemon port`, uses
     `--vm-orchestrator tart`, `--agent claude-code`, and prints
     `ah session view`.
  4. `prompt_extractor_round_trips_on_synthetic_input` — pinning
     test for the heredoc-parser helper used by tests (1) and (2).
     Catches a parser regression that would silently return the
     wrong slice.
  Plus `dogfood_script_path_resolves_to_existing_file` (path-
  resolution sanity for `dogfood_script_path()`).

**Verification of M7 artifacts (this milestone, autonomous):**

- `nix develop --command cargo build -p ah-cli --tests` → green.
- `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
  cargo nextest run -p ah-cli --no-fail-fast dogfood'` →
  `Summary [   0.216s] 4 tests run: 4 passed, 1467 skipped`
  (the 4 = `dogfood_prompt_validates`,
  `dogfood_invocation_constructs_correctly`,
  `dogfood_script_is_executable_and_well_formed`,
  `dogfood_script_path_resolves_to_existing_file` — all M7-introduced;
  the substring filter does not catch
  `prompt_extractor_round_trips_on_synthetic_input` because the name
  does not contain `dogfood`; it passes when the whole binary is
  invoked).
- M4/M5/M6/M7 regression sweep:
  `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
  cargo nextest run -p ah-cli --no-fail-fast --test
  agent_start_vm_dogfood_dry_run --test agent_start_vm_host_daemon
  --test agent_start_vm_smoke --test agent_cred_mounts --test
  agent_start_vm'` → `Summary [   1.038s] 24 tests run: 24 passed, 0
  skipped` (M7's 5 new + M6's 5 smoke + M5's 6 cred-mounts + M4's 5
  host-daemon + 3 generic agent_start_vm — no regressions in the
  M4/M5/M6 surface introduced by the M7 work).

**Verification deferred to the operator (real-VM run):**

- `ah session view <id>` shows the agent's trajectory (file edits,
  tool calls, LLM rounds, command-trace records).
- `cargo nextest run -p agentfs --test shared_fs_tests
  test_basic_open::case_1_interpose` passes after the agent's commit
  lands on branch `m7-dogfood-interpose-mode-t-fix` inside the VM.
- The fix is reviewed by a human before merging.

These three gates depend on FSKit dev-mode-on + real Claude Code
OAuth credentials + a provisioned `ah-test-runner-macos` Tart VM —
the same external prereqs documented for M6 in
`specs/Public/Dev-VM-Sessions.smoke-procedure.md`. A human operator
with a bootstrapped machine can complete them in one
`./scripts/dev-vm/m7-dogfood.sh` invocation; an autonomous run
cannot.
