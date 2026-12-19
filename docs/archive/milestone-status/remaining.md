# Remaining status records

The branch base `61cf092f1fb2f8707d74365fd637caacc07fc1dc` has 12 paths
matching `git ls-tree -r --name-only HEAD | grep '\.status\.md$'` (9,916 lines).
Substitute the base SHA for HEAD to reproduce the inventory. This supplements
the [earlier 46 records](README.md). Original line numbers below refer to that
base. Reports, proposed designs and old “verified” labels retain their dates.
A test name identifies what to inspect, without implying a new run.

## macOS sandbox

`Mac-AgentHarborFS-Sandbox-Tests.status.md` (1,005 lines) →
[March 11 report and December observations](2026-03-11-Mac-AgentHarborFS-Sandbox-Tests.md).
The [Sandbox Hardening plan](../../../milestones/2026-09-29-Sandbox-Hardening-and-Cleanup.milestones.org)
owns the remaining daemon checks. The March numbering restarts at 1.
The “production-ready” conclusion does not establish all twelve earlier items.

- **1–3, 6, 9 (March 2–3, 8).** Merge PTY, protocol, launch, followers
  and end-to-end status into MACINT-M1. Compare
  [CLI](../../../crates/ah-cli/src/sandbox.rs) `build_macos_launch_request`
  and the accepted-launch tests at 11164–11326 with
  [server](../../../crates/ah-fs-snapshots-daemon/src/server.rs) modes 1/3/2
  at 3093–3167 and `exit_status_is_published_to_session_socket` and
  `signal_terminates_child_via_session_socket`. The [smoke script](../../../scripts/test-macos-interpose-e2e.sh)
  checks echo, status, cwd and denied writes. Interactive resize, signals and
  concurrent replay still need joint evidence.
- **4–5 (March 4–5), December priorities 0–3.** MACINT-M1 retains data-plane,
  path policy, routing, skips and isolation checks. The December write blocker
  predates [Unix copy-up](../../../crates/agentharborfs-core/src/vfs.rs)
  at 9893 and [test_fd_open_write_copyup_from_lower](../../../crates/agentharborfs-core/src/tests/unix.rs)
  at 1322. These do not resolve the [transport and symlink observations](2026-03-11-Mac-AgentHarborFS-Sandbox-Tests.md#remaining-failing-tests)
  on macOS. Check the CLI's socket override tests at 9528–9578 and staging
  code at 2704 against [MACSB-AREQ4](../../../specs/Sandboxing/Local-Sandboxing-on-macOS.md).
  The full overlay remains with [Native Session Migration](../../../milestones/Native-Session-Migration.milestones.org)
  lines 122–129, awaiting [BPP-M4](../../../milestones/2026-11-02-Background-Process-Packaging.milestones.org)
  (signed FSKit delivery check at 3730).
- **7–8 (March 1, 6, 8).** MACINT-M1 retains workflow, telemetry and grouped CI
  coverage. [Justfile](../../../Justfile) lines 3543, 3986 and 4151 and the
  [developer guide](../../development/daemon-development.md) identify entry
  points. No permission or daemon changes were made.
- **10 and 12.** Archive the proposed prebuilt image, sub-100 ms benchmark,
  Seatbelt-only comparison and decision criteria (lines 375–459) alongside
  the four alternatives. The CLI already selects between approaches at
  2650–2708. MACSB-AREQ4 specifies the full FSKit root in place of the
  proposed minimal image. Neither prototype nor performance target is certified.
- **11 (March 6–7).** MACINT-M2 retains limits, input validation, audit,
  timeout, cleanup and recovery. Server lines 2920 and 3802 handle inactivity.
  That leaves the combined failure and shutdown tests open. The
  [optional ideas](2026-03-11-Mac-AgentHarborFS-Sandbox-Tests.md#known-issues--future-work)
  remain proposals, with follower coverage folded into MACINT-M1.

## Process fleet

`crates/ah-mux/process-fleet.status.md` (135 lines, no IDs) →
[Process Fleet PF-M1](../../../milestones/Process-Fleet.milestones.org).
All 38 deliverables across binary, Compose, expansion, Tmuxinator, templates,
direct CLI and health supervision remain planned. Preserve the 5 unit,
8 integration and 6 end-to-end scenarios separately. The [manifest](../../../crates/ah-mux/Cargo.toml)
and [backend tests](../../../crates/ah-mux/tests/integration_tests.rs)
(`helper_split_pane`, `helper_run_command`) supply building blocks.
Filtering `cargo metadata --offline --locked --no-deps --format-version 1`
to ah-mux returned only `ah_mux` (lib), `integration_tests` and `measure_size`
(tests). There is no process-fleet binary to exercise.

## Primed evaluator

`primed-evaluator.status.md` (471 lines) → [July 17 verification log](2026-07-17-primed-evaluator.md#milestones).
Retain task 55 as a dated campaign. [Workflow Commands](../../../milestones/ah-workflow-commands.milestones.org)
tracks subsequent routing and verification (lines 785–835 and M14).
Compare [spec.rs](../../../crates/ah-cli/src/spec.rs) with the original criteria.

- **M1, M2.** Guarded apply and severity. See `run_apply_findings`,
  `apply_findings_with_agent`, accepted-only and empty-set tests at 6918
  and 7023, and severity serialization and default tests at 6770 and 6833.
  The [apply subcommand](../../../ah-lib/loops/subcommands/spec-apply-findings.ts)
  is also part of the current route.
- **M3, M4.** Direct apply and natural turn end versus deterministic convergence.
  Compare the prompt and probe tests at 8122–8156, fixed Manager dispatch at
  8248, review rounds at 8549, consolidate default at 9240 and the
  [ledger tests](../../../ah-lib/tests/refinement-round.test.ts).
  The original watchdog design is historical. The July log's scoped runs
  do not establish a current full CLI suite pass.

## Dashboard QA

`qa-dashboard-fixes.status.md` (475 lines) → [February 14 QA record](2026-02-14-qa-dashboard-fixes.md#latest-update-2026-02-14).
Archive A–I (Q1–Q7), sessions 1–11 and DS regressions as observations.
The full campaign recorded 479 passes and one failure. Only the focused
G and H reruns recorded 30/30 and 20/20. Compare the [harness](../../../scripts/qa-dashboard-live.sh)
DS-065 retry loop at 1202 and DS-070 fast completion at 1603 with the
[handoff](../../../notes/ghostty-dashboard-arena-rebased-handoff.md).
Draft navigation still has [input](../../../crates/ah-tui/tests/prd_input_tests.rs)
and [fuzz](../../../crates/ah-tui/tests/fuzz_viewmodel_tests.rs) cases at
463 and 157. No new dashboard campaign is inferred from those fixtures.

## Eight adapter records

The [adapter inventory](adapters.md) covers the shared interface and seven
providers (7,830 lines), including the individual source names, original
IDs, design links, integration paths, current tests and open acceptance
criteria in Cloud Sessions LEGACY-M10. All live behavior remains unverified.
