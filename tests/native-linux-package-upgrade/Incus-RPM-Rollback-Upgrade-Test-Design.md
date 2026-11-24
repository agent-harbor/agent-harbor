<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahrpm createrepo prereq prereqs procps replacepkgs rockylinux
-->

# Incus RPM Rollback Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the RPM/dnf rollback path and proves two
Linux-verifiable fault points:

- `before-adoption`, where the successor daemon fails before current metadata
  is published.
- `after-successor-before-publication`, where the successor daemon has already
  taken over and then fails before current metadata is published.

The proof uses real version N and N+1 `.rpm` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests. The Incus guest installs, fault-injects, and repairs those
packages with real `dnf` and `rpm`, runs the real daemon and real
`ah agent record` runner processes, and reuses the existing
`guest-rpm-rollback-upgrade-driver.sh` semantics from the Docker RPM
rollback proof. No LLM server is needed for this slice.

## Prepared Base Snapshot

The workload reuses the prepared Rocky Linux 9 Incus RPM base recipe from
`test-incus-rpm-package-base`. That recipe is documented in
`Incus-RPM-Upgrade-Test-Design.md` and writes evidence under:

```text
target/test-logs/incus-rpm-package-base/<run-id>/
```

The recipe creates generated `ah-incus-rpm-base-*` and
`ah-incus-rpm-clone-*` instances plus a generated `ahrpm*` Incus bridge,
downloads a fixed Rocky Linux 9 prerequisite RPM set on the host from
`https://dl.rockylinux.org/pub/rocky/9/`, verifies the RPM metadata with host
`rpm`, builds a local repository with host `createrepo_c`, pushes the
repository into the guest, configures the guest with only the local
`file:///opt/agent-harbor-rpm-prereq-repo` dnf repo enabled, validates
Rocky/RHEL-family version 9 and dnf/rpm prerequisites through a disposable
clone, creates a base snapshot, writes `env.sh`, and can preserve the base in
keep mode for a workload runner. The rollback workload accepts an externally
supplied `AH_INCUS_RPM_BASE_ENV_FILE` or calls
`prepare-incus-rpm-package-base.sh --keep` and owns cleanup of the generated
base and bridge.

## Workload Runner

`run-incus-rpm-rollback-upgrade-test.sh` builds portable Agent Harbor binaries
and real nFPM N/N+1 `.rpm` packages for `agent-harbor-fs`, `agent-harbor-ai-tools`
and `agent-harbor`. It copies the prepared base snapshot to a disposable Incus
clone, starts the clone, waits for exec readiness, validates that guest
`dnf install -y jq procps-ng ca-certificates` still succeeds with only the
local file repo enabled, pushes the package archive plus
`guest-rpm-rollback-upgrade-driver.sh`, and runs that driver through
`incus exec`.

The host passes the rollback environment expected by the guest driver. The
default Just target keeps the before-adoption fault mode:

```text
AH_RPM_ROLLBACK_UPGRADE_VERSION_N
AH_RPM_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE
AH_RPM_ROLLBACK_UPGRADE_FAULT_MODE=before-adoption
```

Inside the guest, the driver installs N, starts the real daemon and a long
running N `ah agent record` runner, injects
`AH_DAEMON_UPGRADE_FAULT=before-adoption` into the N+1 dnf upgrade attempt,
requires the dnf/rpm transaction to fail or to leave the activation pointer
on N, verifies current metadata remains on N, starts a post-failure runner
that still resolves to N, repairs the package configuration with
`rpm -Uvh --replacepkgs` against the real N+1 RPMs, verifies N+1 is activated,
verifies a new runner resolves to N+1, and proves cleanup refuses live old
runners before succeeding after they exit.

The post-takeover publication-failure Just target reuses the same prepared
Rocky Linux base, real nFPM `.rpm` packages, real `dnf`/`rpm` transaction, and
guest driver, but sets the Incus wrapper fault mode:

```text
AH_INCUS_RPM_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

The host forwards that mode to the guest as:

```text
AH_RPM_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication
```

The guest injects
`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication` into the N+1
dnf upgrade attempt. That fault fires after the successor N+1 daemon takes
over but before current metadata publication succeeds. The expected rollback
state is generation N after the failed transaction: current metadata still
points at N, the original N runner remains live, the daemon is restored to N
from a new process instead of leaving the failed N+1 process in charge, and a
post-failure runner resolves to N. The repair step is the same real
`rpm -Uvh --replacepkgs` path; after repair, current metadata advances to
N+1, the daemon hands off to N+1, a new runner resolves to N+1, and cleanup
refuses live old N runners before succeeding after they exit. Guest evidence
must include post-takeover scriptlet logs that mention both successor takeover
and daemon rollback success.

The host pulls `/evidence`, validates guest `assertions.json`, writes a host
`assertions.json`, deletes the disposable clone before success, and deletes
the generated base and `ahrpm*` network when the workload created them.
Failure output is compact and prints `evidence:` plus log path and byte-size
summaries. Missing Incus, missing package tools, failed guest prerequisites,
rollback assertion failures, or cleanup failures return nonzero.

## Evidence

The before-adoption workload run creates:

```text
target/test-logs/incus-native-linux-rpm-rollback-upgrade/<run-id>/
```

The post-takeover publication-failure workload run creates:

```text
target/test-logs/incus-native-linux-rpm-post-takeover-rollback-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory, Incus
command logs, pulled guest evidence, and host assertions. The host
`assertions.json` confirms `status=passed`, `package_manager_dnf=true`,
the selected `rollback_fault_mode`, including
`rollback_fault_mode=before-adoption` for the before-adoption target and
`rollback_fault_mode=after-successor-before-publication` for the
post-takeover target, `old_runner_survived=true`, `daemon_remains_on_n=true`,
`post_failure_runner_on_n=true`, `repair_activated_n_plus_one=true`,
`new_runner_on_n_plus_one=true`, `cleanup_refused_live_old_runner=true`,
`cleanup_removed_old_after_runner_exit=true`, `guest_assertions_passed=true`,
`real_nfpm_rpm_packages_built=true`, `no_simulator_shortcuts=true`,
`rpm_repair_left_no_incomplete_packages=true`,
`clone_deleted_before_success=true`, `generated_base_deleted_or_external=true`,
and `generated_network_deleted_or_external=true`. In before-adoption mode
the host also confirms `daemon_pid_unchanged_after_fault=true`. In
post-takeover mode the host confirms
`post_takeover_fault_restored_daemon_from_new_n_process=true` and
`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`. Guest
evidence includes dnf/rpm package-manager logs, the faulted dnf status, the
`rpm-upgrade-fault.expected-error-lines.log` scriptlet error-line evidence,
current metadata snapshots, daemon PID snapshots, runner manifests,
`/proc/<pid>/exe` captures, live-reference snapshots, cleanup refusal/success
logs, `rpm-verify-after-repair.txt` showing no missing files after repair,
post-takeover daemon-rollback evidence
(`daemon-after-post-takeover-fault.txt`) when that mode is selected, and
guest `assertions.json`.

## Non-Goals

This bounded slice does not implement Incus APK/apk, Incus Pacman/Arch, Incus
`agent-harbor-ai-tools`, real-adapter sessions, VM package workloads, macOS
package workloads, Windows package workloads, Linux package release-gate
integration, AppImage auto-update, non-Docker portable/AppImage platform
coverage, broader package-manager/container/VM rollback coverage, or full
M6/M7 completion.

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
