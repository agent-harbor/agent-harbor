<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words AppImage Incus prereqs
-->

# Linux Package Activation Gate Test Design

## Scope

This gate is the Linux-verifiable coverage policy layer over the completed M6
Linux package-activation slices. It does not replace the lower-level evidence
gates. Instead, it consumes their machine-readable summaries, checks that the
right producers supplied the completed Linux coverage items, and separates two
use cases:

- release mode: fail closed unless every completed Linux coverage item has
  passing, fresh, structurally valid evidence;
- developer mode: record host capabilities and validate supplied evidence where
  possible, but clearly state that the run is not release coverage.

The completed Linux coverage items are:

- Docker/Linux native package upgrade evidence gate;
- Docker/Linux native package rollback evidence gate;
- Docker/Linux native package post-takeover rollback evidence gate;
- Linux portable tarball evidence gate;
- prepared guest capability/inventory contract;
- Docker prepared guest lifecycle proof;
- Incus prepared guest lifecycle proof;
- Incus prepared snapshot recipe and validation proof.

This gate deliberately does not mark full M6 or M7 complete. The portable
tarball's rollback and post-takeover rollback proofs, VM restore workloads,
macOS, Windows, and full cross-platform release-gate orchestration remain
outstanding; until the portable rollback proofs exist, the top-level release
gate fails the portable family
([Package-Activation-Release-Gate-Test-Design.md](../package-release-gate/Package-Activation-Release-Gate-Test-Design.md)).

Until 2026-11-18 the portable item also required three Linux AppImage proofs
(`appimage_upgrade`, `appimage_rollback` and
`appimage_post_takeover_rollback`) and was keyed `portable_appimage_evidence_gate`.
The operator retired the hot-upgrade Linux AppImage activation channel on
2026-11-18 (BPP-M2n in
`milestones/2026-11-02-Background-Process-Packaging.milestones.org`), so the
item is now `portable_evidence_gate` and requires the portable tarball proof
only.

## Modes

`run-linux-package-activation-gate.sh` defaults to release mode:

```text
--mode release
```

Release mode is mandatory and fail-closed. Each completed Linux item must have
an evidence directory supplied through an argument or environment variable, or
the operator must explicitly request fresh producers with `--run-producers`.
Release mode never skips mandatory Linux items because Docker or Incus is
unavailable on the host. A missing, stale, malformed, unavailable, or failing
item fails the gate.

Developer mode is a convenience check:

```text
--mode developer
```

Developer mode writes the same summary files and records Docker and Incus host
capabilities. Missing evidence for an unavailable capability is recorded as
`unavailable`, and missing evidence for an available capability is recorded as
`not_run`. Developer mode never sets `release_coverage=true`; it writes
`release_coverage=false` and its summary says which items were validated and
which were not. Supplied evidence is still parsed structurally, so malformed or
failing supplied evidence makes the developer check fail.

Fresh producer execution is always explicit:

```text
--run-producers
```

In release mode this runs any missing producer and then validates its evidence.
In developer mode it runs only producers whose host capability is available and
records unavailable producers honestly.

Status evidence for completed Linux slices is expected to come from a fresh
release-mode `--run-producers` run after a completed slice is added. That run
records the lower-level producer evidence directories and `release_coverage=true`
in the same `gate-summary.json`.

## Evidence Inputs

The gate accepts evidence directories through arguments:

```text
--native-upgrade-evidence-dir DIR
--native-rollback-evidence-dir DIR
--native-post-takeover-rollback-evidence-dir DIR
--portable-evidence-dir DIR
--prepared-capabilities-evidence-dir DIR
--prepared-docker-evidence-dir DIR
--prepared-incus-lifecycle-evidence-dir DIR
--prepared-incus-snapshot-evidence-dir DIR
```

The equivalent environment variables are:

```text
AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_UPGRADE_DIR
AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_ROLLBACK_DIR
AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_POST_TAKEOVER_ROLLBACK_DIR
AH_LINUX_PACKAGE_ACTIVATION_GATE_PORTABLE_DIR
AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_CAPABILITIES_DIR
AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_DOCKER_DIR
AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_INCUS_LIFECYCLE_DIR
AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_INCUS_SNAPSHOT_DIR
```

