<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahdeb netplan
-->

# Incus DEB Upgrade Test Design

## Scope

This test is the first real Incus package-manager workload proof for the M6
installed-version activation campaign. It is scoped to the core DEB/apt
upgrade path only.

The proof uses real version N and N+1 `.deb` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests. The Incus guest installs and upgrades those packages with real
`apt`, runs the real daemon handoff path, and uses the same `ah agent record`
live-runner assertions as the Docker DEB upgrade proof. No LLM server is
needed for this slice.

## Prepared Base Snapshot

The prepared Ubuntu Incus snapshot recipe is a separate maintained artifact
from the workload runner. `prepare-incus-deb-package-base.sh` creates evidence
under:

```text
target/test-logs/incus-deb-package-base/<run-id>/
```

The recipe creates unique generated resources named
`ah-incus-deb-base-*` and `ah-incus-deb-clone-*`, plus a short per-run
generated Incus bridge named `ahdeb*`. The bridge gives the prepared Ubuntu
guest deterministic networking even when the host's default Incus bridge is
not assigning DHCP leases to new Ubuntu containers. The recipe writes a static
netplan configuration inside the prepared base and cleans the generated bridge
with the generated base unless keep mode is requested. Every clone of a base
inherits that address on that bridge, so one base serves one workload at a
time: a runner given an externally managed base holds the base's exclusive
lease (`tests/prepared-guest-leases/with-prepared-guest-lease.sh`, steps 1 and
2 of the host-side lifecycle in
[Daemon-Hot-Upgrade-Integration-Test-Design.md](../../specs/Daemon-Hot-Upgrade-Integration-Test-Design.md#prepared-guest-environments-and-leasing))
until its clone is deleted. When
`AH_INCUS_DEB_IMAGE_REF` is supplied, it must name a local cached Incus image
alias or fingerprint. Otherwise the recipe uses the documented Ubuntu 24.04
remote image reference `images:ubuntu/24.04`, which lets Incus cache the image
locally as part of the run.

The recipe starts the base instance, validates Ubuntu and DEB package-manager
prerequisites, writes a prepared marker, stops the base, creates the snapshot,
then copies the snapshot to a disposable clone and validates that the clone can
start and run the package-manager commands. It writes an env file containing at
least:

```text
AH_INCUS_DEB_BASE_INSTANCE
AH_INCUS_DEB_SNAPSHOT_NAME
AH_INCUS_DEB_PROJECT
AH_INCUS_DEB_BASE_ARTIFACT_ID
AH_INCUS_DEB_NETWORK_NAME
```

By default the recipe validates and cleans all generated Incus resources before
returning success. An explicit keep flag preserves the generated base snapshot
for a workload runner, while still deleting the disposable validation clone.
A preparation that fails removes its instance and network even in keep mode.
Failures are fail-closed: missing Incus, an unreachable Incus daemon, missing
Ubuntu/apt prerequisites, guest network/DNS failure, or cleanup failure returns
nonzero and prints compact `evidence:` plus log path/size summaries.

## Workload Runner

`run-incus-deb-upgrade-test.sh` is the workload proof. It builds portable
Agent Harbor binaries and real nFPM N/N+1 `.deb` packages the same way the
Docker `run-deb-upgrade-test.sh` runner does. It then acquires a prepared
Ubuntu Incus base snapshot:

- If `AH_INCUS_DEB_BASE_ENV_FILE` is supplied, the runner sources that env
  file and treats the base snapshot as externally managed.
- Otherwise the runner calls `prepare-incus-deb-package-base.sh --keep`,
  sources the generated env file, and deletes the generated base before the
  workload returns success.

For the workload itself, the runner copies the base snapshot into a uniquely
named disposable clone, starts the clone, pushes `/packages`,
`guest-deb-upgrade-driver.sh`, and an empty `/evidence` directory, then runs
the existing guest DEB upgrade driver through `incus exec` with the version
environment used by the Docker proof.

The host pulls `/evidence` back into the workload evidence directory, validates
the guest `assertions.json`, writes a host `assertions.json` containing the
clone name, base artifact id, versions, package manager, old-runner survival,
daemon handoff, cleanup refusal/success, and evidence directory, and deletes
the clone before reporting success. On failure, the runner captures Incus list,
config, and instance log evidence, pulls any guest evidence that exists, and
cleans or quarantines only generated `ah-incus-deb-*` instance resources and
generated `ahdeb*` networks.

## Evidence

Every workload run creates:

```text
target/test-logs/incus-native-linux-deb-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory,
Incus command logs, pushed package archive metadata, pulled guest evidence, and
machine-readable host assertions. The guest evidence remains the evidence
produced by `guest-deb-upgrade-driver.sh`, including runner manifests,
`/proc/<pid>/exe` captures, daemon PID metadata, package-manager logs,
activation-store snapshots, cleanup refusal/success logs, and guest
`assertions.json`.

## Non-Goals

This bounded slice does not implement RPM/dnf, APK/apk, Pacman/Arch, rollback
or post-takeover rollback, `agent-harbor-ai-tools`, real adapter sessions,
mocked LLM server flows, VM package workloads, macOS package workloads,
Windows package workloads, Linux package release-gate integration,
AppImage auto-update, non-Docker portable/AppImage platform coverage, or full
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
