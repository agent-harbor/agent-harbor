<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud-VM-Adapters — Implementation status
last_updated: 2026-06-15

---

**Phase 1 (CV1-CV12) complete as of 2026-06-10.** Aggregate: 12 research docs in docs/research/Cloud-VM-\*.md totalling ~46k words. Protocol-design items: 55 (5 CV1 AWS, 5 GCP, 5 AZ, 5 OCI, 3 HC, 5 OVH, 6 DO, 9 KS, 7 NM, 5 OS). Mocking strategies per cloud + Incus harness per local cloud established. Phase 2 (CV13-CV15 design) ready to start.

**SC13-SC15 (implementation + validation) complete as of 2026-06-18.** SC13 shipped the eight public-cloud adapters under `crates/ah-cloud-vm/src/{aws,gcp,azure,oci,hetzner,ovh,digitalocean,openstack}.rs`. SC14 shipped the three cluster adapters under `crates/ah-cloud-vm/src/{kubernetes,kubevirt,nomad}.rs`. Validation is split by what each lane needs:

- **Cloud-adapter wire-shape lanes** — `tests/mock-cloud/` drives each adapter via `ah … --vm-orchestrator <cloud>` against mock cloud APIs that run as **host processes** (Moto for AWS EC2; wiremock for the rest). No VM boots, so no Incus. Each lane asserts the captured create-VM request + the BI1 carrier. **All 8 pass.**
- **Real cluster lanes** — [SC15](../../../specs/SC15-NixOS-Incus-E2E.md)'s NixOS-in-Incus harness (`tests/sc15-incus/`) drives `kube-pod` / `kubevirt` / `nomad-job` against a real k3s + KubeVirt cluster and a real Nomad agent.

What each adapter's lane verifies:

| Adapter         | SC13/SC14 in-process tests (MockServer) | Wire-shape / cluster lane             | Notes                                            |
| --------------- | --------------------------------------- | ------------------------------------- | ------------------------------------------------ |
| `aws-ec2`       | ✔ shipped                              | `mock-cloud/aws` (Moto, stateful)     | DescribeImages→RunInstances + BI1 UserData.      |
| `gcp-compute`   | ✔ shipped                              | `mock-cloud/gcp` (wiremock)           | instances.insert + carrier in metadata.          |
| `azure-vm`      | ✔ shipped                              | `mock-cloud/azure` (wiremock)         | ARM PUT virtualMachines + carrier in customData. |
| `oci-compute`   | ✔ shipped                              | `mock-cloud/oci` (wiremock)           | POST /instances + base64 carrier.                |
| `hetzner-cloud` | ✔ shipped                              | `mock-cloud/hetzner` (wiremock)       | POST /servers + carrier in user_data.            |
| `digitalocean`  | ✔ shipped                              | `mock-cloud/digitalocean` (wiremock)  | POST /droplets + carrier in user_data.           |
| `ovh-cloud`     | ✔ shipped                              | `mock-cloud/ovh` (wiremock)           | Triple-auth REST + carrier in userData.          |
| `openstack`     | ✔ shipped                              | `mock-cloud/openstack` (wiremock)     | Keystone token → Nova POST /servers.             |
| `kube-pod`      | ✔ shipped                              | `sc15-incus/k8s-real-k3s` (**real**)  | env carrier round-trips via real init container. |
| `kubevirt`      | ✔ shipped                              | `sc15-incus/kubevirt-real` (**real**) | cloudInitNoCloud secret → real VMI.              |
| `nomad-job`     | ✔ shipped                              | `sc15-incus/nomad-real` (**real**)    | Template stanza → real Nomad job.                |

Live-cloud (real AWS / GCP / etc. accounts) smoke tests still live behind the per-cloud `live-<cloud>` cargo features and are out of scope on the macOS dev host. The mock + real-cluster path closes the validation loop without paid cloud accounts.

→ See [Linux-Build-Host-Required-Work.md §6](../../../specs/Linux-Build-Host-Required-Work.md) for the per-adapter credentials + smoke-test commands the live cloud lane needs, and [§7](../../../specs/Linux-Build-Host-Required-Work.md) for the SC14 K8s/Nomad live cluster checks beyond the SC15 harness.

Status of each milestone defined in
[Cloud-VM-Adapters.md](../../../specs/Cloud-VM-Adapters.md). Implementation agents
update their milestone's section when work lands; review agents
verify before commit.

# Phase 1 — Research (CV1–CV12)

Each research milestone produces a single Markdown document under
`docs/research/` covering: ecosystem overview, image-build path, API
shape relevant to the adapter contract, authentication model, cost
signal availability, snapshot/restore semantics, common gotchas, and
candidate libraries/CLIs. Each document is ~1500–3000 words. The
review agent verifies factual claims against linked sources and
checks completeness.

## CV1 — AWS (EC2 + AMI ecosystem) — **Completed (2026-06-09)**

