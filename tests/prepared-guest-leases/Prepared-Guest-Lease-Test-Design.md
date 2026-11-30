# Prepared Guest Lease Test Design

This slice adds a Linux-verifiable lease helper for package-upgrade,
container, and VM harnesses that need exclusive access to mutable prepared
guests. It is a harness component only: it does not restore Incus snapshots,
boot VMs, run macOS or Windows package proofs, or claim full release-gate
coverage.

## Pool File

The helper consumes a JSON pool file with one prepared guest record per mutable
test resource:

```json
{
  "guests": [
    {
      "guest_id": "ubuntu-deb-01",
      "base_artifact_id": "docker-image:agent-harbor/ubuntu-deb:20260527",
      "resource_id": "agent-harbor-upgrade-ubuntu-deb-01",
      "labels": {
        "os": "linux",
        "package": "deb",
        "backend": "docker"
      }
    }
  ]
}
```

`guest_id` is the stable lease identity. `base_artifact_id` names the prepared
image, snapshot, or host profile the guest must start from. `resource_id` names
the mutable runtime resource that the harness must restore, destroy, or clean
before release. `labels` are exact-match selectors used by tests, for example
`--require os=linux --require package=deb`.

Records can be extended later with Incus, VM, or disposable-host connection
data, but the lease helper treats those fields as opaque metadata. Quarantine
state is stored outside the pool file so operators can inspect and clear it
without rewriting maintained artifact inventory.

## Acquisition and Waiting

Each guest has a host lock file under the lease state directory. Acquisition is
process-safe because the helper opens the matching guest's lock file and takes
an exclusive `flock` before writing lease metadata or running the wrapped
command.

Selection is deterministic:

1. Load the pool file.
2. Filter records by required labels.
3. Exclude records marked quarantined in the pool or by a state-directory
   quarantine record.
4. Sort by `guest_id`.
5. Try each matching guest's lock without blocking.
6. Holding the lock, check the guest again before writing lease metadata: a
   state-directory quarantine record or an existing active lease file makes the
   helper release the lock and try the next guest. The filter of step 3 ran
   before the lock was held, and another worker may have quarantined the guest
   since.
7. If every matching non-quarantined guest is locked, sleep briefly and retry.

That retry loop is the blocking wait. Concurrent tests do not share a mutable
guest; when the pool is saturated they queue until a matching lease is released.
If every matching record is quarantined, the helper fails clearly instead of
waiting forever.

## Lease Metadata

An active lease file is written under:

```text
<state-dir>/leases/<safe-guest-id>.json
```

The JSON record includes:

- `run_id`
- `owner_pid`
- `guest_id`
- `base_artifact_id`
- `resource_id`
- `labels`
- `acquired_at`
- `heartbeat_at`
- `lease_file`

The helper updates `heartbeat_at` while the wrapped command is running. The
wrapped command receives the selected guest through environment variables:

- `AH_PREPARED_GUEST_ID`
- `AH_PREPARED_GUEST_BASE_ARTIFACT_ID`
- `AH_PREPARED_GUEST_RESOURCE_ID`
- `AH_PREPARED_GUEST_LABELS_JSON`
- `AH_PREPARED_GUEST_LEASE_FILE`
- `AH_PREPARED_GUEST_RUN_ID`

## Release and Quarantine

The lock remains held until the wrapped command exits and lease finalization
completes. The active lease file is then archived, with the wrapped command's
exit status and a release state (`released`, `failed` or `quarantined`), under:

```text
<state-dir>/lease-archive/
```

and removed from the active lease directory.

When `--quarantine-on-failure` is set and the wrapped command exits non-zero,
the helper writes:

```text
<state-dir>/quarantine/<safe-guest-id>.json
```

before releasing the lock. Later acquisitions skip that guest. This models a
failed cleanup or failed restore path: the guest may still be dirty, so it must
be operator-visible and unavailable until an operator repairs the resource and
removes the quarantine record.

Without `--quarantine-on-failure`, a non-zero exit archives the lease as
`failed` and the guest is available again. That is correct only for a guest
that the wrapped command cannot dirty, such as an immutable image run in a
disposable container. A wrapped command that mutates or restores the guest
itself passes `--quarantine-on-failure`. Either way the wrapped command's exit
status is the cleanup contract: it exits non-zero when its workload or its
cleanup failed, so a failed cleanup is never archived as `released`.

Stale lease maintenance is intentionally not automatic stealing. A stale
heartbeat can mean the helper crashed, but it can also mean the guest or cleanup
process is still running. Operators should inspect the active lease, host
process, guest resource, and quarantine state before clearing a lock or lease
record.

## Test Coverage

`run-prepared-guest-lease-test.sh` creates a temporary pool and state directory
under `target/test-logs/prepared-guest-leases/<run-id>/`. It verifies:

- three concurrent workers over two matching guests never exceed two active
  leases;
- no two workers hold the same `guest_id` at the same time;
- the third worker waits until a lease is released instead of failing or
  sharing a guest;
- lease metadata contains run id, owner PID, guest id, base artifact id,
  labels, and heartbeat;
- heartbeat advances while a holder is still running;
- `--quarantine-on-failure` writes a quarantine record; and
- later matching acquisitions skip the quarantined guest and fail clearly when
  no non-quarantined matching guest remains.
- a stale active lease file without a held helper lock is not overwritten and
  requires operator intervention before the guest can be reused.

The test asserts against generated JSON evidence instead of trusting exit
status alone.

## Non-Goals and Outstanding Work

This slice does not implement:

- actual Incus restore recipes;
- VM base-snapshot restore recipes;
- macOS package-upgrade tests;
- Windows package-upgrade tests;
- real-adapter mocked-LLM scenarios;
- AppImage activation coverage;
- rollback fault injection;
- full host-side package-upgrade orchestration;
- release-gate policy for every package family; or
- automatic stale-lease stealing.
