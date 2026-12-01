<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Prepared Incus Guest Lifecycle Test Design

## Scope

This is the Linux-verifiable Incus prepared guest lifecycle proof for the M6
prepared environment work. Docker lifecycle and cross-backend capability
inventory tests already exist. This proof exercises real Incus image,
snapshot, restore, copy, guest execution, and cleanup mechanics.

The proof does not run package-manager upgrade workloads. It also does not
exercise VM, macOS, or Windows restore paths, real adapter sessions, mocked LLM
traffic, package evidence bundles, or the full M6 release gate.

## Host Preconditions

The test requires a working local `incus` client and reachable Incus daemon. It
probes daemon reachability with the same robust sequence used by the prepared
guest capability inventory:

1. `incus project list --format=json`
2. `incus info --format json`
3. `incus info`

The first successful probe is recorded as evidence. Missing Incus or an
unreachable daemon is a test failure, not a skip.

The test uses a local cached container image. An operator may set
`AH_PREPARED_INCUS_IMAGE_REF` to force a specific local image reference. Without
the override, the test selects a cached local image from
`incus image list --format=json` where `cached=true` and `type=container`.
Selection metadata, including fingerprint, architecture, properties, and
update source, is written to the evidence directory. The test does not download
remote images by default.

## Incus Resources

Every run creates uniquely named resources from the run id:

- base instance: `ah-prepared-incus-base-<run-id>`
- base snapshot: `base-snapshot-<run-id>`
- disposable clone: `ah-prepared-incus-clone-<run-id>`

Names are sanitized to Incus-compatible lower-case characters. The host
controller refuses to run if any generated resource already exists.
Cleanup only targets the exact generated base and clone names. It does not
list, mutate, or delete existing `agent-harbor-local-*` containers.

The script has a cleanup trap. On success or failure it attempts to delete the
disposable clone first and then the base instance with snapshots. Cleanup logs
and final `incus list` probes are captured under the evidence directory.

## Lease Pool

After the base snapshot exists, the test writes a one-record prepared guest
pool and executes the lifecycle worker through
`tests/prepared-guest-leases/with-prepared-guest-lease.sh`.

The record uses:

- `backend=incus`
- `os=linux`
- `lifecycle=snapshot-restore`
- `base_artifact_id=incus-snapshot:<project>/<base-instance>@<snapshot>`
- `resource_id=incus-instance:<base-instance>`

The lease is held while the worker mutates, restores, clones, validates, and
deletes the disposable clone. Cleanup evidence is written before the wrapped
worker exits, so the lease helper can only archive the lease after cleanup is
complete. The base instance is deleted after the lease is archived (see
"Lifecycle Worker"). That is safe because the pool, the base and the lease
state directory all belong to this run: the state directory sits under the
run's evidence directory, so no other consumer can acquire the released lease.

## Lifecycle Worker

The leased worker proves actual Incus behavior:

1. Confirm the selected lease metadata points at the expected Incus snapshot
   artifact and mutable base instance.
2. Write a marker file inside the running base instance after the snapshot.
3. Stop the base instance, restore the base snapshot, start the base instance,
   and verify the marker file is gone.
4. Copy the base snapshot to the disposable clone.
5. Start the disposable clone and wait until `incus exec` succeeds.
6. Run basic guest commands in the clone.
7. Write and read a clone evidence file through `incus exec`.
8. Delete the disposable clone and verify it no longer exists before the lease
   exits.

After the lease exits, the host controller verifies the lease archive and then
deletes the base instance with snapshots. The base is deleted only after cleanup
evidence has been captured.

## Assertions And Evidence

Evidence is written under:

```text
target/test-logs/prepared-incus-guest-lifecycle/<run-id>/
```

The directory contains probe logs, selected image metadata, base and snapshot
inspect output, generated pool JSON, lease stdout/stderr, active lease/archive
records, worker command logs, restore/clone cleanup logs, and
`assertions.json`.

The machine-readable assertions include booleans for:

- daemon reachable;
- local prepared image selected;
- base launched;
- snapshot created;
- restore removed the mutation;
- disposable clone started;
- guest validation passed;
- cleanup deleted clone and base;
- lease archived;
- no active leases remain.

All assertions must be true for the target to pass.

## Non-Goals And Outstanding Work

This milestone proves Incus lifecycle mechanics only. The following remain
outstanding:

- package-manager upgrade workloads inside Incus guests;
- Incus package evidence-bundle gates;
- VM base-snapshot restore execution;
- macOS or Windows prepared guest restore execution;
- real adapter sessions against a mocked LLM server;
- full M6 release-gate orchestration.
