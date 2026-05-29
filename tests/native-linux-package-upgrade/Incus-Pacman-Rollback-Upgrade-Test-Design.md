<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahpacman prereq procps oniguruma libutempter pkgbuild noconfirm multilib
-->

# Incus Pacman Rollback Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the Pacman/Arch before-adoption rollback path and
proves one Linux-verifiable fault point:

- `before-adoption`, where the successor daemon fails before current metadata
  is published.

The proof uses real version N and N+1 `.pkg.tar.zst` packages for
`agent-harbor-fs` and `agent-harbor-cli` built from the production nFPM
manifests with `--packager archlinux`. The Incus guest installs,
fault-injects, and repairs those packages with real `pacman -U`, runs the
real daemon and real `ah agent record` runner processes, and reuses the
existing `guest-pacman-rollback-upgrade-driver.sh` semantics from the Docker
Pacman rollback proof. Unlike APK/apk, pacman does preserve the fault
environment variables into maintainer scriptlets, so the rollback fault is
the real `AH_DAEMON_UPGRADE_FAULT=before-adoption` injection rather than a
stale-runner-live-reference effective trigger. No LLM server is needed for
this slice.

## Prepared Base Snapshot

The workload reuses the prepared Arch Linux Incus Pacman base recipe from
`test-incus-pacman-package-base`. That recipe is documented in
`Incus-Pacman-Upgrade-Test-Design.md` and writes evidence under:

```text
target/test-logs/incus-pacman-package-base/<run-id>/
```

The recipe creates generated `ah-incus-pacman-base-*` and
`ah-incus-pacman-clone-*` instances plus a generated `ahpacman*` Incus
bridge, downloads a fixed Arch prerequisite `.pkg.tar.zst` closure on the
host from `https://geo.mirror.pkgbuild.com/` (parsing each repo's `desc`
files to resolve the current `%FILENAME%`), builds a local repository with
host `repo-add agent-harbor-local-prereqs.db.tar.zst *.pkg.tar.zst`, pushes
the repository into the guest at `/opt/agent-harbor-pacman-prereq-repo`,
rewrites `/etc/pacman.conf` to disable the default `core`, `extra`, and
`multilib` mirrors and enable only the local `[agent-harbor-local-prereqs]`
repo with `SigLevel = Optional TrustAll`, validates Arch Linux and `pacman
-Sy --noconfirm --needed jq procps-ng ca-certificates bash fuse3 tmux`
prerequisites through a disposable clone, creates a base snapshot, writes
`env.sh`, and can preserve the base in keep mode for a workload runner. The
rollback workload accepts an externally supplied
`AH_INCUS_PACMAN_BASE_ENV_FILE` or calls
`prepare-incus-pacman-package-base.sh --keep` and owns cleanup of the
generated base and bridge.

## Workload Runner

`run-incus-pacman-rollback-upgrade-test.sh` builds portable Agent Harbor
binaries and real nFPM N/N+1 `.pkg.tar.zst` packages for `agent-harbor-fs`
and `agent-harbor-cli` with nfpm `--packager archlinux`. It copies the
prepared base snapshot to a disposable Incus clone, starts the clone, waits
for exec readiness, validates that guest `pacman -Sy --noconfirm --needed
jq procps-ng ca-certificates bash fuse3 tmux` still succeeds with only the
local file repo enabled, pushes the package archive plus
`guest-pacman-rollback-upgrade-driver.sh`, and runs that driver through
`incus exec`.

The host passes the rollback environment expected by the guest driver. The
default Just target keeps the before-adoption fault mode:

```text
AH_PACMAN_ROLLBACK_UPGRADE_VERSION_N
AH_PACMAN_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE
AH_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE=before-adoption
```

Inside the guest, the driver installs N, starts the real daemon and a long
running N `ah agent record` runner, injects
`AH_DAEMON_UPGRADE_FAULT=before-adoption` into the N+1 `pacman -U` upgrade
attempt, requires the pacman transaction to fail or to leave the activation
pointer on N, verifies current metadata remains on N, starts a post-failure
runner that still resolves to N, repairs the package configuration by
re-running `pacman -U` against the real N+1 `.pkg.tar.zst` packages without
the fault variable, verifies N+1 is activated, verifies a new runner
resolves to N+1, and proves cleanup refuses live old runners before
succeeding after they exit.

The host pulls `/evidence`, validates guest `assertions.json`, writes a host
`assertions.json`, deletes the disposable clone before success, and deletes
the generated base and `ahpacman*` network when the workload created them.
Failure output is compact and prints `evidence:` plus log path and byte-size
summaries. Missing Incus, missing package tools, failed guest prerequisites,
rollback assertion failures, or cleanup failures return nonzero.

## Evidence

The before-adoption workload run creates:

```text
target/test-logs/incus-native-linux-pacman-rollback-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory, Incus
command logs, pulled guest evidence, and host assertions. The host
`assertions.json` confirms `status=passed`, `package_manager_pacman=true`,
`rollback_fault_mode=before-adoption`, `old_runner_survived=true`,
`daemon_remains_on_n=true`, `daemon_pid_unchanged_after_fault=true`,
`post_failure_runner_on_n=true`, `repair_activated_n_plus_one=true`,
`new_runner_on_n_plus_one=true`, `cleanup_refused_live_old_runner=true`,
`cleanup_removed_old_after_runner_exit=true`, `guest_assertions_passed=true`,
`scriptlet_failure_evidence_recorded=true`,
`real_nfpm_pacman_packages_built=true`, `no_simulator_shortcuts=true`,
`clone_deleted_before_success=true`, `generated_base_deleted_or_external=true`,
and `generated_network_deleted_or_external=true`. Guest evidence includes
pacman package-manager logs, the faulted pacman status, the
`pacman-upgrade-fault.expected-error-lines.log` scriptlet error-line evidence,
current metadata snapshots, daemon PID snapshots, runner manifests,
`/proc/<pid>/exe` captures, live-reference snapshots, cleanup refusal/success
logs, the `ah-pacman-env-probe` package-manager environment probe evidence
showing pacman preserves `AH_DAEMON_UPGRADE_FAULT` and
`AH_DAEMON_ACTIVATION_FAULT` into `post_upgrade`, and guest `assertions.json`.

## Non-Goals

This bounded slice does not implement Incus Pacman post-takeover publication
failure rollback, Incus `agent-harbor-ai-tools`, real-adapter sessions, VM
package workloads, macOS package workloads, Windows package workloads, Linux
package release-gate integration, AppImage auto-update, non-Docker
portable/AppImage platform coverage, broader package-manager/container/VM
rollback coverage, or full M6/M7 completion.
