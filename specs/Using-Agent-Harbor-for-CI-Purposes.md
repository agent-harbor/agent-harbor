---
title: Using Agent Harbor for CI Purposes
status: Draft
last_updated: 2026-09-14
---

<!-- cspell:words GARM GOSTI -->

# Using Agent Harbor for CI Purposes

## Summary

Agent Harbor's per-session **sandbox**, per-project **snapshot starting points**, and
crash-safe **resource-lifecycle** machinery — all built for interactive agent
sessions — also make an excellent substrate for running **CI jobs**. A CI job is
just a non-interactive process launched into a sandbox (or VM / cloud VM) with no
agent attached.

This document is the CI-consumer view: **why** Agent Harbor is advantageous for CI
(the sandbox + snapshot properties), **what makes it safe** (the resource manager),
and the **normative cleanup policies** a CI runtime must obey. Following the
wiki convention, the mechanisms are cross-linked, not restated here — the new,
non-duplicated content is the cleanup policy in [Normative cleanup policies](#normative-cleanup-policies).

**Consumers:** the GARM `garm-provider-agentharbor` adapter and the direct
(no-agent) sandbox-launch endpoints added to the [REST Service](../docs/archive/milestone-status/REST-Service/REST-Service.md)
(see [Direct Sandbox Launch](REST-Service/Direct-Sandbox-Launch.md), which maps
the cleanup policies below onto concrete endpoint semantics), specified in the
fleet campaign `reprobuild-specs: Sovereign-CI-Fleet-And-GOSTI-Substrate`.

## Why Agent Harbor is advantageous for CI

- **Per-job process/network isolation → many jobs per host, not one VM per job.**
  Each job runs in its own sandbox whose process tree is invisible to every other
  job's, so mutually-distrusting jobs share a host cheaply. Details:
  [Local Sandboxing — Linux](../docs/archive/milestone-status/Sandboxing/Local-Sandboxing-on-Linux.md),
  [macOS](../docs/archive/milestone-status/Local-Sandboxing-on-macOS.md),
  [Windows](../docs/archive/milestone-status/Sandboxing/Local-Sandboxing-on-Windows.md),
  [Sandbox Profiles](Sandbox-Profiles.md). The load-bearing invariants — process
  enumeration/kill invisibility, the same-port illusion, filesystem isolation —
  are precisely what CI concurrency needs.
- **Cached per-project starting points → fast, low-disk CI starts.**
  Each project's `build-command` recipe yields a CoW clean-build snapshot that is
  an ideal CI starting point. Details:
  [Session Starting Points](Session-Starting-Points.md),
  [FS Snapshots Overview](FS-Snapshots/FS-Snapshots-Overview.md).
- **One substrate selector — local sandbox | VM | cloud VM.**
  The same launch surface serves a local sandbox, a guest VM, or a cloud VM.
  Details: [Multi-OS Testing](Multi-OS-Testing.md),
  [Existing VM Fleet Setup](Existing-VM-Fleet-Setup.md).

## What makes it safe: the resource manager

Agent Harbor already carries a crash-safe resource-lifecycle chassis; a CI runtime
RIDES it rather than reinventing it.

- **`cleanup_token`** — an opaque handle whose contract is _idempotent teardown
  across crashes and process boundaries_ (the `FsSnapshotProvider` /
  `PreparedWorkspace` contract; surfaced through the [REST API](REST-Service/API.md)).
- **`ah gc` reconcile + reaper** — a DB-backed ledger swept against reality:
  reconcile → tombstone → orphan → stale-by-max-age → LRU/quota eviction.
- **Resource pooling lifecycle** —
  [AgentHarborFS Backing Storage Lifecycle](AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md).
- **Deadlines / TTL + idle auto-stop + temporary-VM auto-delete** —
  [Executor Enrollment](Executor-Enrollment.md).
- **Crash-safe state rebuilt from the persistent DB on startup** —
  [State Persistence](State-Persistence.md).
- **Process-tree containment** (cgroups / Windows Job Objects / PGID) — a crashed
  supervisor never leaks its children.

## Normative cleanup policies

These rules are normative for any CI runtime built on Agent Harbor. They look
obvious, but the crash decision and the record-ordering are exactly where leaks
hide, so they are stated precisely. Keywords MUST / MUST NOT / SHOULD per RFC 2119.

### R1 — Record before create

Every CI job OWNS a resource set (a sandbox or VM or cloud instance + its
`cleanup_token`, workspace snapshot, process tree, bound ports). The runtime MUST
record the owning entry in the resource ledger **before** the resource is created
(record-then-create). A recorded-but-not-yet-created entry is harmless (the reaper
finds nothing to free); a created-but-unrecorded resource is a leak that cannot be reaped.
Cloud instances MUST be created with an owner tag (job id + a campaign tag) so they
are reapable even if the ledger entry is lost.

### R2 — Free on completion

When a CI job finishes (success OR failure), its resources MUST be freed. CI jobs
are **ephemeral**: one job, then destroy — the sandbox/VM/instance is never reused
across jobs. `cleanup(token)` is idempotent (see R7).

### R3 — Free on timeout / deadline

If a job exceeds its `absolute_stop` deadline or its idle-timeout, the runtime MUST
free the job's resources with no grace beyond the deadline. A cloud instance MUST be
**terminated** (not merely stopped) on timeout — a stopped instance can still bill.

### R4 — Crash recovery: resume-or-free (the central rule)

On startup after a **host restart** or an **agent-harbor crash**, the runtime MUST
examine every job in the ledger and, per job, choose exactly one:

- **(a) RESUME** — _iff_ full connection to the job can be re-established **without
  data loss**: the job's process/sandbox/VM is still alive, AND its workspace/state
  (AgentHarborFS / DB) is intact, AND the runner's GitHub connection can be re-attached.
  Then reattach and let the job continue.
- **(b) FREE** — otherwise: tear down all resources associated with the job
  (`cleanup_token`; terminate any cloud instance; release ports/snapshots). The
  GitHub job was either never started or is re-queued, and GARM re-provisions a
  fresh job.

Under ANY uncertainty the runtime MUST choose **(b) FREE** — a resource that cannot
be confidently re-owned is treated as an orphan. A partially-provisioned resource
(mid-create at crash time) is always FREE.

### R5 — Orphan reaping

Any ledger resource with no live owning job (per the `ah gc` reconcile sweep) MUST
be reaped within a bounded window. For cloud instances the runtime MUST ALSO
reconcile against the cloud provider's list-instances — the authoritative source of
truth for **billable** resources: any instance carrying the campaign tag but not
backed by a live ledger entry MUST be terminated.

### R6 — Cloud: no runaway charges

A crash mid-provision MUST NOT strand a billable instance. Because every cloud
instance is tagged (R1) and carries a TTL (R3), the tag reaper + the cloud
reconcile source (R5) terminate any orphan even if the ledger is lost. A
cost-reconcile job SHOULD periodically assert zero drift between the ledger and the
cloud account and alert on any tagged instance older than its TTL.

### R7 — Idempotent, double-free-safe cleanup

All cleanup MUST be idempotent (safe to retry across crashes and process
boundaries), per the `cleanup_token` contract. Freeing an already-freed resource is
a no-op, not an error — so a reaper and a normal teardown racing on the same
resource is safe.

## Relationship to GARM

GARM remains the runner control plane and the instance-bookkeeping **backstop** (its
own instance DB + the stateless provider's `ListInstances` reconcile + orphan
sweep). The Agent Harbor resource manager is a **second, crash-safe layer**. The
reconcile sources — GARM's DB, Agent Harbor's ledger, and (for cloud) the provider
list-instances — MUST agree; a divergence beyond the reaper window is an alerting
condition. The adapter and endpoints that wire this together are specified in the
fleet campaign (`reprobuild-specs: Sovereign-CI-Fleet-And-GOSTI-Substrate`).

Division of responsibility for cloud instances (decided 2026-10-05): GARM's
database is the **owner of record** (it decides that an instance should exist and
asks for its deletion), and **cleanup is delegated to Agent Harbor**, which
guarantees termination of every instance it created without any GARM schema
change: the job ledger and instance lease are written before the create, every
instance is tagged, the lease reconciler reaps by tag, and the stateless `ah gc
cloud-vms` reaper bounds any instance to its `ah-expires-at`. See
[Direct Sandbox Launch § The `cloud-vm` substrate](REST-Service/Direct-Sandbox-Launch.md#the-cloud-vm-substrate-ah6).

## Non-Goals

- **Long-term artifact storage** — that is CI-system territory, not the
  sandbox/snapshot layer (see the non-goals in
  [Session Starting Points](Session-Starting-Points.md)).
- **Re-implementing GARM's job/webhook/JIT model** — GARM keeps that; Agent Harbor
  only provides the isolated execution substrate + the resource lifecycle.
- **Cloud IaaS abstraction beyond CI needs** — only the create/tag/terminate +
  list-instances reconcile that R1/R5/R6 require.
