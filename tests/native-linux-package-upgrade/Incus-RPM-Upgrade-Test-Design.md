<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahrpm checksig prereq procps rpmkeys
-->

# Incus RPM Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the core RPM/dnf upgrade path only.

The proof uses real version N and N+1 `.rpm` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests. The Incus guest installs and upgrades those packages with real
`dnf` and `rpm`, runs the real daemon handoff path, and uses the existing
`guest-rpm-upgrade-driver.sh` assertions for packaged `ah agent record`
live runners. No LLM server is needed for this slice.

## Prepared Base Snapshot

The prepared RPM-family Incus snapshot recipe is a separate maintained
artifact from the workload runner. `prepare-incus-rpm-package-base.sh` creates
evidence under:

```text
target/test-logs/incus-rpm-package-base/<run-id>/
```

The recipe defaults to the documented Rocky Linux 9 Incus image reference
`images:rockylinux/9`. Rocky Linux 9 is used because the local preflight found
that `incus image info images:rockylinux/9` is available while
`images:fedora/40` is not. When `AH_INCUS_RPM_IMAGE_REF` is supplied, it must
name a local cached Incus image alias or fingerprint; the default remote
reference is the only remote image reference used by this recipe.

The recipe creates unique generated resources named `ah-incus-rpm-base-*` and
`ah-incus-rpm-clone-*`, plus a short per-run generated Incus bridge named
`ahrpm*`. It downloads a small fixed Rocky Linux 9 prerequisite RPM set on the
host from `https://dl.rockylinux.org/pub/rocky/9/`, verifies each RPM's
signature with host `rpmkeys --checksig` against the Rocky Linux 9 key pinned
in the recipe (as [Daemon-Hot-Upgrade-Integration-Test-Design.md](../../specs/Daemon-Hot-Upgrade-Integration-Test-Design.md#prepared-guest-environments-and-leasing) requires), builds a local repository with host `createrepo_c`, and pushes
that repository into the guest. The guest is configured with only the local
`file:///opt/agent-harbor-rpm-prereq-repo` dnf repo enabled, so the proof does
not depend on guest-side remote dnf metadata.

The base starts from Rocky Linux 9, validates that `/etc/os-release` is a
Rocky/RHEL-family version 9 environment, installs and validates real
prerequisites with guest `dnf`/`rpm` (`jq`, `procps-ng`, `ca-certificates`,
`tar`, `tmux`, and `fuse3`/`fusermount3`), writes a prepared marker, stops the
base, creates the snapshot, then copies the snapshot to a disposable validation
clone and validates that the clone can start and run the package-manager
commands. The unchanged guest driver still runs `dnf install -y jq procps-ng
ca-certificates`; the base recipe proves that command succeeds against the
local repo with external Rocky repositories disabled.

The env file contains at least:

```text
AH_INCUS_RPM_BASE_INSTANCE
AH_INCUS_RPM_SNAPSHOT_NAME
AH_INCUS_RPM_PROJECT
AH_INCUS_RPM_BASE_ARTIFACT_ID
AH_INCUS_RPM_NETWORK_NAME
```

By default the recipe validates and cleans all generated Incus resources before
returning success. `--keep` preserves the generated base snapshot and network
for a workload runner while still deleting the disposable validation clone.
A preparation that fails removes its instance and network even in keep mode.
Failures are fail-closed: missing Incus, an unreachable Incus daemon, missing
host `curl`, `rpm`, or `createrepo_c`, missing Rocky/RHEL-family RPM
prerequisites, guest local-repo validation failure, or cleanup failure returns
nonzero and prints compact `evidence:` plus log path/size summaries.

## Workload Runner

`run-incus-rpm-upgrade-test.sh` is the workload proof. It builds portable
Agent Harbor binaries and real nFPM N/N+1 `.rpm` packages the same way the
Docker `run-rpm-upgrade-test.sh` runner does. It then acquires a prepared
Rocky Linux 9 Incus base snapshot:

- If `AH_INCUS_RPM_BASE_ENV_FILE` is supplied, the runner sources that env
  file and treats the base snapshot as externally managed.
- Otherwise the runner calls `prepare-incus-rpm-package-base.sh --keep`,
  sources the generated env file, and deletes the generated base and network
  before the workload returns success.

For the workload itself, the runner copies the base snapshot into a uniquely
named disposable `ah-incus-rpm-clone-*` clone, starts the clone, pushes
`/packages`, `guest-rpm-upgrade-driver.sh`, and an empty `/evidence`
directory, validates that guest `dnf install -y jq procps-ng ca-certificates`
still succeeds with only the local file repo enabled, then runs the unchanged
RPM guest driver through `incus exec` with `AH_RPM_UPGRADE_VERSION_N` and
`AH_RPM_UPGRADE_VERSION_N_PLUS_ONE`.

The guest proof installs N with real `dnf`, starts a packaged N daemon and an
old packaged `ah agent record` runner, upgrades to N+1 with real `dnf`,
verifies the old N runner survives, observes successor daemon handoff to N+1,
starts a new runner on N+1, verifies cleanup refuses while the old runner is
live, then verifies cleanup succeeds after the old runner exits.

The host pulls `/evidence` back into the workload evidence directory, validates
the guest `assertions.json`, writes a host `assertions.json` containing the
clone name, base artifact id, versions, `package_manager=dnf`, old-runner
survival, daemon handoff, cleanup refusal/success, real RPM package build
checks, guest evidence pull status, generated name checks, no-simulator
shortcuts, and base/clone/network cleanup, and deletes the clone before
reporting success. On failure, the runner captures Incus list, config, and
instance log evidence, pulls any guest evidence that exists, and cleans or
quarantines only generated `ah-incus-rpm-*` instance resources and generated
`ahrpm*` networks.

## Evidence

Every workload run creates:

```text
target/test-logs/incus-native-linux-rpm-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory, Incus
command logs, pushed package archive metadata, pulled guest evidence, and
machine-readable host assertions. The guest evidence remains the evidence
produced by `guest-rpm-upgrade-driver.sh`, including runner manifests,
`/proc/<pid>/exe` captures, daemon PID metadata, dnf/rpm package-manager logs,
activation-store snapshots, cleanup refusal/success logs, and guest
`assertions.json`.

## Non-Goals

This bounded slice does not implement RPM rollback or post-takeover rollback,
DEB/apt, APK/apk, Pacman/Arch, Incus `agent-harbor-ai-tools`, real adapter
package-manager sessions, mocked LLM server flows, VM package workloads,
macOS package workloads, Windows package workloads, Linux package release-gate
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
