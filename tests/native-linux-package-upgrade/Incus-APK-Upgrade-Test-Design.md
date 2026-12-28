<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahapk prereq procps APKINDEX busybox
-->

# Incus APK Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the core APK/apk upgrade path only.

The proof uses real version N and N+1 `.apk` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests. The Incus guest installs and upgrades those packages with real
`apk add --allow-untrusted`, runs the real daemon handoff path, and uses
the existing `guest-apk-upgrade-driver.sh` assertions for packaged
`ah agent record` live runners. No LLM server is needed for this slice.

## Prepared Base Snapshot

The prepared Alpine APK-family Incus snapshot recipe is a separate maintained
artifact from the workload runner. `prepare-incus-apk-package-base.sh` creates
evidence under:

```text
target/test-logs/incus-apk-package-base/<run-id>/
```

The recipe defaults to the documented Alpine edge Incus image reference
`images:alpine/edge`. Alpine edge is used because the local preflight found
that `incus image info images:alpine/edge` is available. When
`AH_INCUS_APK_IMAGE_REF` is supplied, it must name a local cached Incus image
alias or fingerprint; the default remote reference is the only remote image
reference used by this recipe.

The recipe creates unique generated resources named `ah-incus-apk-base-*` and
`ah-incus-apk-clone-*`, plus a short per-run generated Incus bridge named
`ahapk*`. It downloads a fixed Alpine edge prerequisite `.apk` set on the
host using host `apk fetch --recursive --root <staging> --arch x86_64`
against the Alpine edge mirror
`https://dl-cdn.alpinelinux.org/alpine/edge/main`, verifying each package
against the Alpine signing keys pinned in the recipe (never
`--allow-untrusted`, as [Daemon-Hot-Upgrade-Integration-Test-Design.md](../../specs/Daemon-Hot-Upgrade-Integration-Test-Design.md#prepared-guest-environments-and-leasing) requires), then builds a
local repository with host `apk index --allow-untrusted --output
APKINDEX.tar.gz`, signs the index with a key made for the run, and pushes the
repository and the public key into the guest. The guest is
configured with only the local `/opt/agent-harbor-apk-prereq-repo` repo
enabled in `/etc/apk/repositories`, so the proof does not depend on
guest-side remote APK mirrors or signed APKINDEX downloads.

The base starts from Alpine edge, validates that `/etc/os-release` is an
Alpine Linux environment, installs and validates real prerequisites with
guest `apk add --allow-untrusted --no-cache` (`jq`, `procps`, `procps-ng`,
`ca-certificates`, `tar`, `bash`, `busybox-extras`, `fuse3`, and `tmux`),
writes a prepared marker, stops the base, creates the snapshot, then copies
the snapshot to a disposable validation clone and validates that the clone
can start and run the package-manager commands. The unchanged guest driver
still runs `apk add --quiet jq procps ca-certificates fuse3 tmux`; the base
recipe proves that command succeeds against the local repo with external
Alpine repositories disabled.

The env file contains at least:

```text
AH_INCUS_APK_BASE_INSTANCE
AH_INCUS_APK_SNAPSHOT_NAME
AH_INCUS_APK_PROJECT
AH_INCUS_APK_BASE_ARTIFACT_ID
AH_INCUS_APK_NETWORK_NAME
```

By default the recipe validates and cleans all generated Incus resources before
returning success. `--keep` preserves the generated base snapshot and network
for a workload runner while still deleting the disposable validation clone.
A preparation that fails removes its instance and network even in keep mode.
Failures are fail-closed: missing Incus, an unreachable Incus daemon, missing
host `apk` or `curl`, missing Alpine prerequisites, guest local-repo validation
failure, or cleanup failure returns nonzero and prints compact `evidence:` plus
log path/size summaries.

## Workload Runner

`run-incus-apk-upgrade-test.sh` is the workload proof. It builds portable
Agent Harbor binaries and real nFPM N/N+1 `.apk` packages the same way the
Docker `run-apk-upgrade-test.sh` runner does. It then acquires a prepared
Alpine Incus base snapshot:

- If `AH_INCUS_APK_BASE_ENV_FILE` is supplied, the runner sources that env
  file and treats the base snapshot as externally managed.
- Otherwise the runner calls `prepare-incus-apk-package-base.sh --keep`,
  sources the generated env file, and deletes the generated base and network
  before the workload returns success.

For the workload itself, the runner copies the base snapshot into a uniquely
named disposable `ah-incus-apk-clone-*` clone, starts the clone, pushes
`/packages`, `guest-apk-upgrade-driver.sh`, and an empty `/evidence`
directory, validates that guest `apk add --allow-untrusted --no-cache jq
procps ca-certificates` still succeeds with only the local file repo enabled,
then runs the unchanged APK guest driver through `incus exec` with
`AH_APK_UPGRADE_VERSION_N` and `AH_APK_UPGRADE_VERSION_N_PLUS_ONE`.

The guest proof installs N with real `apk add --allow-untrusted`, starts a
packaged N daemon and an old packaged `ah agent record` runner, upgrades to
N+1 with real `apk add --allow-untrusted`, verifies the old N runner
survives, observes successor daemon handoff to N+1, starts a new runner on
N+1, verifies cleanup refuses while the old runner is live, then verifies
cleanup succeeds after the old runner exits.

The host pulls `/evidence` back into the workload evidence directory, validates
the guest `assertions.json`, writes a host `assertions.json` containing the
clone name, base artifact id, versions, `package_manager=apk`, old-runner
survival, daemon handoff, cleanup refusal/success, real APK package build
checks, guest evidence pull status, generated name checks, no-simulator
shortcuts, and base/clone/network cleanup, and deletes the clone before
reporting success. On failure, the runner captures Incus list, config, and
instance log evidence, pulls any guest evidence that exists, and cleans or
quarantines only generated `ah-incus-apk-*` instance resources and generated
`ahapk*` networks.

## Evidence

Every workload run creates:

```text
target/test-logs/incus-native-linux-apk-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory, Incus
command logs, pushed package archive metadata, pulled guest evidence, and
machine-readable host assertions. The guest evidence remains the evidence
produced by `guest-apk-upgrade-driver.sh`, including runner manifests,
`/proc/<pid>/exe` captures, daemon PID metadata, apk package-manager logs,
activation-store snapshots, cleanup refusal/success logs, and guest
`assertions.json`.

## Non-Goals

This bounded slice does not implement APK rollback or post-takeover rollback,
DEB/apt, RPM/dnf, Pacman/Arch, Incus `agent-harbor-ai-tools`, real adapter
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