The post-takeover rollback item is intentionally separate from the rollback
item: `--native-post-takeover-rollback-evidence-dir DIR` or
`AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_POST_TAKEOVER_ROLLBACK_DIR` must point
at evidence produced by
`tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-evidence-gate.sh`.

The default freshness window is 72 hours and can be overridden with
`--max-age-hours` or `AH_LINUX_PACKAGE_ACTIVATION_GATE_MAX_AGE_HOURS`.

## Evidence Contract

Every gate run writes a unique directory:

```text
target/test-logs/linux-package-activation-gate/<run-id>/
```

The directory contains:

- `host.log` with orchestration timestamps and compact failure context;
- `host-capabilities.json` with Docker, Incus, Linux, and Python capability
  probes;
- one producer log per lower-level producer run when `--run-producers` is used;
- `gate-summary.json` with mode, release coverage claim, per-item status,
  freshness, producer identity, evidence paths, and validation failures.

The gate validates real JSON summaries rather than matching strings in logs:

- native upgrade: `evidence-gate-summary.json`, eight expected upgrade proof
  targets, all proof statuses passed, no gate failures;
- native rollback: `rollback-evidence-gate-summary.json`, eight expected
  rollback proof targets, all proof statuses passed, no gate failures;
- native post-takeover rollback:
  `post-takeover-rollback-evidence-gate-summary.json`, eight expected
  post-takeover rollback proof targets, all proof statuses passed, no gate
  failures, `post-takeover-rollback-matrix-summary.json`, and proof evidence
  directories;
- portable: `portable-linux-evidence-gate-summary.json` with schema
  `agent-harbor.portable-linux-evidence-gate.v1`, the one expected proof name
  `portable_tarball_upgrade`, all statuses passed (the self-test case
  `release-missing-portable-tarball` proves a summary without it fails). Its
  age is the age of the nested proof the summary records, not of the wrapping
  run, and release mode refuses a summary that wrapped pre-existing evidence
  (the portable gate's diagnostic mode), so wrapping an old proof today cannot
  make it fresh;
- prepared capabilities: `prepared-guest-capabilities-summary.json`, passing
  contract assertions, unavailable backends carrying explicit reasons, and
  passing negative fixtures;
- Docker lifecycle: `assertions.json`, all four package families, released
  leases, no active leases, no quarantine, and removed containers;
- Incus lifecycle: `assertions.json`, daemon, snapshot restore, clone startup,
  guest validation, cleanup, lease archive, and no-active-lease checks;
- Incus snapshot recipe: `prepare-record.json`,
  `prepare/prepared-marker.json`, `validation/validation-summary.json`, and
  `validation/assertions.json` proving the prepared snapshot recipe and
  disposable-clone validation completed with cleanup.

## Fixture Policy Tests

The gate script includes `--self-test`. It creates fixture evidence under:

```text
target/test-logs/linux-package-activation-gate-self-test/<run-id>/
```

The self-test invokes the real gate against fixture directories and proves:

- release mode passes with complete fresh evidence for all completed Linux
  items;
- release mode fails for missing, failing, stale, malformed, or unavailable
  evidence;
- developer mode records unavailable host capabilities and does not claim
  release coverage;
- producer-specific proof sets are enforced, so rollback evidence cannot be
  replaced by upgrade evidence and upgrade/rollback evidence cannot be
  substituted for post-takeover rollback evidence;
- the post-takeover rollback item is exercised through both CLI and environment
  input and fails closed for missing, failing, malformed, stale, and
  wrong-producer evidence;
- schema checks are enforced where a producer exposes a schema.

## Non-goals

This gate is a Linux package-activation coverage gate for completed M6 slices.
It does not implement the remaining M6/M7 work:

- Incus package-manager upgrade or rollback workloads;
- VM restore executors and VM package workloads;
- macOS or Windows package upgrade workloads;
- decoded real third-party adapter sessions inside package-manager guests;
- full cross-platform release-gate orchestration.
