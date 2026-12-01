<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words subtests
-->

# Linux Native Package Evidence Gate Test Design

## Scope

This gate is a Linux-only, Docker-backed evidence-bundle check for the native
package upgrade proofs. It runs, or explicitly consumes, the prepared native
Linux package matrix evidence and then inspects each nested proof evidence
directory. The gate does not rely on the matrix exit status alone.

The default `just test-native-linux-package-evidence-gate` path runs
`run-linux-native-package-prepared-matrix.sh`, so the proof starts from the
maintained Docker base images before validating the nested package evidence.
For local triage, the script can consume an existing prepared-matrix evidence
directory or a raw package-matrix evidence directory, but the default target
must always create fresh prepared-matrix evidence.

## Evidence Contract

Every gate run creates a unique directory:

```text
target/test-logs/native-linux-package-evidence-gate/<run-id>/
```

The gate writes:

- `host.log` with orchestration timestamps and failure context.
- `prepared-matrix.log` when it runs the prepared matrix itself.
- `evidence-gate-summary.json` with one entry per package proof, all required
  artifacts, assertion checks, and pass/fail status.

The gate accepts a prepared-matrix summary by reading
`prepared-matrix-summary.json` and following `matrix_evidence_dir`. It accepts a
raw package-matrix evidence directory by reading `matrix-summary.json`
directly. In both cases, the matrix summary must contain exactly eight passing
proof entries with evidence directories:

- DEB, RPM, APK, and Pacman core package upgrade proofs.
- DEB, RPM, APK, and Pacman AI-tools split-package upgrade proofs.

## Required Artifacts

For every proof, the gate requires package-family-aware evidence:

- Host/container logs: `host.log`, `docker.log`, and `versions.txt`.
- Package build logs for version N and N+1 package artifacts plus
  `build-portable-binaries.log`, nFPM manifests, and `packages.txt`.
- Package-manager logs for the family:
  - DEB: `apt-update`, `apt-prereqs`, `apt-install-*`, and `dpkg-query`.
  - RPM: `dnf-prereqs`, `dnf-install-*`, and `rpm-query`.
  - APK: `apk-bootstrap.log`, `apk-prereqs`, `apk-add-*`, and `apk-query`.
  - Pacman: `pacman-prereqs`, `pacman-install-*`, `pacman-query`,
    `pacman.log`, and generated package hook/file inspection logs.
- Daemon PID and executable evidence through `daemon.pid.json` where available,
  daemon live-reference snapshots, and `daemon-*.proc-exe.txt` captures.
- Activation-store current metadata in `current.json`.
- Live-reference snapshots in `live-references/` and activation-store tree
  snapshots in `activation-store.tree`.
- Cleanup refusal and success evidence: stdout, stderr, refusal status, and
  assertions proving refusal while the old runner is live and removal after the
  old runner exits.
- `assertions.json` proving version N, version N+1, package-manager use,
  daemon handoff/PID advancement, live old-process survival, N+1 post-upgrade
  execution, and cleanup behavior.

Core package proofs additionally require old and new runner manifests, runner
stdout/stderr logs, recorded session outputs, and `/proc/<pid>/exe` captures
for the old runner before and after upgrade plus the new runner after upgrade.

AI-tools package proofs additionally require direct stable-launcher metadata
for version N and N+1, the old AI-tool runner manifest, old AI-tool readiness
metadata, old AI-tool cmdline captures before and after upgrade, AI-tool
payload root assertions, and deterministic AI-tool payload evidence. These
proofs intentionally use deterministic shell fixture AI tools; real
third-party adapter protocol sessions remain outside this gate.

## Failure Behavior

The gate fails closed. Missing commands, missing summaries, fewer or more than
eight proof entries, non-passing matrix records, absent evidence directories,
missing required files, empty evidence files, malformed JSON, or failed
assertion predicates make the gate fail. Every required file must have content
except a command's stdout and stderr captures, which a successful command may
leave empty.

On failure, the script prints the gate evidence directory and compact log path
summaries. Detailed package-manager, build, daemon, runner, and cleanup logs
remain in the nested proof evidence directories listed in
`evidence-gate-summary.json`.

## Non-goals

This gate partially satisfies M6
`package_upgrade_evidence_bundle_contains_required_artifacts` only for
Docker-backed Linux native package upgrade proofs. The RPM/dnf, APK/apk, and
Pacman/Arch AI-tools rollback fault-injection proofs are separate
Docker-backed targets with their own evidence bundles under
`target/test-logs/native-linux-rpm-ai-tools-rollback-upgrade/<run-id>/`,
`target/test-logs/native-linux-apk-ai-tools-rollback-upgrade/<run-id>/`, and
`target/test-logs/native-linux-pacman-ai-tools-rollback-upgrade/<run-id>/`;
they are not part of the eight-entry prepared matrix consumed by this gate.
The gate does not claim:

- Decoded real third-party adapter session events with a mocked LLM server.
- Incus package-upgrade runs.
- Prepared VM pools, macOS, or Windows package-upgrade proofs.
- AppImage proofs.
- Broader successor-daemon fault injection.
- Full release-gate policy enforcement across every package family.
