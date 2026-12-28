<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words replacepkgs subtests
-->

# Linux Native Package Rollback Evidence Gate Test Design

## Scope

This gate is a Linux-only, Docker-backed evidence-bundle check for the native
package rollback fault-injection proofs. It consolidates the DEB, RPM, APK,
and Pacman core rollback proofs plus the matching AI-tools rollback proofs
into one prepared-guest release-style gate.

The default `just test-native-linux-package-rollback-evidence-gate` path
prepares and validates the maintained Docker base images, maps those prepared
image tags to the rollback proof distro variables, runs all eight rollback
proofs, and then inspects each nested proof evidence directory. The gate does
not rely on the matrix exit status alone.

For local triage, the gate can consume an existing prepared rollback matrix
evidence directory or a raw rollback matrix evidence directory. That path is
not the release proof; the default target must create fresh prepared rollback
matrix evidence.

## Evidence Contract

Every gate run creates a unique directory:

```text
target/test-logs/native-linux-package-rollback-evidence-gate/<run-id>/
```

The gate writes:

- `host.log` with orchestration timestamps and failure context.
- `prepared-rollback-matrix.log` when it runs the prepared rollback matrix.
- `rollback-evidence-gate-summary.json` with one entry per rollback proof,
  required artifacts, assertion checks, and pass/fail status.

The prepared wrapper writes:

```text
target/test-logs/native-linux-package-prepared-rollback-matrix/<run-id>/
```

with base-image preparation logs, validation logs, the prepared image
environment, the nested rollback matrix log, and
`prepared-rollback-matrix-summary.json`.

The raw rollback matrix writes:

```text
target/test-logs/native-linux-package-rollback-matrix/<run-id>/
```

with Docker metadata, effective image variables, per-subtest logs, parsed
nested evidence directories, and `rollback-matrix-summary.json`.

The matrix summary must contain exactly eight passing proof entries:

- DEB, RPM, APK, and Pacman core package rollback proofs.
- DEB, RPM, APK, and Pacman AI-tools split-package rollback proofs.

## Required Artifacts

For every proof, the gate requires package-family-aware rollback evidence:

- Host/container logs: `host.log`, `docker.log`, `versions.txt`, and
  `packages.txt`.
- Package build logs for version N and N+1 package artifacts plus
  `build-portable-binaries.log` and nFPM manifests.
- Package-manager fault logs and repair logs for the family:
  - DEB: `apt-upgrade-fault.*`, `dpkg-configure-after-fault.*`,
    `dpkg-audit-after-failed-upgrade.txt`, and
    `dpkg-audit-after-repair.txt`.
  - RPM: `dnf-upgrade-fault.*`, RPM scriptlet failure evidence, package query
    snapshots, and `rpm -Uvh --replacepkgs` repair logs.
  - APK: `apk-upgrade-fault.*`, scriptlet environment probe evidence, the
    unsupported runner's live reference and the refusal that names it, the
    killed runner's live reference and its removal, repository index evidence, and
    `apk fix --reinstall` repair logs.
  - Pacman: `pacman-upgrade-fault.*`, scriptlet environment probe evidence,
    generated `.INSTALL` hook inspections, package query snapshots, and
    `pacman -U --noconfirm` reinstall repair logs.
- Current metadata snapshots after initial N install, after the faulted
  package-manager attempt, after repair, and after final pass.
- Daemon PID evidence proving the daemon stays on N after the fault and
  advances to a successor only after repair.
- Activation-store tree snapshots and cleanup refusal/success logs.
- `assertions.json` proving package-manager use, fault route, repair route,
  current-pointer rollback behavior, old-process survival, post-failure new
  runner behavior, and cleanup behavior.

Core package proofs additionally require old, post-failure, and new runner
manifests, runner stdout/stderr logs, recorded session outputs, and
`/proc/<pid>/exe` captures showing old sessions remain rooted at version N
until they exit while repaired sessions use version N+1.

AI-tools package proofs additionally require direct stable-launcher metadata
for version N, post-failure, and version N+1, old/post-failure/new AI-tool
runner manifests, Codex readiness files, Codex cmdline captures, AI-tool
payload root assertions, and deterministic AI-tool payload evidence. These
proofs intentionally use deterministic shell fixture AI tools; decoded
third-party adapter protocol sessions with a mocked LLM remain outside this
gate.

## Failure Behavior

The gate fails closed. Missing commands, missing summaries, fewer or more than
eight proof entries, non-passing matrix records, absent evidence directories,
missing required files, empty evidence files, malformed JSON, wrong current
metadata, wrong runner payload roots, absent package-manager failure evidence,
or failed assertion predicates make the gate fail. Empty evidence files are
those the [evidence gate](Linux-Native-Package-Evidence-Gate-Test-Design.md#failure-behavior)
requires to have content; the `dpkg --audit` captures may also be empty, and
`dpkg-audit-after-repair.txt` is empty in every passing DEB proof.

On failure, the script prints the gate evidence directory and compact log path
summaries. Detailed package-manager, build, daemon, runner, AI-tool, and
cleanup logs remain in the nested proof evidence directories listed in
`rollback-evidence-gate-summary.json`.

## Non-goals

This gate partially satisfies M6 rollback coverage only for Docker-backed
Linux native package rollback proofs. It does not claim:

- Incus package rollback runs.
- Prepared VM pools, macOS, or Windows rollback proofs.
- AppImage rollback or auto-update behavior.
- Decoded real third-party adapter session events with a mocked LLM server.
- Post-takeover publication failure injection.
- Full release-gate policy enforcement across every package family.
