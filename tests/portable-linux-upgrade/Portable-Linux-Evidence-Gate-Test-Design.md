<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words AppImage
-->

# Portable Linux Evidence Gate Test Design

## Current State

Agent Harbor has one Linux-only Docker-backed portable activation proof:

- `tests/portable-linux-upgrade/run-portable-tarball-upgrade-test.sh` builds
  real portable Linux binaries with the repo Nix flake, assembles N and N+1
  tarballs, extracts them side by side in an Ubuntu Docker guest, and proves
  stable-launcher activation preserves a live old `ah agent record` runner
  while new runners use N+1.

Until 2026-11-18 the gate also ran three Linux AppImage proofs (side-by-side
upgrade, before-adoption rollback and post-takeover rollback) from
`tests/appimage-linux-upgrade/`. The operator retired the hot-upgrade Linux
AppImage activation channel on 2026-11-18 (BPP-M2n in
`milestones/2026-11-02-Background-Process-Packaging.milestones.org`): no
release ever shipped a CLI AppImage. Those proofs, their recipes and the
AppImage launcher were removed, and the gate was narrowed to the portable
tarball proof. The Electron desktop app's AppImage is not an installed-version
activation channel and is not covered here.

The proof is a strong integration test, but it is a separate entry point. M6
also needs evidence-bundle gates that run or consume lower-level proofs and
fail closed by validating the nested evidence directory rather than trusting
only process exit status.

## Scope

`tests/portable-linux-upgrade/run-portable-linux-evidence-gate.sh` is a
Linux-only evidence-bundle gate for the existing portable tarball proof. By
default it runs `run-portable-tarball-upgrade-test.sh` fresh and validates the
evidence directory that proof prints.

For local triage, the gate can be pointed at an existing evidence directory
with `--portable-tarball-evidence-dir DIR` (or
`AH_PORTABLE_LINUX_EVIDENCE_GATE_TARBALL_DIR`). This mode is explicitly
diagnostic; the Just target runs the fresh default path.

## Evidence Contract

Every gate run writes a unique directory:

```text
target/test-logs/portable-linux-evidence-gate/<run-id>/
```

The gate stores compact host logs, one captured stdout/stderr log for the
nested proof when it runs it, and a machine-readable summary:

```text
portable-linux-evidence-gate-summary.json
```

The summary records the gate run id, whether the nested proof was fresh or
pre-existing evidence, when the nested proof itself ran (taken from its own
evidence, never from the gate run), the nested evidence directory, required
artifacts, assertion checks, and any validation failures. Its `proofs` list
holds one entry, `portable_tarball_upgrade`.

## Validation Rules

The gate fails closed. It requires the expected evidence directory, core host
and guest logs, runner manifests, cleanup logs, and `assertions.json`. It then
validates:

- side-by-side tarball extraction
- stable launcher use for daemon and runners
- old runner survival across activation
- daemon PID handoff from N to N+1
- new runner rooted at N+1
- `current.json` rooted at N+1 with the `portable-linux` channel
- cleanup refusal while the old runner is live
- `not-managed` cleanup after the old runner exits
- user-owned old and new roots remain present

## M6 Boundary

This gate partially satisfies M6 for Linux Docker portable tarball evidence
bundles. It does not claim Incus restore, VM snapshot restore, macOS, Windows,
real third-party adapter sessions, non-Docker portable gates, non-Docker
package-manager/container/VM rollback coverage, or full release gates.
