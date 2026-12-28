<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words ahpacman prereq procps oniguruma libutempter pkgbuild noconfirm multilib
-->

# Incus Pacman Upgrade Test Design

## Scope

This test is the next Linux-verifiable M6 Incus package-manager workload
proof. It is scoped to the core Pacman/Arch upgrade path only.

The proof uses real version N and N+1 `.pkg.tar.zst` packages for
`agent-harbor-fs`, `agent-harbor-ai-tools` and `agent-harbor` built from the production nFPM
manifests with `--packager archlinux`. The Incus guest installs and upgrades
those packages with real `pacman -U`, runs the real daemon handoff path, and
uses the existing `guest-pacman-upgrade-driver.sh` assertions for packaged
`ah agent record` live runners. No LLM server is needed for this slice.

## Prepared Base Snapshot

The prepared Arch Pacman-family Incus snapshot recipe is a separate
maintained artifact from the workload runner.
`prepare-incus-pacman-package-base.sh` creates evidence under:

```text
target/test-logs/incus-pacman-package-base/<run-id>/
```

The recipe defaults to the documented Arch Linux Incus image reference
`images:archlinux`. Arch Linux is used because the local preflight found
that `incus image info images:archlinux` is available. When
`AH_INCUS_PACMAN_IMAGE_REF` is supplied, it must name a local cached Incus
image alias or fingerprint; the default remote reference is the only remote
image reference used by this recipe.

