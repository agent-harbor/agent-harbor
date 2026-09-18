<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — Oracle Cloud (OCI Compute) research
status: Draft, Research
milestone: CV4
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **Oracle Cloud Infrastructure (OCI) Compute only**;
sibling clouds are covered in CV1 (AWS), CV2 (GCP), CV3 (Azure), and
CV5–CV10. Feeds the protocol-design milestone (CV13) and the eventual
OCI implementation (CV48+). Mirrors [Cloud-VM-AWS.md](Cloud-VM-AWS.md),
[Cloud-VM-GCP.md](Cloud-VM-GCP.md), and
[Cloud-VM-Azure.md](Cloud-VM-Azure.md) for direct comparison.

Versions referenced (mid-2026): `oci` CLI 3.55.x, `oci` Python SDK
2.140.x, community [`oci-sdk-rust`](https://github.com/oracle/oci-sdk-rust)
0.5.x (no first-party Oracle Rust SDK), Packer `oracle-oci` 1.0.x,
OCI Compute API `20160918`.

## 1. OCI Compute instance lifecycle

### 1.1 `LaunchInstance` — the provisioning call

The OCI Compute equivalent of EC2's `RunInstances` is
[`LaunchInstance`](https://docs.oracle.com/en-us/iaas/api/#/en/iaas/20160918/Instance/LaunchInstance)
under the Core Services API. Unlike EC2 (regional) and Azure
(regional + zonal), OCI introduces a **third locality dimension**:
every instance lives in a region's **availability domain** (AD) _and_
in a mandatory **compartment** (the OCI-unique IAM scoping unit). The
call surface the AH adapter needs:

| Field                                            | Required | Notes for AH                                                                                                                                                                                                             |
| ------------------------------------------------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `compartmentId`                                  | yes      | OCID of the target compartment (`ocid1.compartment.oc1..aaaa…`). No analog in AWS/GCP/Azure — see §9 gotchas.                                                                                                            |
| `availabilityDomain`                             | yes      | Per-region name, e.g. `Uocm:PHX-AD-1`. Not all shapes available in all ADs.                                                                                                                                              |
| `shape`                                          | yes      | Maps AH `size_class` to a shape, e.g. `small → VM.Standard.E4.Flex` (1 OCPU/8 GB), `medium → VM.Standard.E4.Flex` (2 OCPU/16 GB), `gpu → VM.GPU.A10.1`. Flexible shapes accept `shapeConfig.ocpus` + `memoryInGBs`.      |
| `sourceDetails`                                  | yes      | `{sourceType: "image", imageId: "ocid1.image…"}` for a custom/Oracle image, or `{sourceType: "bootVolume", bootVolumeId: …}` to attach an existing boot volume.                                                          |
| `subnetId` (legacy) / `createVnicDetails`        | yes      | OCID of the subnet. `createVnicDetails.assignPublicIp = false` is the AH default — reverse-SSH from the VM.                                                                                                              |
| `metadata`                                       | no       | Flat string map. Reserved keys `ssh_authorized_keys` (newline-separated pubkeys; replaces EC2 `KeyName`) and `user_data` (base64 cloud-init, 16 KB cap). AH writes both plus `ah_session_id`, `ah_managed`, `ah_ttl_at`. |
| `freeformTags`                                   | no       | K/V map for cost attribution; OCI analog of EC2 tags.                                                                                                                                                                    |
| `definedTags`                                    | no       | Namespaced governance tags `{ns: {k: v}}` enforced by compartment policy.                                                                                                                                                |
| `instanceOptions.areLegacyImdsEndpointsDisabled` | no       | Set `true` to force IMDSv2 (§3). AH default: `true`.                                                                                                                                                                     |
| `preemptibleInstanceConfig`                      | no       | `{preemptionAction: {type: "TERMINATE", preserveBootVolume: false}}` (§9).                                                                                                                                               |

References:
[`LaunchInstance` REST](https://docs.oracle.com/en-us/iaas/api/#/en/iaas/20160918/Instance/LaunchInstance),
[`oci compute instance launch`](https://docs.oracle.com/en-us/iaas/tools/oci-cli/latest/oci_cli_docs/cmdref/compute/instance/launch.html),
[`oci` Python SDK ComputeClient](https://docs.oracle.com/en-us/iaas/tools/python/latest/api/core/client/oci.core.ComputeClient.html).

```bash
oci compute instance launch \
  --compartment-id $AH_COMPARTMENT_OCID \
  --availability-domain "Uocm:PHX-AD-1" \
  --shape VM.Standard.E4.Flex \
  --shape-config '{"ocpus":1,"memoryInGBs":8}' \
  --image-id ocid1.image.oc1.phx.aaaa... \
  --subnet-id ocid1.subnet.oc1.phx.aaaa... \
  --assign-public-ip false \
  --metadata '{"ssh_authorized_keys":"ssh-ed25519 AAAA... ah","user_data":"'"$(base64 -w0 cloud-init.yml)"'","ah_session_id":"s-42","ah_managed":"true","ah_ttl_at":"2026-06-10T01:00Z"}' \
  --freeform-tags '{"ah_session_id":"s-42","ah_managed":"true","ah_ttl_at":"2026-06-10T01:00Z"}' \
  --instance-options '{"areLegacyImdsEndpointsDisabled":true}' \
  --preemptible-instance-config '{"preemptionAction":{"type":"TERMINATE","preserveBootVolume":false}}'
```

### 1.2 State machine and work requests

Instance lifecycle (`GetInstance.lifecycleState`):

```
PROVISIONING → RUNNING → STOPPING → STOPPED → STARTING → RUNNING
            ↘ TERMINATING → TERMINATED
            ↘ CREATING_IMAGE (ad-hoc image capture)
```

Most mutating calls are **async via
[work requests](https://docs.oracle.com/en-us/iaas/Content/General/Concepts/workrequestoverview.htm)**:
`LaunchInstance` returns an `opc-work-request-id` header; poll
`GetWorkRequest` for `ACCEPTED → IN_PROGRESS → SUCCEEDED|FAILED|CANCELED`
plus a `percentComplete` float. Structurally identical to GCE Operations
and Azure `Azure-AsyncOperation` — see OCI-2 below. SDK waiters:
`oci.wait_until(...)`; CLI: `--wait-for-state RUNNING`.

No first-class `instance-status-ok` analog. The in-VM agent signals
the daemon over reverse-SSH for the boot-complete check.

### 1.3 Stop vs reset vs terminate

| Op                    | Action                         | Lifecycle    | Billing                                      | Boot vol                                                   |
| --------------------- | ------------------------------ | ------------ | -------------------------------------------- | ---------------------------------------------------------- |
| **Stop (soft)**       | `--action SOFTSTOP`            | `STOPPED`    | no vCPU/RAM; boot+block volumes still billed | yes                                                        |
| **Reset (soft/hard)** | `--action SOFTRESET` / `RESET` | unchanged    | unchanged                                    | yes                                                        |
| **Start**             | `--action START`               | `RUNNING`    | resumes                                      | yes                                                        |
| **Terminate**         | `instance terminate`           | `TERMINATED` | none thereafter                              | `--preserve-boot-volume` (CLI default **true**, SDK false) |

OCI behaviour is **closer to GCE than Azure**: a stopped instance
genuinely releases the compute reservation (no Azure-style "stopped
but still billed" trap). Only boot/block volumes accrue storage
(~$0.0255/GB/mo).

Critical AH default: terminate with `--preserve-boot-volume false`.
The CLI defaults to `true`, the canonical newcomer foot-cannon —
orphan boot volumes accumulate silently (§9).

### 1.4 TTL / auto-termination

No first-class `maxRunDuration` analog. Three options:

1. **Preemptible Capacity** — ~50% discount, max 24 h lifetime, but
   OCI chooses preemption time. Not caller-controlled.
2. **In-VM `shutdown -h +N`** plus a self-terminate hook calling
   `oci compute instance terminate` via instance-principal creds (§4).
   AH default. Requires a dynamic group + policy for self-termination.
3. **[OCI Resource Scheduler](https://docs.oracle.com/en-us/iaas/Content/resource-scheduler/home.htm)**
   (GA late 2025) — cron-driven start/stop/terminate. Heavyweight but
   the only _cloud-enforced_ path.

Recommendation: **(2) default, (3) backstop**. Like Azure (AZ-1), OCI
lacks a native "delete-after-N-hours" knob — captured as OCI-1.

## 2. Custom image build and distribution

### 2.1 `oci compute image create` from a running instance

```bash
oci compute image create \
  --compartment-id $AH_COMPARTMENT_OCID \
  --instance-id ocid1.instance.oc1.phx.aaaa... \
  --display-name "ah-base-x86_64-20260609"
```

Instance stops briefly during capture (~2–5 min); image OCID is
region-local. Equivalent surface to EC2 `CreateImage` and Azure
`virtualMachines.capture`, but **non-destructive** — no
`sysprep`/`generalize` step (Oracle Cloud Agent handles it
transparently). Avoids Azure's AZ-5 destructive-snapshot trap.

### 2.2 Packer + bring-your-own-image

[Packer's `oracle-oci` builder](https://developer.hashicorp.com/packer/integrations/hashicorp/oracle)
launches a temp instance, runs provisioners, calls `CreateImage`,
terminates. The right choice for AH's published base images. Direct
publish into a target compartment with `freeformTags` for lineage
tracking.

Three import paths exist: `oci compute image import` from Object
Storage (`.qcow2`/`.vmdk`/`.vhd`/`.oci`), custom image from boot
volume backup (§6), OCI Marketplace (overkill for AH).

### 2.3 Sharing and cross-region copy

Within tenancy: anyone with `read image` IAM permission. Cross-tenancy
goes via Object Storage export/import (no direct share). Cross-region
copy via `oci compute image export` → `import` from a regional bucket
URL. Unlike GCE (global images), OCI images are **regional** like AWS
AMIs; publishing pipeline must replicate per region.

## 3. In-VM metadata service (IMDSv2 with `Authorization: Bearer Oracle`)

OCI's [IMDSv2](https://docs.oracle.com/en-us/iaas/Content/Compute/Tasks/gettingmetadata.htm)
sits at `http://169.254.169.254/opc/v2/` and requires the static
header **`Authorization: Bearer Oracle`** on every request — the
cross-cloud analog of AWS IMDSv2's PUT-token, GCE's `Metadata-Flavor:
Google`, Azure's `Metadata: true`. Uniquely, **the token is a fixed
literal**, not a per-session secret; SSRF mitigation only, not a
crypto boundary.

IMDSv1 (no header) is still served by default; set
`instanceOptions.areLegacyImdsEndpointsDisabled = true` at
`LaunchInstance` time to force v2 (AH default).

```bash
curl -sH "Authorization: Bearer Oracle" http://169.254.169.254/opc/v2/instance/
curl -sH "Authorization: Bearer Oracle" http://169.254.169.254/opc/v2/identity/cert.pem
```

Endpoints the in-VM agent cares about:

- `instance/` — `id`, `region`, `availabilityDomain`, `compartmentId`,
  `shape`, `image`, `metadata.*` (all keys set at `LaunchInstance`).
- `instance/metadata/<key>` — single metadata key (e.g. `ah_session_id`).
- `identity/cert.pem` + `identity/key.pem` + `identity/intermediate.pem`
  — **X.509 chain backing instance principals**. SDKs sign API calls
  with this without any pre-shared secret. Rotates ~every 24 h.
- `identity/dynamic-groups` — dynamic-group OCIDs for IAM eval (§4).

**No first-party OIDC/JWT endpoint** analog of GCE's
`service-accounts/default/identity?audience=…`. OCI identity is
cert-based, not OIDC-based. The in-VM-agent → AH-daemon handshake
must either present the X.509 chain (daemon validates against the
OCI intermediate CA) or fall back to a per-session shared secret.
See OCI-4.

## 4. Authentication models for the adapter binary

Four shapes:

1. **User API key (`~/.oci/config`)** — PEM key-pair + tenancy/user
   OCIDs + fingerprint, written by `oci setup config`. SDK signs each
   request (HTTP Signatures). Long-lived shared secret; OCI analog of
   AWS access keys / GCP SA key files. _Discouraged but ubiquitous._
2. **Session token (`oci session authenticate`)** — browser-based
   login → short-lived (60 min, refreshable to 24 h) token in
   `~/.oci/sessions/<profile>/`. OCI analog of AWS SSO / `gcloud auth
login`. _Recommended for workstations._
3. **Instance Principal** — for callers inside an OCI VM: SDK fetches
   the X.509 chain from IMDS, gets a federated token from Identity.
   No key material on disk. Matches AWS instance role / GCP attached
   SA / Azure managed identity.
4. **Resource Principal** — same idea for OCI Functions, OKE pods,
   Data Science notebooks. Selected via
   `OCI_RESOURCE_PRINCIPAL_VERSION=2.2`.

OCI Identity Federation with external IdPs (SAML 2.0 → Okta/Entra)
federates human logins but still hands the SDK a session token —
operationally (2). **There is no OCI Workload-Identity-Federation
analog of GCP/Azure WIF as of 2026-06** — the cleanest CI path is
still a per-CI-user API key rotated quarterly.

### Recommended profile for AH

Workstation: **session token**. CI: **user API key** in sandbox
tenancy. In-OCI daemons/bastions: **instance principal**. Adapter
auto-detects via `$OCI_CLI_AUTH` (`instance_principal` /
`resource_principal` / `security_token`), falling back to
`~/.oci/config`; emits a warning when long-lived API keys are detected
(mirroring CV1/CV2/CV3).

### Minimal IAM policy

OCI IAM is **policy-statement DSL** (free text), not JSON. Standard
pattern: **per-compartment scoping** (analog of Azure per-RG). Create
group `ah-adapter` (or dynamic group for instance principals) and
compartment `ah-sessions`; bind:

```text
Allow group ah-adapter to manage instance-family in compartment ah-sessions
Allow group ah-adapter to manage volume-family in compartment ah-sessions
Allow group ah-adapter to manage virtual-network-family in compartment ah-sessions
Allow group ah-adapter to inspect compartments in tenancy
Allow group ah-adapter to manage object-family in compartment ah-images where target.bucket.name='ah-image-staging'
```

Tag-where conditions exist (`where target.resource.tag.Ops.Project =
'AH'`) but are less granular than AWS request-tag conditions —
**compartments are the IAM boundary, not tags**.

## 5. Cost signal availability

Three sources, none real-time:

- **[Cost Analysis API](https://docs.oracle.com/en-us/iaas/Content/Billing/Concepts/costanalysisoverview.htm)**
  — compartment/tag/service breakdown, ~24 h lag, daily granularity.
- **[Budgets](https://docs.oracle.com/en-us/iaas/Content/Billing/Concepts/budgetsoverview.htm)**
  — tag- or compartment-scoped with email alerts.
- **[Price list API](https://docs.oracle.com/en-us/iaas/api/#/en/price-list/20210408/PriceList/ListProducts)**
  — catalog rates per SKU for provisioning-time estimates.

Pricing-model quirks the adapter must surface:

- **Per-OCPU vs per-vCPU.** Ampere ARM (`A1.Flex`) and recent AMD
  (`E4.Flex`, `E5.Flex`) bill per OCPU (= 1 physical core = 2 vCPU
  with SMT). Legacy fixed shapes bill per shape-hour. Don't conflate.
- **Memory billed separately on Flex shapes.** Doubling memory at
  fixed OCPU visibly raises cost. Split in estimate strings.

Same UX shape as CV1+CV2+CV3: price-list estimate at provision,
`billing_seconds × cached rate` at destroy, Cost Analysis reconcile
~24 h later.

### Always Free tier — the CV4 differentiator

OCI's [Always Free](https://www.oracle.com/cloud/free/) tier:

- 2 × `VM.Standard.E2.1.Micro` AMD VMs (1/8 OCPU, 1 GB), perpetual.
- 4 OCPUs + 24 GB RAM on `VM.Standard.A1.Flex` Ampere ARM — enough
  for several concurrent agent sessions.
- 200 GB block volume, 10 GB Object Storage, 10 TB egress/mo.

**Biggest contrast vs CV1/CV2/CV3**: AWS free t2.micro is
time-limited; GCP Always-Free is one e2-micro; Azure free B1S is 12
months only. OCI Always Free is durable enough that **real-account
testing is cheaper than building a mock** — see §7.

## 6. Snapshot and restore semantics

Two capture primitives plus a hybrid:

- **[Boot volume backup](https://docs.oracle.com/en-us/iaas/Content/Block/Tasks/backingupabootvolume.htm)**
  (`bootVolumeBackups.create`): incremental, content-addressed.
  `INCREMENTAL` (default) stores changed blocks only; `FULL` from
  scratch. Stored in Object Storage; no auto-expiry.
- **[Block volume backup](https://docs.oracle.com/en-us/iaas/Content/Block/Concepts/blockvolumebackups.htm)**
  (`volumeBackups.create`): same primitive for non-boot volumes.
- **Custom image from instance** (§2.1): launchable image rather than
  a raw block backup. Equivalent to AWS `CreateImage` / GCE
  `compute.images.create --source-disk`.

### Restore paths

- **Backup → new instance:** `bv boot-volume create --source-details
'{"type":"bootVolumeBackup","id":…}'` → `compute instance launch
--source-details '{"sourceType":"bootVolume",…}'`.
- **Backup → existing instance (replace boot volume):** **no clean
  in-place equivalent of Azure's disk-swap (AZ-2)**. Workaround
  requires `instances.update --boot-volume-id` after `STOPPED`. Most
  adapters fall back to "new instance, migrate state".
- **Block volume backup → new volume → attach:** identical to CV1.
- **Custom image:** normal `provision`.

Cross-region copy via `oci bv boot-volume-backup copy
--destination-region`. **Instance pools** (`computeManagement` API)
provide an instance-config + boot-backup template, heavier than
single-VM sessions need.

**Lifecycle**:
[volume backup policies](https://docs.oracle.com/en-us/iaas/Content/Block/Tasks/schedulingvolumebackups.htm)
attach cron + retention. AH attaches a tagged policy at first use
rather than reaping in `destroy`.

## 7. Mocking strategies (cross-reference CV11)

**No first-party OCI emulator exists.** No LocalStack analog, no
Azurite-equivalent for Compute. The community has not produced a
viable OCI Compute emulator either (Project Vera, from CV2/CV3,
explicitly lists OCI as a non-goal).

**And it doesn't matter.** OCI's Always Free tier (§5) is large enough
that a single test tenancy can host the entire AH CI matrix for OCI
without spending a cent. **Real-account testing is meaningfully
cheaper than building a mock fleet** — a strict reversal of CV1/CV2/CV3,
where free-tier capacity is the binding constraint.

Recommendation:

1. **Per-tenancy Always-Free smoke tests as the default CI path**,
   gated behind `--real-cloud` like CV1/CV2/CV3, run on every PR.
   Tag `ah_test=true`; rely on a daemon-side reaper.
2. **Custom httpmock-based fixtures** for unit tests where
   deterministic replay matters (signing-header behaviour, error
   injection, throttling). Capture once with `OCI_CLI_DEBUG=1`;
   replay in Rust with `httpmock`/`wiremock` or Python with
   `responses`/`VCR.py`.

CV4's mocking story is closest to CV3 (record-replay-only) in terms
of mock tooling but materially de-risked by the durable free tier.

## 8. Adapter binary candidate technologies

| Tech                                                                                       | Pros                                                                                                                  | Cons                                                                                                                                                       |
| ------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Rust + community [`oci-sdk-rust`](https://github.com/oracle/oci-sdk-rust)**              | Single static binary, fits AH's Rust-first stack and `ah-cloud-*` PATH model. Oracle-hosted GitHub org.               | Not first-party-supported (no SLA), surface coverage lags Python/Java ~6 months, 0.x breaking changes. **Highest implementation risk of the four clouds.** |
| **Python + official [`oci`](https://docs.oracle.com/en-us/iaas/tools/python/latest/) SDK** | Idiomatic, richest examples, Oracle-supported; bundled signer handles HTTP Signatures + instance/resource principals. | Requires Python on every workstation; ~80 MB install; packaging headache.                                                                                  |
| **Shell + `oci` CLI**                                                                      | Zero SDK dep; auditable; first-class everywhere.                                                                      | Cold start ~600–900 ms; JSON-string error parsing; shared `~/.oci/config`. ~250 MB install.                                                                |

**Recommendation: Python + official `oci` SDK** — the only one of the
four covered clouds where the recommendation **diverges from
CV1/CV2/CV3's Rust-first answer**. The community Rust crate is too
immature for a 2026 production adapter; surface coverage gaps would
force CLI shell-outs. The Oracle-supported signer / instance-principal
/ resource-principal helpers are non-trivial to reimplement.
PyInstaller / `shiv` packaging into a single redistributable matches
the `ah-cloud-oracle` PATH-discovery model at the cost of ~25 MB
bloat over a pure Rust adapter. Re-evaluate when `oci-sdk-rust`
reaches 1.0 GA (likely 2027).

## 9. Common gotchas

- **Compartments are mandatory and hierarchical.** Every resource
  belongs to exactly one compartment; compartments form a tree under
  the tenancy. IAM, billing, and quotas are compartment-scoped. **No
  analog in AWS/GCP/Azure** — GCP projects are flat under an org,
  Azure RGs aren't hierarchical. The request schema must carry a
  `compartmentId`; defaulting from `~/.oci/config` is brittle in CI.
- **Availability domains are per-region and sparse.** Phoenix /
  Ashburn / Frankfurt have 3; many regions have 1. Shape availability
  differs per AD (`VM.GPU.*` often only one AD per region). Adapter
  should support fall-back across ADs.
- **Shape compatibility per image.** Custom images carry
  `compatibleShapes`; launching x86 on `A1.Flex` silently fails the
  work request. Validate at provision time.
- **Spot/preemptible capacity is regional and limited.** Fewer regions
  than on-demand; `OutOfCapacity` is common in peak hours. Adapter
  must distinguish capacity vs quota vs network errors (same protocol
  gap as CV1's `VcpuLimitExceeded` vs `InsufficientInstanceCapacity`).
- **Per-OCPU vs per-vCPU pricing.** See §5. Surfacing "vCPU count" is
  misleading on ARM.
- **`--preserve-boot-volume true` is the CLI default for terminate.**
  Orphan boot volumes accumulate silently — adapter must always pass
  `false` unless snapshotting.
- **Public IP exhaustion.** Ephemeral public IPs are per-tenancy
  quota-capped (~50 default); runaway tests drain in minutes. AH's
  reverse-SSH model (`--assign-public-ip false`) sidesteps it.
- **VCN / subnet must pre-exist.** Unlike Azure (auto-VNet) or AWS
  (default VPC), OCI does **not** auto-create a VCN for tenancies
  created after 2024. Adapter must accept a `subnetId` or fail with
  a clear message.
- **Free-Tier ARM has a global capacity squeeze.** Always-Free
  `A1.Flex` is famously oversubscribed; some regions are steady-state
  `OutOfCapacity`. Hardened CI targets two regions.
- **Tag namespaces vs free-form.** Free-form is `Map<String,String>`;
  defined tags are namespaced (`{"Operations": {"Project": "AH"}}`)
  and tied to policy. Tenancies with
  [tag default policies](https://docs.oracle.com/en-us/iaas/Content/Tagging/Tasks/managingtagdefaults.htm)
  may require certain defined tags everywhere — surface as a config.
- **Instance-principal eventual consistency.** New dynamic groups +
  policies take 30–60 s to propagate; retry with backoff on 401.

## 10. Map to the AH adapter protocol

| AH op         | OCI API call(s)                                                                                                                                                                                                                                                                                                                                                                                                                                  | Notes                                                                                                                                                                                                                                                                                                    |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`     | none                                                                                                                                                                                                                                                                                                                                                                                                                                             | Compiled-in `{adapter_name: "ah-cloud-oracle", adapter_version: "0.1.0", protocol_version: 1}`.                                                                                                                                                                                                          |
| `provision`   | Validate compartment + AD + shape compatibility → optionally create per-session VCN/subnet (or use caller-provided) → `LaunchInstance` with `freeformTags` + `metadata` set atomically → poll `GetWorkRequest` until `SUCCEEDED` → `GetInstance` until `lifecycleState=RUNNING` → `ListVnicAttachments` + `GetVnic` to read private/public IP → optionally attach an in-VM self-terminate hook (or Resource Scheduler entry) from `ttl_seconds`. | Tags + metadata at create avoid orphan-tag race. `expires_at` is **not cloud-enforced natively** (see OCI-1); adapter reports `achieved_enforcement: "in_vm"` or `"resource_scheduler"`.                                                                                                                 |
| `attach_disk` | `volumes.create` (if `disk_ref` is a spec, not OCID) → wait work request → `computeClient.attachVolume` (iSCSI or paravirtualized) → wait. In-VM agent runs `iscsiadm` for iSCSI volumes (paravirtualized just appears as `/dev/oracleoci/oraclevd*`).                                                                                                                                                                                           | Same CV1/CV2/CV3 gap: `mount_path` belongs to the in-VM agent. Split `device_hint` (adapter) from `mount_path` (in-VM). OCI adds an `attachment_type` field (`iscsi` vs `paravirtualized`) the protocol should surface.                                                                                  |
| `snapshot`    | Boot-volume only: `bootVolumeBackups.create --type INCREMENTAL`. Block volumes: `volumeBackups.create`. Whole-VM-as-image: `images.create --instance-id` (non-destructive, unlike Azure).                                                                                                                                                                                                                                                        | Same CV1+ recommendation: split `snapshot_volume` vs `snapshot_vm`. OCI's `snapshot_vm` is **non-destructive** (no `generalize` step), simpler than Azure AZ-5.                                                                                                                                          |
| `restore`     | From boot volume backup → new instance: `bootVolumes.create --source-details bootVolumeBackup` → `LaunchInstance --source-details bootVolume`. From custom image: normal `provision`. From block volume backup → existing instance: `volumes.create --source-details volumeBackup` → `attachVolume`.                                                                                                                                             | Two-shape response (`vm_id` vs `disk_handle`) from CV1/CV2/CV3 applies. OCI has **no first-class in-place disk-swap** equivalent to Azure AZ-2; adapter returns `not_supported_for_existing_vm` for that path.                                                                                           |
| `destroy`     | `instances.terminate --preserve-boot-volume false` (override CLI default) → poll work request → optional `vcn.delete` if adapter created a per-session VCN. `billing_seconds` from `timeCreated` to now.                                                                                                                                                                                                                                         | `force=false` refuses if freeform tag `ah_protected=true`. The per-session VCN cleanup is similar to Azure's RG cascade pattern (AZ-3) but is **per-VCN, not whole-compartment** — compartment cascade-delete exists (`compartments.delete`) but takes much longer and is risky for shared compartments. |
| `list`        | `instances.listInstances --compartment-id $COMP --lifecycleState RUNNING` plus client-side filter on `freeformTags["ah_managed"] == "true"`.                                                                                                                                                                                                                                                                                                     | OCI's `ListInstances` does not support server-side tag filtering — client-side filter required. Pagination via `opc-next-page` header.                                                                                                                                                                   |
| `get_console` | `instanceConsoleConnections.create` returns a console-connection OCID; the actual console is **SSH-tunneled** (`ssh -o ProxyCommand='ssh -W %h:%p <connection-ocid>@instance-console.<region>.oci.oraclecloud.com'`) rather than HTTP-fetchable text/image. There is no `GetConsoleOutput` analog.                                                                                                                                               | Major protocol gap: OCI consoles are **interactive SSH only**; there is no captured-text or screenshot endpoint. Adapter must either expose `{console_ssh_command: "ssh …"}` (new shape) or wrap the connection in an HTTP proxy. See OCI-3 below.                                                       |

### Protocol gaps flagged

All five CV1 issues (no callback channel, underspecified `disk_ref`,
no `build_image` op, unmodeled quota errors, narrow
`console_url_or_text`) apply identically. CV2 + CV3 items have OCI
answers:

- **(GCP-1) Cloud-enforced TTL.** OCI is **closer to Azure (AZ-1)
  than GCE**: no native `delete-after-N-hours`; Resource Scheduler is
  the heavyweight path, in-VM `shutdown` the cheap one. Report
  `achieved_enforcement ∈ {"in_vm", "resource_scheduler", "none"}`
  per the AZ-1 shape.
- **(GCP-2) Async-by-default.** Matches GCE/Azure: every mutation
  returns a work-request id. `{operation_handle, wait_operation}`
  maps directly.
- **(GCP-3) OIDC-style in-VM identity.** **OCI is the odd one out**:
  instance principals are X.509-cert-based, not OIDC/JWT-based. No
  `audience`-parameterised signed token endpoint. Captured as OCI-4.
- **(GCP-4) Locality bundle.** OCI adds a **fifth layer** beyond
  Azure's: `{tenancy_ocid, compartment_ocid, region,
availability_domain, vcn_ocid, subnet_ocid}`.
- **(GCP-5) Image-family vs concrete.** OCI has **no image-family
  abstraction** — every image is a concrete OCID, no `latest`
  convention. Rolling-pointer semantics must be emulated by the AH
  publishing pipeline (e.g. an Object-Storage JSON manifest mapping
  `ah-base-x86_64 → ocid1.image…`). `image_ref` resolution mode is
  always `"concrete"`.

### Oracle-specific protocol additions

- **(OCI-1) TTL enforcement is per-cloud, no native `delete-after-N`.**
  Same shape as AZ-1: OCI offers `resource_scheduler` (heavyweight)
  and `in_vm` (cheap, fragile), no `cloud_delete` primitive. Adapters
  report achieved enforcement level so the daemon knows whether to
  maintain its own reaper.
- **(OCI-2) Work requests carry `percentComplete`.** Every mutating
  Compute/Block/VCN call returns `opc-work-request-id` with a
  `percentComplete: f32`. The GCP/Azure `{operation_handle}` shape
  generalises cleanly, but the protocol should also expose
  `percent_complete` for progress streaming — richer than GCE
  Operation's enum-only `status` and Azure's opaque LRO.
- **(OCI-3) Console access is interactive SSH, not captured text.**
  `instanceConsoleConnections.create` returns an SSH-tunneled console;
  no `GetConsoleOutput`-style text dump or screenshot. `get_console`
  response needs an extra variant:
  `{console_ssh_command?, console_text?, console_image?, console_url?}`.
  OCI populates `console_ssh_command` only.
- **(OCI-4) In-VM identity is X.509-cert-based, not OIDC.** GCE/Azure
  (and AWS via STS) expose an OIDC-style signed JWT; OCI exposes a
  cert chain at `/opc/v2/identity/cert.pem`. The GCP-3 handshake
  shape should allow `auth: {kind: "x509_chain", chain: […]}`
  alongside `auth: {kind: "oidc", …}`; daemons accepting OCI VMs
  must trust the OCI intermediate CA.
- **(OCI-5) Compartment is a first-class IAM scope.** AWS has no
  analog; GCP projects are flat under an org; Azure RGs are flat
  under a subscription. The locality bundle (GCP-4) must include
  `compartment_ocid`, and `provision` should accept an optional
  `session_compartment_id` for per-session scoping (analog of Azure's
  per-session RG, AZ-3). When omitted, adapter falls back to default.

## Sources

Lifecycle & API:
[`LaunchInstance` REST](https://docs.oracle.com/en-us/iaas/api/#/en/iaas/20160918/Instance/LaunchInstance),
[`oci compute instance launch`](https://docs.oracle.com/en-us/iaas/tools/oci-cli/latest/oci_cli_docs/cmdref/compute/instance/launch.html),
[work requests](https://docs.oracle.com/en-us/iaas/Content/General/Concepts/workrequestoverview.htm),
[preemptible capacity](https://docs.oracle.com/en-us/iaas/Content/Compute/Concepts/preemptible.htm),
[Resource Scheduler](https://docs.oracle.com/en-us/iaas/Content/resource-scheduler/home.htm).
Images & snapshots:
[custom images](https://docs.oracle.com/en-us/iaas/Content/Compute/Tasks/managingcustomimages.htm),
[Packer Oracle plugin](https://developer.hashicorp.com/packer/integrations/hashicorp/oracle),
[boot volume backups](https://docs.oracle.com/en-us/iaas/Content/Block/Tasks/backingupabootvolume.htm),
[block volume backups](https://docs.oracle.com/en-us/iaas/Content/Block/Concepts/blockvolumebackups.htm),
[backup policies](https://docs.oracle.com/en-us/iaas/Content/Block/Tasks/schedulingvolumebackups.htm).
Identity & auth:
[IMDSv2](https://docs.oracle.com/en-us/iaas/Content/Compute/Tasks/gettingmetadata.htm),
[instance principals](https://docs.oracle.com/en-us/iaas/Content/Identity/Tasks/callingservicesfrominstances.htm),
[resource principals](https://docs.oracle.com/en-us/iaas/Content/Functions/Tasks/functionsaccessingociresources.htm),
[SDK auth methods](https://docs.oracle.com/en-us/iaas/Content/API/Concepts/sdk_authentication_methods.htm),
[Identity Federation](https://docs.oracle.com/en-us/iaas/Content/Identity/Concepts/federation.htm),
[IAM policy reference](https://docs.oracle.com/en-us/iaas/Content/Identity/Reference/policyreference.htm).
Cost:
[Cost Analysis](https://docs.oracle.com/en-us/iaas/Content/Billing/Concepts/costanalysisoverview.htm),
[Budgets](https://docs.oracle.com/en-us/iaas/Content/Billing/Concepts/budgetsoverview.htm),
[Always Free](https://www.oracle.com/cloud/free/).
Tooling:
[`oci` Python SDK](https://docs.oracle.com/en-us/iaas/tools/python/latest/),
[`oci-cli`](https://docs.oracle.com/en-us/iaas/tools/oci-cli/latest/),
[`oci-sdk-rust`](https://github.com/oracle/oci-sdk-rust),
[`wiremock`](https://docs.rs/wiremock),
[VCR.py](https://vcrpy.readthedocs.io).
