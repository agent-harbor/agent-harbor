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

> **Legacy transport — local-dev only.** The SSH-tunnel callback
> shown in this Summary and in the architecture diagram below is the
> interim Dev-VM-Sessions transport, retained for single-workstation
> local development. It is **not** the normative model for public
> clouds. The normative transport is the first-boot enrollment
> handshake plus the long-lived egress **QUIC** enrollment channel;
> the authoritative contracts are
> [Cloud-VM-Adapter-Protocol.md](Cloud-VM-Adapter-Protocol.md) (wire
> protocol) and
> [Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md)
> (credential bootstrap + enrollment). Read the SSH-tunnel references
> in this document as legacy context, not as the target design.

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
- A pre-provisioning **shutdown timer** is registered so that an AH
  crash within the next N minutes still results in VM teardown. **For
  any paid cloud this timer MUST be enforced by a mechanism that
  survives the AH daemon's own crash** — a cloud-native TTL /
  self-deleting resource (`ttl_enforcement` ∈ {`cloud_delete`,
  `cloud_deallocate`, `cluster_cronjob`, `nomad_periodic`, `heat_stack`},
  per [Cloud-VM-Adapter-Protocol.md §4.2](Cloud-VM-Adapter-Protocol.md#42-ttl-request--response))
  or an independent out-of-process reaper with its own liveness. The
  in-process `daemon_reaper` alone does **not** satisfy this: a daemon
  that crashes stops reaping. If neither a cloud-native TTL nor an
  independent reaper is available for the target substrate, provisioning
  on a paid cloud **fails closed** rather than creating a VM a daemon
  crash would leak indefinitely (an `in_vm` timer MAY back it up but is
  not sufficient alone — a VM that never boots would leak).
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

_Diagram is **legacy (local-dev only)**: the SSH-tunnel callback is
the interim Dev-VM-Sessions transport. In the normative design the
cloud VM enrolls at first boot and opens an egress **QUIC**
enrollment channel back to the server — see
[Cloud-VM-Adapter-Protocol.md §8](Cloud-VM-Adapter-Protocol.md#8-in-vm-enrollment-handshake)
and [Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)._

## Adapter protocol (draft — finalized in Phase 2 milestones)

> **Non-normative overview.** The op table and the `provision.bootstrap`
> shape in this section are an illustrative early sketch. The
> **normative** wire protocol — canonical op set, request/response
> schemas, and the one true `BootstrapPayload`/`SecondStageDescriptor`
> shape — lives in
> [Cloud-VM-Adapter-Protocol.md](Cloud-VM-Adapter-Protocol.md) and
> [Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md), backed by
> the [`crates/ah-cloud-adapter-proto/`](../../crates/ah-cloud-adapter-proto/)
> type battery. Where this document and those disagree, they win.

Every adapter speaks a versioned JSON protocol over stdin/stdout.
**Operations** the daemon may request:

| Op            | Request fields                                                     | Response fields                                     |
| ------------- | ------------------------------------------------------------------ | --------------------------------------------------- |
| `version`     | —                                                                  | `{adapter_name, adapter_version, protocol_version}` |
| `provision`   | `{image_ref, size_class, region, bootstrap, tags, ttl_seconds, …}` | `{vm_id, public_ip, internal_ip, expires_at}`       |
| `attach_disk` | `{vm_id, disk_ref, mount_path}`                                    | `{disk_handle}`                                     |
| `snapshot`    | `{vm_id, label}`                                                   | `{snapshot_id}`                                     |
| `restore`     | `{snapshot_id, …}`                                                 | `{vm_id, …}`                                        |
| `destroy`     | `{vm_id, force: bool}`                                             | `{destroyed_at, billing_seconds}`                   |
| `list`        | `{filter}`                                                         | `{vms: [{vm_id, state, tags, created_at}, …]}`      |
| `get_console` | `{vm_id}`                                                          | `{console_url_or_text}`                             |

A `protocol_version` field on every response lets the daemon
negotiate. The schema lives in a small core crate
`crates/ah-cloud-adapter-proto/` (TBD by Phase 2).

### `provision.bootstrap` — per-instance credential injection

Cloud VM images are public artifacts and MUST NOT carry baked-in
secrets. The `bootstrap` field on the provision request is the
per-instance payload that the adapter is required to render into
the cloud provider's native first-boot configuration channel
(`user-data` for AWS/GCP/Azure/Oracle/Hetzner/OVH/DigitalOcean,
the per-VM cloud-init seed for KubeVirt / Nomad / OpenStack, and
the equivalent metadata mount for local Tart/Lima/QEMU). The
in-image bootstrap services consume the payload at known paths
and discard it after first boot.

Bootstrap payload shape (illustrative — **non-normative**; the
canonical field names and structure are the `BootstrapPayload` of
[Cloud-VM-Bootstrap-Wire.md §2](Cloud-VM-Bootstrap-Wire.md#2-canonical-bootstrap-payload),
where `creator_ssh_pubkey`/`creator_ssh_from` appear as the nested
`creator.ssh_authorized_key`/`creator.ssh_from_cidrs`):

```json
{
  "creator_ssh_pubkey": "ssh-ed25519 AAAA…",
  "creator_ssh_from": ["203.0.113.0/24"],
  "enrollment": {
    "server_url": "https://ap.example.com",
    "server_spiffe_id": "spiffe://example.org/ah/serve",
    "tenant_id": "acme",
    "project_id": "prod",
    "token": "eyJ…",
    "token_jti": "01HVZK…",
    "token_expires_at": "2026-06-10T13:00:00Z",
    "iid_attestor": "aws_iid"
  }
}
```

- `creator_ssh_pubkey` is an **ephemeral, per-VM** ED25519 public
  key generated by the daemon. The matching private key lives only
  in the daemon's memory (or `$XDG_RUNTIME_DIR` with `0600`) for
  the VM's lifetime and is discarded on destroy. The in-image
  cloud-init writes it to `~admin/.ssh/authorized_keys` and SHOULD
  pin it with `from="…"` matching `creator_ssh_from`. This
  credential exists for break-glass administrative actions
  (debug stuck enrollment, post-mortem) only — it is NOT used for
  routine operations, which ride the QUIC enrollment channel
  instead.
- `enrollment.token` is a short-lived JWT minted by the server,
  scoped to a single VM (`token_jti` is single-use; replay MUST be
  rejected) and a single tenant/project. The in-image
  `ah executor enroll` service redeems it for an X.509 SVID + trust
  bundle (directly or via SPIRE workload registration). After
  redemption the token grants no further privilege.
- `enrollment.iid_attestor`, when set, tells the in-image bootstrap
  to substitute the JWT step with the cloud's native instance
  identity document (AWS IMDSv2, GCP metadata, Azure managed
  identity, …). The server then validates the IID against the
  cloud's signing keys instead of the JWT. Preferred where
  available because it removes the token from the trust path.
- Per-session credentials the agent needs _after_ enrollment
  (LLM tokens, Git forge tokens, the in-tree credential manifest)
  are NOT carried in `bootstrap`. They are delivered over the
  established QUIC channel as part of the
  `ExecutorControl.LaunchSession` payload, so they ride the same
  mTLS-authenticated, tenant-scoped path as every other RPC.

Adapters that cannot accommodate first-boot user-data (rare;
some custom-VM environments) MUST surface this as a
`PERMANENT_ERROR` from `provision`; falling back to baked-in
secrets is not an acceptable degradation.

See [REST-Service/API.md §"Credential bootstrap for cloud VM
images"](REST-Service/API.md#credential-bootstrap-for-cloud-vm-images)
for the protocol-level rationale.

## Image management

Each platform has its own image distribution path. The campaign ships
official base images for each target — see Phase 4 milestones.

| Platform     | Image format                                           | Distribution                                       |
| ------------ | ------------------------------------------------------ | -------------------------------------------------- |
| AWS          | AMI                                                    | AWS Marketplace (paid) or community AMI            |
| GCP          | Compute Image                                          | GCP Marketplace                                    |
| Azure        | Managed Image                                          | Azure Marketplace                                  |
| Oracle       | OCI Image                                              | OCI Marketplace                                    |
| Hetzner      | Snapshot/Image                                         | API only (no marketplace)                          |
| OVH          | Snapshot                                               | OVH Marketplace (limited)                          |
| DigitalOcean | Snapshot                                               | Marketplace (limited; mostly API)                  |
| Kubernetes   | OCI container (KubeVirt VirtualMachineInstance) or PVC | Container registry (ghcr.io/agent-harbor/k8s-vm-…) |
| Nomad        | Raw image / OCI                                        | HTTP/S3-hosted artifact                            |
| OpenStack    | Glance image                                           | Project-local Glance                               |

## Testing strategy

| Category                             | Approach                                                                                                                                                                                                                                                                     |
| ------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Local clouds (K8s, Nomad, OpenStack) | **Real integration tests** in Incus containers. Each platform gets an Incus profile that spins up a single-node cluster; tests run against it. Slow but high-confidence. Phase 1 milestone CV12 covers the Incus harness.                                                    |
| Public clouds                        | **Mocks** — research in CV11. Candidates: LocalStack (AWS), moto (boto3 mocks), gcloud emulators, custom fixtures. Mocks verify the adapter's protocol contract; real-cloud smoke tests run under a separate `--real-cloud` test flag against the maintainer's own accounts. |
| Adapter contract                     | The shared `crates/ah-cloud-adapter-proto/` crate exports a `protocol_contract_test_battery()` helper that any adapter must pass.                                                                                                                                            |
| Crash-recovery                       | Kill the daemon mid-provision; restart; assert the orphan VM gets reaped within N seconds. Applies symmetrically to local VMs (M14 fixes the orphan-Tart-VM issue).                                                                                                          |

## Milestone tracker

See [Cloud-VM-Adapters.status.md](../milestones/Cloud-VM-Adapters.status.md).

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
