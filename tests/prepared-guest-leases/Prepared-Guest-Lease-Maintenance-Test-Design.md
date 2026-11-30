<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Prepared Guest Lease Maintenance Test Design

This slice adds a Linux-verifiable operator maintenance proof for prepared guest
lease state. It builds on the existing lease helper state format and does not
change acquisition behavior. The goal is to prove the control-plane runbook for
stale active lease files and quarantined resources: observe first, fail closed
when a mutable resource may be dirty, and clear only after an operator supplies
matching cleanup or restore evidence.

This is not a Docker, Incus, VM, macOS, Windows, or package-upgrade executor.
Backend-specific restore and cleanup commands remain owned by their lifecycle
or package harnesses. This script only validates evidence and archives the
blocking lease or quarantine record so the existing helper can acquire the
resource again.

## Existing State Format

The maintenance command consumes the same pool and state directories used by
`with-prepared-guest-lease.sh`:

- `<state-dir>/locks/<safe-guest-id>.lock`
- `<state-dir>/leases/<safe-guest-id>.json`
- `<state-dir>/lease-archive/*.json`
- `<state-dir>/quarantine/<safe-guest-id>.json`

It does not rewrite the pool file. Pool records remain the source of truth for
`guest_id`, `base_artifact_id`, `resource_id`, and selector labels. State
records are operator-visible runtime facts produced by the helper or by
maintenance actions.

## Inventory Mode

The default operation scans the pool and state directory and writes a JSON
inventory to stdout. The inventory contains:

- normalized pool records;
- active lease files whose helper lock is currently held;
- stale active lease files whose helper lock is not held;
- quarantined resources from state-directory quarantine records and pool
  records marked quarantined;
- existing lease and quarantine archives; and
- compact counts and failure reasons.

Inventory mode is fail-closed. If stale active leases, quarantine records, pool
quarantines, malformed state JSON, or lock-probe errors are present, the command
still emits the inventory JSON but exits nonzero. Operators and release gates
can therefore consume the machine-readable inventory without accidentally
treating a dirty resource as reusable.

## Evidence-Gated Clear Actions

Two explicit clear actions are supported:

```bash
prepared-guest-lease-maintenance.sh \
  --pool pool.json \
  --state-dir lease-state \
  --clear-stale guest-id \
  --restore-evidence restore-evidence.json

prepared-guest-lease-maintenance.sh \
  --pool pool.json \
  --state-dir lease-state \
  --clear-quarantine guest-id \
  --restore-evidence cleanup-restore-evidence.json
```

The evidence file must be structured JSON with:

- `guest_id`
- `resource_id`
- `base_artifact_id`
- `run_id`
- `action`
- `status: "passed"`
- `evidence_dir`

The script validates that `guest_id`, `resource_id`, and `base_artifact_id`
match both the blocking state record and the pool record when the pool record is
present, and that `run_id` matches the `run_id` of the blocking active lease or
quarantine record. The run ID binds the evidence to the lease generation that
left the guest dirty: evidence of an earlier run's cleanup of the same resource
names a different run and is refused. `evidence_dir` must name an existing directory so the JSON is a pointer
to retained restore or cleanup proof, not an empty token.

Stale lease clearing accepts restore-style actions. Quarantine clearing accepts
cleanup, restore, or combined cleanup/restore actions. Both actions take the
prepared guest helper lock first, and validate the evidence against the blocking
record and archive it while holding that lock, so the record that was validated
is the one that is cleared. If the lock is held by a live
helper or cleanup process, stale clearing is refused even when the active lease
file looks old.

## Archival and Logs

Clearing is archival, not deletion:

- a cleared stale active lease is copied into
  `<state-dir>/lease-archive/` with maintenance metadata before the active lease
  file is removed;
- a cleared quarantine record is copied into
  `<state-dir>/quarantine-archive/` with maintenance metadata before the
  quarantine record is removed.

Each command invocation writes a per-action JSONL log and a machine-readable
summary under a unique evidence directory. The integration test keeps every
stdout, stderr, action log, summary, and assertion file under
`target/test-logs/prepared-guest-lease-maintenance/<run-id>/`.

## Test Coverage

`run-prepared-guest-lease-maintenance-test.sh` creates a temporary pool and
state directory and proves:

- inventory reports active, archived, stale, quarantined, and pool records with
  stable JSON structure;
- stale clearing without restore evidence fails closed and leaves the active
  lease blocking reacquisition;
- stale clearing with evidence for the wrong resource fails closed;
- stale and quarantine clearing with evidence from an earlier run of the same
  guest and resource (another `run_id`) fail closed;
- stale clearing with matching restore evidence archives the active lease and
  allows the helper to acquire the guest again;
- quarantine clearing without restore or cleanup evidence fails closed;
- quarantine clearing with matching cleanup/restore evidence archives the
  quarantine record and allows reacquisition;
- a live held helper lock is not cleared even when the lease file has an old
  heartbeat; and
- failure output points at concise logs and summaries rather than dumping full
  command logs inline.

## Non-Goals and Remaining Work

This slice does not implement:

- Docker container cleanup or restore commands;
- Incus package-workload restore executors;
- QEMU/libvirt VM snapshot restore executors;
- macOS or Windows disposable host reset automation;
- package-manager upgrade workloads;
- real third-party adapter package-manager sessions;
- AppImage auto-update coverage;
- full M6/M7 release gates; or
- automatic stale-lease stealing without operator evidence.
