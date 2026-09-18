<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: SC29 — Accumulated follow-ups (host-portable; not Linux-build-host gated)
status: tracking index — companion to
[`Linux-Build-Host-Required-Work.md`](Linux-Build-Host-Required-Work.md);
this file lists deferred items that DO NOT need a Linux build host
last_updated: 2026-06-16

---

## How this index relates to its companion

Every "deferred" / "follow-up" / "stub" / "TODO" flag in the SC1-SC28
commit graph falls into one of three buckets:

- **(i)** Needs a Linux build host (substantial disk and/or external
  services). → Tracked in
  [`Linux-Build-Host-Required-Work.md`](Linux-Build-Host-Required-Work.md).
- **(ii)** Can be done on any developer host; small enough to land in a
  focused commit. → Closed in-line under the SC29 Phase 3 commit series
  (see SC29 commit bodies for the per-item closures).
- **(iii)** Can be done on any developer host but is large enough that
  it benefits from being scheduled (≥ ~2 hours, or needs design review,
  or carries cross-cutting refactoring risk). → **This file.**

Each entry below lists the originating commit that introduced or
flagged the gap, an effort tag (S = ≤ 30 min, M = ≤ 2 h, L = > 2 h),
and the milestone or design doc the work slots into.

## 1. Recorder + AHR ingestion / event-fusion completeness

### 1.1 Recorder `/v1/session-moments` ingestion endpoint

- **Effort**: L
- **Origin**: SC25 commit `737edbf93` shipped the per-agent hook
  scripts (`hooks/claude/*`, `hooks/codex/*`) that POST `SessionMoment`
  JSON to the in-VM recorder's UDS at
  `$AH_RECORDER_SOCKET` (default `/run/ah-recorder/session.sock`).
  The recorder side of the contract — an HTTP UDS server that accepts
  `POST /v1/session-moments` and feeds the payloads into the
  `EventFusionBuffer` — does not exist yet. Today the hooks' file
  mirror at `$AH_SESSION_MOMENT_LOG` (default
  `/tmp/ah-session-moments.jsonl`) is the only sink.
- **Scope**: Add a `serve_session_moments` task to `ah-recorder` (axum
  over `tokio::net::UnixListener`); parse `SessionMoment` per
  `ah-rest-api-contract`; push into the fusion buffer alongside the
  existing `Snapshot`, `AgentEvent`, `SessionFileEvent` sources. Per
  AHR-Event-Fusion §Design step 4.
- **Slots into**: `specs/AHR-Event-Fusion.md` next milestone;
  `Devcontainer-Design.status.md` M6 (currently "partial").

### 1.2 Snapshot trigger `FileWritten → AgentHarborFS snapshot` — SHIPPED (SC31)

- **Status**: shipped 2026-06-16 via SC31. The in-VM
  `InVmLocalServices::execute_agent` now constructs an
  `AgentHarborFsSnapshotTrigger` per session and threads it into the
  cmdtrace server's handler so each `Request::FileWrite` shim event
  calls `provider.snapshot_now(...)` before the sidecar AHR append.
  See [`docs/Component-Architecture.md` §9](../../docs/Component-Architecture.md)
  and [`specs/SC8-In-VM-Recording.md` §"Failure modes & gaps"](SC8-In-VM-Recording.md).
- **Origin**: SC21 commit `74b3ee7b5`. `EventFusionBuffer` carries
  `SnapshotTriggerSource::Shim`; the SC31 commits wire the shim's
  `FileWritten` events into the per-session AgentHarborFS provider via the
  new `SnapshotTrigger` trait in
  `crates/ah-cli/src/server/in_vm_local_services.rs`.
- **Unit test**: `sc31_cmdtrace_file_write_invokes_snapshot_trigger`
  in the same file.

### 1.3 MITM CA-fingerprint audit in `InVmLocalServices::probe_mitm_ca`

- **Effort**: M
- **Origin**: SC17 commit `681443ba8`. Today the probe only confirms
  `/usr/local/share/ah-mitm/ca.fingerprint` +
  `/etc/ssl/certs/ca-certificates.crt` exist before activating MITM.
  The audit should hash the system trust bundle and compare against
  the fingerprint file so a stale or tampered CA fails closed.
- **Scope**: Read both files, compute the matching hash, compare,
  return a typed `MitmActivationDecision` instead of a bool. Add
  unit tests for the three failure modes (missing fingerprint /
  missing system bundle / hash mismatch).
- **Slots into**: SC17 follow-up; same status doc as 1.2.

## 2. VM-recipe schema + driver hygiene

### 2.1 `[base].flavor` schema validation in `ah-vm-recipe`

- **Effort**: S
- **Origin**: SC27 spec text + SC28 `7f09ddfaa`. The recipe spec text
  documents the field and its values (`nixos | ubuntu | hybrid`); the
  TOML parser in `crates/ah-vm-recipe/src/schema.rs` does not reject
  unknown / mistyped values. Today the field is treated as
  documentation.
- **Scope**: Add an enum variant for `BaseFlavor`, decode in
  `BaseSection`, error path on unknown values with the allowed-set
  in the diagnostic. Round-trip unit test.
