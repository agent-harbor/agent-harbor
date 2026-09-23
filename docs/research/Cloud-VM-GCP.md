<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — GCP (Compute Engine + Image Families) research
status: Draft, Research
milestone: CV2
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **Google Compute Engine (GCE) only**; sibling clouds are
covered in CV1 (AWS) and CV3–CV10. The output is intended to feed the
protocol-design milestone (CV13) and the eventual GCP implementation
milestone. Mirrors the structure of [Cloud-VM-AWS.md](Cloud-VM-AWS.md) so
the two are directly comparable.

Versions referenced (newest stable as of 2026-06): `gcloud` 503.x,
`google-cloud-compute` (Python) 1.27.x,
[`google-cloud-compute-v1`](https://crates.io/crates/google-cloud-compute-v1)
Rust crate 2.2.x (part of the official
[googleapis/google-cloud-rust](https://github.com/googleapis/google-cloud-rust)
SDK), Packer `googlecompute` plugin 1.2.x.

## 1. GCE instance lifecycle

### 1.1 `instances.insert` — the provisioning call

The Compute Engine equivalent of `RunInstances` is
[`compute.instances.insert`](https://cloud.google.com/compute/docs/reference/rest/v1/instances/insert).
Unlike EC2, GCE is **zonal**: every instance lives in exactly one zone
(e.g. `us-central1-a`), and the call is scoped accordingly. The request
body the AH adapter assembles has a small required subset:

| Field                    | Required | Notes for AH                                                                                                                                                                                                  |
| ------------------------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `name`                   | yes      | DNS-1123 label, unique within the (project, zone). AH uses `ah-<session_id>-<short_rand>`.                                                                                                                    |
| `machineType`            | yes      | A zonal URL: `zones/us-central1-a/machineTypes/e2-small`. AH `size_class` maps to a list, e.g. `small → e2-small`, `medium → n2-standard-2`, `gpu → g2-standard-4` (with attached `acceleratorConfig`).       |
| `disks[]`                | yes      | At least one with `boot=true`. `initializeParams.sourceImage` accepts a family URL (see §2.3) like `projects/agent-harbor-public/global/images/family/ah-base-x86_64`. `autoDelete=true` is the AH default.   |
| `networkInterfaces[]`    | yes      | At least one; `network=global/networks/default` plus an `accessConfigs` entry to get an ephemeral external IPv4. AH normally leaves `accessConfigs` empty (no public IP) and relies on the reverse-SSH model. |
| `metadata.items[]`       | no       | Where AH injects `ssh-keys`, `startup-script`, `shutdown-script`, and custom `ah-session-id` keys. Replaces EC2 `UserData` + tags-for-metadata.                                                               |
| `serviceAccounts[]`      | no       | The default Compute Engine SA gets attached unless overridden. Set `scopes` (legacy) **or** rely on IAM roles bound to the SA (modern).                                                                       |
| `labels`                 | no       | Key/value map applied at create time — the GCP analog of EC2 tags for cost attribution. Keys/values lower-case, limited charset.                                                                              |
| `tags.items[]`           | no       | **Network** tags only — these are firewall-rule targets, not free-form labels. Different concept from EC2 tags.                                                                                               |
| `scheduling`             | no       | `preemptible=true` or `provisioningModel=SPOT` for Spot VMs; `automaticRestart`, `onHostMaintenance` (`MIGRATE` vs `TERMINATE`), `instanceTerminationAction`.                                                 |
| `shieldedInstanceConfig` | no       | `enableSecureBoot`, `enableVtpm`, `enableIntegrityMonitoring`. AH should enable all three by default.                                                                                                         |

References: [`instances.insert` REST](https://cloud.google.com/compute/docs/reference/rest/v1/instances/insert),
[`gcloud compute instances create`](https://cloud.google.com/sdk/gcloud/reference/compute/instances/create),
[`google-cloud-compute-v1` crate](https://docs.rs/google-cloud-compute-v1).

```bash
gcloud compute instances create ah-s42-abc \
  --project=my-proj \
  --zone=us-central1-a \
  --machine-type=e2-small \
  --image-family=ah-base-x86_64 \
  --image-project=agent-harbor-public \
  --no-address \
  --metadata-from-file=startup-script=./startup.sh \
  --metadata=ah-session-id=s-42,ah-managed=true,enable-oslogin=FALSE \
  --labels=ah_session_id=s-42,ah_managed=true,ah_ttl_at=2026-06-10t01-00z \
  --service-account=ah-vm@my-proj.iam.gserviceaccount.com \
  --scopes=cloud-platform \
  --shielded-secure-boot --shielded-vtpm --shielded-integrity-monitoring \
  --provisioning-model=SPOT \
  --instance-termination-action=DELETE
```

### 1.2 State machine and waiters

GCE states:
[`PROVISIONING → STAGING → RUNNING → REPAIRING? → STOPPING → SUSPENDED|TERMINATED`](https://cloud.google.com/compute/docs/instances/instance-lifecycle).
Terminology mismatch with EC2:

- **`TERMINATED` in GCE** = "stopped, disk retained" (EC2's `stopped`).
- **Deleted** is a separate verb; there is no zombie tombstone after
  `instances.delete` — the resource is gone.
- **`REPAIRING`** is an SLA-excluded intermediate state when the host
  fails or maintenance forces a repair.

Unlike EC2, every mutating GCE call is asynchronous and returns an
[Operation](https://cloud.google.com/compute/docs/reference/rest/v1/zoneOperations)
object (`zoneOperations`, `regionOperations`, or `globalOperations`).
Callers either:

- **Use the SDK's built-in wait helper** —
  `Operation.result()` in Python, `.wait()` on the Rust
  `Operation` future, or `gcloud … --async=false` (the CLI default,
  which polls for you), or
- **Poll `zoneOperations.get`** and read `status` (`PENDING → RUNNING →
DONE`) plus `error.errors[]`.

Two-stage waiting is therefore: (a) wait for the `instances.insert`
Operation to be `DONE`, then (b) poll `instances.get` until
`status == RUNNING` and (optionally) `instances.getSerialPortOutput`
shows the startup script completed. There is no first-class equivalent
of EC2's `instance-status-ok` health check.

### 1.3 Stop vs suspend vs reset vs delete

| Op                                | gcloud                             | Billing effect                                                 | Disks retained?                      |
| --------------------------------- | ---------------------------------- | -------------------------------------------------------------- | ------------------------------------ |
| **STOP** (`instances.stop`)       | `gcloud compute instances stop`    | No vCPU/RAM charges; PD storage still billed                   | yes                                  |
| **SUSPEND** (`instances.suspend`) | `gcloud compute instances suspend` | A small fee for the suspended-memory snapshot, plus PD storage | yes                                  |
| **RESET** (`instances.reset`)     | `gcloud compute instances reset`   | Unchanged (hard reboot)                                        | yes                                  |
| **DELETE** (`instances.delete`)   | `gcloud compute instances delete`  | None thereafter                                                | only if `autoDelete=false` on a disk |

For AH the default at session end is **DELETE**. `STOP` is the
"pause overnight" affordance. `SUSPEND` is rarely the right answer for
AH (memory-snapshot cost + slow resume), and `RESET` is reserved for
rescue flows. The same orphan-billing risk as EC2 applies and CV14
persistence must track stopped + suspended instances.

### 1.4 TTL / auto-termination

GCE offers more first-class TTL paths than EC2 and the AH adapter
should pick from them in priority order:

1. **`scheduling.maxRunDuration` + `instanceTerminationAction=DELETE`.**
   Native field on the instance; Compute Engine itself enforces it
   even if the caller dies. _This is the AWS-orphan-fix done right._
   Available for all VMs (Spot and on-demand). The AH adapter should
   set this for **every** provisioned VM as a backstop.
2. **Spot VM (`provisioningModel=SPOT`) with 24-hour implicit cap.**
   Spot VMs are killed within 24 h regardless. Cheap, but
   non-deterministic — pair with (1) for a tighter bound.
3. **[Instance schedules](https://cloud.google.com/compute/docs/instances/schedule-instance-start-stop)**
   (`resourcePolicies/.../instanceSchedulePolicies`). Scheduled
   start/stop via cron expressions. Heavyweight for one-off VMs.
4. **In-VM `shutdown -h +N` from `startup-script`** combined with
   `instanceTerminationAction=DELETE`. Same idea as the EC2
   recommendation but redundant once (1) exists.

Recommendation: **(1) is the AH default**; rely on Compute Engine's
own enforcement rather than scheduling out-of-band Lambdas.

## 2. Custom image build and distribution

### 2.1 Packer's `googlecompute` builder

[Packer's `googlecompute` plugin](https://developer.hashicorp.com/packer/integrations/hashicorp/googlecompute)
launches a temp VM, runs provisioners, then snapshots its boot disk
into a new image — the sole supported builder for GCE (no analogue of
EC2's `amazon-ebssurrogate` / `amazon-import` zoo since GCE is uniform
around `instances.insert`). The plugin writes **image family**
membership when configured.

### 2.2 `gcloud compute images create`

No-Packer alternative:

```bash
gcloud compute images create ah-base-x86_64-20260609 \
  --source-disk=ah-builder-disk --source-disk-zone=us-central1-a \
  --family=ah-base-x86_64
```

Also accepts `--source-snapshot`, `--source-image` (cross-project
clone), `--source-uri=gs://…/disk.tar.gz` (raw import).

### 2.3 Image families

[Image families](https://cloud.google.com/compute/docs/images/image-families-best-practices)
are named rolling pointers. `--image-family=ah-base-x86_64
--image-project=agent-harbor-public` always resolves to the latest
non-deprecated image. Deprecation is a first-class state (`gcloud
compute images deprecate --state=DEPRECATED|OBSOLETE|DELETED`), so
rollback is an attribute flip, not a republish.

**For AH this is the right primitive for `image_ref`**: a stable
family name in a stable project, with the build pipeline publishing
dated images and deprecating old ones. GCE images are global, so no
region → AMI-id lookup table either.

### 2.4 Sharing and cross-project copy

- **Per-project IAM**: `roles/compute.imageUser` on the image project,
  bound to specific users/SAs/groups, or to `allAuthenticatedUsers` /
  `allUsers` for public images.
- **GCP Marketplace** (paid, partner onboarding) — overkill for AH's
  open base images.
- **Cross-project copy**: `gcloud compute images create … --source-image
projects/SRC/global/images/IMG`; caller needs `compute.imageUser` on
  the source.

Images are **global resources** — no per-region copy is needed. (Image
data replicates lazily on first cross-region launch.)

## 3. Metadata server (in-VM identity)

The GCE metadata server at
[`http://metadata.google.internal`](https://cloud.google.com/compute/docs/metadata/overview)
(alias `169.254.169.254`) **requires the `Metadata-Flavor: Google`
header on every request** — the SSRF-mitigation analog of AWS IMDSv2's
token, but stricter: missing or wrong header → 403. No PUT-token
dance.

```bash
curl -s -H "Metadata-Flavor: Google" \
  http://metadata.google.internal/computeMetadata/v1/instance/id
curl -s -H "Metadata-Flavor: Google" \
  "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/identity?audience=https://ah-daemon.local"
```

Endpoints the in-VM AH agent cares about:

- `instance/{id,hostname,zone}`, `project/project-id`.
- `instance/attributes/<key>` — keys the adapter set in
  `metadata.items[]` (including `ah-session-id`).
- `instance/service-accounts/default/token` — short-lived OAuth2
  access token for the attached SA.
- `instance/service-accounts/default/identity?audience=…` — signed
  **OIDC ID token** with the SA as subject. _More flexible than EC2's
  IMDS STS creds_: the audience field lets the in-VM agent identify
  itself to the AH daemon with a Google-signed JWT the daemon can
  verify offline via Google's JWKS — no per-session shared secret
  needed. **Flag for CV13.**
- `instance/preempted` (Spot only) — `TRUE` once preemption is
  scheduled; pairs with the ACPI G2 soft-off signal delivered ~30 s
  before termination.

## 4. Authentication models for the adapter binary

Four credential shapes, in increasing maturity:

1. **Application Default Credentials (ADC)** — `gcloud auth
application-default login` lands a user refresh token in
   `~/.config/gcloud/application_default_credentials.json`; every
   Google client library auto-discovers it. Best for workstations.
2. **Service-account key file (JSON)** — long-lived bearer credentials;
   the GCP analog of AWS access keys. _Discouraged_; many orgs disable
   creation via the `constraints/iam.disableServiceAccountKeyCreation`
   Org Policy.
3. **Service-account impersonation** — `gcloud auth
application-default login --impersonate-service-account SA@…`. SDK
   calls [`iamcredentials.generateAccessToken`](https://cloud.google.com/iam/docs/reference/credentials/rest/v1/projects.serviceAccounts/generateAccessToken)
   transparently; user needs `roles/iam.serviceAccountTokenCreator`.
   Best audit trail (human actor named in logs).
4. **Workload Identity Federation (WIF)** — for non-GCP-hosted callers
   (GitHub Actions, GitLab CI, AWS, Azure, in-house IdP). An identity
   pool exchanges the external OIDC/SAML token for a federated GCP
   token that impersonates an SA. **Replaces SA key files** for CI.

### Recommended profile for AH

Workstation default: **ADC**, with `--impersonate-service-account` as
an opt-in for org-managed identity. CI test runs: **WIF** from GitHub
Actions into a dedicated `ah-ci@…` SA — no key files anywhere. Reject
SA key files with a warning, mirroring CV1.

### Minimal IAM policy

The adapter needs to create/list/snapshot/destroy its own resources,
scoped (via label conditions and project scoping) to what it owns.
GCE doesn't have AWS-style fine-grained
`Condition: aws:ResourceTag/...` for every API, but IAM Conditions
can match on `resource.name`, and per-project (or per-folder) scoping
is the standard way to bound blast radius.

Recommended **custom role** (project-scoped):

```yaml
title: 'AH Adapter (GCE)'
includedPermissions:
  # instances
  - compute.instances.{create,delete,get,list,start,stop,suspend,resume}
  - compute.instances.{setLabels,setMetadata,setTags}
  - compute.instances.{attachDisk,detachDisk}
  - compute.instances.{getSerialPortOutput,getScreenshot}
  # disks, snapshots, images
  - compute.disks.{create,delete,get,list,use}
  - compute.snapshots.{create,delete,get,list,useReadOnly}
  - compute.machineImages.{create,delete,get,list}
  - compute.images.useReadOnly
  # networking + ops + SA pass-through
  - compute.subnetworks.{use,useExternalIp}
  - compute.{zoneOperations,globalOperations}.get
  - iam.serviceAccounts.actAs # PassRole-equivalent
```

(Expand the `{a,b}` shorthand into one permission per line when
authoring the actual role YAML — GCP IAM does not accept brace
expansion.)

Bind this custom role at the **project** level for the adapter's SA
(or for the human user if running under ADC). For per-resource
tighter bounding, add an
[IAM Condition](https://cloud.google.com/iam/docs/conditions-overview)
restricting `resource.name` to `projects/PROJ/zones/*/instances/ah-*`.

## 5. Cost signal availability

Three sources, none real-time:

- **[Cloud Billing Catalog](https://cloud.google.com/billing/v1/how-tos/catalog-api)**
  (`cloudbilling.googleapis.com`) — per-SKU public pricing. AWS
  Pricing-API analog; use for provisioning-time estimates.
- **[BigQuery billing export](https://cloud.google.com/billing/docs/how-to/export-data-bigquery)**
  — only path to actual billed amounts. Hourly granularity, ~24 h lag,
  one-time setup by the billing account owner. Per-instance
  attribution flows through **labels** (`labels[ah_session_id]`).
- **[Billing budgets API](https://cloud.google.com/billing/docs/how-to/budget-api-overview)**
  — Pub/Sub-driven tripwires; not per-session.

Practical AH UX (same shape as CV1): show Catalog-derived
`ttl_hours × rate` at provision; report `billing_seconds × cached
rate` at destroy; reconcile against BigQuery export ~24 h later via a
background `cost-reconcile` op.

GCE label keys/values must be lowercase `[a-z0-9_-]`, ≤63 chars — the
adapter normalizes `ah:session_id` → `ah_session_id` during the
generic-shape → GCP translation.

## 6. Snapshot and restore semantics

GCP exposes **three** capture primitives where AWS has two:

- **[PD snapshot](https://cloud.google.com/compute/docs/disks/snapshots)**
  (`compute.snapshots.create`): incremental, content-addressed copy of
  a PD. Defaults to **multi-regional** (geo-redundant); **regional**
  snapshots are cheaper but restorable only within-region.
- **Image** (`compute.images.create --source-disk|--source-snapshot`):
  immutable, launchable; single-disk only.
- **[Machine image](https://cloud.google.com/compute/docs/machine-images)**
  (`compute.machineImages.create`): captures **all** attached disks
  **plus** instance configuration (machine type, NICs, metadata,
  labels, SA bindings). The "AMI of a multi-volume instance" analog,
  but with config baked in.

### Choice for AH

- Single boot disk (most agent sessions): **PD snapshot** is the cheap
  right answer.
- "Snapshot this whole VM so I can re-launch it identically next
  week": **machine image** preserves metadata, labels, and disk
  topology that PD snapshots drop.

### Restore paths

- **PD snapshot → new disk → new VM:** `disks.insert
--source-snapshot` then `instances.insert`.
- **PD snapshot → existing VM:** `disks.insert --source-snapshot` →
  `instances.attachDisk` → in-VM mount.
- **Machine image:** `instances.insert --source-machine-image=…`
  reconstructs everything in one call.

### Lifecycle policies

[Resource policies](https://cloud.google.com/compute/docs/disks/scheduled-snapshots)
attach a cron + retention spec to a disk; Compute Engine
creates/expires snapshots automatically. The adapter should attach a
tagged retention policy at first use rather than reaping in `destroy`.

## 7. Mocking strategies (cross-reference CV11)

### gcloud emulator suite — **NO Compute Engine emulator exists**

The official [`gcloud emulators`](https://cloud.google.com/sdk/gcloud/reference/emulators)
catalog covers **Pub/Sub, Bigtable, Datastore, Firestore, and Spanner —
and only those**. There is **no first-party Compute Engine emulator**;
the closest official aid is a community
[GCE metadata-server emulator](https://github.com/salrashid123/gce_metadata_server)
for in-VM agent testing. This is the **biggest contrast with CV1**:
where LocalStack Community gives AWS adapters a near-complete EC2
fake out of the box, GCP adapter authors have to assemble their own
test substrate.

### Alternatives

- **[Vera](https://github.com/project-vera/vera)** (community) — high-fidelity
  multi-cloud emulator that claims coverage of 91 GCE resource types
  including instances, disks, snapshots, firewalls, and image
  families. Promising for adapter integration tests but not yet a
  Google-supported product; pin a known-good version and treat it as
  best-effort.
- **Pulumi / Terraform `--target` with mock providers** — sufficient
  for non-runtime tests (shape of the request, not execution).
- **[`google-cloud-go` `httpreplay`](https://pkg.go.dev/cloud.google.com/go/httpreplay)** —
  record-replay of the JSON-over-HTTPS wire traffic. The Rust adapter
  can do the same with [`wiremock`](https://docs.rs/wiremock) or
  [`httpmock`](https://docs.rs/httpmock) against the
  Compute REST endpoint URLs. The CV1 plan around httpmock-based
  unit-test fixtures applies identically.
- **Real-cloud smoke tests** gated behind `--real-cloud`, scoped to a
  dedicated low-cost project + region (`us-central1`,
  `e2-micro`), labeled `ah_test=true`, with a budget alert + Cloud
  Scheduler reaper for any VM alive after 1 h.

### Free-tier reality check

GCP's [Always Free](https://cloud.google.com/free) tier includes
**one** `e2-micro` per month in `us-west1`, `us-central1`, or
`us-east1`, plus 30 GB of standard PD. That's enough for one
long-running smoke VM but not enough for parallel CI fan-out. The
**90-day, $300 free trial** is the practical CI budget for new
contributors; after that, real-cloud smoke tests cost real money. No
free tier of Compute Engine resembles the "spin up 20 LocalStack
containers in parallel" affordance.

## 8. Adapter binary candidate technologies

| Tech                                                                                     | Pros                                                                                                                             | Cons                                                                                                                                                                                                |
| ---------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Rust + [`google-cloud-compute-v1`](https://crates.io/crates/google-cloud-compute-v1)** | Single static binary, fits AH's Rust-first stack and the `ah-cloud-*` PATH-discovery model. Async-native via `google-cloud-gax`. | Smaller community than `aws-sdk-ec2`; the Google Rust SDK only reached GA in 2025 and surface coverage is occasionally one minor behind Python/Go.                                                  |
| **Python + `google-cloud-compute`**                                                      | Most idiomatic SDK; richest examples; pairs with Vera and httpreplay easily.                                                     | Requires Python on the user's workstation; per-platform packaging (PyInstaller / shiv / Nix) is the same headache as in CV1.                                                                        |
| **Shell + `gcloud compute`**                                                             | Zero SDK dependency beyond `gcloud`; trivially auditable.                                                                        | Per-call latency dominates (~700 ms cold for `gcloud`; the Python entry-point is slower to start than `aws` v2); error handling is JSON-parsing strings; the `gcloud` install footprint is ~400 MB. |

**Recommendation: Rust + `google-cloud-compute-v1`.** Same rationale
as CV1 — AH already ships Rust binaries, the `ah-cloud-gcp` single-binary
distribution model wins, and the Google Rust SDK is now first-party
supported. Watch out for the SDK churn surface (the crate is still on
2.x and breaking minors are possible); pin and update deliberately.

## 9. Common gotchas

- **Project + zone are mandatory context.** Almost every Compute call
  needs `project`, and most are zonal (`zone=us-central1-a`) or
  regional (`region=us-central1`). The adapter request schema must
  carry both; defaulting from `gcloud config` is convenient locally
  but brittle in CI.
- **Quotas are per-region per-project.** `CPUS` (on-demand),
  `PREEMPTIBLE_CPUS`, `IN_USE_ADDRESSES`, `DISKS_TOTAL_GB` are the
  ones that bite. New projects start at ~24 vCPUs/region; quota
  bumps go through a separate request flow. Surface
  `quota` errors as their own retryable class.
- **Default VPC may be missing.** Org Policy
  `constraints/compute.skipDefaultNetworkCreation` is increasingly
  default-on at enterprise orgs; the adapter must not assume a
  `default` network exists. Either fail with a clear "no network"
  error or accept a `network`/`subnetwork` URL in the request.
- **Firewalls are project-global and tag-targeted.** Unlike EC2
  security groups (instance-attached), GCE firewall rules apply to
  `tags` (the _network_ tags from §1.1). The adapter should create a
  tag like `ah-vm` and rely on the operator to ensure an `allow-ssh
→ ah-vm` firewall exists, rather than creating per-session
  firewalls (which the SA may not have rights to do).
- **OS Login vs metadata SSH keys.** Project metadata `enable-oslogin=TRUE`
  makes Compute Engine ignore user-provided `ssh-keys` and instead
  evaluate `roles/compute.osLogin` per session — incompatible with
  the AH "inject our pubkey via metadata" model. The adapter should
  set `enable-oslogin=FALSE` on the instance (overrides project
  metadata) when shipping its own ssh-key. Reference:
  [About OS Login](https://cloud.google.com/compute/docs/oslogin).
- **Spot VMs have ~30 s preemption notice + ACPI G2.** Shorter than
  AWS Spot's 2 minutes. Detection is via
  `metadata/computeMetadata/v1/instance/preempted` returning `TRUE`,
  or by trapping `SIGTERM` from the ACPI signal. A 120 s
  preemption notice is currently in Preview behind
  `--preemption-notice-duration=120s`; not yet GA. The in-VM agent
  must flush AHR events faster than its EC2 counterpart.
- **Service account scopes vs IAM roles.** The legacy `--scopes`
  model (e.g. `--scopes=cloud-platform`) gates what the in-VM SA
  can do _in addition to_ its IAM roles. Modern guidance is to
  always set `--scopes=cloud-platform` and rely on IAM to bound
  access; explicitly narrowing scopes is a footgun (silently breaks
  SDK calls).
- **Image families are mutable pointers.** Convenient for
  `latest`-style refs but bad for reproducibility — the AH adapter
  should resolve a family to its concrete image name at
  `provision`-time and record the concrete name so a later
  `restore` is reproducible even after the family rolls forward.

## 10. Map to the AH adapter protocol

| AH op         | GCP API call(s)                                                                                                                                                                                                                                                                       | Notes                                                                                                                                                                                                   |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`     | none                                                                                                                                                                                                                                                                                  | Adapter returns `{adapter_name: "ah-cloud-gcp", adapter_version: "0.1.0", protocol_version: 1}` from compiled-in constants.                                                                             |
| `provision`   | Resolve image family → image name (`compute.images.getFromFamily`) → `compute.instances.insert` with labels + metadata in one call → wait `zoneOperations.get` to `DONE` → `compute.instances.get` to read external/internal IPs. Set `scheduling.maxRunDuration` from `ttl_seconds`. | Labels applied at create avoid the orphan-label race. `expires_at` is GCE-native via `maxRunDuration` — no out-of-band reaper required.                                                                 |
| `attach_disk` | If `disk_ref` is `{size_gb,...}`: `compute.disks.insert` → wait → `compute.instances.attachDisk` → wait. If `disk_ref` is an existing disk id: skip create. The in-VM agent mounts at `mount_path`.                                                                                   | Same CV1 protocol gap: `mount_path` belongs to the in-VM agent, not the adapter. Suggested clarification — split into `device_hint` (adapter-side) and a callback the in-VM agent listens for to mount. |
| `snapshot`    | For boot-disk only: `compute.snapshots.insert` → wait. For whole-VM: `compute.machineImages.insert` → wait.                                                                                                                                                                           | Same CV1 recommendation: split into `snapshot_disk` and `snapshot_vm`; GCE makes this even more important because `machineImages` carry config the snapshot path drops.                                 |
| `restore`     | From snapshot, into new disk → new VM: `compute.disks.insert --sourceSnapshot` → `compute.instances.insert`. From machine image: `compute.instances.insert --sourceMachineImage`.                                                                                                     | Two-shape response (`vm_id` vs `disk_handle`) issue is identical to CV1.                                                                                                                                |
| `destroy`     | `compute.instances.delete` → wait `zoneOperations.get` to `DONE`. Adapter computes `billing_seconds` from `creationTimestamp` to now.                                                                                                                                                 | For `force=false`, refuse if label `ah_protected=true` is set. Disks marked `autoDelete=true` are removed by the delete cascade; explicitly-attached extra disks must be deleted separately.            |
| `list`        | `compute.instances.aggregatedList --filter="labels.ah_managed=true"`.                                                                                                                                                                                                                 | `aggregatedList` returns instances across **all zones** in one paginated call — nicer than CV1's per-region fan-out.                                                                                    |
| `get_console` | `compute.instances.getSerialPortOutput` (text, up to 1 MB, multiple ports). For screenshot: `compute.instances.getScreenshot` returns base64 PNG. There is also a browser console via Cloud Console + IAP but no stable URL the SDK can return.                                       | Same CV1 `console_url_or_text` protocol gap — text vs image media types should be distinct fields; the screenshot endpoint requires `compute.instances.getScreenshot` perm and Shielded VM enabled.     |

### Protocol gaps flagged (additive to CV1)

All five CV1 issues (no callback channel, underspecified `disk_ref`,
no `build_image` op, unmodeled quota errors, narrow
`console_url_or_text`) apply identically to GCP. Five GCP-specific
additions:

- **(GCP-1) Cloud-enforced TTL is a stronger guarantee.** GCE's
  `maxRunDuration` + `instanceTerminationAction=DELETE` lets the cloud
  itself enforce the TTL even if the adapter and AH daemon both die.
  The protocol should distinguish _daemon-enforced_ TTL (CV1 default)
  from _cloud-enforced_ TTL so the daemon can prefer the latter where
  available (GCP, newer Azure deployment policies).
- **(GCP-2) Async-by-default operations.** Every GCE mutation returns
  an Operation handle. An optional `async: true` request returning
  `{operation_handle}` plus a follow-up `wait_operation` op would let
  the daemon stream progress and also serve the CV1 "no callback
  channel" gap.
- **(GCP-3) Workload-identity-style in-VM auth.** GCE's
  `service-accounts/default/identity?audience=…` produces a
  Google-signed JWT identifying the VM. Expose this in the in-VM
  agent → daemon handshake (`auth: {kind: "oidc", issuer: …,
audience: …}`) as an alternative to per-session shared secrets;
  equivalent constructs exist on AWS (IMDSv2 → STS
  `GetCallerIdentity`) and Azure (IMDS managed identity), so the
  generic modelling pays off across CV2–CV4.
- **(GCP-4) Zonal/regional/global locality.** The protocol's `region`
  field is too coarse — GCE needs `zone`; networks are global, subnets
  regional, instances zonal. A `{region, zone, network_uri,
subnet_uri}` bundle is more faithful (Azure/OCI have similar nested
  locality).
- **(GCP-5) Image family vs concrete image.** `image_ref` should carry
  a resolution mode (`"family"` vs `"concrete"`) **and** the resolved
  concrete id in the `provision` response, so `restore` is
  deterministic across image-family rolls.

## Sources

Lifecycle & API:
[`instances.insert`](https://cloud.google.com/compute/docs/reference/rest/v1/instances/insert),
[`gcloud compute instances create`](https://cloud.google.com/sdk/gcloud/reference/compute/instances/create),
[lifecycle states](https://cloud.google.com/compute/docs/instances/instance-lifecycle),
[Operations](https://cloud.google.com/compute/docs/reference/rest/v1/zoneOperations),
[suspend/resume](https://cloud.google.com/compute/docs/instances/suspend-resume-instance),
[instance schedules](https://cloud.google.com/compute/docs/instances/schedule-instance-start-stop),
[`maxRunDuration`](https://cloud.google.com/compute/docs/instances/limit-vm-runtime),
[Spot VMs](https://cloud.google.com/compute/docs/instances/spot).
Images & snapshots:
[Packer `googlecompute`](https://developer.hashicorp.com/packer/integrations/hashicorp/googlecompute),
[image families](https://cloud.google.com/compute/docs/images/image-families-best-practices),
[custom images](https://cloud.google.com/compute/docs/images/create-custom),
[PD snapshots](https://cloud.google.com/compute/docs/disks/snapshots),
[machine images](https://cloud.google.com/compute/docs/machine-images),
[scheduled snapshots](https://cloud.google.com/compute/docs/disks/scheduled-snapshots).
Identity & auth:
[metadata server](https://cloud.google.com/compute/docs/metadata/overview),
[OIDC ID tokens](https://cloud.google.com/compute/docs/instances/verifying-instance-identity),
[ADC](https://cloud.google.com/docs/authentication/application-default-credentials),
[SA impersonation](https://cloud.google.com/iam/docs/service-account-impersonation),
[Workload Identity Federation](https://cloud.google.com/iam/docs/workload-identity-federation),
[OS Login](https://cloud.google.com/compute/docs/oslogin).
Cost:
[Billing Catalog](https://cloud.google.com/billing/v1/how-tos/catalog-api),
[BigQuery billing export](https://cloud.google.com/billing/docs/how-to/export-data-bigquery),
[Free Tier](https://cloud.google.com/free).
Tooling:
[`gcloud emulators`](https://cloud.google.com/sdk/gcloud/reference/emulators),
[Project Vera](https://github.com/project-vera/vera),
[community metadata-server emulator](https://github.com/salrashid123/gce_metadata_server),
[Google Cloud Rust SDK](https://github.com/googleapis/google-cloud-rust),
[`google-cloud-compute-v1` crate](https://crates.io/crates/google-cloud-compute-v1),
[`google-cloud-compute` Python](https://cloud.google.com/python/docs/reference/compute/latest).
