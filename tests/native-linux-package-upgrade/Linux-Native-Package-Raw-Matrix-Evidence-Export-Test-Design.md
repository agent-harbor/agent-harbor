<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words subtests
-->

# Linux Native Package Raw Matrix Evidence Export Test Design

## Scope

This is a fast contract test for the Docker/Linux raw package matrix wrappers:

- `run-linux-native-package-matrix.sh`
- `run-linux-native-package-rollback-matrix.sh`

It covers host-side evidence export behavior only. It does not run Docker,
build packages, execute package managers, validate Incus workloads, start VMs,
or exercise macOS or Windows package execution.

## Contract

Both raw matrix wrappers must:

- Run the expected eight Just-facing package targets for their matrix.
- Capture each subtest stdout/stderr in `subtests/<target>.log`.
- Parse the subtest `evidence: <path>` line into the matrix summary.
- Write `matrix-summary.json` or `rollback-matrix-summary.json`
  incrementally after each target.
- Record each result with `target`, `status`, `exit_status`, `log_path`, and
  `evidence_dir`.
- On failure, print compact host output containing `evidence:`,
  `failed_target:`, `failed_evidence:`, and
  `failed_log: <path> (<bytes> bytes)` without dumping full subtest logs.

The wrappers also expose a side-effect-free `--print-command-plan` mode. Local
fixture overrides are honored only when the exact wrapper self-test flag is set:

- `AH_NATIVE_PACKAGE_MATRIX_SELF_TEST=1`
- `AH_NATIVE_PACKAGE_ROLLBACK_MATRIX_SELF_TEST=1`

Leaked target-command override variables without those flags must be ignored,
and the command plan must still show the production `just <target>` execution
shape.

## Fixture Test

`just test-native-linux-package-raw-matrix-evidence-export` invokes both raw
wrappers in success and failure modes with a deterministic fixture target
command. The fixture receives the target name, creates a per-target evidence
directory, prints the normal `evidence:` line, and can fail a selected target
with a sentinel payload that must remain only in the subtest log.

The test validates:

- Success summaries contain all expected upgrade and rollback targets.
- Every summary result has status, exit status, log path, and an existing
  per-target evidence directory.
- Failure summaries are written before the wrapper exits and preserve the
  failed target evidence directory.
- Failure output contains `failed_target:`, `failed_evidence:`, and bounded
  `failed_log:` byte-size lines.
- The fixture sentinel payload is not printed inline to host stdout/stderr.
- Bogus override variables are ignored unless the matching self-test flag is
  set, using `--print-command-plan` without creating matrix evidence.

## Non-Goals

This test is not evidence that the package-manager proof bodies pass. Those
remain covered by the Docker-backed package targets, prepared matrix wrappers,
and evidence-bundle gates. This test also does not claim Incus package-manager
workloads, VM restore executors, macOS package execution, Windows package
execution, AppImage auto-update, or full M6/M7 release-gate coverage.
