<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words replacepkgs subtests
-->

# Linux Native Package Post-Takeover Rollback Evidence Gate Test Design

## Scope

This gate is a Linux-only, Docker-backed evidence-bundle check for all eight
completed native package-manager post-takeover publication-failure rollback
proofs: DEB/apt, RPM/dnf, APK/apk, and Pacman for both the core
`agent-harbor-fs`/CLI packages and the `agent-harbor-ai-tools` split package.

The default `just test-native-linux-package-post-takeover-rollback-evidence-gate`
path runs a fresh raw post-takeover rollback matrix and then inspects the
nested proof evidence directories. It does not trust the matrix exit status
alone. For local triage, the gate can consume an existing raw matrix evidence
directory with `--post-takeover-rollback-matrix-evidence-dir DIR` or
`AH_NATIVE_LINUX_PACKAGE_POST_TAKEOVER_ROLLBACK_EVIDENCE_INPUT_DIR`.

This is Linux/Docker package-manager post-takeover rollback evidence only. It
does not claim Incus, VM, macOS, Windows, AppImage auto-update,
real-adapter package-manager sessions, non-Docker coverage, or full M6/M7
release-gate policy.

## Matrix Contract

`just test-native-linux-package-post-takeover-rollback-matrix` runs exactly
these existing targets, sequentially under a repo-local `flock` lock:

- `test-native-linux-deb-post-takeover-rollback-upgrade`
- `test-native-linux-rpm-post-takeover-rollback-upgrade`
- `test-native-linux-apk-post-takeover-rollback-upgrade`
- `test-native-linux-pacman-post-takeover-rollback-upgrade`
- `test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade`
- `test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade`
- `test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade`
- `test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade`

Each matrix run writes:

```text
target/test-logs/native-linux-package-post-takeover-rollback-matrix/<run-id>/
```

with host environment metadata, Docker metadata, effective distro/image
variables for the core and AI-tools package-manager proofs, one full log per
nested proof, incremental `records.jsonl`, and
`post-takeover-rollback-matrix-summary.json`. Each summary record contains the
target name, status, exit status, subtest log path, and parsed nested evidence
directory.

The matrix has a side-effect-free `--print-command-plan` path and an exact
self-test-only target command override. The override is ignored unless the
explicit self-test flag is set.

On failure, the matrix prints only compact host context:

```text
evidence: <matrix evidence dir>
failed_target: <target>
failed_evidence: <nested evidence dir if parsed>
failed_log: <path> (<bytes> bytes)
```

## Gate Evidence

Each gate run writes:

```text
target/test-logs/native-linux-package-post-takeover-rollback-evidence-gate/<run-id>/
```

with `host.log`, the fresh matrix log when run by default, and
`post-takeover-rollback-evidence-gate-summary.json`. The summary records the
input matrix directory, the matrix summary, gate-level failures, and one proof
validation result per core or AI-tools package-family target.

## Required Nested Evidence

For all eight proofs, the gate validates:

- Host/container/build logs, including `host.log`, `docker.log`,
  `build-portable-binaries.log`, package build logs, nFPM manifests, and
  package lists.
- Package-manager fault and repair logs:
  - DEB: apt fault, dpkg configure repair, apt repair, and dpkg audit evidence.
  - RPM: dnf fault, rpm replacepkgs repair, rpm/dnf status and query evidence.
  - APK: apk fault, `apk fix --reinstall` repair, repair repository evidence,
    scriptlet environment evidence showing both fault variables stripped,
    current-pointer directory publication fault evidence, nonzero fault exit,
    and N+1 package database evidence.
  - Pacman: Pacman fault, Pacman reinstall repair, generated `.INSTALL`
    evidence, scriptlet environment evidence showing the activation fault is
    preserved, observed fault exit status, and N+1 package database evidence.
- Current metadata after installing N, after the post-takeover fault, and after
  repair. The fault must leave current on N; repair must advance current to
  N+1.
- The `current` pointer itself, read without following it (`lstat` and
  `readlink`), after installing N and after repair. Each time it must be a
  symlink whose target is the installed-version root that `current.json` names
  at that moment: a valid `current.json` beside a missing, dangling or
  non-symlink `current` fails the proof.
- Daemon rollback evidence under version N after the fault, with a restored
  daemon PID different from the pre-fault N daemon PID, plus daemon handoff to
  N+1 after repair.
- Successor fencing evidence after the fault: the failed N+1 successor
  daemon's PID and process start time, captured while it ran, and proof that
  this process has exited; and a daemon status query over the daemon socket,
  answered by the restored N daemon (its version and PID), listing the
  surviving sessions. A PID file that names the restored daemon while the
  successor still runs, or a socket that the successor answers, fails the
  proof.
- Old, post-failure, and new runner manifests and `/proc/<pid>/exe` captures.
  Old and post-failure runners must stay rooted at N; new repaired runners must
  use N+1.
- Live-reference snapshots and cleanup refusal/success logs.
- `assertions.json` booleans including
  `post_takeover_fault_restored_daemon_from_new_n_process`,
  `post_takeover_fault_logs_reported_takeover_and_rollback_success`,
  `post_takeover_fault_successor_exited`,
  `post_takeover_fault_restored_daemon_answers_status`,
  `current_metadata_stayed_on_n_after_fault`, repair success, old-runner
  survival, and package-manager-specific transaction assertions.

For the four `agent-harbor-ai-tools` proofs, the gate additionally requires
`agent-harbor-ai-tools` package build logs and nFPM manifests, old,
post-failure, and new AI-tool runner manifests, AI-tool runner
`/proc/<pid>/exe` captures, `codex` ready files, `codex` command-line captures,
direct `codex` launcher stdout/stderr evidence, deterministic shell fixture
payload assertions, direct `codex` payload-root assertions, old `codex`
survival assertions, and `n_plus_one_activation_root_contains_ai_tools`.

## Fixture Self-Test

`just test-native-linux-package-post-takeover-rollback-evidence-gate-self-test`
does not run Docker. It creates fixture matrix/proof evidence and proves:

- The gate accepts a complete eight-proof fixture.
- The gate fails closed for missing proof evidence.
- The gate fails closed for wrong core and AI-tools post-takeover proof
  evidence.
- The raw matrix self-test override is ignored without the exact self-test flag.
- The raw matrix self-test override exports failed target/evidence/log context
  compactly when a fixture target fails.

The self-test writes its own unique evidence directory and machine-readable
`assertions.json`.
