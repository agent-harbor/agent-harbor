<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahpacman prereq procps oniguruma libutempter pkgbuild noconfirm multilib
-->

# Incus Pacman Rollback Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the Pacman/Arch rollback path and proves two
Linux-verifiable fault points:

- `before-adoption`, where the successor daemon fails before current metadata
  is published.
- `after-successor-before-publication`, where the successor daemon has already
  taken over and then fails before current metadata is published.

The proof uses real version N and N+1 `.pkg.tar.zst` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests with `--packager archlinux`. The Incus guest installs,
fault-injects, and repairs those packages with real `pacman -U`, runs the
real daemon and real `ah agent record` runner processes, and reuses the
existing `guest-pacman-rollback-upgrade-driver.sh` semantics from the Docker
Pacman rollback proof. Unlike APK/apk, pacman does preserve the fault
environment variables into maintainer scriptlets, so both rollback faults
are real environment-variable injections rather than stale-runner
live-reference or activation-store pointer effective triggers. No LLM server
is needed for this slice.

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
binaries and real nFPM N/N+1 `.pkg.tar.zst` packages for `agent-harbor-fs`,
`agent-harbor-ai-tools` and `agent-harbor` with nfpm `--packager archlinux`. It copies the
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

The post-takeover publication-failure Just target reuses the same prepared
Arch Linux base, real nFPM `.pkg.tar.zst` packages, real `pacman -U`
transaction, and guest driver, but sets the Incus wrapper fault mode:

```text
AH_INCUS_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

The host forwards that mode to the guest as:

```text
AH_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

The guest injects
`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication` into the N+1
pacman upgrade attempt. That fault fires after the successor N+1 daemon takes
over but before current metadata publication succeeds. The expected rollback
state is generation N after the failed transaction: current metadata still
points at N, the original N runner remains live, the daemon is restored to N
from a new process instead of leaving the failed N+1 process in charge, and a
post-failure runner resolves to N. The repair step is the same real
`pacman -U` reinstall path; after repair, current metadata advances to N+1,
the daemon hands off to N+1, a new runner resolves to N+1, and cleanup
refuses live old N runners before succeeding after they exit. Guest evidence
must include post-takeover scriptlet logs that mention both successor
takeover and daemon rollback success.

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

The post-takeover publication-failure workload run creates:

```text
target/test-logs/incus-native-linux-pacman-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory, Incus
command logs, pulled guest evidence, and host assertions. The host
`assertions.json` confirms `status=passed`, `package_manager_pacman=true`,
the selected `rollback_fault_mode`, including
`rollback_fault_mode=before-adoption` for the before-adoption target and
`rollback_fault_mode=after-successor-before-publication` for the
post-takeover target, `old_runner_survived=true`, `daemon_remains_on_n=true`,
`post_failure_runner_on_n=true`, `repair_activated_n_plus_one=true`,
`new_runner_on_n_plus_one=true`, `cleanup_refused_live_old_runner=true`,
`cleanup_removed_old_after_runner_exit=true`, `guest_assertions_passed=true`,
`scriptlet_failure_evidence_recorded=true`,
`real_nfpm_pacman_packages_built=true`, `no_simulator_shortcuts=true`,
`clone_deleted_before_success=true`, `generated_base_deleted_or_external=true`,
and `generated_network_deleted_or_external=true`. In before-adoption mode
the host also confirms `daemon_pid_unchanged_after_fault=true`. In
post-takeover mode the host confirms
`post_takeover_fault_restored_daemon_from_new_n_process=true` and
`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`. Guest
evidence includes pacman package-manager logs, the faulted pacman status, the
`pacman-upgrade-fault.expected-error-lines.log` scriptlet error-line evidence,
current metadata snapshots, daemon PID snapshots, runner manifests,
`/proc/<pid>/exe` captures, live-reference snapshots, cleanup refusal/success
logs, the `ah-pacman-env-probe` package-manager environment probe evidence
showing pacman preserves `AH_DAEMON_UPGRADE_FAULT` and
`AH_DAEMON_ACTIVATION_FAULT` into `post_upgrade`, post-takeover
daemon-rollback evidence (`daemon-after-post-takeover-fault.txt`) when that
mode is selected, and guest `assertions.json`.

## Non-Goals

This bounded slice does not implement Incus `agent-harbor-ai-tools`,
real-adapter sessions, VM package workloads, macOS package workloads, Windows
package workloads, Linux package release-gate integration, AppImage
auto-update, non-Docker portable/AppImage platform coverage, broader
package-manager/container/VM rollback coverage, or full M6/M7 completion.

## The Package Set

Since BPP-M2p (`specs/Packaging.md` § Package Hierarchy, PKG-AREQ10) the
package that carries `ah` and its activation is `agent-harbor`, which depends
on `agent-harbor-fs` and `agent-harbor-ai-tools` of its own version; the
retired CLI-only package this proof installed before is no longer built. The
runner expands each production nFPM config with `nfpm-package-set.py`. The
`ah`, snapshot daemon, AgentHarborFS and proxy binaries are the real portable
builds. Every other payload is a stand-in: Appium, `oq`, the AI tools (unless
this proof stages its own versioned AI-tools payloads), and a stub Electron app
that nothing in the guest starts. Every dependency on a distribution package
except `tmux` and `fuse3` is left out, so the guest needs nothing the prepared
base images do not carry. The Electron libraries and the desktop stack are
checked by `tests/nfpm_package_relations_test.py` and the release's repository
installs, not here.
