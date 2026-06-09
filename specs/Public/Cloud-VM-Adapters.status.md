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

## CV3 — Azure (VM + image gallery) — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-Azure.md` (~3895 words;
  overage is code blocks, the custom-role JSON, and the §10
  protocol-mapping table, all explicitly allowed by the brief — same
  shape as CV1+CV2. Azure has a denser auth surface (5 credential
  shapes) and ARM resource-group semantics that justify the additional
  density vs CV2.)
- **Coverage**: All 10 brief sections present — Azure VM lifecycle
  (`Microsoft.Compute/virtualMachines` PUT, provisioning-state vs
  power-state two-axis model, async LROs via `Azure-AsyncOperation` /
  `Location` headers, stop-vs-deallocate-vs-delete billing trap, four
  TTL paths headed by DevTest-Labs Auto-shutdown), image build (Packer
  `azure-arm` builder, Managed Image legacy vs Azure Compute Gallery
  (formerly Shared Image Gallery) current, `latest` as the image-family
  analog, ACG `2026-03-03` deletion-protection defaults, RBAC + direct
  + community + Marketplace sharing, cross-region replication at
  version-create time), IMDS (`169.254.169.254` with mandatory
  `Metadata: true` header, no PUT-token dance, managed-identity OAuth2
  endpoint, attested-document endpoint, scheduledevents for Spot),
  auth (5 shapes: interactive `az login`, SP-with-secret,
  SP-with-certificate, Managed Identity, Workload Identity Federation;
  per-RG scoping pattern + custom-role JSON), cost (Retail Prices API
  + Cost Management API + Azure Monitor; tag inheritance is opt-in;
  Azure tags are `:`-friendly so `ah:session_id` passes through),
  snapshot/restore (managed disk snapshots with `incremental: true`,
  VM-as-image capture, Azure Backup; in-place disk-swap as the
  restore-into-existing-VM primitive; no first-class snapshot
  lifecycle policy), mocking (Azurite is storage-only; **no
  first-party Compute emulator**, biggest mocking gap; record-replay
  via wiremock/httpmock/responses/VCR.py; Project Vera; real-cloud
  smoke), adapter binary (Rust + `azure_core` + `azure_identity` +
  auto-generated `azure_mgmt_compute` recommended), gotchas (RG as
  lifecycle unit, auto-NSG opening port 22, stop vs deallocate billing,
  vCPU quotas per-region per-subscription per-family, Spot 30 s notice,
  ephemeral OS disks, Entra propagation lag), and a full op-by-op
  protocol mapping for all 8 draft ops.
- **Protocol feedback for CV13** (additive to CV1+CV2 — all five CV1
  issues and all five GCP-1..GCP-5 issues apply with Azure-flavored
  answers; five Azure-specific additions):
  1. **AZ-1: TTL enforcement is a per-cloud capability, not a binary.**
     GCE delivers `cloud_delete`; Azure delivers only `cloud_deallocate`
     natively; AWS delivers none. The `ttl` shape should let callers
     request an enforcement level and adapters report the achieved
     level (`{seconds, requested_enforcement, achieved_enforcement,
     reason}`).
  2. **AZ-2: Restore-into-existing-VM is a first-class Azure flow.**
     Disk swap (`deallocate` → `update --os-disk <new>` → `start`)
     preserves VM identity (NIC, IP, MI, SSH host keys). Neither AWS
     nor GCE has an equally clean in-place pattern. `restore` should
     accept an optional `target_vm_id`; AWS/GCE adapters return
     `not_supported_for_existing_vm` until a workaround lands.
  3. **AZ-3: Resource-group as a lifecycle unit.** Azure RG
     cascade-deletes all child resources. Expose `session_group_id` on
     `provision`; adapters that support it (Azure RG, GCP project, AWS
     CFN stack) tear down by group id. Solves orphan-NIC /
     orphan-public-IP bugs that CV1's `DeleteOnTermination=true` walk
     only partially addresses.
  4. **AZ-4: Console artifacts are URL-typed with finite TTL.**
     `retrieveBootDiagnosticsData` returns SAS URLs (text + PNG) that
     expire. Protocol console responses should carry per-artifact
     `expires_at`.
  5. **AZ-5: "Generalize" is destructive for snapshot-as-image.**
     AWS/GCE image-from-running-VM is non-destructive; Azure VM-as-image
     requires `generalize`, destroying the source VM. `snapshot_vm`
     should distinguish `{nondestructive, destructive}`; the Azure
     destructive path is the only route to a reusable ACG image
     version.

  These feed forward to CV13 (adapter protocol design).

