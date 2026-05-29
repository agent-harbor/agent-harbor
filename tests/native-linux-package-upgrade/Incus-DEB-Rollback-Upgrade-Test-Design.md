<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahdeb dpkg nFPM netplan prereqs
-->

# Incus DEB Rollback Upgrade Test Design

## Scope

This test is the second real Incus package-manager workload proof for the M6
installed-version activation campaign. It is scoped to the core DEB/apt
rollback path with the before-adoption activation fault only.

The proof uses real version N and N+1 `.deb` packages for
`agent-harbor-fs` and `agent-harbor-cli` built from the production nFPM
manifests. The Incus guest installs, fault-injects, and repairs those
packages with real `apt` and `dpkg`, runs the real daemon and real
`ah agent record` runner processes, and reuses the existing
`guest-deb-rollback-upgrade-driver.sh` semantics from the Docker DEB rollback
proof. No LLM server is needed for this slice.

## Prepared Base Snapshot

The workload reuses the prepared Ubuntu Incus DEB base recipe from
`test-incus-deb-package-base`. That recipe is documented in
`Incus-DEB-Upgrade-Test-Design.md` and writes evidence under:

```text
target/test-logs/incus-deb-package-base/<run-id>/
```

The recipe creates generated `ah-incus-deb-base-*` and
`ah-incus-deb-clone-*` instances plus a generated `ahdeb*` Incus bridge,
validates Ubuntu 24.04 and apt prerequisites, creates a base snapshot, writes
`env.sh`, and can preserve the base in keep mode for a workload runner. The
rollback workload accepts an externally supplied `AH_INCUS_DEB_BASE_ENV_FILE`
or calls `prepare-incus-deb-package-base.sh --keep` and owns cleanup of the
generated base and bridge.

## Workload Runner

`run-incus-deb-rollback-upgrade-test.sh` builds portable Agent Harbor binaries
and real nFPM N/N+1 `.deb` packages for `agent-harbor-fs` and
`agent-harbor-cli`. It copies the prepared base snapshot to a disposable Incus
clone, starts the clone, waits for exec and network readiness, pushes the
package archive plus `guest-deb-rollback-upgrade-driver.sh`, and runs that
driver through `incus exec`.

The host passes the same rollback environment used by the Docker target:

```text
AH_DEB_ROLLBACK_UPGRADE_VERSION_N
AH_DEB_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE
AH_DEB_ROLLBACK_UPGRADE_FAULT_MODE=before-adoption
```

Inside the guest, the driver installs N, starts the real daemon and a long
running N `ah agent record` runner, injects
`AH_DAEMON_UPGRADE_FAULT=before-adoption` into the N+1 apt upgrade attempt,
requires the apt/dpkg transaction to fail, verifies current metadata remains
on N, starts a post-failure runner that still resolves to N, repairs the
package configuration with `dpkg --configure -a` and `apt-get install -f`,
verifies N+1 is activated, verifies a new runner resolves to N+1, and proves
cleanup refuses live old runners before succeeding after they exit.

The host pulls `/evidence`, validates guest `assertions.json`, writes a host
`assertions.json`, deletes the disposable clone before success, and deletes
the generated base and network when the workload created them. Failure output
is compact and prints `evidence:` plus log path and byte-size summaries.
Missing Incus, missing package tools, failed guest prerequisites, rollback
assertion failures, or cleanup failures return nonzero.

## Evidence

Every workload run creates:

```text
target/test-logs/incus-native-linux-deb-rollback-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory, Incus
command logs, pulled guest evidence, and host assertions. The host
`assertions.json` confirms `status=passed`, `package_manager=apt`,
`rollback_fault_mode=before-adoption`, old runner survival, post-failure
runner root N, repair activation of N+1, new runner root N+1, cleanup
refusal/success, pulled guest evidence, clone deletion before success, and
generated base/network cleanup. Guest evidence includes apt/dpkg logs, the
faulted apt status, `dpkg --audit` before and after repair, current metadata
snapshots, daemon PID snapshots, runner manifests, `/proc/<pid>/exe`
captures, live-reference snapshots, cleanup refusal/success logs, and guest
`assertions.json`.

## Non-Goals

This bounded slice does not implement RPM/dnf, APK/apk, Pacman/Arch,
post-takeover rollback, `agent-harbor-ai-tools`, real-adapter sessions, VM
package workloads, macOS package workloads, Windows package workloads, Linux
package release-gate integration, AppImage auto-update, non-Docker
portable/AppImage platform coverage, broader package-manager/container/VM
rollback coverage, or full M6/M7 completion.
