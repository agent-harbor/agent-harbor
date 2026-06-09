<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---
title: Cloud VM Adapters — pluggable backends for public and local clouds
status: Draft, Needs-Implementation
last_updated: 2026-06-09
---

## Summary

Extends the existing `VmOrchestrator` model
([Dev-VM-Sessions.md](Dev-VM-Sessions.md), `crates/ah-vm/`) from
local-hypervisor backends (Tart, Lima, UTM, QEMU, Hyper-V) to **cloud
backends** — both public (AWS, GCP, Azure, Oracle, Hetzner, OVH,
DigitalOcean) and "local cloud" software (Kubernetes, Nomad,
OpenStack). Adapters are **external executables** that conform to a
shared adapter-protocol contract, so the community can ship new
adapters without modifying the Agent Harbor core.

A cloud VM works transparently like a local one:

- AH host daemon (per Auto-Daemonization.md) drives the lifecycle.
- The cloud VM connects back to the daemon over an SSH tunnel.
- Recording events stream to the daemon via the same AHR protocol
  (Dev-VM-Sessions.md §AHR streaming).
- Starting points and snapshots are managed by the daemon.

## Why external executables (not in-tree backends)

Each cloud has its own SDK, auth model, and quirks. Embedding all of
them in `crates/ah-vm/` would:

- Drag in dozens of provider SDKs as crate dependencies.
- Make it impossible for the community to add a new provider without
  forking AH.
- Tie release cycles together (a new GCP SDK bumps an AH release).

The external-executable model decouples them. An adapter is a single
binary or script discovered on PATH (e.g. `ah-cloud-aws`,
`ah-cloud-kubernetes`) that:

1. Reads a JSON request on stdin and platform-specific config from env
   or files.
2. Performs the requested cloud operation (provision VM, snapshot,
   destroy, etc.).
3. Writes a JSON response to stdout.
4. Exits with a standard exit code (`0` = success, `1` = retryable
   transient error, `2` = permanent error, `3` = adapter misconfig,
   etc.).

This is similar to git's "subcommand binary discovered on PATH" model
(`git foo` invokes `git-foo`) and to CNI plugins for Kubernetes.

## Non-goals

- **Replacing cloud-provider CLIs.** Adapters delegate to the official
  SDK or CLI under the hood where possible. AH does not re-implement
  the wire protocols.
