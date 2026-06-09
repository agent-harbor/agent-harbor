<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---
title: Cloud-VM-Adapters — Implementation status
last_updated: 2026-06-09
---

Status of each milestone defined in
[Cloud-VM-Adapters.md](Cloud-VM-Adapters.md). Implementation agents
update their milestone's section when work lands; review agents
verify before commit.

# Phase 1 — Research (CV1–CV12)

Each research milestone produces a single Markdown document under
`specs/Research/` covering: ecosystem overview, image-build path, API
shape relevant to the adapter contract, authentication model, cost
signal availability, snapshot/restore semantics, common gotchas, and
candidate libraries/CLIs. Each document is ~1500–3000 words. The
review agent verifies factual claims against linked sources and
checks completeness.

## CV1 — AWS (EC2 + AMI ecosystem) — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-AWS.md` (~3287 words; overage
  is code blocks, IAM JSON, and the §10 protocol-mapping table, all
  explicitly allowed by the brief).
- **Coverage**: All 10 brief sections present — EC2 lifecycle
  (`RunInstances`, stop vs terminate, TTL options), AMI build (Packer
  `amazon-ebs`, `CreateImage`, sharing, KMS cross-region), IMDSv2 (PUT
  token flow, in-VM identity), auth (long-lived keys, assumed role, IAM
  Identity Center, IAM Roles Anywhere; minimal tag-scoped IAM policy
  sketch), cost (Pricing API + Cost Explorer + cost-allocation tags),
  snapshot/restore (EBS snapshot vs AMI; restore paths; DLM), mocking
  (LocalStack Community vs Pro, moto, `aws-sdk-rust + httpmock`,
  real-cloud smoke), adapter binary (Rust + `aws-sdk-ec2` recommended),
  gotchas, and a full op-by-op protocol mapping for all 8 draft ops.
- **Protocol feedback for CV13**: 5 design issues surfaced, each
  grounded in the doc body:
  1. No callback channel for async events (spot interruption notice,
     instance-state changes) — needs `watch` or `events` op.
  2. `get_console` response is too narrow — text and screenshot are
     distinct media types; no stable console URL exists.
  3. `snapshot`/`restore` collapse two cost/restore models — split
     into `snapshot_volume` vs `snapshot_vm`; restore returns either
     `{vm_id}` or `{disk_handle}`.
  4. Exit-code `1` lumps quota/capacity/throttling failures — needs
     structured `error.code` + `error.retry_hint_ms`.
  5. `attach_disk.mount_path` is mis-attributed to the adapter — only
     the in-VM agent can mount; rename to `device_hint` or specify a
     callback contract. Also: `disk_ref` polymorphism (volume id vs
     snapshot id vs spec) is underspecified; no `build_image` op.

  These feed forward to CV13 (adapter protocol design).

## CV2 — GCP (GCE + image families) — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-GCP.md` (~3495 words;
  overage is code blocks, the custom-role YAML, and the §10
  protocol-mapping table, all explicitly allowed by the brief — same
  shape as CV1).
- **Coverage**: All 10 brief sections present — GCE lifecycle
  (`instances.insert`, zonal scoping, stop/suspend/reset/delete,
  async Operations + waiters, four TTL paths headed by
  `scheduling.maxRunDuration` + `instanceTerminationAction=DELETE`),
  custom image build (Packer `googlecompute`, `gcloud compute images
  create`, image families as rolling pointers, cross-project IAM +
  global image distribution), metadata server (`Metadata-Flavor:
  Google` header, OIDC ID token via
  `service-accounts/default/identity?audience=…`, Spot
  `instance/preempted`), auth (ADC, SA key files (discouraged), SA
  impersonation, Workload Identity Federation; minimal project-scoped
  custom role), cost (Billing Catalog + BigQuery export + Billing
  Budgets; lowercase label normalization), snapshot/restore (PD
  snapshot vs image vs machine image; restore paths; resource
  policies), mocking (no first-party GCE emulator — biggest contrast
  with CV1; Project Vera, httpreplay/httpmock, real-cloud smoke;
  free-tier reality check), adapter binary (Rust +
  `google-cloud-compute-v1` recommended), gotchas (project+zone
  context, per-region quotas, OS Login vs metadata SSH keys, Spot 30 s
  notice, scopes vs IAM, image-family mutability), and a full
  op-by-op protocol mapping for all 8 draft ops.
