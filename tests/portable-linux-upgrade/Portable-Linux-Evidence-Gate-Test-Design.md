<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words AppImage appdir prereqs
-->

# Portable Linux Evidence Gate Test Design

## Current State

Agent Harbor has four Linux-only Docker-backed portable activation proofs:

- `tests/portable-linux-upgrade/run-portable-tarball-upgrade-test.sh` builds
  real portable Linux binaries with the repo Nix flake, assembles N and N+1
  tarballs, extracts them side by side in an Ubuntu Docker guest, and proves
  stable-launcher activation preserves a live old `ah agent record` runner
  while new runners use N+1.
- `tests/appimage-linux-upgrade/run-appimage-upgrade-test.sh` builds a real
  AppImage by default with the repo-pinned `nix bundle --bundler
.#toAppImageNS .#agent-harbor` command, assembles side-by-side AppImage
  roots, and proves AppImage activation preserves a live old runner while new
  runners use N+1.
- `tests/appimage-linux-upgrade/run-appimage-rollback-upgrade-test.sh` builds
  a real AppImage by default, injects
  `AH_DAEMON_UPGRADE_FAULT=before-adoption` during N+1 activation, proves the
  current pointer and daemon remain on N after the failed attempt, then clears
  the fault and proves a repair activation advances to N+1 without killing
  old N runners.
- `tests/appimage-linux-upgrade/run-appimage-post-takeover-rollback-upgrade-test.sh`
  builds a real AppImage by default, injects
  `AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication` after N+1
  successor daemon takeover, proves activation fails with daemon rollback
  success evidence, verifies `current` metadata remains on N and the restored
  daemon is a new N process, then repairs to N+1 without killing old N
  runners.

Those proofs are strong integration tests, but they are separate entry points.
M6 also needs evidence-bundle gates that run or consume lower-level proofs and
fail closed by validating the nested evidence directories rather than trusting
only process exit status.

## Scope

`tests/portable-linux-upgrade/run-portable-linux-evidence-gate.sh` is a
Linux-only evidence-bundle gate for the existing portable tarball and AppImage
proofs. By default it runs all four lower-level proofs fresh:

1. `run-portable-tarball-upgrade-test.sh`
2. `run-appimage-upgrade-test.sh`
3. `run-appimage-rollback-upgrade-test.sh`
4. `run-appimage-post-takeover-rollback-upgrade-test.sh`

The default AppImage upgrade proof runs with `AH_APPIMAGE_PATH` unset so it
must build a real AppImage with the repo-pinned Nix bundler. After that proof
passes, the gate parses the built AppImage path from the upgrade evidence and
passes it to both rollback proofs as `AH_APPIMAGE_PATH`; the rollback proofs
therefore reuse the same real artifact instead of rebuilding it. If the
upgrade evidence does not name an executable AppImage, the gate fails closed
instead of letting a rollback proof build a replacement artifact. This keeps
the default path production-like while avoiding two AppImage bundle builds.

For local triage, the gate can be pointed at existing evidence directories for
any of the four nested proofs. This mode is explicitly diagnostic; the Just
target runs the fresh default path.

## Evidence Contract

Every gate run writes a unique directory:

```text
target/test-logs/portable-linux-evidence-gate/<run-id>/
```

The gate stores compact host logs, one captured stdout/stderr log per nested
proof that it runs, and a machine-readable summary:

```text
portable-linux-evidence-gate-summary.json
```

The summary records the gate run id, whether each nested proof was fresh or
pre-existing evidence, the nested evidence directories, the reused AppImage
path when applicable, required artifacts, assertion checks, and any validation
failures.

## Validation Rules

The gate fails closed. For each nested proof it requires the expected evidence
directory, core host and guest logs, runner manifests, cleanup logs, and
`assertions.json`. It then validates the proof-specific relationships below.

Portable tarball validation requires:

- side-by-side tarball extraction
- stable launcher use for daemon and runners
- old runner survival across activation
- daemon PID handoff from N to N+1
- new runner rooted at N+1
- cleanup refusal while the old runner is live
- `not-managed` cleanup after the old runner exits
- user-owned old and new roots remain present

AppImage upgrade validation requires:

- AppImage build or metadata evidence, and a real repo-pinned AppImage build
  for the fresh default path
- side-by-side AppImage roots that share the same immutable AppImage artifact
- stable launcher use for daemon and runners
- process environment evidence proving `AH_RUNTIME_ROOT` and
  `AH_RUNTIME_ROOT_CHANNEL=appimage`
- old runner survival across activation
- daemon PID handoff from N to N+1
- new runner rooted at N+1
- cleanup refusal and `not-managed` cleanup without deleting user-owned roots

AppImage rollback validation requires:

- rollback reuse of the exact AppImage artifact built by the upgrade proof in
  the fresh default path
- fault injection through `AH_DAEMON_UPGRADE_FAULT=before-adoption`
- nonzero faulted activation status
- current metadata and daemon PID/version remain on N after the fault
- old and post-failure runners remain rooted at N
- repair activation advances current metadata and daemon PID/version to N+1
- old N runners survive repair
- new runner after repair is rooted at N+1
- cleanup refusal and `not-managed` cleanup without deleting user-owned roots

AppImage post-takeover rollback validation requires:

- rollback reuse of the exact AppImage artifact built by the upgrade proof in
  the fresh default path
- fault injection through
  `AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`
- nonzero faulted activation status
- fault logs mention successor daemon takeover and daemon rollback success
- current metadata remains on N after the fault
- restored daemon is a new live N process, not the pre-fault daemon PID
- old and post-failure runners remain rooted at N
- repair activation advances current metadata and daemon PID/version to N+1
- old N runners survive repair
- new runner after repair is rooted at N+1
- cleanup refusal and `not-managed` cleanup without deleting user-owned roots

## M6 Boundary

This gate partially satisfies M6 for Linux Docker portable tarball and AppImage
evidence bundles. It does not claim AppImage auto-update, Incus restore, VM
snapshot restore, macOS, Windows, real third-party adapter sessions through
AppImage, non-Docker portable gates, non-Docker package-manager/container/VM
rollback coverage, or full release gates.
