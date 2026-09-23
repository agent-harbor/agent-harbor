<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — Azure (Virtual Machines + Compute Gallery) research
status: Draft, Research
milestone: CV3
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **Azure Virtual Machines only**; sibling clouds are
covered in CV1 (AWS), CV2 (GCP), and CV4–CV10. The output is intended
to feed the protocol-design milestone (CV13) and the eventual Azure
implementation milestone. Mirrors the structure of
[Cloud-VM-AWS.md](Cloud-VM-AWS.md) and [Cloud-VM-GCP.md](Cloud-VM-GCP.md)
so the three are directly comparable.

Versions referenced (newest stable as of 2026-06): `az` CLI 2.74.x,
`azure-mgmt-compute` (Python) 34.x, `azure-identity` (Python) 1.20.x,
official Azure SDK for Rust (`azure_core`, `azure_identity`) from the
[Feb 2026 release](https://azure.github.io/azure-sdk/releases/2026-02/rust.html),
auto-generated [`azure_mgmt_compute`](https://docs.rs/azure_mgmt_compute/latest/azure_mgmt_compute/)
crate, Compute Gallery API `2026-03-03`, IMDS api-version
`2024-07-17`, Packer `azure-arm` 2.4.x.

## 1. Azure VM lifecycle

### 1.1 `Microsoft.Compute/virtualMachines` — the provisioning call

Azure has no single `RunInstances`-equivalent verb; the canonical
provisioning step is a PUT against the
[`Microsoft.Compute/virtualMachines`](https://learn.microsoft.com/en-us/rest/api/compute/virtual-machines/create-or-update)
ARM resource — surfaced as `az vm create` (CLI) and
`virtual_machines.begin_create_or_update` (SDKs). Almost every
dependency (NIC, public IP, NSG, disk) is its own ARM resource and
must exist before the VM PUT succeeds. `az vm create` quietly authors
6+ child resources on the caller's behalf; programmatic callers
replicate that or PUT a single
[ARM/Bicep template](https://learn.microsoft.com/en-us/azure/azure-resource-manager/templates/overview).

| Field (VM resource body)                        | Required | Notes for AH                                                                                                                                                                               |
| ----------------------------------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `location`                                      | yes      | Azure region, e.g. `westeurope`. Add `zones: ["1"]` for zonal VMs.                                                                                                                         |
| `properties.hardwareProfile.vmSize`             | yes      | E.g. `Standard_B2s`, `Standard_D2s_v5`. AH `size_class` maps per region.                                                                                                                   |
| `properties.storageProfile.imageReference`      | yes      | Marketplace tuple `{publisher, offer, sku, version}` **or** ACG version id `/subscriptions/{sub}/.../galleries/{g}/images/{i}/versions/{v}` (use `latest` for image-family semantics; §2). |
| `properties.osProfile`                          | yes      | `computerName`, `adminUsername`, `linuxConfiguration.ssh.publicKeys[]`. AH injects an ed25519 pubkey, bypassing any KeyVault dance.                                                        |
| `properties.osProfile.customData`               | no       | Base64-encoded cloud-init. **64 KB cap** (vs EC2's 16 KB). AH uses this to set `AH_DAEMON_URL` and start the reverse-SSH tunnel.                                                           |
| `properties.networkProfile.networkInterfaces[]` | yes      | ARM ids of pre-created NICs. Unlike EC2/GCE, the NIC is a separate resource.                                                                                                               |
| `properties.diagnosticsProfile.bootDiagnostics` | no       | `enabled=true` for managed boot diagnostics (serial console + screenshot, §10). AH default: on.                                                                                            |
| `properties.securityProfile`                    | no       | `securityType=TrustedLaunch` (default for V2 since 2025) plus `uefiSettings`. AH default: all on.                                                                                          |
| `properties.priority` + `evictionPolicy`        | no       | `Spot` + `Delete` for cheap ephemeral VMs (§9).                                                                                                                                            |
| `properties.scheduledEventsProfile`             | no       | `terminateNotificationProfile.notBeforeTimeout = "PT15M"` extends the 30 s eviction notice to 15 min.                                                                                      |
| `identity`                                      | no       | `{type: "SystemAssigned"}` enables IMDS-issued OAuth2 tokens (§3).                                                                                                                         |
| `tags`                                          | no       | Free-form K/V map applied atomically at PUT. Azure analog of EC2 tags / GCE labels.                                                                                                        |

References:
[`virtualMachines.createOrUpdate` REST](https://learn.microsoft.com/en-us/rest/api/compute/virtual-machines/create-or-update),
[`az vm create`](https://learn.microsoft.com/en-us/cli/azure/vm#az-vm-create),
[Azure SDK for Rust overview](https://learn.microsoft.com/en-us/azure/developer/rust/sdk/overview),
[`azure_mgmt_compute` crate](https://docs.rs/azure_mgmt_compute/latest/azure_mgmt_compute/).

```bash
az vm create -g ah-rg-s42 -n ah-s42-abc -l westeurope \
  --image /subscriptions/${SUB}/resourceGroups/ah-img/providers/Microsoft.Compute/galleries/ahgallery/images/ah-base-x64/versions/latest \
  --size Standard_B2s --admin-username ah \
  --ssh-key-values ~/.ssh/ah_ed25519.pub \
  --custom-data ./cloud-init.yml --assign-identity '[system]' \
  --enable-secure-boot true --enable-vtpm true \
  --priority Spot --eviction-policy Delete --nsg-rule NONE \
  --tags ah:session_id=s-42 ah:managed=true ah:ttl_at=2026-06-10T01:00Z \
  --boot-diagnostics-storage ''  # managed boot diagnostics (no SA needed)
```

### 1.2 State machine and async operations

Azure exposes **two** state axes per VM:

- **Provisioning state** (the ARM control-plane view): `Creating →
Updating → Succeeded | Failed | Canceled`.
- **Power state** (the runtime view, returned by
  `instanceView`): `PowerState/starting → PowerState/running →
PowerState/stopping → PowerState/stopped → PowerState/deallocating
→ PowerState/deallocated`.

Every mutating call is **asynchronous** (like GCE, unlike EC2's
mostly-synchronous EC2 control plane). The HTTP response is `202
Accepted` with either an `Azure-AsyncOperation` header (poll the
returned URL until `status: Succeeded|Failed|Canceled`) or a
`Location` header (poll until 200/2xx). The Azure SDKs wrap this as
`begin_*` methods returning a long-running-operation (LRO) poller; the
CLI hides it behind `--no-wait` toggling. Reference:
[Async operations in Azure](https://learn.microsoft.com/en-us/azure/azure-resource-manager/management/async-operations).

Two-stage waiting for AH `provision`: (a) poll the LRO for the
`virtualMachines.createOrUpdate` PUT until `Succeeded`; (b) call
`virtualMachines.instanceView` until `PowerState/running` appears in
the statuses array. There is no first-class equivalent of EC2's
`instance-status-ok` health check; if AH wants to know that cloud-init
finished, it must read boot diagnostics serial output (§10) or have
the in-VM agent itself signal the daemon.

### 1.3 Stop vs deallocate vs delete — the single biggest VM-lifecycle gotcha on Azure

| Op                                            | CLI                | Power state   | Billing effect                                          | Disks retained?                                                                              |
| --------------------------------------------- | ------------------ | ------------- | ------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| **Stop** (`virtualMachines.powerOff`)         | `az vm stop`       | `stopped`     | **Still charged** for vCPU/RAM (host reservation held). | yes                                                                                          |
| **Deallocate** (`virtualMachines.deallocate`) | `az vm deallocate` | `deallocated` | No vCPU/RAM; disks + reserved public IP still billed.   | yes                                                                                          |
| **Restart** (`virtualMachines.restart`)       | `az vm restart`    | unchanged     | unchanged                                               | yes                                                                                          |
| **Delete** (`virtualMachines.delete`)         | `az vm delete`     | gone          | None for the VM record itself.                          | **OS disk retained by default** unless `--delete-os-disk` / `--delete-data-disks` is passed. |

The canonical Azure newcomer mistake: a guest-initiated `shutdown -h`
lands the VM in `stopped` but the host reservation is **not** released
— compute billing continues. Only explicit `deallocate` (or
[Auto-shutdown](https://learn.microsoft.com/en-us/azure/virtual-machines/auto-shutdown-vm),
which deallocates) frees the bill.

For AH the default at session end is **delete the entire resource
group** (`az group delete --name ah-rg-s42 --yes --no-wait`), which
cascades to every child resource. Cleanest analog of EC2
`TerminateInstances + DeleteOnTermination=true`. `deallocate` (not
`stop`) is the "pause overnight" affordance.

### 1.4 TTL / auto-termination

Azure has more first-class TTL paths than AWS but fewer than GCE:

1. **Auto-shutdown** (DevTest Labs feature, available on any VM): a
   `Microsoft.DevTestLab/schedules` resource attached by id sets a
   daily local-time shutdown that **deallocates** (not deletes) the
   VM. Free, native, enforced by Azure itself. _No native "delete
   after N hours" — only "deallocate at clock time T"_.
2. **Spot VM** (`priority: Spot, evictionPolicy: Delete`). Cheap but
   non-deterministic — useless as a TTL.
3. **Azure Automation runbook / Logic App / Function timer.**
   Adapter-authored one-shot scheduled task invokes
   `virtualMachines.delete` or RG-delete. Analog of EC2
   EventBridge+Lambda. Extra subscription resources required.
4. **In-VM `shutdown -h +N` from `customData`** — but there is no
   analog of EC2's `InstanceInitiatedShutdownBehavior=terminate`, so
   the guest shutdown lands in `stopped` (billing continues, §1.3). To
   force a real delete, the in-VM agent must call
   `virtualMachines.delete` over IMDS-issued credentials (§3) on
   itself. Awkward but works.

Recommendation: **(1) auto-shutdown as the cloud backstop**, plus a
daemon-side reaper as the authoritative path. Azure does not (as of
2026-06) ship a true "cloud-enforced delete-after-N-hours" knob
equivalent to GCE's `maxRunDuration` — **flag for protocol item AZ-1
below**.

## 2. Image build and distribution

### 2.1 Packer's `azure-arm` builder

[Packer's azure plugin](https://developer.hashicorp.com/packer/integrations/hashicorp/azure)
ships three builders; only one matters for AH:

- **`azure-arm`** — provisions a temp VM via ARM, runs provisioners,
  captures the OS disk into either a Managed Image (legacy) or
  **an Azure Compute Gallery image version (current)**. Set
  `shared_image_gallery_destination` to publish into ACG directly.
- **`azure-chroot`** — builds against a mounted OS disk; Packer host
  must itself be an Azure VM. Useful for in-Azure CI, not laptops.
- **`azure-dtl`** — DevTest Labs only.

### 2.2 Managed Images (legacy) vs Shared Image Gallery / Azure Compute Gallery (current)

Azure has two image abstractions:

- **[Managed Images](https://learn.microsoft.com/en-us/azure/virtual-machines/capture-image-resource)**
  (`Microsoft.Compute/images`): the original VM-capture artifact. One
  region, no versioning, no replication, sharing only via RBAC on the
  image resource. **Marked legacy; new designs should not use them.**
- **[Azure Compute Gallery](https://learn.microsoft.com/en-us/azure/virtual-machines/azure-compute-gallery)**
  (formerly **Shared Image Gallery**, abbreviated SIG → ACG): the
  current recommended primitive. A Gallery contains Image Definitions
  (metadata: OS, generation, security type), which contain Image
  Versions (the actual launchable artifacts). Supports replication,
  versioning, multi-tenant sharing.

For AH **the answer is always ACG**. Schema:
`<gallery>/images/<definition>/versions/<major>.<minor>.<patch>`.

### 2.3 Image versioning + image-family analog

ACG versions follow strict `<major>.<minor>.<patch>` semver
([What's New for Azure Compute Gallery](https://learn.microsoft.com/en-us/azure/virtual-machines/compute-gallery-whats-new)).
There is no separate "image family" object as in GCE, but the magic
version string `latest` resolves to the highest non-excluded version
of an Image Definition at create-time — operationally the same as a
GCE image family. Old versions can be marked
[`excludeFromLatest: true`](https://learn.microsoft.com/en-us/azure/virtual-machines/azure-compute-gallery#replication)
or hidden via the `endOfLifeDate` attribute.

**Heads-up:** starting with API version `2026-03-03`, new gallery
image versions default to `endOfLifeDate = publishDate + 6 months`
**and `blockDeletionBeforeEndOfLife = true`** unless explicitly
overridden, blocking deletion of recently-published versions. AH's
image-publishing pipeline must either set these explicitly or accept
the 6-month deletion lock. Reference:
[Compute Gallery deletion-protection changes](https://github.com/Azure/azure-cli/issues/32376).

### 2.4 Sharing and cross-region replication

- **RBAC at the gallery / image / version level** via the
  `Compute Gallery Reader` role bound to user / group / SP / MI.
- **Direct shared gallery** (cross-tenant) via Entra ID
  [Direct Sharing](https://learn.microsoft.com/en-us/azure/virtual-machines/shared-gallery).
- **Community gallery**: public sharing without Azure auth (analog of
  AWS Community AMIs / GCP public images).
- **Azure Marketplace**: paid, multi-week partner onboarding.
  Overkill for AH base images.

ACG image versions **replicate to target regions** at version-create
time; the user pays storage per replicated copy. AH's publish pipeline
should replicate to the ~10 most common Azure regions and let the
adapter fail clearly otherwise.

## 3. Instance Metadata Service (IMDS)

Azure IMDS sits at `http://169.254.169.254` with the **mandatory
`Metadata: true` header** on every request (the SSRF-mitigation analog
of GCE's `Metadata-Flavor: Google`; no PUT-token dance — Azure has no
IMDSv2-style versioning of the auth model). Reference:
[Azure Instance Metadata Service](https://learn.microsoft.com/en-us/azure/virtual-machines/instance-metadata-service).

```bash
curl -sH "Metadata: true" "http://169.254.169.254/metadata/instance?api-version=2024-07-17"
curl -sH "Metadata: true" "http://169.254.169.254/metadata/identity/oauth2/token?api-version=2018-02-01&resource=https://management.azure.com/"
curl -sH "Metadata: true" "http://169.254.169.254/metadata/scheduledevents?api-version=2020-07-01"
```

Endpoints the in-VM AH agent cares about:

- `metadata/instance/compute/{vmId, vmSize, location, resourceGroupName, subscriptionId, tagsList}` — identity + locality + adapter-set tags.
- `metadata/identity/oauth2/token?resource=…&client_id=…` — a
  managed-identity-backed **OAuth2 access token** for the named
  resource (ARM = `https://management.azure.com/`, or a custom AAD app
  for the AH daemon callback). System- and user-assigned variants both
  work. **The Azure analog of GCE's identity-token endpoint**: the
  in-VM agent presents an Entra-signed bearer to the AH daemon, which
  validates it offline via Entra's JWKS — no per-session shared
  secret.
- `metadata/scheduledevents` — Spot eviction + maintenance notices.
  Default lead time 30 s for Spot, extendable to 15 min via
  `scheduledEventsProfile.terminateNotificationProfile.notBeforeTimeout`.
- `metadata/attested/document` — signed attestation JWT proving the VM
  runs on real Azure hardware in the claimed sub/region.

Latest stable IMDS api-version (mid-2026): **`2024-07-17`** (with
`2025-04-07` rolling out). The api-version is mandatory.

## 4. Authentication models for the adapter binary

Five credential shapes; the 2026-recommended ones are (1), (4), and (5):

1. **Interactive `az login`.** Browser flow lands a refresh-token cred
   in `~/.azure/`. SDK auto-discovers via `AzureCliCredential` /
   `DefaultAzureCredential`. Best for workstations.
2. **Service Principal with client secret.** Env vars
   `AZURE_TENANT_ID`/`AZURE_CLIENT_ID`/`AZURE_CLIENT_SECRET`. Picked up
   by `EnvironmentCredential`. _Long-lived shared secret — discouraged
   but ubiquitous in CI._
3. **Service Principal with certificate.** Env var
   `AZURE_CLIENT_CERTIFICATE_PATH` (PEM/PFX). Better than (2);
   rotation is operational pain.
4. **Managed Identity** (system- or user-assigned). For callers running
   inside Azure (hosted AH daemon VM, Function, AKS pod). IMDS issues
   tokens (§3); no key material on disk. **Recommended for in-Azure callers.**
5. **Workload Identity Federation (OIDC).** For non-Azure-hosted
   callers (GitHub Actions, GitLab CI, AWS roles, GCP SAs, on-prem
   IdPs). Federated credential on an Entra app exchanges an external
   OIDC token for a short-lived AAD token — no client secret.
   **Replaces SP-with-secret** for CI. Reference:
   [Workload Identity Federation](https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation).

### Az CLI service-principal recipes

```bash
# SP with secret (CI)
az login --service-principal -u $AZURE_CLIENT_ID -p $AZURE_CLIENT_SECRET -t $AZURE_TENANT_ID
# SP with certificate
az login --service-principal -u $AZURE_CLIENT_ID -p ./cert.pem -t $AZURE_TENANT_ID
# Managed identity (only inside an Azure VM / AKS pod)
az login --identity                                       # system-assigned
az login --identity --username <user-assigned-MI-client-id>
# Workload identity federation (e.g. GitHub Actions)
az login --service-principal -u $AZURE_CLIENT_ID -t $AZURE_TENANT_ID --federated-token $ACTIONS_ID_TOKEN
```

### Recommended profile for AH

Workstation default: **interactive `az login`** (the SDK picks it up
via `AzureCliCredential`). CI test runs: **Workload Identity
Federation** from GitHub Actions into a dedicated `ah-ci` Entra app —
no client secrets on disk. SP-with-secret is accepted with a warning;
SP-with-certificate is preferred over SP-with-secret. Reject any
discovered legacy management certificates outright.

### Minimal RBAC role for the adapter

Azure RBAC has no AWS-style request-tag conditions on most Compute
actions, so the standard pattern is **per-resource-group scoping**:
the adapter creates a dedicated resource group per session and is
granted only `Virtual Machine Contributor` + `Network Contributor` +
`Disk Contributor` + `Reader` at that scope. Resource-group deletion
on session end cleans up everything atomically.

Sketch of a custom-role JSON (assignable at subscription/MG scope
containing only AH's RGs):

```json
{
  "Name": "AH Adapter (Azure VM)",
  "IsCustom": true,
  "Actions": [
    "Microsoft.Compute/virtualMachines/read",
    "Microsoft.Compute/virtualMachines/write",
    "Microsoft.Compute/virtualMachines/delete",
    "Microsoft.Compute/virtualMachines/start/action",
    "Microsoft.Compute/virtualMachines/restart/action",
    "Microsoft.Compute/virtualMachines/deallocate/action",
    "Microsoft.Compute/virtualMachines/instanceView/read",
    "Microsoft.Compute/virtualMachines/retrieveBootDiagnosticsData/action",
    "Microsoft.Compute/virtualMachines/capture/action",
    "Microsoft.Compute/disks/*",
    "Microsoft.Compute/snapshots/*",
    "Microsoft.Compute/galleries/images/versions/read",
    "Microsoft.Network/networkInterfaces/*",
    "Microsoft.Network/networkSecurityGroups/*",
    "Microsoft.Network/publicIPAddresses/*",
    "Microsoft.Network/virtualNetworks/subnets/join/action",
    "Microsoft.Resources/subscriptions/resourceGroups/*",
    "Microsoft.ManagedIdentity/userAssignedIdentities/assign/action"
  ],
  "AssignableScopes": ["/subscriptions/00000000-0000-0000-0000-000000000000"]
}
```

## 5. Cost signal availability

Three sources, none real-time:

- **[Retail Prices API](https://learn.microsoft.com/en-us/rest/api/cost-management/retail-prices/azure-retail-prices)**
  (`prices.azure.com/api/retail/prices`) — public catalog of every
  SKU's PAYG + reservation prices. No auth. Use for provisioning-time
  estimates (catalog only, not the caller's post-EA rate).
- **[Cost Management API](https://learn.microsoft.com/en-us/rest/api/cost-management/)**
  — actual billed amounts. Daily granularity, 8–24 h lag (faster than
  AWS Cost Explorer). Tag-filterable if the subscription has
  [tag inheritance](https://learn.microsoft.com/en-us/azure/cost-management-billing/costs/enable-tag-inheritance)
  enabled and `ah:session_id` is set on the RG.
- **Azure Monitor metrics** — coarse; not useful per-session.

Practical AH UX (same shape as CV1+CV2): Retail-API estimate at
provision; `billing_seconds × cached rate` at destroy; reconcile via
Cost Management ~24 h later in a background `cost-reconcile` op.

Azure tags are case-sensitive and `:`-friendly, so `ah:session_id`
passes through unchanged. **Tag inheritance is opt-in per
subscription**; without it, tags must be set on every resource (VM,
disk, NIC, public IP) at create time.

## 6. Snapshot and restore semantics

Azure exposes **three** capture primitives (parallel to GCE):

- **[Managed disk snapshot](https://learn.microsoft.com/en-us/azure/virtual-machines/snapshot-copy-managed-disk)**
  (`Microsoft.Compute/snapshots`): full or incremental copy of a
  managed disk. `incremental: true` is content-addressed
  (changed-block only) and cost-optimal. LRS by default; ZRS
  optional.
- **Capture VM as Image** (`virtualMachines.capture` /
  `az image create --source <vm>`): produces an ACG image version (or
  legacy Managed Image). Captures OS + data disks + VM config.
  **Requires the VM be generalized** (Linux: `waagent -deprovision+user`;
  Windows: `sysprep`) before capture — destructive to the source VM.
- **[Azure Backup Service](https://learn.microsoft.com/en-us/azure/backup/backup-azure-vms-introduction)**:
  agent-based, application-consistent, vaulted. Heavyweight; right for
  long-lived production VMs, wrong for ephemeral agent sessions.

### Disk swap — the "restore in-place" path (no clean EC2/GCE analog)

1. `az snapshot create --source <osDisk-id>` to capture.
2. `az disk create --source <snapshot-id>` to materialize as a new disk.
3. `az vm stop` then `az vm update --os-disk <new-disk-id>` to
   atomically swap the OS disk on a stopped VM.
4. `az vm start`.

Faster than re-provisioning, preserves VM identity (NIC, IP, MI). The
right primitive for AH's "rewind to snapshot N within the same
session" use case.

### Restore paths

- **Snapshot → new VM**: `disks.create --sourceResource <snapshot>` → `virtualMachines.createOrUpdate`. Or capture-as-image → normal provision.
- **Snapshot → existing VM**: disk swap above.
- **ACG image version**: a normal `provision`.

### Lifecycle policies

Snapshot lifecycle is **not first-class** — no
`Microsoft.Compute/snapshotLifecyclePolicies`. Standard pattern:
[Azure Policy](https://learn.microsoft.com/en-us/azure/governance/policy/overview)

- a scheduled Automation/Logic App runbook calling `snapshots.delete`
  on tag-matched aged snapshots. AH should tag every snapshot
  `ah:expire_after=<ISO>` and reap in `list`/`destroy` reconciliation.

## 7. Mocking strategies (cross-reference CV11)

### Azurite — storage only, NOT compute

[Azurite](https://learn.microsoft.com/en-us/azure/storage/common/storage-use-azurite)
is the official Azure Storage emulator (Blob, Queue, Table). It is
**the only first-party Azure emulator** and **does not cover the
Compute control plane at all**. There is **no Azure equivalent of
LocalStack's `RunInstances` coverage** — the biggest mocking gap on
Azure, mirroring GCP's "no first-party Compute emulator" gap from CV2.

### Alternatives

- **Record-replay against ARM.** The official
  [`azure-sdk-for-rust`](https://github.com/Azure/azure-sdk-for-rust)
  exposes a `pipeline` middleware abstraction interceptable with
  [`wiremock`](https://docs.rs/wiremock) or
  [`httpmock`](https://docs.rs/httpmock); the Python SDK is
  interceptable with [`responses`](https://github.com/getsentry/responses)
  or [`VCR.py`](https://vcrpy.readthedocs.io). Capture once, replay
  forever. Fixtures rot when the API gains required fields.
- **[Vera](https://github.com/project-vera/vera)** (community
  multi-cloud emulator from CV2). Claims partial Azure Compute
  coverage (VMs, disks, NICs, NSGs). Not Microsoft-supported; pin
  versions.
- **[Microsoft Learn sandbox](https://learn.microsoft.com/en-us/training/modules/intro-to-azure-sandbox/)**
  — interactive only, _not useful for CI_.
- **[Azure free account](https://azure.microsoft.com/en-us/pricing/free-services)**
  — $200 credit / 30 days + 12 months of free B1S VMs. Per-subscription
  quotas blow up fast under parallel CI; closer to GCP's 90-day trial
  than AWS's perpetually-free t2.micro.
- **Real-cloud smoke tests** gated behind `--real-cloud`, scoped to a
  dedicated subscription, `northeurope`, Standard_B1s, tagged
  `ah:test=true`, with an Automation cleanup runbook on a 1 h timer.

CV1's "LocalStack Community covers the round-trip protocol contract"
strategy has **no Azure equivalent**; the adapter must lean harder on
record-replay fixtures + real-cloud smoke. Budget for this in CV11.

## 8. Adapter binary candidate technologies

| Tech                                                                                   | Pros                                                                                                                                                            | Cons                                                                                                                                                                                                                                              |
| -------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Rust + official Azure SDK (`azure_core` + `azure_identity` + `azure_mgmt_compute`)** | Single static binary; fits AH's Rust-first stack and the `ah-cloud-*` PATH-discovery model. Microsoft-official Rust SDK shipped GA milestones across 2025–2026. | Official SDK focuses on data-plane crates (Storage, Key Vault); management-plane `azure_mgmt_*` crates remain on older auto-generated code. Some surface gaps — see [release notes](https://azure.github.io/azure-sdk/releases/latest/rust.html). |
| **Python + `azure-mgmt-compute` + `azure-identity`**                                   | Most idiomatic; richest examples; pairs cleanly with `responses` / VCR.py.                                                                                      | Requires Python on every workstation; per-platform packaging is the same headache as CV1/CV2. Install ~150 MB.                                                                                                                                    |
| **Shell + `az` CLI**                                                                   | Zero SDK dep beyond `az`; trivially auditable; first-class for every resource.                                                                                  | Slowest CLI cold start (~800–1200 ms); JSON-string error parsing; `~/.azure/` auth state is shared with interactive use (CI footgun); install ~600 MB.                                                                                            |

**Recommendation: Rust + `azure_mgmt_compute` (+ `azure_identity`).**
Same rationale as CV1 + CV2. Use `azure_core` and `azure_identity`
(official) for auth + transport; use `azure_mgmt_compute`
(auto-generated, under the same org) for Compute calls until the
management-plane crates are officially GA. Pin versions explicitly and
re-evaluate every six months.

## 9. Common gotchas

- **Resource group is mandatory and is the lifecycle unit.** Cleanest
  tear-down is `az group delete --no-wait`. AH should create one RG
  per session (`ah-rg-<session_id>`) and never share RGs across
  sessions.
- **VM create authors many child resources.** A single `az vm create`
  silently authors public IP, NIC, NSG (`allow-ssh-from-any` rule!),
  VNet, subnet if missing. Programmatic callers must replicate this.
  The auto-NSG opening port 22 to the world is a frequent
  security-review finding; AH should always pass `--nsg-rule NONE`
  and rely on the reverse-SSH model.
- **Stop vs deallocate vs delete.** See §1.3 — the canonical billing
  trap. Default the adapter to `delete` at session end.
- **vCPU quotas are per-region per-subscription per-family.** New
  subscriptions start at ~10 vCPUs total for `Standard_B`-family in
  most regions. Quota bumps go through support. Surface
  `OperationNotAllowed: Quota exceeded` as its own retryable class.
- **Spot eviction notice is 30 s by default**, extendable to 15 min
  via `scheduledEventsProfile.terminateNotificationProfile.notBeforeTimeout`.
  In-VM agent must poll IMDS `scheduledevents` and flush AHR events
  fast; same ~30 s window as GCE Spot.
- **Disk SKU pricing**: Premium SSD ~3× Standard SSD ~5× Standard HDD
  per GB-month. Standard SSD is cost-optimal for ephemeral agent
  sessions. **Ephemeral OS disks** (`diffDiskSettings.option=Local`)
  are free but data is lost on stop/deallocate and VM cannot be
  resized.
- **NSG rules are stateful per direction**, priority-numbered (lower
  wins). Auto-NSG opens inbound `22` from `*`; pass `--nsg-rule NONE`.
- **Image generation matters.** ACG image definitions carry
  `hyperVGeneration` (V1/V2) and `securityType`
  (Standard/TrustedLaunch/ConfidentialVM). V2 + TrustedLaunch default
  since API `2025-03-03`; switching back requires recreating the
  Image Definition.
- **Public IP is a separate ARM resource** (~$3.65/mo for Standard
  SKU even unattached). AH should pass `--public-ip-address ""` and
  use reverse-SSH.
- **Entra propagation is eventually consistent.** Newly-created MIs
  take 5–15 s before `--identity` accepts them. Retry on
  `IdentityNotFound`.
- **Region availability of VM sizes is uneven.** Adapter should fall
  back across a per-`size_class` preferred list rather than
  hard-failing.

## 10. Map to the AH adapter protocol

| AH op         | Azure API call(s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Notes                                                                                                                                              |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`     | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Compiled-in `{adapter_name: "ah-cloud-azure", adapter_version, protocol_version}`.                                                                 |
| `provision`   | `resourceGroups.createOrUpdate` (per-session RG) → resolve `image_ref` (ACG `latest` → concrete) → `networkSecurityGroups.createOrUpdate` (egress-only) → `virtualNetworks.createOrUpdate` → `networkInterfaces.createOrUpdate` → `virtualMachines.createOrUpdate` (with `identity.SystemAssigned`, `customData`, `tags`) → poll `Azure-AsyncOperation` until `Succeeded` → `virtualMachines.instanceView` until `PowerState/running` → optional auto-shutdown schedule from `ttl_seconds`. | Tags applied at create avoid orphan-tag race. Cloud-side TTL via auto-shutdown is _deallocate_ only — see AZ-1.                                    |
| `attach_disk` | `disks.createOrUpdate` (if spec, not id) → wait → `virtualMachines` PUT with appended `dataDisks[]` (no first-class attach verb in ARM; SDK wraps the round-trip).                                                                                                                                                                                                                                                                                                                          | CV1/CV2 gap: `mount_path` belongs to the in-VM agent. Split `device_hint` (adapter) from `mount_path` (in-VM).                                     |
| `snapshot`    | OS-disk only: `snapshots.createOrUpdate` with `incremental: true`. Whole-VM with config: generalize → `galleries/images/versions.createOrUpdate`.                                                                                                                                                                                                                                                                                                                                           | Split protocol into `snapshot_disk` and `snapshot_vm`; VM-as-image is **destructive** (generalize) — see AZ-5.                                     |
| `restore`     | Snapshot → new VM: `disks.createOrUpdate --sourceResource` → `virtualMachines.createOrUpdate`. Snapshot → in-place: `virtualMachines.deallocate` → `update --osDisk <new>` → `start`. ACG image: normal `provision`.                                                                                                                                                                                                                                                                        | Two-shape response (`vm_id` vs `disk_handle`) issue from CV1/CV2. Azure's in-place disk-swap is unique — see AZ-2.                                 |
| `destroy`     | Default: `resourceGroups.delete --no-wait` (cascade). Alternative (shared RG): per-resource delete. `billing_seconds` from VM `timeCreated`.                                                                                                                                                                                                                                                                                                                                                | `force=false` refuses if tag `ah:protected=true`. RG-delete vs per-resource is a protocol choice — see AZ-3.                                       |
| `list`        | `virtualMachines.listAll` (sub-wide) with server-side tag filter `tagName eq 'ah:managed' and tagValue eq 'true'`.                                                                                                                                                                                                                                                                                                                                                                          | Prefer server-side filtering; `list` (RG-scoped) is client-filter only.                                                                            |
| `get_console` | `virtualMachines.retrieveBootDiagnosticsData` returns SAS URLs for serial-console blob (text) and screenshot blob (PNG). Requires `bootDiagnostics.enabled=true`.                                                                                                                                                                                                                                                                                                                           | URLs are time-limited — see AZ-4. Suggested protocol shape: `{console_text_url?, console_image_url?, console_text?, console_image?, expires_at?}`. |

### Protocol gaps flagged

All five CV1 issues (no callback channel, underspecified `disk_ref`,
no `build_image` op, unmodeled quota errors, narrow
`console_url_or_text`) apply identically. The five GCP-flagged items
all have Azure answers:

- **(GCP-1) Cloud-enforced TTL.** Azure has **no native
  delete-after-N-hours**. Auto-shutdown deallocates at a clock-time
  only; native `cloud_delete` requires a Logic App / Automation
  runbook.
- **(GCP-2) Async-by-default.** Azure matches: every mutation is
  `202 Accepted` with `Azure-AsyncOperation`/`Location`. CV2's
  `{operation_handle, wait_operation}` shape maps cleanly.
- **(GCP-3) OIDC-style in-VM identity.** IMDS
  `/metadata/identity/oauth2/token` returns an Entra-signed bearer;
  `/metadata/attested/document` returns a signed attestation JWT.
  Same handshake shape as GCE.
- **(GCP-4) Locality bundle.** Azure adds more layers:
  `{subscription, resource_group, region, zone?, vnet_uri, subnet_uri}`.
- **(GCP-5) Image-family vs concrete.** ACG `latest` is the family
  analog; `image_ref` should carry `{kind, gallery, definition, version?}`
  and the resolved concrete id should come back in `provision`.

### Azure-specific protocol additions

- **(AZ-1) TTL enforcement is a per-cloud capability, not a binary.**
  GCE delivers `cloud_delete`; Azure delivers only `cloud_deallocate`
  natively; AWS delivers none. The `ttl` shape should let callers
  request an enforcement level and adapters report the achieved level
  (`{seconds, requested_enforcement, achieved_enforcement, reason}`).
- **(AZ-2) Restore-into-existing-VM is a first-class Azure flow.**
  Disk swap (`deallocate` → `update --os-disk <new>` → `start`)
  preserves VM identity (NIC, IP, MI, SSH host keys). Neither AWS
  nor GCE has an equally clean in-place pattern. `restore` should
  accept an optional `target_vm_id`; AWS/GCE adapters return
  `not_supported_for_existing_vm` until a workaround lands.
- **(AZ-3) Resource-group as a lifecycle unit.** Azure RG cascade-deletes
  all child resources. Expose `session_group_id` on `provision`;
  adapters that support it (Azure RG, GCP project, AWS CFN stack)
  tear down by group id. Solves orphan-NIC / orphan-public-IP bugs
  that CV1's `DeleteOnTermination=true` walk only partially addresses.
- **(AZ-4) Console artifacts are URL-typed with finite TTL.**
  `retrieveBootDiagnosticsData` returns SAS URLs (text + PNG) that
  expire. Protocol console responses should carry per-artifact
  `expires_at`.
- **(AZ-5) "Generalize" is destructive for snapshot-as-image.**
  AWS/GCE image-from-running-VM is non-destructive; Azure VM-as-image
  requires `generalize`, destroying the source VM. `snapshot_vm`
  should distinguish `{nondestructive, destructive}`; the Azure
  destructive path is the only route to a reusable ACG image version.

## Sources

Lifecycle & API:
[`virtualMachines.createOrUpdate`](https://learn.microsoft.com/en-us/rest/api/compute/virtual-machines/create-or-update),
[`az vm create`](https://learn.microsoft.com/en-us/cli/azure/vm#az-vm-create),
[Azure SDK for Rust](https://learn.microsoft.com/en-us/azure/developer/rust/sdk/overview),
[`azure_mgmt_compute`](https://docs.rs/azure_mgmt_compute/latest/azure_mgmt_compute/),
[Async operations](https://learn.microsoft.com/en-us/azure/azure-resource-manager/management/async-operations),
[Auto-shutdown](https://learn.microsoft.com/en-us/azure/virtual-machines/auto-shutdown-vm),
[Spot VMs](https://learn.microsoft.com/en-us/azure/virtual-machines/spot-vms).
Images & snapshots:
[Packer `azure-arm`](https://developer.hashicorp.com/packer/integrations/hashicorp/azure),
[Azure Compute Gallery](https://learn.microsoft.com/en-us/azure/virtual-machines/azure-compute-gallery),
[ACG What's New](https://learn.microsoft.com/en-us/azure/virtual-machines/compute-gallery-whats-new),
[Disk snapshots](https://learn.microsoft.com/en-us/azure/virtual-machines/snapshot-copy-managed-disk),
[Azure Backup](https://learn.microsoft.com/en-us/azure/backup/backup-azure-vms-introduction).
Identity & auth:
[IMDS](https://learn.microsoft.com/en-us/azure/virtual-machines/instance-metadata-service),
[Managed identities](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/overview),
[Workload Identity Federation](https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation),
[RBAC custom roles](https://learn.microsoft.com/en-us/azure/role-based-access-control/custom-roles).
Cost:
[Retail Prices API](https://learn.microsoft.com/en-us/rest/api/cost-management/retail-prices/azure-retail-prices),
[Cost Management API](https://learn.microsoft.com/en-us/rest/api/cost-management/),
[Tag inheritance](https://learn.microsoft.com/en-us/azure/cost-management-billing/costs/enable-tag-inheritance),
[Azure free account](https://azure.microsoft.com/en-us/pricing/free-services).
Tooling:
[Azurite](https://learn.microsoft.com/en-us/azure/storage/common/storage-use-azurite),
[azure-sdk-for-rust](https://github.com/Azure/azure-sdk-for-rust),
[wiremock](https://docs.rs/wiremock),
[VCR.py](https://vcrpy.readthedocs.io).