- **Running AH _inside_ a cloud VM** (the cloud VM is the executor;
  the daemon runs on the user's workstation or a fixed bastion). This
  could change in a future "cloud daemon" milestone but is out of
  scope here.
- **Cloud cost optimization.** Adapters report provisioning cost
  signals where available, but AH does not auto-shutdown to save
  money (yet).

## Crash-safe lifecycle

Cloud VMs cost money the moment they are provisioned. AH must
guarantee:

- Every provisioning event is **persisted before the cloud API call
  begins** (the `recordings_index`-equivalent for VM rows). On daemon
  restart, AH discovers all unfinalized provisioning attempts and
  reconciles with the cloud (delete if not needed, attach if still
  needed).
- A pre-provisioning **shutdown timer** is registered with the
  adapter (or with a sidecar process) so that an AH crash within the
  next N minutes still results in VM teardown.
- Cleanup-on-restart logic applies symmetrically to **local VMs** —
  this fixes the orphan-Tart-VM problem that prepare.sh's
  manual-iteration model has bumped into already.

## Architecture

```
┌────────────────────────────────────────────────────────────────────┐
│  HOST                                                             │
│  ┌─────────────────────────────────────────────────────┐          │
│  │  ah daemon                                          │          │
│  │  - VmLifecycleManager (persisted in SQLite)         │          │
│  │  - Discovers adapters by name on PATH               │          │
│  │  - Sends JSON request to ah-cloud-<provider> stdin  │          │
│  │  - Tracks the resulting VM's external id            │          │
│  │  - Sets shutdown-timer / TTL on the cloud resource  │          │
│  └─────────────────┬───────────────────────────────────┘          │
│                    │                                              │
│                    │ stdin: ProvisionRequest JSON                 │
│                    ▼                                              │
│  ┌─────────────────────────────────────────────────────┐          │
│  │  ah-cloud-aws (external binary, NOT in-tree)        │          │
│  │  - Wraps boto3/aws-cli/aws-sdk-rust                 │          │
│  │  - Returns: ProvisionResponse on stdout             │          │
│  └─────────────────┬───────────────────────────────────┘          │
│                    │                                              │
│                    ▼                                              │
│              cloud API                                            │
└────────────────────┼──────────────────────────────────────────────┘
                     │
                     ▼
                 ┌──────────────┐
                 │ Cloud VM     │ ◄──── SSH tunnel ────── back to host
                 │  with `ah`   │       (same as Dev-VM-Sessions     │
                 │  binary &    │        host-daemon model)          │
                 │  agents      │                                    │
                 └──────────────┘
```

## Adapter protocol (draft — finalized in Phase 2 milestones)

Every adapter speaks a versioned JSON protocol over stdin/stdout.
**Operations** the daemon may request:

| Op | Request fields | Response fields |
|----|----------------|-----------------|
| `version` | — | `{adapter_name, adapter_version, protocol_version}` |
| `provision` | `{image_ref, size_class, region, ssh_pubkey, tags, ttl_seconds, …}` | `{vm_id, public_ip, internal_ip, expires_at}` |
| `attach_disk` | `{vm_id, disk_ref, mount_path}` | `{disk_handle}` |
| `snapshot` | `{vm_id, label}` | `{snapshot_id}` |
| `restore` | `{snapshot_id, …}` | `{vm_id, …}` |
| `destroy` | `{vm_id, force: bool}` | `{destroyed_at, billing_seconds}` |
| `list` | `{filter}` | `{vms: [{vm_id, state, tags, created_at}, …]}` |
| `get_console` | `{vm_id}` | `{console_url_or_text}` |

A `protocol_version` field on every response lets the daemon
negotiate. The schema lives in a small core crate
`crates/ah-cloud-adapter-proto/` (TBD by Phase 2).

## Image management

Each platform has its own image distribution path. The campaign ships
official base images for each target — see Phase 4 milestones.

| Platform | Image format | Distribution |
|----------|--------------|--------------|
| AWS | AMI | AWS Marketplace (paid) or community AMI |
| GCP | Compute Image | GCP Marketplace |
| Azure | Managed Image | Azure Marketplace |
| Oracle | OCI Image | OCI Marketplace |
| Hetzner | Snapshot/Image | API only (no marketplace) |
| OVH | Snapshot | OVH Marketplace (limited) |
| DigitalOcean | Snapshot | Marketplace (limited; mostly API) |
| Kubernetes | OCI container (KubeVirt VirtualMachineInstance) or PVC | Container registry (ghcr.io/agent-harbor/k8s-vm-…) |
| Nomad | Raw image / OCI | HTTP/S3-hosted artifact |
| OpenStack | Glance image | Project-local Glance |

## Testing strategy

| Category | Approach |
|----------|----------|
| Local clouds (K8s, Nomad, OpenStack) | **Real integration tests** in Incus containers. Each platform gets an Incus profile that spins up a single-node cluster; tests run against it. Slow but high-confidence. Phase 1 milestone CV12 covers the Incus harness. |
| Public clouds | **Mocks** — research in CV11. Candidates: LocalStack (AWS), moto (boto3 mocks), gcloud emulators, custom fixtures. Mocks verify the adapter's protocol contract; real-cloud smoke tests run under a separate `--real-cloud` test flag against the maintainer's own accounts. |
| Adapter contract | The shared `crates/ah-cloud-adapter-proto/` crate exports a `protocol_contract_test_battery()` helper that any adapter must pass. |
| Crash-recovery | Kill the daemon mid-provision; restart; assert the orphan VM gets reaped within N seconds. Applies symmetrically to local VMs (M14 fixes the orphan-Tart-VM issue). |

## Milestone tracker

See [Cloud-VM-Adapters.status.md](Cloud-VM-Adapters.status.md).

Milestones are numbered **CV1–CVn** (Cloud-VM-N) so they don't
collide with the Dev-VM-Sessions M1–M7 numbering. They run in three
phases:

- **Phase 1 — Research (CV1–CV12)**: collect ecosystem docs + mocking
  options + Incus integration patterns. One sub-agent per platform.
- **Phase 2 — Design (CV13–CV15)**: finalize the adapter protocol,
  the lifecycle-persistence model (covers local + cloud VMs), and the
  base-image distribution conventions.
- **Phase 3 — Per-adapter implementation (CV16+)**: each adapter is
  its own subcampaign with: spec → impl → tests → image-build recipe
  → published image → integration verification.

## See also

- [Dev-VM-Sessions.md](Dev-VM-Sessions.md) — local-VM host-daemon
  model that cloud VMs extend.
- [Auto-Daemonization.md](Auto-Daemonization.md) — the daemon
  lifecycle that hosts the `VmLifecycleManager`.
- [State-Persistence.md](State-Persistence.md) — where the
  VM-lifecycle SQLite tables live.
- [`crates/ah-vm/`](../../crates/ah-vm/) — local `VmOrchestrator`
  backends; cloud adapters do NOT implement this trait directly but
  share its abstractions through a wrapper.
- [`metacraft/ah-vm-image-templates/`](https://github.com/agent-harbor/ah-vm-image-templates) —
  local image templates; cloud image recipes (Packer/cloud-native)
  live here too.