## CV4 — Oracle Cloud (OCI Compute) — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-Oracle.md` (~3455 words;
  overage is code blocks, IAM policy statements, and the §10
  protocol-mapping table, all explicitly allowed by the brief — same
  shape as CV1+CV2+CV3).
- **Coverage**: All 10 brief sections present — OCI Compute lifecycle
  (`LaunchInstance` with mandatory `compartmentId` + `availabilityDomain`,
  flex shapes, work requests with `opc-work-request-id` +
  `percentComplete`, stop vs reset vs terminate billing model closer to
  GCE than Azure, three TTL paths headed by in-VM self-terminate via
  instance principal + Resource Scheduler backstop), custom image build
  (`oci compute image create` non-destructive, Packer `oracle-oci`,
  cross-region export/import via Object Storage, no global image
  abstraction), IMDSv2 (`http://169.254.169.254/opc/v2/` with literal
  `Authorization: Bearer Oracle` header — fixed token, not per-session;
  X.509 cert chain at `/opc/v2/identity/cert.pem` rotating every ~24 h),
  auth (4 shapes: user API key, session token, instance principal,
  resource principal; no OCI Workload-Identity-Federation analog as of
  2026-06; policy-statement DSL with per-compartment scoping pattern),
  cost (Cost Analysis API + Budgets + Price List API; per-OCPU vs
  per-vCPU pricing trap on ARM/AMD Flex shapes; memory billed
  separately), snapshot/restore (`bootVolumeBackups.create` incremental,
  `volumeBackups.create`, `images.create --instance-id` non-destructive;
  no clean in-place disk-swap equivalent to Azure AZ-2; volume backup
  policies for lifecycle), mocking (**Always Free tier large enough
  that real-account CI is cheaper than mocking** — strict reversal vs
  CV1/CV2/CV3; httpmock/VCR.py for unit tests), adapter binary
  (**Python + official `oci` SDK recommended — diverges from
  CV1/CV2/CV3's Rust-first answer** because `oci-sdk-rust` is community
  0.5.x and lags first-party SDKs ~6 months), gotchas (mandatory
  hierarchical compartments, sparse availability domains, shape
  compatibility per image, `--preserve-boot-volume true` CLI default
  foot-cannon, no auto-VCN for post-2024 tenancies, Always Free A1
  oversubscription, instance-principal eventual consistency), and a
  full op-by-op protocol mapping for all 8 draft ops.
