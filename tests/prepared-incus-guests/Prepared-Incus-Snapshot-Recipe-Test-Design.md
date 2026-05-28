<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words NixOS
-->

# Prepared Incus Snapshot Recipe Test Design

## Scope

This is the Linux-verifiable Incus prepared-snapshot recipe slice for M6. It is
modeled after the Docker prepared-base-image recipe split, but it is deliberately
scoped to what this Linux host can verify with real Incus resources and the
local cached NixOS container image.

The split is explicit:

- `prepare-prepared-incus-snapshot.sh` selects a local cached Incus container
  image, creates a uniquely named base instance, writes the prepared marker,
  records Agent Harbor metadata, creates a base snapshot, and emits an env file
  plus a one-record prepared guest lease pool.
- `validate-prepared-incus-snapshot.sh` consumes the env file, validates the
  prepared base and snapshot metadata, leases the snapshot artifact, copies it
  to a disposable clone, starts the clone, verifies guest commands and the
  prepared marker, deletes the clone before lease release, and deletes the base
  instance with snapshots by default.

`just test-prepared-incus-snapshot-recipe` runs the prepare script with
validation enabled. The default target must leave no generated
`ah-prepared-incus-*` resources behind.

## Host Preconditions

The recipe requires a working local `incus` client and reachable Incus daemon.
Missing Incus, an unreachable daemon, or an unavailable local cached container
image is a test failure, not a skip.

The recipe never downloads remote Incus images by default. An operator may set
`AH_PREPARED_INCUS_IMAGE_REF` to point at a local image alias or fingerprint,
but remote references containing `:` are rejected. Without the override, the
recipe selects a cached local Incus image where `cached=true` and
`type=container`, records the full `incus image list --format=json` output, and
writes the selected image metadata to `selected-image.json`.

The current Linux-verifiable host only has a cached NixOS container image. This
slice therefore validates Incus snapshot mechanics and prepared-marker state. It
does not install package-manager prerequisites for DEB/RPM/APK/Pacman workloads
and does not run package-manager upgrade workloads inside Incus.

## Resource Names And Cleanup

Every run derives Incus resource names from the run id:

- base instance: `ah-prepared-incus-base-<run-id>`
- base snapshot: `prepared-snapshot-<run-id>`
- disposable clone: `ah-prepared-incus-clone-<run-id>`

The scripts sanitize generated names to lower-case Incus-compatible characters
and refuse to continue if a generated base or clone instance already exists.
Cleanup only targets those exact generated names. The scripts do not mutate or
delete existing `agent-harbor-local-*` containers.

Validation deletes the disposable clone before the lease helper archives the
lease. Unless `--keep` is passed to validation, it then deletes the generated
base instance with snapshots and records cleanup evidence. `--keep` is a
maintenance mode for operators who intentionally want to inspect or reuse the
prepared snapshot; the Just target does not use it.

## Metadata And Marker

The recipe stores Agent Harbor metadata on the base instance before the
snapshot is created, so the snapshot artifact contains the same Incus
`user.agent-harbor.*` config keys. Validation reads and checks the keys from
both the mutable base instance and the immutable snapshot:

- `user.agent-harbor.source-image-fingerprint`
- `user.agent-harbor.recipe-fingerprint`
- `user.agent-harbor.recipe-hash`
- `user.agent-harbor.generated-at`
- `user.agent-harbor.base-artifact-id`
- `user.agent-harbor.evidence-dir`
- `user.agent-harbor.prepared-marker-path`
- `user.agent-harbor.run-id`

The `base_artifact_id` exposed to the lease helper is:

```text
incus-snapshot:<project>/<instance>@<snapshot>
```

The mutable resource id is:

```text
incus-instance:<instance>
```

The recipe fingerprint/hash is derived from the selected source image
fingerprint, the prepare script hash, the validation script hash, the design doc
hash, and the prepared marker path. The prepared marker is a JSON file written
inside the base before the snapshot is created. Validation proves the marker
survives by pulling it from a disposable clone copied from the snapshot and
comparing its expected run id, source image fingerprint, recipe fingerprint,
base artifact id, and evidence directory.

## Evidence

Evidence is written under:

```text
target/test-logs/prepared-incus-snapshot-recipe/<run-id>/
```

The top-level directory contains the generated `env.sh`, the prepared guest pool
JSON, selected image metadata, and `prepare-record.json`.

The `prepare/` subdirectory contains daemon probes, Incus image list output,
base initialization/start/stop/snapshot command logs, metadata command logs,
the prepared marker JSON, base and snapshot config output, and failure cleanup
logs if preparation fails.

The `validation/` subdirectory contains metadata validation records, the lease
state, active and archived lease records, clone copy/start/exec/file-pull logs,
clone cleanup logs, base cleanup or keep evidence, `validation-summary.json`,
and `assertions.json`.

The validation assertions include booleans for:

- Incus daemon reachable;
- env file loaded;
- base instance exists before validation;
- snapshot exists before validation;
- base metadata valid;
- snapshot metadata valid;
- lease metadata matched the snapshot artifact and mutable base resource;
- disposable clone started;
- clone metadata valid;
- guest commands passed;
- prepared marker valid;
- clone deleted before lease release;
- no active leases remain;
- base cleanup matched the requested mode.

All assertions must pass for the Just target to pass.

## Non-Goals And Outstanding Work

This slice only proves the prepared Incus snapshot recipe and validation path on
the local cached container image. The following remain outstanding:

- Incus package-manager upgrade workloads and package evidence-bundle gates;
- DEB/RPM/APK/Pacman-specific Incus prepared images;
- QEMU/libvirt VM base-snapshot recipes and restore executors;
- macOS and Windows disposable-host profiles or VM restore automation;
- real-adapter mocked-LLM package-manager sessions;
- AppImage auto-update;
- broader non-Docker package-manager/container/VM rollback coverage;
- full M6 release-gate orchestration.