- **Protocol feedback for CV13** (additive to CV1 — all five CV1
  issues apply unchanged):
  1. **GCP-1: Cloud-enforced TTL.** GCE's `maxRunDuration` +
     `instanceTerminationAction=DELETE` lets the cloud itself enforce
     the TTL even if the adapter and daemon both die. Protocol should
     distinguish *daemon-enforced* TTL from *cloud-enforced* TTL so
     the daemon can prefer the latter where available.
  2. **GCP-2: Async-by-default operations.** Every GCE mutation
     returns an Operation handle. An optional `async: true` request
     returning `{operation_handle}` plus a `wait_operation` op would
     let the daemon stream progress and serve the CV1 "no callback
     channel" gap.
  3. **GCP-3: Workload-identity-style in-VM auth.** GCE's
     `service-accounts/default/identity?audience=…` produces a
     Google-signed JWT identifying the VM. Expose this in the in-VM
     agent → daemon handshake as an alternative to per-session shared
     secrets; equivalent constructs exist on AWS and Azure, so the
     generic modelling pays off across CV2–CV4.
  4. **GCP-4: Zonal/regional/global locality bundle.** The protocol's
     `region` field is too coarse — GCE needs `zone`; networks are
     global, subnets regional, instances zonal. A `{region, zone,
     network_uri, subnet_uri}` bundle is more faithful (Azure/OCI
     have similar nested locality).
  5. **GCP-5: Image family vs concrete image.** `image_ref` should
     carry a resolution mode (`"family"` vs `"concrete"`) **and** the
     resolved concrete id in the `provision` response, so `restore`
     is deterministic across image-family rolls.

  These feed forward to CV13 (adapter protocol design).

## CV3 — Azure (VM + image gallery) — **Pending**

- **Goal**: `specs/Research/Cloud-VM-Azure.md`.
- **Coverage**: Azure VM creation; managed image vs shared image
  gallery; Azure CLI vs azure-sdk-rust; managed identities; Azure VM
  pricing; OS-disk snapshots.

## CV4 — Oracle Cloud (OCI Compute) — **Pending**

- **Goal**: `specs/Research/Cloud-VM-Oracle.md`.
- **Coverage**: OCI compute instances; custom image creation; OCI CLI
  vs oci-sdk; instance principals; pricing; block-volume backups.

## CV5 — Hetzner Cloud — **Pending**

- **Goal**: `specs/Research/Cloud-VM-Hetzner.md`.
- **Coverage**: Hetzner Cloud API; server creation; snapshot/image
  creation; auth (API token); pricing simplicity; lack of
  marketplace.

## CV6 — OVH (Public + Private Cloud) — **Pending**

- **Goal**: `specs/Research/Cloud-VM-OVH.md`.
- **Coverage**: OVH Public Cloud (OpenStack-based) vs Private Cloud
  (VMware-based); OVH API auth (application key + secret + consumer
  key); image management; pricing.

## CV7 — DigitalOcean — **Pending**

- **Goal**: `specs/Research/Cloud-VM-DigitalOcean.md`.
- **Coverage**: Droplet API; user-data; snapshots & images; auth (PAT
  vs OAuth); marketplace integration; pricing.

## CV8 — Kubernetes (KubeVirt or kubevirt-VirtualMachine) — **Pending**

- **Goal**: `specs/Research/Cloud-VM-Kubernetes.md`.
- **Coverage**: KubeVirt CRDs (`VirtualMachine`,
  `VirtualMachineInstance`); kubectl vs k8s-openapi; image distribution
  via containerized DataVolumes; service-account auth; namespace
  isolation; integration with K8s storage classes.

## CV9 — Nomad (with qemu / firecracker drivers) — **Pending**

- **Goal**: `specs/Research/Cloud-VM-Nomad.md`.
- **Coverage**: Nomad job submission; qemu driver; firecracker driver
  via task-driver-plugin; image distribution; ACL tokens; job
  lifecycle hooks for cleanup.

## CV10 — OpenStack (Nova + Glance) — **Pending**