- **Slots into**: `Project-VM-Recipes.md` §"`[base]` block".

### 2.2 `kubevirt` adapter: VirtualMachine + VMI split (vs VMI-only)

- **Effort**: M
- **Origin**: SC14 KubeVirt adapter ships VMI directly; the
  VirtualMachine + VMI split is a follow-up per the SC14 commit body.
  `stop_vm` falls back to delete (no graceful stop) because there is
  no parent VM resource.
- **Scope**: Add `kubevirt_create_vm` mode that posts a
  `VirtualMachine` resource owning a VMI template; implement graceful
  `stop_vm` via `running: false` patch instead of delete; thread the
  mode through `KubeVirtConfig`.
- **Slots into**: `Cloud-VM-Adapters.md` SC14 row.

## 3. Test-infra hygiene (host-portable)

### 3.1 Caveat 1.2: subprocess-spawning ah-cli tests need shared fixtures

- **Effort**: L
- **Origin**: SC16 Caveat 1 (still open after SC23's partial closure).
  ~58 tests across `daemon_lifecycle`, `daemon_discovery`,
  `daemon_recording`, `daemon_acp`, `daemon_reconnect`, `daemon_rest`,
  `daemon_footprint`, `daemon_upstream`, `acp_*`, `enrollment_*`,
  `agent_*_parity_test`, `standalone_binary_parity_test`,
  `m13c_tray_feed`, `daemon_deployed_version_activation` fail under
  default parallelism because they spawn the `ah` binary and contend
  for sockets / PID files / ports. Pass under `-j 1`.
- **Scope**: Convert each suite to bind on port `0`, derive per-test
  `AH_HOME` temp directories, isolate UDS paths to per-test temp directories. The
  pattern is in `b95a8c7e0` (SC2 isolation work for
  `server_consolidation_smoke`); apply systematically.
- **Slots into**: `SC16-Stabilization-Report.md` Caveat 1.2; same
  Linux-host item is referenced in
  `Linux-Build-Host-Required-Work.md` §8 (CI confirmation step).

### 3.2 `integration_test_codex_*` needs the `llm-api-proxy` build-dep pattern

- **Effort**: S
- **Origin**: SC23 commit `9612ec434` shipped the
  `AH_LLM_API_PROXY_BIN` + on-demand `cargo build` pattern for
  `ah-agents::test_utils`. The same pattern needs to be applied to the
  callers in `crates/ah-cli/tests/integration_test_codex_*.rs` that
  still shell out to `target/debug/llm-api-proxy` directly.
- **Scope**: Replace the hard-coded paths with the
  `workspace_binaries`-style helper; verify the codex integration
  tests pass on a clean target dir.
- **Slots into**: same row as 3.1.

### 3.3 SC21-D3 LocalServices: integration-level coverage (not just unit)

- **Effort**: M
- **Origin**: SC21 commit `70b618e2e` ships unit tests for all seven
  pull-RPC methods (`read_branch_file`, `write_branch_file`,
  `list_branches`, `branch_status`, `branch_diff`,
  `get_session_diff_path`, `get_session_logs`) inside
  `crates/ah-cli/src/server/in_vm_local_services.rs`. The
  integration-level path — REST router dispatches to the QUIC pull-
  RPC dispatch loop → in-VM `LocalServices` — is only exercised for
  `get_session_diff` (SC9) and `get_session_logs` (SC8) today.
- **Scope**: Add a cross-binary integration test that stands up a
  minimal `ah server start` + in-VM dispatcher pair, issues one
  REST call per method, and asserts the round-trip. Mirror the
  `crates/ah-cli/tests/sc9_session_diff_forwarding.rs` test shape.
- **Slots into**: `AH-Server-Consolidation.plan.org` SC21 row.

## 4. Cloud-VM adapter polish (host-portable, not live-cloud)

### 4.1 `iid_oci`, `k8s_projected_token`, `nomad_workload_identity` enrollment handlers

- **Effort**: M
- **Origin**: SC14 spec body + commit `e346618fa`. The host-side
  `EnrollmentService` returns `501 method_not_supported` for these
  three workload-identity proof types. The SC13/SC14 adapters today
  use static bearer tokens (`KUBE_TOKEN`, `NOMAD_TOKEN`) for create-
  VM dispatch; the workload-identity verifiers are decoupled.
- **Scope**: Implement each proof type's verifier crate analogously
  to `aws_iid_verifier` / `gcp_iid_verifier` / `azure_iid_verifier`.
  Mock the cloud's KMS-equivalent verification endpoint in tests.
- **Slots into**: `Cloud-VM-Adapters.md` SC14 row;
  `Cloud-VM-Adapters.status.md` §4.1 prose.

### 4.2 Hetzner `build_image` per-tenant snapshot import

- **Effort**: M
- **Origin**: SC13 commit `e346618fa` (per Hetzner row notes).
  `Cloud-VM-Base-Images.md §4.1` documents that Hetzner has no cross-
  tenant image sharing; each customer's project pulls a per-tenant
  snapshot via `hcloud-upload-image` against the §6 OCI fallback.
  The `build_image` op for Hetzner is the missing piece.
- **Scope**: Wire `crates/ah-cloud-vm/src/hetzner.rs::build_image`
  to shell out to `hcloud-upload-image` (or replicate the API calls)
  given the §6 OCI fallback URL; cache the resulting snapshot id in
  `meta.json` keyed by `<arch>-<version>`. Unit-test against a
  wiremock endpoint.
- **Slots into**: `Cloud-VM-Base-Images.md` §5.2.

## 5. Spec-graph / docs hygiene

### 5.1 Sandbox per-branch PathPolicy implementation cells

- **Effort**: L
- **Origin**: SC22 commits `205cd224d` + `e294c543f`. The
  cross-platform path-class contract tests in
  `crates/sandbox/tests/sandbox_path_classes.rs` are intentionally
  pinned to fail on the remaining implementation cells (tracked
  tasks #36, #37, #39, #40, #41 per the commit body).
- **Scope**: Out-of-scope for SC29 — each tracked task is its own
  unit of work. Listed here so the tracking surface is single-
  rooted. See `crates/sandbox/tests/sandbox_path_classes.rs` module
  doc for the per-cell roadmap.
- **Slots into**: the existing per-task issues; not a new SC.

### 5.2 Per-language session-diff structured entries

- **Effort**: M
- **Origin**: SC9 commit `891899cd0`. The REST handler renders the
  unified diff verbatim; per-file structured entries (the
  `SessionDiff.files: Vec<SessionDiffFile>` field on the response)
  are intentionally left empty.
- **Scope**: Parse the unified diff into per-file entries with the
  classic `+`/`-`/binary/rename markers; populate the response;
  add round-trip tests.
- **Slots into**: `SC9` REST contract in the consolidation plan.

## SC29 Phase 4 closure status (2026-06-16, branch `sc29-linux-host-work`)

A focused pass on a Linux build host closed the host-portable items
below. Each landed as its own verified commit (unit/integration tests +
`clippy -D warnings` for the touched crates):

| Item | Status   | Notes                                                                                                        |
| ---- | -------- | ------------------------------------------------------------------------------------------------------------ |
| 1.1  | **DONE** | `ah-recorder::session_moments::serve_session_moments` — UDS `POST /v1/session-moments` → fusion.             |
| 1.2  | open     | Shim `FileWritten → AgentHarborFS snapshot` fusion wiring — not started.                                     |
| 1.3  | **DONE** | `probe_mitm_ca` → typed `MitmActivationDecision`; hashes trust bundle vs fingerprint, fail-closed.           |
| 2.1  | **DONE** | `BaseFlavor` enum + `[base].flavor` validation + family-compat in `ah-vm-recipe`.                            |
| 2.2  | **DONE** | KubeVirt `VirtualMachine`+VMI split mode (`KubeVirtCreateMode`); graceful `stop_vm`.                         |
| 3.1  | open     | Subprocess-test isolation — Linux-CI gate; see Linux-Build-Host-Required-Work §8.                            |
| 3.2  | **DONE** | Verified already closed by SC23 — callers route through `ah_agents::test_utils::llm_api_proxy_bin`.          |
| 3.3  | open     | LocalServices cross-binary integration test — harness pattern identified (`sc9_session_diff_forwarding.rs`). |
| 4.1  | **DONE** | `iid_oci` / `k8s_projected_token` / `nomad_workload_identity` enrollment verifiers (were 501).               |
| 4.2  | open     | Hetzner `build_image` — the trait exposes `upload_image`, not `build_image`; needs a design call.            |
| 5.1  | open     | Sandbox per-branch PathPolicy cells — explicitly its own tracked tasks (out of SC29 scope).                  |
| 5.2  | **DONE** | `parse_unified_diff_files` populates per-file `SessionDiffResponse.files` from the in-VM diff.               |

Companion Linux-build-host progress (`Linux-Build-Host-Required-Work.md`
§3 Family A): the `ah-linux-nixos-base` flake config now **evaluates and
builds** — four never-exercised blockers were fixed (the `ah-enroll`
shell/home conflicts, the UID-605 `isNormalUser` assertion, the
`useHostResolvConf` vs systemd-resolved assertion, the missing `pkgs.ah`
overlay) plus a stale `winfsp-sys` vendor hash in `nix/packages.nix`.

## 6. Items NOT in this file (cross-reference)

- Anything that needs a Linux build host with substantial disk +
  external services → [`Linux-Build-Host-Required-Work.md`](Linux-Build-Host-Required-Work.md).
- Anything already closed by an SC29 Phase 3 commit (see
  `git log --grep='SC29' agent-dev`).

## See also

- [`Linux-Build-Host-Required-Work.md`](Linux-Build-Host-Required-Work.md) — companion index for Linux-host-required items.
- [`SC16-Stabilization-Report.md`](SC16-Stabilization-Report.md) §"SC17–SC26 reconciliation" — the per-milestone closeout sweep this catalog complements.
- [`AH-Server-Consolidation.plan.org`](../milestones/AH-Server-Consolidation.plan.org) §Tests — the SC1-SC28 tracking table that drives the milestone status surface.