The recipe creates unique generated resources named `ah-incus-pacman-base-*`
and `ah-incus-pacman-clone-*`, plus a short per-run generated Incus bridge
named `ahpacman*`. It downloads a fixed Arch prerequisite `.pkg.tar.zst` set
on the host: it first fetches `core.db` and `extra.db` from the
`https://geo.mirror.pkgbuild.com/` mirror, parses each package's `desc`
entry to find the current `%FILENAME%`, downloads each `.pkg.tar.zst` from
the matching `core/os/x86_64/` or `extra/os/x86_64/` directory, builds a
local repository with host `repo-add agent-harbor-local-prereqs.db.tar.zst
*.pkg.tar.zst`, and pushes that repository into the guest at
`/opt/agent-harbor-pacman-prereq-repo`. The guest `/etc/pacman.conf` is
rewritten to disable the default `core`, `extra`, and `multilib` Arch
mirrors and enable only the local `[agent-harbor-local-prereqs]` repo with
`SigLevel = Optional TrustAll` and `Server =
file:///opt/agent-harbor-pacman-prereq-repo`, so the proof does not depend
on guest-side remote pacman mirrors through the Incus bridge. Before
`repo-add`, the host verifies each downloaded package's detached `.sig`
against the Arch Linux packager keys pinned in the recipe, as
[Daemon-Hot-Upgrade-Integration-Test-Design.md](../../specs/Daemon-Hot-Upgrade-Integration-Test-Design.md#prepared-guest-environments-and-leasing) requires;
`TrustAll` then trusts only packages the host verified.

The requested prerequisite packages are `jq`, `procps-ng`, `ca-certificates`,
`tar`, `bash`, `fuse3` and `tmux`. The staged set is their dependency closure
as pacman resolves it for the selected base image, not a hand-kept list: the
Arch repositories are rolling, and a cached image or fingerprint can be older
or newer than the packages the mirror offers today. The recipe pushes the
fetched `core.db` and `extra.db` into the base's sync directory
(`/var/lib/pacman/sync`), runs `pacman -Sp --print-format '%r %f'` for the
requested packages against the base's own installed-package database, and
downloads exactly the files it prints: every requested package (installed or
not, so that `pacman -Sy --needed` succeeds in offline mode) and every
dependency the base does not already satisfy at the version required. A base
whose closure pacman cannot resolve is rejected with pacman's message before
anything is installed.

The base starts from Arch Linux, validates that `/etc/os-release` reports
`ID=arch`, runs `pacman -Sy` against the local repo only, installs the requested
prerequisites with guest `pacman -S --needed --noconfirm`, validates each by
running it (`jq --version`, `tmux -V`, `fusermount3 --version`, `ps --version`,
`tar --version`, `bash --version`), not only by its presence,
writes a prepared marker, stops the base, creates the snapshot, then copies
the snapshot to a disposable validation clone and validates that the clone
can start and run the package-manager commands. The unchanged guest driver
still runs `pacman -Sy --noconfirm --needed jq procps-ng ca-certificates
bash fuse3 tmux`; the base recipe proves that command succeeds against the
local repo with external Arch repositories disabled.

The env file contains at least:

```text
AH_INCUS_PACMAN_BASE_INSTANCE
AH_INCUS_PACMAN_SNAPSHOT_NAME
AH_INCUS_PACMAN_PROJECT
AH_INCUS_PACMAN_BASE_ARTIFACT_ID
AH_INCUS_PACMAN_NETWORK_NAME
```

By default the recipe validates and cleans all generated Incus resources
before returning success. `--keep` preserves the generated base snapshot
and network for a workload runner while still deleting the disposable
validation clone. A preparation that fails removes its instance and network
even in keep mode. Failures are fail-closed: missing Incus, an unreachable
Incus daemon, missing host `pacman`, `repo-add`, or `curl`, missing Arch
prerequisites, guest local-repo validation failure, or cleanup failure
returns nonzero and prints compact `evidence:` plus log path/size
summaries.

## Workload Runner

`run-incus-pacman-upgrade-test.sh` is the workload proof. It builds portable
Agent Harbor binaries and real nFPM N/N+1 `.pkg.tar.zst` packages the same
way the Docker `run-pacman-upgrade-test.sh` runner does, using nfpm
`--packager archlinux`. It then acquires a prepared Arch Incus base
snapshot:

- If `AH_INCUS_PACMAN_BASE_ENV_FILE` is supplied, the runner sources that
  env file and treats the base snapshot as externally managed.
- Otherwise the runner calls `prepare-incus-pacman-package-base.sh --keep`,
  sources the generated env file, and deletes the generated base and
  network before the workload returns success.

For the workload itself, the runner copies the base snapshot into a uniquely
named disposable `ah-incus-pacman-clone-*` clone, starts the clone, pushes
`/packages`, `guest-pacman-upgrade-driver.sh`, and an empty `/evidence`
directory, validates that guest `pacman -Sy --noconfirm --needed jq
procps-ng ca-certificates bash fuse3 tmux` still succeeds with only the
local file repo enabled, then runs the unchanged Pacman guest driver
through `incus exec` with `AH_PACMAN_UPGRADE_VERSION_N` and
`AH_PACMAN_UPGRADE_VERSION_N_PLUS_ONE`.

The guest proof installs N with real `pacman -U`, starts a packaged N
daemon and an old packaged `ah agent record` runner, upgrades to N+1 with
real `pacman -U`, verifies the old N runner survives, observes successor
daemon handoff to N+1, starts a new runner on N+1, verifies cleanup
refuses while the old runner is live, then verifies cleanup succeeds after
the old runner exits.

The host pulls `/evidence` back into the workload evidence directory,
validates the guest `assertions.json`, writes a host `assertions.json`
containing the clone name, base artifact id, versions,
`package_manager=pacman`, old-runner survival, daemon handoff, cleanup
refusal/success, real Pacman package build checks, guest evidence pull
status, generated name checks, no-simulator shortcuts, and
base/clone/network cleanup, and deletes the clone before reporting
success. On failure, the runner captures Incus list, config, and instance
log evidence, pulls any guest evidence that exists, and cleans or
quarantines only generated `ah-incus-pacman-*` instance resources and
generated `ahpacman*` networks.

## Evidence

Every workload run creates:

```text
target/test-logs/incus-native-linux-pacman-upgrade/<run-id>/
```

The evidence includes host logs, package build logs, package inventory,
Incus command logs, pushed package archive metadata, pulled guest evidence,
and machine-readable host assertions. The guest evidence remains the
evidence produced by `guest-pacman-upgrade-driver.sh`, including runner
manifests, `/proc/<pid>/exe` captures, daemon PID metadata, pacman
package-manager logs, activation-store snapshots, cleanup refusal/success
logs, and guest `assertions.json`.

## Non-Goals

This bounded slice does not implement Pacman rollback or post-takeover
rollback, DEB/apt, RPM/dnf, APK/apk, Incus `agent-harbor-ai-tools`, real
adapter package-manager sessions, mocked LLM server flows, VM package
workloads, macOS package workloads, Windows package workloads, Linux
package release-gate integration, AppImage auto-update, non-Docker
portable/AppImage platform coverage, broader package-manager/container/VM
rollback coverage, or full M6/M7 completion.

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