- **Goal**: `specs/Research/Cloud-VM-OpenStack.md`.
- **Coverage**: Nova instance lifecycle; Glance image upload; Heat
  templates; auth (Keystone tokens, application credentials); image
  formats; volume snapshots.

## CV11 — Public-cloud mocking strategies — **Pending**

- **Goal**: `specs/Research/Cloud-VM-Public-Cloud-Mocks.md`.
- **Coverage**: LocalStack (open vs Pro), moto, gcloud emulator suite,
  Azurite (Azure Storage emulator), httpmock-based custom mocks,
  cloud-vendor-provided sandboxes (AWS Free Tier programmatic
  acquisition?), record-and-replay tools (VCR-style). For each: what
  it covers, what it doesn't, license, maintenance level.

## CV12 — Incus integration test harness — **Pending**

- **Goal**: `specs/Research/Cloud-VM-Incus-Test-Harness.md`.
- **Coverage**: Incus container/VM creation from CI; running a
  single-node Kubernetes (k3s/k0s/kind) inside Incus; running
  OpenStack DevStack inside Incus; running Nomad+qemu inside Incus;
  resource budget and test runtime targets; Incus profile templates;
  artifact retention.

# Phase 2 — Design (CV13–CV15)

## CV13 — Adapter protocol design — **Pending**

- **Goal**: Specify the JSON protocol over stdin/stdout. Lives in a
  new spec file `specs/Public/Cloud-VM-Adapter-Protocol.md`. New
  crate `crates/ah-cloud-adapter-proto/` defines the wire types,
  versioning policy, contract-test battery.
- **Verification**:
  - Protocol-version negotiation works.
  - Round-trip JSON for every operation.
  - A reference no-op adapter at
    `crates/ah-cloud-adapter-noop/` passes the contract battery.

## CV14 — VM lifecycle persistence + crash recovery — **Pending**

- **Goal**: New SQLite tables `vm_provisioning_attempts` and
  `vm_lifecycle_events`. On every cloud-side mutation, AH writes a
  row BEFORE the API call and updates it AFTER. On daemon restart,
  AH walks unfinalized rows + reconciles with the adapter
  (`adapter list` op + `destroy` if orphan). **Applies to LOCAL VMs
  too** (Tart, Lima, etc.) — fixes the orphan-Tart-VM issue.
- **Verification**:
  - Integration test: kill daemon mid-provision (after row insert,
    before adapter `provision` call returns); restart; assert orphan
    is destroyed.
  - Integration test: simulate adapter crash; daemon retries with
    backoff; eventual success or permanent-error mark.

## CV15 — Base-image distribution conventions — **Pending**

- **Goal**: Document how AH publishes per-cloud base images.
  Per-cloud image names follow `agent-harbor-base-<arch>-<version>`;
  publishing mechanism per cloud (AWS Marketplace listing, GCP custom
  image, KubeVirt OCI registry, etc.) documented. Goes in
  `metacraft/ah-vm-image-templates/docs/cloud-image-distribution.md`.

# Phase 3 — Per-adapter implementation (CV16+)

Each adapter gets its own milestone-set: implementation spec →
adapter binary → base-image recipe → publishing pipeline →
integration verification. Numbering allocated when Phase 2 ships.

Tentative order of implementation (prioritizing the highest-value
combinations first):

| Order | Adapter | Notes |
|-------|---------|-------|
| CV16+ | **Hetzner** | Simplest public cloud API; no marketplace overhead; good first public-cloud target. |
| CV20+ | **Kubernetes (KubeVirt)** | Highest leverage for self-hosted users; can be tested with Incus. |
| CV24+ | **DigitalOcean** | Simple API, well-documented. |
| CV28+ | **AWS** | Highest market share; most complex auth + image flow. |
| CV32+ | **GCP** | Second-highest market share. |
| CV36+ | **Azure** | Third public-cloud target. |
| CV40+ | **Nomad** | Self-hosted alternative. |
| CV44+ | **OpenStack** | Larger surface than Kubernetes but well-specified. |
| CV48+ | **Oracle** | Smaller market but free-tier is attractive. |
| CV52+ | **OVH** | Public-cloud is OpenStack-based; share code with CV44. |