- **Protocol feedback for CV13** (additive to CV1+CV2+CV3 — all five
  CV1 issues, all five GCP-1..GCP-5 issues, and all five AZ-1..AZ-5
  issues apply with OCI-flavored answers; five OCI-specific additions):
  1. **OCI-1: TTL enforcement is per-cloud, no native `delete-after-N`.**
     Same shape as AZ-1: OCI offers `resource_scheduler` (heavyweight)
     and `in_vm` (cheap, fragile), no `cloud_delete` primitive.
     Adapters report achieved enforcement level so the daemon knows
     whether to maintain its own reaper.
  2. **OCI-2: Work requests carry `percentComplete`.** Every mutating
     Compute/Block/VCN call returns `opc-work-request-id` with a
     `percentComplete: f32`. The GCP/Azure `{operation_handle}` shape
     generalises cleanly, but the protocol should also expose
     `percent_complete` for progress streaming — richer than GCE
     Operation's enum-only `status` and Azure's opaque LRO.
  3. **OCI-3: Console access is interactive SSH, not captured text.**
     `instanceConsoleConnections.create` returns an SSH-tunneled
     console; no `GetConsoleOutput`-style text dump or screenshot.
     `get_console` response needs an extra variant
     (`{console_ssh_command?, console_text?, console_image?,
     console_url?}`); OCI populates `console_ssh_command` only.
  4. **OCI-4: In-VM identity is X.509-cert-based, not OIDC.** GCE/Azure
     (and AWS via STS) expose an OIDC-style signed JWT; OCI exposes a
     cert chain at `/opc/v2/identity/cert.pem`. The GCP-3 handshake
     shape should allow `auth: {kind: "x509_chain", chain: […]}`
     alongside `auth: {kind: "oidc", …}`; daemons accepting OCI VMs
     must trust the OCI intermediate CA.
  5. **OCI-5: Compartment is a first-class IAM scope.** AWS has no
     analog; GCP projects are flat under an org; Azure RGs are flat
     under a subscription. The locality bundle (GCP-4) must include
     `compartment_ocid`, and `provision` should accept an optional
     `session_compartment_id` for per-session scoping (analog of
     Azure's per-session RG, AZ-3). When omitted, adapter falls back
     to default.

  These feed forward to CV13 (adapter protocol design).

## CV5 — Hetzner Cloud — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-Hetzner.md` (~3915 words;
  smallest CV1–CV5 doc by design — Hetzner's API surface is the
  smallest in the set and many sections are short because the
  corresponding cloud features simply don't exist; absences are flagged
  explicitly so CV13 doesn't waste capability bits).
- **Coverage**: All 10 brief sections present — Hetzner Cloud server
  lifecycle (`POST /v1/servers` with `name`, `server_type`, `image`,
  `location`, `ssh_keys` as resource ids not inline, `user_data`,
  `labels`, `public_net.enable_ipv4: false` to save €0.50/mo; shallowest
  state graph in CV1–CV5; **stopped servers continue to accrue full
  hourly rate** — no "pause billing" state, so `DELETE` is the right
  session-end default; no native delete-after-N mechanism — only `in_vm`
  or `daemon_reaper`), image build (whole-server `create_image` with
  `type=snapshot`, `type=backup` requires +20% Backups feature; no
  `POST /v1/images` from-blob — community `hcloud-upload-image` boots
  rescue + `dd`s remote raw; **no marketplace at all** — snapshots are
  project-private with no `shared=public` flag), in-VM metadata
  (`http://169.254.169.254/hetzner/v1/metadata` with **no auth header
  required** — unlike AWS/GCE/Azure/OCI; **no native identity-token
  endpoint** — neither OIDC nor X.509 cert chain; labels not exposed via
  metadata), auth (**exactly one auth shape**: project-scoped API token
  as `Authorization: Bearer`; no federation/SSO/OIDC/role-assumption/
  tag-conditions — by far the simplest in the campaign), cost (per-hour
  with **published monthly cap** — a hard upper bound, a property no
  other cloud offers; `GET /v1/pricing` returns entire ~20 KB catalog
  with `{net, gross}` Euro strings; **no Cost-Explorer-style historical
  API** but the adapter's figure is **authoritative**, not estimated),
  snapshot+restore (whole-server only, volume snapshots not GA;
  in-place `actions/rebuild` — second cloud after Azure with a clean
  in-place restore, *one* API call vs Azure's three-step disk-swap),
  mocking (no first-party emulator; community `hcloud-mock` partial; the
  big lever is real-cloud CI at **~€0.001 per full create→snapshot→
  restore→delete run** — by far the cheapest real-cloud CI lane in
  CV1–CV5), adapter binary (**recommends official `hcloud` CLI in a
  shell-script adapter for v0 — diverges from CV1/CV2/CV3 Rust SDK and
  CV4 Python SDK** because the CLI is first-party, the API is small
  enough that CLI surface covers AH without gaps, and ~100 ms cold
  start vanishes in the ~5–10 s provision time; migrate to Rust +
  community `hcloud-rust` once stable), gotchas (no spot tier — no
  interruption to handle; **3600 req/h/token rate limit** — very low,
  requires bounded poll frequency; SSH keys must be uploaded as
  Hetzner-side resources first; primary IPv4 charges accrue
  independently of server; `ah/session_id` not `ah:session_id` because
  label keys cannot contain `:`), and a full op-by-op protocol mapping
  for all 8 draft ops.
- **Protocol feedback for CV13** (additive to CV1+CV2+CV3+CV4 — all
  five CV1 issues, all GCP-1..GCP-5, AZ-1..AZ-5, OCI-1..OCI-5 apply
  with Hetzner-flavored answers; **only three Hetzner-specific
  additions**, the shortest list yet, reflecting that Hetzner is mostly
  a strict subset of the prior clouds):
  1. **HC-1: No in-VM cloud-signed identity.** Hetzner metadata cannot
     mint a cloud-signed credential. The in-VM-agent handshake needs
     `auth: {kind: "shared_secret", value: <opaque>}` injected via
     `user_data` as a documented fallback. Adapters that cannot produce
     a signed token (Hetzner today; likely DigitalOcean, OVH) set
     `auth.kind = "shared_secret"` in `provision` so the daemon does not
     attempt cert/JWT validation. Cross-cuts CV6+CV7.
  2. **HC-2: No cloud-side billing pause.** Stopping a Hetzner server
     does not pause billing. The per-cloud capability report needs
     `stop_pauses_billing: bool`; Hetzner returns `false`. AWS, GCE,
     Azure (deallocate, not stop), OCI return `true`. The daemon uses
     this to avoid silently degrading UX on Hetzner-class clouds.
  3. **HC-3: Pricing is authoritative, not estimated.** Hetzner catalog
     price equals charged price (with a hard monthly cap). The
     cost-report response needs an `is_authoritative: bool` bit, `true`
     for Hetzner, `false` for the four prior clouds. The daemon can skip
     the "reconcile later" background job for Hetzner sessions.

  These feed forward to CV13 (adapter protocol design).

## CV6 — OVH (Public Cloud, OpenStack-based) — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-OVH.md` (~4531 words).
- **Coverage**: OVH Public Cloud (OpenStack-based) — Private Cloud
  (VMware) explicitly out of scope. Ten sections matching CV1–CV5:
  instance lifecycle (`POST /cloud/project/{sn}/instance` wrapper +
  underlying Nova), image catalog (curated + private + no
  marketplace) + snapshot semantics (live, project-scoped), OpenStack
  metadata service (no in-VM cloud-signed identity), the OVH
  three-token auth scheme (AK + AS + CK, interactive consent) vs
  the OpenStack-Keystone path via `POST /cloud/project/{sn}/user`,
  three-tier pricing (hourly / monthly / reserved) + `GET /cloud/price`,
  snapshot/restore including in-place `reinstall`, mocking via
  DevStack-in-Incus (CV12) + httpmock for wrapper, adapter binary
  recommendation (Python `ovh-python` v0 → Rust hybrid with shared
  `ah-cloud-openstack-lib`), and protocol-mapping table for all 8
  AH ops with both OVH-wrapper and Nova-direct call shapes.
- **Protocol feedback for CV13** (additive to CV1+CV2+CV3+CV4+CV5 —
  all five CV1 issues, GCP-1..GCP-5, AZ-1..AZ-5, OCI-1..OCI-5, and
  HC-1..HC-3 apply with the same shape; OVH-specific additions:
  1. **OVH-1 (shared-secret in-VM auth, restates HC-1)**: OVH has no
     in-VM cloud-signed identity (OpenStack metadata mints neither
     JWT nor X.509). The `auth.kind = "shared_secret"` fallback first
     introduced for Hetzner is the only viable adapter→daemon
     handshake. Cross-cuts CV5, CV6, likely CV7.
  2. **OVH-2 (stop-pause billing is monthly-vs-hourly, extends HC-2)**:
     Hetzner's bool `stop_pauses_billing` is insufficient. For OVH a
     stopped **hourly** instance pauses flavor billing at the next
     hour boundary but the boot volume keeps billing; a **monthly**
     instance does not pause at all. CV13 should expose a string enum
     `{"never_monthly", "next_hour_boundary_hourly", "never_hourly"}`.
  3. **OVH-3 (authoritative-billing varies per-instance, inverts HC-3)**:
     `cost_report.is_authoritative` is `true` for `monthly`
     (single flat prepaid charge) but `false` for `hourly` (rounding
     + egress + voucher reconciliation at month-end). CV13 should make
     the flag per-resource, not per-cloud.
  4. **OVH-4 (bootstrap-is-interactive)**: OVH is the **first cloud
     in CV1–CV6 where adapter bootstrap requires human browser
     consent** — the `/auth/credential` flow returns a `validationUrl`
     the user must visit to approve the access-rules list. CV13's
     capabilities response should surface
     `bootstrap_requires_human_consent: bool` so the TUI/daemon
     prompts "open this URL to authorize" rather than failing 403.
  5. **OVH-5 (dual-surface authentication)**: OVH is the only cloud
     where a single adapter holds two unrelated auth contexts (OVH
     three-token + OpenStack user/pass) and routes ops by surface.
     CV13's capability report should expose
     `auth_surfaces: ["ovh-wrapper", "openstack-keystone"]` so the
     CV10 OpenStack adapter can optionally accept OVH-Keystone creds
     for the OpenStack subset with **no OVH-specific code at all**.

  Five additions; three are extensions of prior Hetzner items. OVH
  adds little truly new capability surface beyond CV1–CV5 — the
  expected outcome of "OVH Public Cloud is OpenStack underneath".
- **Code-share recommendation**: lifecycle ops (provision, start,
  stop, snapshot, restore, destroy, attach_disk, list, get_console)
  are implementable entirely via OpenStack APIs (Nova/Glance/Cinder/
  Neutron) with Keystone tokens minted from
  `POST /cloud/project/{sn}/user`. That is **~85% of adapter code
  volume** and is **bit-for-bit identical to the CV10 OpenStack
  adapter** — share via one crate `crates/ah-cloud-openstack-lib/`
  consumed by both `ah-cloud-openstack` and `ah-cloud-ovh`. The
  remaining ~15% is OVH-specific: three-token signing (~150 LoC, or
  zero if delegating to `ovh-python`); the bootstrap UX (~200 LoC
  TUI); `GET /cloud/price` (~50 LoC); optional wrapper niceties
  (project listing, vouchers, invoices) not on the hot path. This
  confirms the roadmap's sequencing: **CV10 before CV52+**, with
  `ah-cloud-ovh` as a thin flavored wrapper around the shared lib.

## CV7 — DigitalOcean — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-DigitalOcean.md` (~3484 words).
- **Coverage**: DigitalOcean Droplets plus adjacent products a VM
  adapter touches (Volumes, Reserved IPs, Spaces, Marketplace
  1-Click apps). Ten sections matching CV1–CV6: droplet lifecycle
  (`POST /v2/droplets`, action-poll model, billing trap on
  `power_off`/`shutdown`), image build + distribution (snapshots,
  first-party `POST /v2/images` URL upload, Marketplace 1-Click,
  per-region replication), link-local metadata service (no auth,
  exposes tags), auth (PAT + scoped-PAT preview; no
  federation/OIDC/IAM), cost signals (per-hour with monthly cap,
  `GET /v2/sizes` for pricing), snapshot/restore including
  single-call in-place `restore` action, mocking via `godo` httptest
  mux + httpmock against OpenAPI, adapter binary recommendation
  (`doctl` v0 → Rust + thin custom client for the stabilised
  adapter), and protocol-mapping table for all 8 AH ops.
- **Protocol feedback for CV13** (additive to CV1+CV2+CV3+CV4+CV5+CV6
  — all five CV1 issues, GCP-1..GCP-5, AZ-1..AZ-5, OCI-1..OCI-5,
  HC-1..HC-3, and OVH-1..OVH-5 apply with the same shape; DO is HC-1's
  second canonical setter. DigitalOcean-specific additions:
  1. **DO-1 (snapshot-disrupts-uptime)**: droplet snapshots require a
     60–180 s power-off cycle; volume snapshots do not. CV13 needs
     capability bit `snapshot_disrupts_uptime: bool` — `true` for DO
     `snapshot_vm`, `false` for DO `snapshot_volume`, `false` for
     AWS/GCE/Azure, `true` (briefer) for Hetzner.
  2. **DO-2 (no billing pause on stop, restates HC-2)**: identical
     content to Hetzner's HC-2; noted locally so per-cloud capability
     tables for DO can cite a DO-N id.
  3. **DO-3 (custom-image upload from URL)**: unlike Hetzner, DO
     accepts `POST /v2/images` from a public HTTPS URL. The
     `build_image` op (CV1 protocol gap) should expose `from_url:
     bool`; DO and AWS (`import-image`) `true`, Hetzner `false`. Lets
     CV15 pick the cheapest publish path per cloud.
  4. **DO-4 (per-region image replication is explicit and billed)**:
     custom images + snapshots are region-bound; cross-region requires
     `POST /v2/images/{id}/actions` `type: "transfer"` at per-region
     per-GB-month rates. Capability bit `images_are_region_scoped:
     bool` — `true` for DO/AWS/GCE/Azure, `false` for Hetzner.
  5. **DO-5 (tags are flat strings; one-tag server filter)**: not
     key/value; AH encodes KV via `:` separator. Server-side filtering
     supports **one tag** per query. Capability bit
     `tag_query_max_predicates: int` — `1` for DO, effectively
     unbounded for Hetzner. Forces adapter-side fan-out for multi-tag
     list.
  6. **DO-6 (tags exposed in metadata)**: in-VM agent reads
     `/metadata/v1/tags` to discover its own AH session id without
     parsing user-data. Capability bit `metadata_exposes_tags: bool`
     lets CV6's in-VM agent prefer this path when present.

  Six additions; two are extensions of prior Hetzner items (DO-2
  restates HC-2; DO-1 generalises HC's snapshot downtime to a typed
  capability bit). DO mostly mirrors Hetzner's shape; the new surface
  comes from first-party URL upload, real volume snapshots, region
  replication, marketplace, and tag-in-metadata.
- **First implementation target verdict**: **confirm Hetzner first,
  DigitalOcean a strong second.** The two are uncannily similar (one
  auth shape, no cloud-enforced TTL, no billing-pause on stop, no
  in-VM identity token, single global endpoint, shallow state
  machine, real-cloud CI under €/¢ per run, in-place restore in one
  call). Hetzner narrowly wins v0 simplicity (smaller surface, no
  region-replication bookkeeping, briefer snapshot downtime); DO
  wins CV15 image publishing (first-party URL upload vs Hetzner's
  rescue-mode community tool). Roadmap stays as planned.

## CV8 — Kubernetes (KubeVirt) — **Completed (2026-06-09)**

- **Deliverable**: `specs/Research/Cloud-VM-Kubernetes.md` (~3634 words).
- **Summary**: First "user controls the substrate" cloud target in the
  campaign. KubeVirt is paradigm-shifted from CV1–CV7: declarative CRDs
  (`VirtualMachine` desired-state + `VirtualMachineInstance` runtime-
  state) replace request/response RPCs; the adapter writes objects and
  watches reconciliation. CDI handles image distribution via container-
  disk registry images (AH-preferred). Auth is the richest in the
  campaign (kubeconfig + OIDC/SAML federation + namespace-scoped RBAC).
  No native cost API or TTL — both addressed via cluster-side patterns
  (Kubecost/OpenCost; in-namespace `CronJob`). First-class snapshot
  CRDs depend on the cluster's CSI driver; in-place restore works
  cleanly (third campaign cloud after Azure and Hetzner). Mocking
  cleanly viable in CV12 via k3s-in-Incus + KubeVirt (nested KVM on
  Linux only; TCG fallback for macOS/GH-Actions). Tentative
  implementation order: after the second public-cloud adapter, folding
  KS-1..KS-9 into protocol_version 2.
- **Protocol issues raised** — largest single-CV contribution so far;
  all five CV1 issues plus all GCP-1..GCP-5, AZ-1..AZ-5,
  OCI-1..OCI-5, HC-1..HC-3, OVH-1..OVH-5, and DO-1..DO-3 apply with
  KubeVirt twists; KubeVirt-specific additions:
  1. **KS-1 (declarative vs RPC)**: every op decomposes into "write
     desired-state, watch until observed matches". Adapter must run
     long-lived watchers; no fire-and-forget. CV13 v1 keeps `provision`
     synchronous (adapter watches internally); streaming mode possible
     in protocol_version 2.
  2. **KS-2 (two-resource lifecycle, `VM` + `VMI`)**: desired and
     observed state live in two API objects with independent watch
     streams. Distinct from AZ-1's two-axis state on one object;
     contract battery must include "VM exists, VMI does not" and
     "VM running, VMI Failed" edge cases.
  3. **KS-3 (`achieved_enforcement: cluster_cronjob`)**: a fourth TTL
     enforcement value alongside `cloud_delete | cloud_deallocate |
     in_vm | daemon_reaper`. Durable like `cloud_delete` without
     cloud-side TTL; also applies to CV9, CV10.
  4. **KS-4 (projected ServiceAccount token identity)**: extends HC-1
     with `auth: {kind: "k8s_projected_token", audience,
     service_account}`. In-VM agent treats it like an OIDC token.
     Cross-cuts CV6+CV7+CV9+CV10.
  5. **KS-5 (cost is non-authoritative by definition)**: KubeVirt
     cannot quote a price; `cost: null` is a valid response shape. CV13
     must accept it. Opposite end of HC-3.
  6. **KS-6 (IP changes on live migration)**: long-running VMIs
     migrate silently and change pod IP. `provision` response is a
     snapshot; daemon must accept out-of-band IP updates. Suggests an
     `events`/`update` channel on the adapter — OCI-side
     no-async-events discussion reaches the same conclusion, but
     KubeVirt makes it acute because migration is routine.
  7. **KS-7 (network-kind discriminator)**: pod IP, `NodePort`,
     `LoadBalancer`, `Multus`, `Service-of-ClusterIP` for daemon-bound
     reverse-SSH all map to different `networks`/`interfaces` blocks.
     `provision.network.kind` enum needed; unsupported kinds return
     `not_supported`.
  8. **KS-8 (hot-plug capability bit)**: whether `attach_disk` requires
     a restart (cold-plug) or completes online (hot-plug) is
     per-cluster (KubeVirt version + CSI driver). Add
     `hot_plug_supported: bool` to adapter capabilities.
  9. **KS-9 (runtime-probed capabilities)**: every CV1–CV7 adapter's
     capabilities are fixed at build time; KubeVirt's are discovered at
     startup (CDI present? snapshot class? KVM nodes? `LiveMigration`
     feature gate?). Recommend a `probe` op separate from `version` so
     callers can distinguish compiled capabilities from runtime ones.
     Also applies to CV9 and CV10.
- **CV12 (Incus harness) notes**: k3s in an Incus VM as the default K8s
  flavour; pin to a KubeVirt-supported K8s minor. Install KubeVirt +
  CDI via official manifests. Allow nested KVM in the Incus profile
  (`raw.qemu: -cpu host`); macOS / Apple Silicon and stock GH-Actions
  runners cannot host this lane. Provide a TCG / `--allow-emulation`
  fallback profile (~30 min runtime budget) that still runs the
  protocol-contract battery. Budget ~3–5 GB RAM and ~10 GB disk per
  concurrent K8s lane. Install Longhorn or `csi-driver-host-path` for
  snapshot tests; without it the `snapshot` op family is unverifiable.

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