- **Deliverable**: `docs/research/Cloud-VM-AWS.md` (~3287 words; overage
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

- **Deliverable**: `docs/research/Cloud-VM-GCP.md` (~3495 words;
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
     distinguish _daemon-enforced_ TTL from _cloud-enforced_ TTL so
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

- **Deliverable**: `docs/research/Cloud-VM-Azure.md` (~3895 words;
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
  - community + Marketplace sharing, cross-region replication at
    version-create time), IMDS (`169.254.169.254` with mandatory
    `Metadata: true` header, no PUT-token dance, managed-identity OAuth2
    endpoint, attested-document endpoint, scheduledevents for Spot),
    auth (5 shapes: interactive `az login`, SP-with-secret,
    SP-with-certificate, Managed Identity, Workload Identity Federation;
    per-RG scoping pattern + custom-role JSON), cost (Retail Prices API
  - Cost Management API + Azure Monitor; tag inheritance is opt-in;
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

- **Deliverable**: `docs/research/Cloud-VM-Oracle.md` (~3455 words;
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

- **Deliverable**: `docs/research/Cloud-VM-Hetzner.md` (~3915 words;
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
  in-place restore, _one_ API call vs Azure's three-step disk-swap),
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

- **Deliverable**: `docs/research/Cloud-VM-OVH.md` (~4531 words).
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
     - egress + voucher reconciliation at month-end). CV13 should make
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

- **Deliverable**: `docs/research/Cloud-VM-DigitalOcean.md` (~3484 words).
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

- **Deliverable**: `docs/research/Cloud-VM-Kubernetes.md` (~3634 words).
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

## CV9 — Nomad (with qemu / firecracker drivers) — **Completed (2026-06-09)**

- **Deliverable**: `docs/research/Cloud-VM-Nomad.md` (~3808 words).
- **Summary**: Second "user controls the substrate" cloud target,
  paired with CV8 (Kubernetes) as the "local cloud" lane. Nomad is
  RPC-flavoured with async-completion (Wait-Index long-poll), shape
  closer to CV1 than CV8 — KS-1's declarative-watch inversion does not
  apply. Lifecycle decomposes into a four-layer hierarchy
  (Job → TaskGroup → Allocation → Task) that the adapter must
  consolidate; the "VM" lives at the Task. The `qemu` driver is
  built-in to every Nomad agent, but `firecracker-task-driver` is a
  community plugin installed per-client-node — capabilities are
  per-driver and per-node, not cluster-wide. No image registry: both
  drivers fetch artifacts (qcow2 / kernel+rootfs) via the `artifact`
  stanza from HTTPS+sha256 (GHCR-as-blob or R2 recommended, same
  substrate as CV8). No native cost API; no in-guest IMDS (cloud-init
  NoCloud ISO + `template` stanza fill the gap). TTL via `stop_after`
  (≥1.7) or a periodic-dispatch sysbatch reaper (NM-3). Snapshot is
  the sharpest divergence: qemu has no native snapshot (degrade unless
  CSI volume attached), firecracker has a first-class `CreateSnapshot`
  API with <1 s capture — **the best snapshot story in any
  local-cloud target**, but `restore` is always to a new job (NM-7).
  Auth is rich (ACL token + mTLS + OIDC + JWT-login); per-namespace +
  per-job-glob ACL is coarser than K8s RBAC but finer than Hetzner.
  Mocking is plausible in CI: `nomad agent -dev` boots in ~3 s; CV12
  uses single-node `nomad agent -dev` inside an Incus VM with nested
  KVM, smaller footprint than CV8 (~2–3 GB RAM). Shell+CLI v0 lands at
  CV5's tempo (~600–900 lines), Rust port ~1200–1800 lines (smaller
  than CV8 because the API surface is tighter and the watch-loop is
  one long-poll endpoint). Ordering: good second local-cloud
  implementation after K8s, validating the KS-9 → NM-1 extension;
  could ship third or fourth overall, ahead of OpenStack (CV10).
- **Protocol issues raised** — all CV1–CV8 issues apply with Nomad
  twists; KS-1, KS-5, KS-7 and KS-9 apply verbatim. Nomad-specific
  additions (seven, fewer than KubeVirt's nine):
  1. **NM-1 (per-driver, per-node capabilities)**: unlike KubeVirt's
     uniform cluster runtime, Nomad clusters can have qemu on every
     client but firecracker on only some. `probe` returns
     `drivers: {<name>: {available_on_n_nodes, version, capabilities}}`.
     Extends KS-9 with per-node and per-driver axes. Same shape will
     help future `libvirt` and Incus-as-cloud adapters — not a
     Nomad-only investment.
  2. **NM-2 (four-layer object hierarchy)**: Job → TaskGroup →
     Allocation → Task is deeper than KubeVirt's VM/VMI. Adapter
     consolidates internally; AH's outward state stays
     `creating | running | stopped | destroyed`. Contract battery
     should include "job running, zero allocations placed" and
     "allocation lost, rescheduling" edge cases.
  3. **NM-3 (`achieved_enforcement: nomad_periodic`)**: a fifth value
     alongside `cloud_delete | cloud_deallocate | in_vm |
daemon_reaper | cluster_cronjob`. CV13 should accept periodic-
     dispatch as a first-class TTL mechanism.
  4. **NM-4 (Nomad Workload Identity)**: extends KS-4 with
     `auth: {kind: "nomad_workload_identity", audience}`. Distinct
     from K8s projected SA tokens — Nomad's WI is per-task (renewed
     on task restart), not continuously refreshable. The in-VM agent
     must handle short-lived tokens.
  5. **NM-5 (per-driver snapshot/hot-plug)**: qemu has no native
     snapshot; firecracker has first-class snapshot. Same cluster,
     two answers. `snapshot: {qemu: false, firecracker: true}`. Hot-
     plug bit (KS-8) follows the same shape, currently `false` for
     both drivers (cold-plug only).
  6. **NM-6 (IP changes on eviction)**: same protocol implication as
     KS-6 (out-of-band IP updates), different trigger — scheduler
     eviction rather than planned live migration.
  7. **NM-7 (restore-is-new)**: neither driver supports in-place
     restore. CV13's `restore` response must support
     `new_vm_id != original_vm_id` as a normal outcome, not an
     AZ-2/KubeVirt special case.
- **CV12 (Incus harness) notes**: single-node `nomad agent -dev`
  inside an Incus VM with nested KVM as the default lane; share the
  K8s lane's profile where possible (`-cpu host`, ~3–5 GB RAM, ~10 GB
  disk). Pre-install the `firecracker-task-driver` plugin under
  `/opt/nomad/plugins/` plus the `firecracker` binary via the
  profile's cloud-init. Provide a `tcg` qemu fallback profile for the
  no-KVM case (~25 min for the qemu battery; firecracker has **no TCG
  mode** so its lane is KVM-only, period). Pre-stage a small qcow2
  (~1 GB Alpine + `ah agent`) and matching firecracker `vmlinux` +
  ext4 rootfs in a profile-local HTTP server so artifact fetches do
  not need external network. Optional: pre-deploy a CSI host-path
  plugin job for the qemu snapshot lane; otherwise `snapshot` returns
  `not_supported` on the qemu side. Budget ~2–3 GB RAM, ~5–8 GB disk
  per concurrent Nomad lane — **smaller than CV8**, so K8s and Nomad
  lanes can co-exist in one CI VM.

## CV10 — OpenStack (Nova + Glance) — **Completed (2026-06-09)**

- **Deliverable**: `docs/research/Cloud-VM-OpenStack.md` (~5057 words).
- **Summary**: Third "user controls the substrate" target after CV8
  (KubeVirt) and CV9 (Nomad), with two distinguishing properties: (1)
  OpenStack is the **canonical "cloud-shape" cloud** — HTTP RPC with a
  flat one-object-per-VM model where Nova servers behave like EC2
  instances, Glance images like AMIs, Cinder volumes like EBS, Keystone
  tokens like IAM Identity Center; every CV1–CV7 mental model
  transfers without adjustment. (2) **Largest intra-cloud variance in
  the campaign** — Mitaka (2016) through Flamingo (2025.2) all live in
  production, so `probe` is mandatory and microversion-aware. Nova's
  `(status, task_state)` two-axis state machine is the **prototype
  that Azure and KubeVirt imitate** (invented circa 2010). `rebuild`
  is the **oldest in-place re-image primitive in any cloud** —
  preserves UUID, ports, floating IPs, MAC, SSH host keys — maps
  cleanly to AZ-2 `restore.target_vm_id`. Image distribution via
  Glance with **four-state visibility** (`private | shared |
community | public`), Packer-OpenStack as cross-cloud build path.
  Auth is Keystone v3 with four shapes (password / application
  credential / token re-scope / federation); recommended adapter
  profile is **application credentials with optional `access_rules`**
  (Train+) — closest analog of OVH's three-token `accessRules` but
  without the interactive consent step (OVH-4 explicitly does not
  apply). **No standard cost API**: Ceilometer deprecated, Gnocchi
  unmaintained, Panko removed, CloudKitty niche — `cost: null` is the
  default response; operator-supplied price map is the portable path.
  Boot-from-volume is the AH default (unlocks Cinder snapshot/restore
  - live migration). Mocking is the **richest in the campaign**:
    DevStack inside Incus with nested KVM (~8 GB RAM, ~40 GB disk, ~30
    min first boot, ~3 min per battery) is the CV12 primary integration
    backend; cassette-based `responses`/`vcr.py` for fast unit tests.
    Shell + `openstack` CLI v0 (~700–900 LoC), migration to a shared
    `ah-cloud-openstack-lib` Python package consumed by both
    `ah-cloud-openstack` and `ah-cloud-ovh`. **OpenStack is the only
    CV1–CV10 cloud where the official Python SDK is unambiguously the
    right runtime** (AWS/GCE/Azure/OCI all have strong Rust stories).
    Sequencing: CV44+ before OVH at CV52+ confirmed; **85% code-share
    with OVH re-confirmed**, with OVH's remaining ~15% being three-token
    signing (~150 LoC), bootstrap TUI (~200 LoC), `GET /cloud/price`
    (~50 LoC), and wrapper niceties.
- **Protocol issues raised** — all CV1 issues apply (no async event
  channel, narrow console field, `snapshot_vm`/`snapshot_volume`
  split, exit-code-1 lumping, `attach_disk.mount_path` polymorphism).
  OpenStack-specific additions (five — small count because OpenStack
  is the _prototype_ several prior items copied; distinctiveness is
  intra-cloud variance, not new capability surface):
  1. **OS-1 (shared-secret in-VM auth)**: restates HC-1 / OVH-1 — no
     cloud-signed in-VM identity (Nova metadata mints neither JWTs nor
     X.509). Cross-cuts CV5, CV6, CV7, CV10.
  2. **OS-2 (`achieved_enforcement: heat_stack`)**: extends KS-3
     (`cluster_cronjob`). When Heat is present, AH packages the
     session as a Heat stack with a wall-clock-alarm-triggered
     auto-delete; cascades the entire session's resources. Durability
     comparable to `cloud_delete` without cloud-side native TTL.
  3. **OS-3 (microversion-pinning probe)**: strong extension of KS-9.
     The `probe` op should accept an optional target microversion and
     return a `(snapshot, microversion)` tuple, re-probable at lower
     microversion to widen compatibility. Same shape will help any
     multi-version REST cloud — not OpenStack-only.
  4. **OS-4 (AZ enters resource-scoping)**: Cinder volumes are
     project+AZ-scoped (attach fails on AZ mismatch); networks
     project+region; floating IPs project+network. The GCP-4 locality
     bundle should attach `availability_zone` as a **first-class**
     field. Cross-cuts CV1 (AWS AZ) and CV2 (GCE zone).
  5. **OS-5 (four-state image visibility)**: DO-4 captured "images
     are region-scoped"; OpenStack adds the `private | shared |
community | public` visibility axis. CV13's
     `build_image`/`publish_image` op needs a `visibility` enum;
     AWS/GCP/Azure map to a subset; OpenStack populates all four.
- **CV12 (Incus harness) notes**: DevStack-in-Incus is the flagship
  integration lane. Incus VM with `raw.qemu: "-cpu host"` (nested
  KVM), ~4 vCPU, ~8 GB RAM, ~40 GB disk; cloud-init installs `git` +
  Python, creates the `stack` user with passwordless sudo, writes
  `/opt/stack/local.conf` (admin/db/rabbit/service passwords + enabled
  services), clones `opendev.org/openstack/devstack`, runs
  `./stack.sh`. First boot ~30–45 min; cache the booted DevStack
  image as an Incus snapshot for re-use across runs (~3 min per
  subsequent provision-snapshot-restore-destroy battery). Heavier
  than CV9 Nomad (~2–3 GB) and CV8 KubeVirt (~3–5 GB) — **Apple
  Silicon and stock GH-Actions runners cannot host this lane**;
  Linux CI with nested KVM only. MicroStack (~4 GB RAM, snap-based,
  no Heat/Octavia by default) is the resource-constrained alternative;
  Kolla-Ansible all-in-one (~12 GB RAM) is useful for CV15 image-build
  pipeline testing.

## CV11 — Public-cloud mocking strategies — **Completed (2026-06-09)**

- **Deliverable**: `docs/research/Cloud-VM-Public-Cloud-Mocks.md` (~4007 words).
- **Summary**: Consolidates the §7 mocking sections from CV1–CV7 (the
  seven public clouds) into a single survey + recommendation matrix;
  local-cloud lanes (CV8 KubeVirt, CV9 Nomad, CV10 OpenStack) stay
  with CV12 Incus harness — different shape, "real software in a
  sandbox" not "fake HTTP API". **Three test workloads** justify
  mocking: contract tests (CV13) need determinism, crash-recovery
  (CV14) needs injectable partial-failures, unit loops need
  millisecond feedback; cost is a tertiary concern (Hetzner/OCI/DO/OVH
  cycles are sub-cent). **Eight workloads A–H** define coverage:
  A=happy-path, B=throttle/backoff, C=orphan-reap on capacity error,
  D=adapter-SIGKILL/daemon-reconcile (the binding constraint —
  requires out-of-process stateful mock), E=all-8-ops, F=error-class
  triggerability, G=`billing_seconds`, H=`achieved_enforcement`
  honesty. **Headline finding**: LocalStack Community is the **only**
  broad out-of-the-box Compute-API fake in the entire matrix, and it
  covers exactly one cloud (AWS); the other six fall back to a mix of
  partial community mocks (`hcloud-mock`, `godo` httptest mux),
  record-replay against published OpenAPI/SDK traffic, and Project
  Vera (multi-cloud Go emulator, single-maintainer, "best-effort"
  AWS/Azure, partial GCE). **Spec-driven mocks via Prism +
  middleware** are viable for the three clouds with clean OpenAPI
  (Hetzner, DO, partly OVH); AWS/GCE/Azure SDKs are too fragmented for
  this. **Real-cloud-with-cleanup is unusually cheap**: ~$50/month
  typical, ~$400/month worst-case across all seven clouds at 50
  cycles/day per cloud; OCI Always Free contributes $0; Hetzner at
  €0.001/cycle is below any mock-maintenance budget.
- **Recommended stacking matrix** (two layers per cloud — fast/cheap
  inner loop + slow/fidelity outer loop): **AWS** = LocalStack
  Community + moto (inner) / LocalStack Pro + real-cloud smoke (outer);
  **GCP** = `wiremock-rs`/`httpmock` cassettes + Vera secondary /
  real-cloud `e2-micro` smoke; **Azure** = cassettes (`responses` /
  VCR.py) / real-cloud `B1ls` smoke + Automation runbook cleanup;
  **Oracle** = `httpmock`/VCR.py cassettes for signing / **Always-Free
  real-cloud as default** (cheaper than any mock); **Hetzner** =
  `hcloud-mock` + custom cassettes / real-cloud every PR
  (€0.001/cycle); **OVH** = DevStack-in-Incus (shared with CV10) +
  cassettes for the wrapper / real-cloud `s1-2` smoke; **DO** =
  `godo` httptest mux + cassettes / real-cloud `s-1vcpu-512mb` smoke.
- **Cost-budget estimate** — per-cloud monthly alert/hard cap:
  AWS $50/$100, GCP $50/$100, Azure $50/$100, OCI $5/$20 (drift
  detector — Always Free should be $0), Hetzner €5/€15, OVH €5/€15,
  DO $20/$50, LocalStack Pro $30/seat/mo (one seat for the AWS
  adapter maintainer; CI uses Community). Typical aggregate
  $30–60/month; worst-case-all-caps-firing $400/month.
- **CI integration**: three nextest profiles — `default` (cassette
  backend, every commit, no Docker/network), `integration`
  (LocalStack Community / `hcloud-mock` / `godo` / DevStack-in-Incus,
  every PR), `real-cloud` (maintainer credentials,
  `workflow_dispatch`-gated). Seven `sweeper-{cloud}.yml`
  cron-`*/15min` workflows walk `list` + `destroy` against anything
  tagged `ah_managed=true` older than 2 h. Tag-by-CI-run-id +
  adapter-side teardown + sweeper + cloud-native TTL +
  PagerDuty-equivalent budget alarms = five-layer cleanup.
- **Open question flagged for spike before CV28+**: **LocalStack Pro
  free-tier limits + "Karpenter container-per-instance" AMI loading**.
  As of 2026-06, $30/seat/mo floor ($420/mo Team starter). Whether
  Karpenter mode loads arbitrary AMI artifacts (incl. AH's base
  image) or only LocalStack-curated bases determines whether AWS
  workload D runs on LocalStack Pro or falls back to real-cloud-only
  (+$20/month, no further complications). 1-day spike needed.
- **Other gaps**: spot-interruption-at-controlled-times (no tool
  stages this on cue — fix via transport-wrapper shim);
  eventually-consistent-read injection (each backend has its own
  knob, no uniform `inject-404-for-Ns`); request-counting quota
  injection (moto has it, `hcloud-mock` doesn't — ~2 weeks to unify);
  cross-AZ failure modes (only LocalStack Pro + real); OVH-4
  bootstrap-consent (no mock can fake browser click);
  authoritative-billing reconciliation (Hetzner HC-3 — manual
  quarterly maintainer check).
- **CV13 inputs**: contract battery needs a first-class
  `--backend={cassette|mock|real}` switch + workload A–H taxonomy;
  defaults are LocalStack for AWS, cassettes for GCP/Azure/OVH-wrapper,
  DevStack for OVH-OpenStack subset, `hcloud-mock` for Hetzner,
  `godo` mux for DO, "real" (Always Free) for OCI.
- **CV14 inputs**: workload D is the binding constraint — in-process
  mocks (moto, `godo` mux) cannot satisfy it; CV14 uses LocalStack
  for AWS, Vera for GCP/Azure (best available), `hcloud-mock
--state-file` for Hetzner; OCI's free tier covers it natively; OVH
  and DO use the local mock with a `wiremock`-injected `503` at
  request-N+1.
- **Suspect claim flagged**: **Project Vera 0.7.x** is described as
  Apache-2.0 multi-cloud (AWS+GCE+Azure) Go emulator with "91 GCE
  resource types"; the document admits single-maintainer, "best-effort
  AWS", and instructs "do not stake the GCE/Azure contract battery
  on Vera alone" — accurate hedge, but the existence of an
  Apache-2.0 GCE/Azure/AWS Compute emulator as of 2026-06 should be
  spot-validated before CV28+/CV32+/CV36+ commit to it as a secondary
  backend.

## CV12 — Incus integration test harness — **Completed (2026-06-10)**

- **Deliverable**: `docs/research/Cloud-VM-Incus-Test-Harness.md` (~3866 words).
- **Summary**: Final Phase-1 milestone. Designs the Incus-based
  integration test harness for the three local-cloud lanes
  (CV8 KubeVirt-on-k3s, CV9 Nomad, CV10 OpenStack/DevStack),
  consolidating the `§7 Mocking strategies / CV12 (Incus harness)`
  sub-sections of those three docs and pairing with CV11 (HTTP-API
  fakes for the seven public clouds) to close out the Phase-1
  test-strategy surface. Nine sections: rationale (Incus is the only
  mainstream orchestrator with nested-KVM as a first-class profile
  flag), capabilities map (profiles, image server, ZFS snapshots,
  `raw.qemu`, `security.nesting`, cgroup limits, bridge networking,
  cloud-init), per-adapter profiles (`ah-cv-k8s` ~3-5 GB / ~10 GB /
  ~3-5 min/cycle; `ah-cv-nomad` ~2-3 GB / ~5-8 GB / ~2 min/cycle;
  `ah-cv-openstack` ~8 GB / ~40 GB / ~30 min first boot then
  ~3 min/cycle), host requirements (Linux x86_64/ARM64 with
  `/dev/kvm`; ZFS for snapshots; ≥16 GB serial / ≥32 GB concurrent),
  CI integration (recommend `ubuntu-latest-nestedvirt` GA for K8s+Nomad
  - self-hosted Linux runner with persistent ZFS pool for OpenStack;
    pre-baked Incus VM images published to
    `ghcr.io/agent-harbor/incus-images/`), test workload pattern
    (snapshot-restore between tests as the second load-bearing
    optimisation alongside pre-baked images), local-dev workflow
    (Linux-native via `nix-shell -p incus zfs`; macOS/Windows have three
    options: push-to-CI, remote Linux dev box, or Orbstack/Lima/WSL2
    Linux microVM with TCG-emulated nested KVM), alternatives
    (DinD, VirtualBox, bare QEMU, Vagrant, libvirt directly, Firecracker
    directly, k3d/kind directly, systemd-nspawn — all rejected with
    reasons), roadmap (8 open questions seeded for Phase 2/3, headed by
    the macOS/Windows dev-loop spike).
- **CI runner recommendation**: adopt `ubuntu-latest-nestedvirt` once
  GA (target 2026-Q3) for K8s and Nomad lanes; keep a self-hosted
  Linux runner with persistent ZFS pool for the OpenStack lane so the
  post-`stack.sh` Incus snapshot can amortise across days; bridge with
  a single self-hosted runner serving all three lanes during the GA
  gap.
- **Top open question for Phase 2 (CV13)**: macOS/Windows contributor
  dev-loop. Recommend a 2-day spike on a `nix-shell -p
ah-cv-darwin-microvm` flake (Orbstack/Lima/WSL2-hosted Linux microVM
  with Incus + AH image cache preinstalled) before locking CV13's
  contract-battery driver design.
- **Closes Phase 1**: CV1-CV7 mapped the seven public clouds; CV8-CV10
  mapped the three local-cloud substrates; CV11 consolidated the
  public-cloud mock surface; CV12 (this doc) consolidated the
  local-cloud test-substrate surface. Phase 2 (CV13 protocol, CV14
  persistence, CV15 image distribution) ready to start with concrete
  test harnesses already specified.

# Phase 2 — Design (CV13–CV15)

## CV13 — Adapter protocol design — **Completed (2026-06-10)**

- **Spec deliverable**: `specs/Cloud-VM-Adapter-Protocol.md`
  (~3500 words + JSON-schema-style request/response shapes for every
  op + a per-research-item mapping table). Synthesises all 55
  numbered items from CV1–CV10 (CV1: 5, GCP: 5, AZ: 5, OCI: 5, HC: 3,
  OVH: 5, DO: 6, KS: 9, NM: 7, OS: 5) into a single versioned JSON
  protocol over stdin/stdout. Only deferral is **KS-1 streaming-mode
  `provision`** (event-stream variant) → protocol_version 2.
- **Crate deliverables**:
  - `crates/ah-cloud-adapter-proto/` — wire types + contract-test
    battery (`battery.rs`). Module layout: `version`, `provision`,
    `lifecycle`, `image`, `snapshot`, `restore`, `console`, `watch`,
    `error`, `capabilities`, `auth`, `locality`, `battery`.
    Top-level `Request` enum is `#[serde(tag = "op")]` so the JSON
    discriminator round-trips. 13 mandatory ops:
    `version`, `probe`, `provision`, `destroy`, `list`,
    `attach_disk`, `snapshot_volume`, `snapshot_vm`, `restore`,
    `get_console`, `watch_events`, `build_image`, `wait_operation`.
  - `crates/ah-cloud-adapter-noop/` — reference adapter
    (`ah-cloud-noop` binary) returning canned responses for every op.
- **Capability bits** (24): `ttl_enforcement`, `stop_pauses_billing`,
  `is_authoritative_cost`, `cost_api_available`,
  `snapshot_disrupts_uptime`, `snapshot_vm_destructive_only`,
  `in_place_restore`, `from_url`, `images_are_region_scoped`,
  `image_visibility_states`, `tag_query_max_predicates`,
  `metadata_exposes_tags`, `hot_plug_disk`, `in_vm_identity`,
  `bootstrap_requires_human_consent`, `auth_surfaces`,
  `network_kinds`, `session_group_destroy`, `async_supported_ops`,
  `watch_events_kinds`, `runtime_probed`, `per_driver_capabilities`,
  `microversion`, `ext`.
- **Error vocabulary** (17 canonical codes + `vendor_*` extension):
  `quota_exceeded`, `capacity_unavailable`, `auth_failed`,
  `permission_denied`, `not_found`, `conflict`, `transient`,
  `throttled`, `not_supported`, `network_kind_unsupported`,
  `not_supported_for_existing_vm`, `license_acceptance_required`,
  `protocol_error`, `protocol_version_unsupported`,
  `bootstrap_consent_required`, `adapter_misconfigured`,
  `internal_error`.
- **Verification (Deliverable 3 + tests)**:
  - 62 tests run via `cargo nextest run -p ah-cloud-adapter-proto -p
ah-cloud-adapter-noop --no-fail-fast` —
    **`Summary [0.852s] 62 tests run: 62 passed, 0 skipped`**.
  - 61 unit tests cover JSON round-trip for every request/response
    type, the `Request` discriminator, the error-code enum, all 8
    TTL enforcement values, all `NetworkSpec` variants, all `DiskSpec`
    variants, `RestoreResponse` for both `Vm` and `Disk` shapes,
    `Capabilities::noop` round-trip, and negative cases (empty
    request, unknown op).
  - 1 cross-crate integration test
    (`crates/ah-cloud-adapter-noop/tests/battery.rs`,
    `noop_adapter_passes_full_contract_battery`) spawns the
    `ah-cloud-noop` binary 14 times — once per canonical op plus a
    negative "unknown op → protocol_error" probe — and asserts every
    op-row passes (`ContractTestReport::all_passed`).
  - `pub fn contract_test_battery(adapter_binary: &Path) ->
ContractTestReport` is the public entry point CV14+/per-adapter
    M's will reuse.
- **Deferred**:
  - **KS-1 streaming `provision`** → protocol_version 2.
  - **`probe`-time auth-shape negotiation reuse** (caching the probe
    result across adapter invocations) → CV14 (lifecycle persistence
    is the natural owner of the probe cache).
  - **JSON-Schema-file artefacts** for downstream tooling
    (TypeScript clients, OpenAPI gateways): the Rust types are the
    source of truth; emitting JSON Schema is a CV15+ concern if/when
    a non-Rust adapter author needs it.

## CV14 — VM lifecycle persistence + crash recovery — **Completed (2026-06-10)**

- **Goal**: New SQLite tables `vm_provisioning_attempts` and
  `vm_lifecycle_events`. On every cloud-side mutation, AH writes a
  row BEFORE the API call and updates it AFTER. On daemon restart,
  AH walks unfinalized rows + reconciles with the adapter
  (`adapter list` op + `destroy` if orphan). **Applies to LOCAL VMs
  too** (Tart, Lima, etc.) — fixes the orphan-Tart-VM issue.
- **Schema** (migration `20260610000001_add_vm_lifecycle.up.sql`,
  schema version bumped 14 → 15):
  - `vm_provisioning_attempts` (12 cols): `attempt_id` (UUID PK),
    `adapter_name`, `started_at`, `finished_at`, `state`
    (`in_flight` | `success` | `failed` | `reconciled_orphan` |
    `reconciled_no_op`), `vm_id`, `session_id`, `request_json`,
    `response_json`, `error_code`, `error_message`, `reconciled_at`.
    Two indexes (`state`, `session_id`).
  - `vm_lifecycle_events` (8 cols): `event_id` (UUID PK),
    `attempt_id` (FK), `occurred_at`, `op`, `request_json`,
    `response_json`, `error_code`, `error_message`. One index
    (`attempt_id`).
- **Crates touched / added**:
  - `crates/ah-local-db/` — new `vm_lifecycle.rs` module
    (`VmLifecycleStore`, `VmProvisioningAttempt`,
    `VmLifecycleEvent`, `VmAttemptState`, plus
    `apply_cv14_schema` / `open_in_memory_cv14_only` test helpers);
    `schema.rs` bumped `SCHEMA_VERSION` + new
    `TABLE_VM_PROVISIONING_ATTEMPTS` / `TABLE_VM_LIFECYCLE_EVENTS`
    constants; `lib.rs` re-exports the new types.
  - `crates/ah-vm-lifecycle/` — **new crate**. `manager.rs`
    (`VmAdapter` trait + `VmLifecycleManager`), `reconcile.rs`
    (`reconcile_orphans` + `ReconciliationReport`),
    `local_orchestrator.rs` (`OrchestratorAdapter` wraps any
    `ah_vm::orchestrator::VmOrchestrator` so the persistence /
    reconciler path is the **same code path** for cloud and local
    backends — this is the orphan-Tart-VM fix), `noop.rs`
    (`InProcessNoopAdapter` for tests + dev). Depends on
    `ah-cloud-adapter-proto` (canonical error vocabulary),
    `ah-local-db`, `ah-vm`, `async-trait`, `chrono`, `serde`,
    `serde_json`, `sqlx`, `tokio`, `tracing`.
- **Op coverage**: `provision` (owns the attempt row), plus
  instrumented event-only ops `destroy`, `attach_disk`,
  `snapshot_volume`, `snapshot_vm`, `restore`. The non-mutating
  protocol ops (`version`, `probe`, `list`, `get_console`,
  `watch_events`, `wait_operation`) are not persisted — they have
  nothing to reconcile.
- **Local-VM scope (the orphan-Tart fix)**: the
  `OrchestratorAdapter` bridge IS wired up; tests assert it through
  a `MockOrchestrator`. The Tart-specific path that
  `crates/ah-cli/src/agent/start.rs::run_in_vm` currently uses is
  **not yet re-wired through the manager** — that rewrite is
  deferred to the M4 caller integration milestone so the persistence
  surface here can be reviewed independently. The bridge is ready;
  the call-site swap is the only thing left.
- **Verification**:
  - 11 tests:
    - `crates/ah-local-db/src/vm_lifecycle.rs` (5 unit tests on the
      store): `started_then_succeeded_round_trip`,
      `failure_records_error_code`, `list_in_flight_filters_state`,
      `mark_reconciled_sets_terminal_state`, `events_round_trip`.
    - `crates/ah-vm-lifecycle/tests/manager_and_reconcile.rs` (6
      integration tests on the manager + reconciler):
      `persistence_records_in_flight_before_call` (gates the noop
      adapter, observes the `in_flight` row mid-call, then releases
      it — proves the persistence ordering rule),
      `persistence_records_success_after_call`,
      `persistence_records_failure` (asserts the CV13 canonical
      error code `quota_exceeded` lands in the row),
      `reconciliation_destroys_orphan_after_crash` (seeds the noop's
      `list_by_tag` with a match, runs `reconcile_orphans`, asserts
      destroy was called and the row moved to `reconciled_orphan`),
      `reconciliation_marks_no_op_when_cloud_clean` (empty listing →
      `reconciled_no_op`),
      `local_backend_wrapped_by_manager_persists_too` (a
      `MockOrchestrator` wrapped in `OrchestratorAdapter` —
      persistence + reconciliation both work for the local path,
      proving the orphan-Tart-VM fix is in scope).
  - All tests use real SQLite (`open_in_memory_cv14_only`), real
    serde JSON round-trip, real `ah_cloud_adapter_proto::ErrorCode`.
  - `nix develop --command bash -c 'export AH_TEST_RESOURCE_GUARD=1;
cargo nextest run -p ah-vm-lifecycle -p ah-local-db
--no-fail-fast -E "package(ah-vm-lifecycle) | (package(ah-local-db)
& test(vm_lifecycle))"'` →
    **`Summary [0.196s] 11 tests run: 11 passed, 131 skipped`**.
- **Deferred** (intentionally):
  - **`run_vm_task` / `run_in_vm` rewrite** (the natural caller of
    the manager in `crates/ah-cli/src/agent/start.rs`) is left for
    Dev-VM-Sessions M4 (where the rest of the run-in-VM rewrite
    lives). The bridge crate is ready; only the call-site needs to
    switch from raw orchestrator calls to
    `VmLifecycleManager::provision/destroy`.
  - **Retry-with-backoff harness**: the reconciler leaves
    `in_flight` rows alone when an adapter `list` / `destroy`
    fails — the daemon caller is expected to re-invoke
    `reconcile_orphans` on a timer. The wrapping retry policy is
    out of scope for CV14 and will be the caller's responsibility
    once auto-daemonization (Auto-Daemonization.md) lands.
  - **Per-adapter wiring** (AWS, Hetzner, etc.) is the Phase 3
    per-adapter milestone work; `VmAdapter` exists now so each
    adapter just implements the trait.

## CV15 — Base-image distribution conventions — **Completed (2026-06-10)**

- **Goal**: Document how AH publishes per-cloud base images.
  Per-cloud image names follow `agent-harbor-base-<arch>-<version>`;
  publishing mechanism per cloud (AWS Marketplace listing, GCP custom
  image, KubeVirt OCI registry, etc.) documented. Goes in
  `metacraft/ah-vm-image-templates/docs/cloud-image-distribution.md`.

- **Deliverables (2026-06-10)**:
  - `specs/Cloud-VM-Base-Images.md` (NEW) — AH-side spec.
    Sections: (1) naming convention `agent-harbor-base-<arch>-<version>`
    uniform across clouds + family/alias semantics; (2) lifecycle
    with `edge`/`stable`/`lts` channels, supersession, deprecation,
    retention `N=3`; (3) base-image contents pinned to Layer 2 of
    `layered-image-architecture.md` (ah CLI, agent user, agentic
    toolchain via Nix profile, ZFS userland, macOS-only FSKit
    extension); (4) per-cloud distribution table for all 10 clouds
    covering storage primitive, publishing tool, discovery mechanism,
    cross-region replication, sharing model; (5) `build_image` op
    contract with three usage patterns (URL-import / per-tenant
    helper / pre-published only); (6) canonical OCI fallback at
    `ghcr.io/agent-harbor/cloud-vm-base-<arch>:<version>`; (7) per-cloud
    publishing pipeline skeleton; (8) multi-region defaults per cloud;
    (9) cost-accounting model (per-GB-mo storage figures × top-3
    regions); (10) future work (per-PR images, signing, attestation).
  - `metacraft/ah-vm-image-templates/docs/cloud-image-distribution.md`
    (NEW) — metacraft-side counterpart. Sections: (1) pipeline
    overview + new `scripts/cloud-publish/` layout; (2) per-cloud
    script template with uniform inputs/outputs/failure-modes; (3)
    credentials handling in CI (GitHub Actions secrets per cloud +
    sops for self-hosted forks); (4) release-cadence integration
    (tag-triggered fan-out, partial-success allowed, rollback via
    alias re-pointing); (5) local-dev `make cloud-publish CLOUD=…
LOCAL_AH_VERSION=…` flow with four guard-rails (local- prefix,
    no alias promote, no retention sweep, `ah-channel=local`).

- **Cross-cloud distribution challenges surfaced**:
  1. **No uniform sharing model.** Hetzner has _no_ cross-tenant
     image sharing at all — every user account must re-import via
     `hcloud-upload-image`. AWS/GCP/Azure/OCI all have public
     visibility but with different RBAC. K8s and Nomad need none of
     this (public registry/CDN handles it). The §6 OCI fallback is
     the great unifier: every cloud either consumes it directly
     (K8s, Nomad) or has a per-tenant import path that pulls from it
     (Hetzner, OVH, DO).
  2. **Marketplace listings have non-trivial onboarding.** AWS,
     Azure, GCP, OCI marketplaces all require seller accounts +
     listing review. Deferred to Phase 4; Phase 3 uses community
     AMIs / shared Image Families / per-account custom-image upload.
  3. **Per-region cost asymmetry.** GCP images are global (no
     per-region cost); AWS/Azure/OCI bill per-region; Hetzner and OVH
     bill per-tenant (so AH pays nothing — the user pays). The cost
     report has to surface both AH-side aggregate cost and per-tenant
     cost separately. Solved via `is_authoritative_cost` field on the
     `probe` op response.

- **Open questions surfaced for Phase 3 (CV16+)**:
  - How does the in-VM `ah-agent` perform content-attestation against
    the cloud-side manifest, given that each cloud surfaces image
    metadata differently? (CV15 specifies the manifest format; the
    verification protocol is a Phase 3 per-adapter design.)
  - Should the `build_image` op's `replicate_to_regions` block until
    replication completes, or return immediately with `replicated_to:
[]` and surface progress via `watch_events`? Default chosen here
    is "block until complete" but AWS's per-region copy can take
    10–30 minutes — may need an async variant via `wait_operation`.
  - When `cloud-publish/<cloud>.sh` returns exit code 4 (partial:
    upload OK, replication or alias-promote failed), should the alias
    remain at the previous version? CV15 says yes; per-adapter teams
    in CV16+ may need to revisit if a cloud's replication is so
    chronically flaky that the policy forces stale aliases.

- **No code/test deliverables.** This is a docs-only milestone.
  Phase 3 per-adapter milestones (CV16+) will implement
  `scripts/cloud-publish/<cloud>.sh` against each cloud's API.

# Phase 3 — Per-adapter implementation (CV16+)

Each adapter gets its own milestone-set: implementation spec →
adapter binary → base-image recipe → publishing pipeline →
integration verification. Numbering allocated when Phase 2 ships.

Tentative order of implementation (prioritizing the highest-value
combinations first):

| Order | Adapter                   | Notes                                                                               |
| ----- | ------------------------- | ----------------------------------------------------------------------------------- |
| CV16+ | **Hetzner**               | Simplest public cloud API; no marketplace overhead; good first public-cloud target. |
| CV20+ | **Kubernetes (KubeVirt)** | Highest leverage for self-hosted users; can be tested with Incus.                   |
| CV24+ | **DigitalOcean**          | Simple API, well-documented.                                                        |
| CV28+ | **AWS**                   | Highest market share; most complex auth + image flow.                               |
| CV32+ | **GCP**                   | Second-highest market share.                                                        |
| CV36+ | **Azure**                 | Third public-cloud target.                                                          |
| CV40+ | **Nomad**                 | Self-hosted alternative.                                                            |
| CV44+ | **OpenStack**             | Larger surface than Kubernetes but well-specified.                                  |
| CV48+ | **Oracle**                | Smaller market but free-tier is attractive.                                         |
| CV52+ | **OVH**                   | Public-cloud is OpenStack-based; share code with CV44.                              |


---

Archived milestone status record. See the [Org successor](../../../milestones/Cloud-VM-Adapter-Protocol.milestones.org) and the [migration inventory](README.md).
