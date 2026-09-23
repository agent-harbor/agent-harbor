<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — Hetzner Cloud research
status: Draft, Research
milestone: CV5
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **Hetzner Cloud** (`hcloud` product line — not
Hetzner Robot dedicated servers). Feeds CV13 (adapter protocol) and the
eventual Hetzner implementation (CV16+ — currently the **first**
scheduled per-adapter milestone). Mirrors
[Cloud-VM-AWS.md](Cloud-VM-AWS.md), [Cloud-VM-GCP.md](Cloud-VM-GCP.md),
[Cloud-VM-Azure.md](Cloud-VM-Azure.md), and
[Cloud-VM-Oracle.md](Cloud-VM-Oracle.md) for direct comparison.

Versions referenced (mid-2026): `hcloud` CLI 1.55.x, `hcloud-go` 2.x,
`hcloud-python` 2.x, community `hcloud-rust` 0.21.x, OpenAPI spec at
`docs.hetzner.cloud/spec.yml`. One global endpoint:
`https://api.hetzner.cloud/v1`.

**Headline contrast with CV1–CV4.** Hetzner Cloud has by a wide margin
**the smallest API surface of the five clouds covered so far**: one
product, one auth shape, one billing model, one global endpoint, no
marketplace, no IAM hierarchy, no spot tier. Many sections below are
deliberately shorter than the AWS/Azure equivalents because Hetzner
intentionally has no analog of the corresponding feature — **absences
are flagged explicitly** so CV13 does not waste capability bits on
knobs Hetzner cannot honour.

## 1. Hetzner Cloud server lifecycle

### 1.1 `POST /v1/servers` — the provisioning call

The Hetzner Cloud API is a **plain REST API documented by a single
OpenAPI spec** at `https://docs.hetzner.cloud/spec.yml`; no signed-
request envelopes, no work-request handles, no LRO headers. Server
creation is one
[`POST /v1/servers`](https://docs.hetzner.cloud/#servers-create-a-server)
call. Fields the AH adapter needs:

| Field                                                 | Required    | Notes for AH                                                                                                                                            |
| ----------------------------------------------------- | ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `name`                                                | yes         | DNS-valid, project-unique. AH uses `ah-<session_id>-<short_uuid>`.                                                                                      |
| `server_type`                                         | yes         | Name or numeric id. `small → cx22`, `medium → cpx21`, `arm-small → cax11`, `dedicated → ccx13`.                                                         |
| `image`                                               | yes         | Name (`ubuntu-24.04`) for system images, or numeric id for tenant snapshots/backups.                                                                    |
| `location` / `datacenter`                             | no (one of) | `fsn1`, `nbg1`, `hel1`, `ash`, `hil`, `sin`. AH default `fsn1`.                                                                                         |
| `ssh_keys`                                            | no          | Array of **Hetzner-side SSH-key resource ids** — keys must be uploaded via `POST /v1/ssh_keys` _before_ server create (no inline pubkey field; see §9). |
| `user_data`                                           | no          | Plain cloud-init (not base64); ~32 KB after gzip. Drops AH host pubkey, sets `AH_DAEMON_URL`, starts in-VM `ah agent` reverse tunnel.                   |
| `labels`                                              | no          | `Map<String,String>`, ~64 max. AH writes `ah/session_id`, `ah/managed=true`, `ah/ttl_at`.                                                               |
| `public_net`                                          | no          | `{enable_ipv4, enable_ipv6, ipv4, ipv6}`. **IPv4 costs €0.50/mo extra**; AH may set `enable_ipv4: false` if the host is dual-stack.                     |
| `firewalls`                                           | no          | AH default: no ingress (reverse-SSH); outbound open by default.                                                                                         |
| `volumes`, `networks`, `placement_group`, `automount` | no          | Standard attachments; `automount: false` because the in-VM agent mounts.                                                                                |

References:
[`POST /v1/servers`](https://docs.hetzner.cloud/#servers-create-a-server),
[`hcloud-go` ServerClient.Create](https://pkg.go.dev/github.com/hetznercloud/hcloud-go/v2/hcloud#ServerClient.Create),
[`hcloud-python` servers.create](https://hcloud-python.readthedocs.io/en/stable/api.clients.servers.html).

```bash
hcloud server create \
  --name ah-s42-7f3a --type cx22 --image ubuntu-24.04 --location fsn1 \
  --ssh-key ah-host --user-data-from-file cloud-init.yml \
  --label ah/session_id=s-42 --label ah/managed=true \
  --label ah/ttl_at=2026-06-10T01:00Z \
  --without-ipv4    # rely on IPv6 outbound; saves €0.50/mo
```

The response embeds an `action` object the client polls directly via
[`GET /v1/actions/{id}`](https://docs.hetzner.cloud/#actions-get-an-action).
No opaque LRO header layer.

### 1.2 State machine and waiters

```
initializing → running ⇄ stopping ⇄ off ⇄ starting
                          ↘ rebuilding ↘ migrating ↘ deleting ↘ unknown
```

The **shallowest state graph** in CV1–CV5: no AWS pending/running/
status-ok split, no Azure provisioning-vs-power two-axis model, no
OCI/GCE work-request layer. Poll `GET /v1/servers/{id}` until
`status == "running"`.

`Action` objects carry `status: running → success | error` plus
`progress: 0–100`. SDKs ship waiters (`hcloud-go`
`Client.Action.WaitFor`, `hcloud-python` `action.wait_until_finished()`).

### 1.3 Stop semantics

`actions/{shutdown|poweroff|reset|poweron|reboot}` and
`DELETE /v1/servers/{id}`. **Critical billing trap**: a stopped Hetzner
server **continues to accrue the full hourly rate** because the CPU/RAM
reservation is held in the DC. There is **no "pause billing" state** —
this is the OCI/GCE-stop trap _without_ the GCE/OCI cure.

The right AH default at session end is therefore `DELETE`, not
`actions/shutdown`. A `stop` op should be a narrow affordance only, and
CV13 must surface a per-cloud `stop_pauses_billing: false` bit so the
daemon does not silently degrade UX on Hetzner (captured as HC-2).

### 1.4 TTL / auto-termination

**Hetzner has no native delete-after-N-hours mechanism.** No
`maxRunDuration`, no Auto-shutdown, no Resource Scheduler, no scheduled
events. Two options:

1. **In-VM `shutdown -h +N`** plus a self-delete callback (in-VM
   `curl -X DELETE` with a scoped token, or via the daemon).
2. **Host-side reaper** scanning `ah/ttl_at < now` and issuing `DELETE`.

There is **no cloud-enforced path**. Per AZ-1/OCI-1,
`achieved_enforcement` ∈ `{in_vm, daemon_reaper}`, never
`cloud_delete`/`cloud_deallocate`. And per §1.3, `cloud_deallocate`
would not save money even if it existed.

## 2. Image build and distribution

### 2.1 Snapshot from a running server

The only path from a configured server to a reusable image is
[`POST /v1/servers/{id}/actions/create_image`](https://docs.hetzner.cloud/#server-actions-create-image-from-a-server)
with `type=snapshot`:

```bash
hcloud server create-image --type snapshot \
  --description "ah-base-x86_64-20260609" \
  --label ah/image-channel=stable ah-builder
```

- `type=snapshot`: tenant-private, persistent until explicitly deleted,
  per-GB-month storage (€0.012/GB/mo).
- `type=backup`: only with the +20% Backup feature enabled on the
  source; auto-rotated to 7 most recent. Not the AH primary path.

Server enters `off` briefly during capture (~30–120 s). The recommended
AH base-image build loop is upstream image → cloud-init/Ansible
provisioner → `create-image` → `server delete`. The community
[Packer hcloud builder](https://developer.hashicorp.com/packer/integrations/hetznercloud/hcloud)
automates this and is the closest analog of CV1's `amazon-ebs` builder.

### 2.2 Custom image upload (no native API)

Hetzner Cloud has **no `POST /v1/images` from-blob endpoint**. Custom
OS-image upload requires the community tool
[`hcloud-upload-image`](https://github.com/apricote/hcloud-upload-image)
(boots a rescue helper, `dd`s a remote raw image, snapshots, deletes
helper). ~3–5 min, ~€0.001. Functional but not first-party — supply-
chain consideration for AH base-image publishing (CV15).

### 2.3 Distribution — no marketplace

**Hetzner Cloud has no marketplace.** No AWS Marketplace, GCP
Marketplace, Azure Compute Gallery, OCI Marketplace, or DigitalOcean
Marketplace analog. The image surface is:

- **Hetzner-curated public images** (`ubuntu-*`, `debian-*`, etc.) and
  **app images** (`docker-ce`, `gitlab-ce`, etc.) — closed to tenants.
- **Tenant snapshots and backups** — **project-private**, with **no
  `shared=public` flag**, no cross-project sharing API, no analog of
  EC2 `ModifyImageAttribute --launch-permission`.

This is a real constraint for AH base-image publishing. Realistic
options for CV15:

1. **Per-project import** via `hcloud-upload-image` from an
   AH-hosted raw `.qcow2`. ~5 min, ~€0.001. **Recommended.**
2. **Per-project Packer build**. Slightly faster than (1) but requires
   Packer locally.
3. **Boot upstream + cloud-init** to pull `ah` from the AH release
   server. Simplest, ~2 min cold start vs ~30 s for a pre-baked
   snapshot. Right default for the _first_ AH-on-Hetzner experience.

Snapshots persist independently of source server (CV1-AMI-like, not
CV3-managed-image-like) and have their own per-GB-month cost.

## 3. In-VM metadata service

Hetzner exposes
[link-local metadata](https://docs.hetzner.cloud/cloud/servers/cloud-init/#metadata-service)
at `http://169.254.169.254/hetzner/v1/metadata`. **No auth header
required** — unlike AWS (PUT-token), GCE (`Metadata-Flavor: Google`),
Azure (`Metadata: true`), OCI (`Authorization: Bearer Oracle`). Plain
GET, plain response. SSRF mitigation is firewall-side only.

Endpoints the in-VM AH agent reads:

```
GET /hetzner/v1/metadata/instance-id       # numeric id
GET /hetzner/v1/metadata/hostname          # server name
GET /hetzner/v1/metadata/public-ipv4
GET /hetzner/v1/metadata/region            # location, e.g. "fsn1"
GET /hetzner/v1/metadata/availability-zone # datacenter
GET /hetzner/v1/metadata/private-networks  # JSON array
GET /hetzner/v1/metadata/public-keys       # SSH pubkeys from create
```

Labels are **not** exposed via metadata (vs AWS `instance/tags/`); the
`ah/session_id` correlation must be plumbed via `user_data`.

**No native identity-token endpoint.** GCE has
`service-accounts/default/identity?audience=…`, Azure has the OAuth2
managed-identity endpoint, AWS has STS via IMDS, OCI has the X.509
cert chain at `/opc/v2/identity/cert.pem`. **Hetzner has none of
these.** The in-VM-agent → daemon handshake must fall back to a
per-session shared secret. Captured as HC-1.

## 4. Authentication models for the adapter binary

**Hetzner Cloud has exactly one auth shape: a project-scoped API
token.** Created in the Cloud Console (Project → Security → API
tokens) with scope `read` or `read & write`. 64-char hex; presented as
`Authorization: Bearer <token>`. **No federation, no SSO, no OIDC, no
IAM Identity Center analog, no service-principal-with-certificate, no
workload-identity-federation, no impersonation, no role-assumption,
no per-resource conditions, no tag-based scoping.** A Hetzner project
is just a billing/resource boundary owned by a single account; the
only programmatic-access primitive is an API token. Stored in
`HCLOUD_TOKEN` env.

### Recommended profile for AH

1. **One read-write API token per project**, stored in `HCLOUD_TOKEN`.
2. **Tag-based naming discipline** to compensate for the lack of
   resource-scoped IAM: every AH resource carries `ah/managed=true`;
   the adapter refuses to operate on any resource lacking that label;
   the daemon reaper filters all destructive sweeps by label. This is
   **discipline, not enforcement** — a compromised token blows away the
   whole project — so the guidance is "use a dedicated Hetzner Cloud
   project for AH, not your main project".
3. **Per-CI read-only tokens** for smoke tests that only need
   `list`/`get`.

Auth-surface comparison:

| Cloud             | Auth shapes | Granularity                                | Federation |
| ----------------- | ----------- | ------------------------------------------ | ---------- |
| AWS (CV1)         | 4           | Per-action × per-resource × tag conditions | Full       |
| GCP (CV2)         | 4           | Per-method × per-resource IAM              | Full       |
| Azure (CV3)       | 5           | Per-action × per-RG via custom roles       | Full       |
| OCI (CV4)         | 4           | Per-verb × per-compartment policy DSL      | Partial    |
| **Hetzner (CV5)** | **1**       | **read vs read-write, per-project**        | **None**   |

This is **by far the simplest auth model in the campaign**. The adapter
has no profile-discovery, no credential chain, no token refresh, no
consent UX — read `HCLOUD_TOKEN` and make Bearer-authenticated calls.

## 5. Cost signals

### 5.1 Pricing — per-hour with monthly cap

Hetzner has **the simplest and most user-friendly cost model in the
set**:

- **Per-hour billing** rounded up (partial hour = full hour).
- **Monthly cap.** Every server type has a published **fixed monthly
  maximum**; once cumulative hourly billing reaches it, additional
  hours that month are free. **You cannot be surprised by a bill
  larger than `(monthly_cap × resource_count × months)`** — a property
  no other cloud in the set offers.
- **Flat globally per resource type** for cloud servers (modulo
  primary-IPv4 surcharges in `ash`/`sin`).
- **Extra-traffic** beyond included monthly allowance (20 TB on x86
  EU, 1 TB on `ash`/`hil`/`sin`).

The AH adapter can therefore quote a **hard upper bound** on session
cost — not an estimate:

```
session_max_cost = min(ceil(ttl_seconds / 3600) * hourly_rate, monthly_rate)
                 + snapshot_storage_gb_mo * 0.012
                 + extra_egress_tb * 1.00   # if applicable
```

### 5.2 Pricing API

[`GET /v1/pricing`](https://docs.hetzner.cloud/#pricing-get-all-prices)
returns the **entire catalog** in one ~20 KB response: server types
(per location), IPs, volumes, snapshots, images, traffic, load
balancers, floating IPs. Every price is `{net, gross}` Euro strings
(German VAT). Cache hours, refresh daily.

```bash
curl -sH "Authorization: Bearer $HCLOUD_TOKEN" \
  https://api.hetzner.cloud/v1/pricing | jq '.pricing.server_types[] | select(.name=="cx22")'
```

### 5.3 No historical / actual-cost API

There is **no Cost-Explorer-style historical analysis API**. Actual
billing is visible only in the Console (Billing → Invoices) and the
monthly PDF/CSV. No equivalent of AWS Cost Explorer, GCP BigQuery
billing export, Azure Cost Management, or OCI Cost Analysis.

For AH:

- At provision: report the **exact** hourly rate and **exact** monthly
  cap from the cached pricing response. No "estimated" caveats.
- At destroy: `billing_hours = ceil((destroyed_at - created_at)/3600);
billing_cost = min(billing_hours * hourly_rate, monthly_rate)`. **The
  adapter's figure is authoritative**; there is no later-arriving
  reconciliation delta, unlike CV1–CV4. Captured as HC-3.

## 6. Snapshot + restore

### 6.1 Snapshot semantics

Per §2.1: snapshot is always **whole-server**. **Volume snapshots are
not a Hetzner Cloud product** as of 2026-06 (roadmap, not GA);
`snapshot_volume` returns `not_supported`. Snapshots are persistent
(not auto-deleted with source), project-private (§2.3), per-GB-month
priced.

### 6.2 Restore

`POST /v1/servers` with `image: <snapshot-id>` creates a new server
(snapshots and images are the same resource type). For **in-place**
restore,
[`POST /v1/servers/{id}/actions/rebuild`](https://docs.hetzner.cloud/#server-actions-rebuild-a-server-from-an-image)
rebuilds the existing server from a chosen image, preserving id, IPs,
and attached resources but wiping the disk. This **matches the AZ-2
in-place-restore shape** — Hetzner is the second cloud after Azure
with a clean in-place restore. The protocol op `restore` with
`target_vm_id` set maps to `rebuild`.

### 6.3 Lifecycle policies

**No native snapshot lifecycle policy** (no DLM, no Azure Backup
retention, no OCI volume backup policy). AH reaps aged snapshots in
the daemon reaper: tag at create with `ah/expire_after=<ISO>`; sweep
by label.

## 7. Mocking strategies (cross-reference CV11)

**No first-party Compute emulator.** Community
[`hcloud-mock`](https://github.com/dvob/hcloud-mock) (Go) covers the
lifecycle ops but is single-maintainer and partial.

The API is **well-documented by a public OpenAPI spec** at
`docs.hetzner.cloud/spec.yml` (~4–5k lines total; the Servers resource
is ~600). A custom mock built with `wiremock`/`httpmock`/`responses`/
`VCR.py` against the spec is **tractable** — closer to the CV3 story
(record-replay) than CV1 (LocalStack).

Recommendation:

1. **Custom httpmock fixtures** for unit tests. Capture once with
   `HCLOUD_DEBUG=1`; replay. Code-generate response stubs from the
   OpenAPI spec.
2. **`hcloud-mock` as a smoke-test backend** for round-trip protocol
   tests.
3. **Real-cloud testing is unusually cheap**: `cx22` is **€0.0061/hour
   including IPv4**. A full CI integration run (create → snapshot →
   restore → delete) costs **under €0.001**. This is the **most cost-
   effective real-cloud CI lane in CV1–CV5** — a strict reversal of
   CV1 (LocalStack is the cheap path) and a milder version of CV4 (OCI
   Always Free).

The right CV5 default is **real-cloud CI every PR**, scoped to a
dedicated `fsn1` project tagged `ah/test=true`, with a daemon-side
reaper sweeping anything alive after 1 h. Total spend is on the order
of euros per month even at high merge velocity.

## 8. Adapter binary candidate technologies

| Tech                                                                                   | Pros                                                                                                                    | Cons                                                                    |
| -------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| **Rust + community [`hcloud-rust`](https://github.com/HenningHolmDE/hcloud-rust)**     | Single static binary; OpenAPI-codegen so coverage is mechanical.                                                        | Community-maintained, no SLA, 0.x breaking changes, lags spec by weeks. |
| **Rust + custom thin client**                                                          | Trivial — plain REST + Bearer + JSON; ~500 lines covers AH needs. Zero supply-chain risk.                               | Adapter author maintains wire types.                                    |
| **Go + official [`hcloud-go`](https://github.com/hetznercloud/hcloud-go)**             | First-party, used by Hetzner's own CLI/Terraform provider/k8s CCM.                                                      | Adds a Go toolchain to AH release pipeline.                             |
| **Python + official [`hcloud-python`](https://github.com/hetznercloud/hcloud-python)** | First-party, tiny, easy to `shiv`/PyInstaller.                                                                          | Requires Python on every workstation.                                   |
| **Shell + official `hcloud` CLI**                                                      | First-party Go binary, ~20 MB, every op is a CLI command. **Fast and reliable** — "the API made executable". `-o json`. | Per-call ~80–150 ms overhead.                                           |

### Recommendation

**For the first-pass CV16+ adapter, use the official `hcloud` CLI in
a shell-script (or thin Rust wrapper) adapter.** Rationale:

- The CLI is **first-party**; it's what Hetzner itself ships and uses.
- The API is small enough that CLI surface covers AH needs without
  gaps (the surface-lag problem that ruled out the OCI CLI for CV4
  does not exist here).
- ~100 ms cold start per op disappears in the ~5–10 s Hetzner
  provision time.
- Keeps the CV16 adapter ~300–500 lines of orchestration; gets us to a
  working public-cloud adapter faster than the CV28+ AWS adapter ever
  will.

**For the stabilised adapter, migrate to Rust + `hcloud-rust`** for
binary parity with the other adapters and to remove the runtime CLI
dependency. The migration is small precisely because the API surface
is small.

This is the **only one of CV1–CV5 where the CLI-first answer is
recommended** — CV1/CV2/CV3 picked Rust SDK, CV4 picked Python SDK;
CV5 picks the CLI for the v0 adapter.

## 9. Common gotchas

- **No spot/preemptible tier.** Every server is on-demand. No
  `MarketType=spot`, no `provisioning_model=SPOT`, no preemptible. The
  silver lining: **no spot interruption** to handle — CV1 §1.4 / GCE
  Spot 30-second-notice machinery is unnecessary.
- **No auto-scaling groups, no instance pools, no managed instance
  groups, no fleets.** Each server is standalone. AH's single-VM
  per-session model fits exactly.
- **No multi-AZ failover.** A datacenter is the failure unit; no
  multi-AZ load balancer, no cross-DC implicit redundancy.
- **Rate limit: 3600 requests per hour per token.** Returned as `429`
  with `RateLimit-*` headers. Compared to AWS, GCE, Azure this is
  **very low** — ~1 req/s sustained. The adapter must avoid chatty
  polling: poll `actions/{id}` at 1 Hz, not 10 Hz; rely on SDK
  long-poll waiters.
- **SSH keys are Hetzner-side resources.** Unlike AWS, GCE, Azure, OCI
  (all of which accept inline pubkeys or metadata), **Hetzner requires
  `POST /v1/ssh_keys` first**. The adapter does a one-time upload of
  the AH host pubkey and caches the returned id (or uploads every
  `provision` and relies on name-dedup returning 409 with the existing
  id).
- **Names must be DNS-valid and project-unique.** AH's
  `ah-<session_id>-<short_uuid>` scheme satisfies both.
- **Labels** use Kubernetes-style validation: key is a DNS subdomain
  (with optional `prefix/name`), value ≤63 chars. **Label keys cannot
  contain `:`** — `ah:session_id` (AWS-style) is invalid; use
  `ah/session_id`.
- **Primary IPv4 charges accrue independently of server billing.**
  Delete the server but keep the IP and you keep paying. AH `destroy`
  must delete the primary IP too unless explicitly kept for affinity.
- **`Location` vs `Datacenter` distinction.** Location = city; DC =
  building. Most ops specify `location` only.
- **No global resource view in the Console.** Console is per-project.
  Multi-project AH operation does its own multi-token sweep.

## 10. Map to the AH adapter protocol

| AH op         | Hetzner API call(s)                                                                                                                                                                                                                                                                                                                                                        | Notes                                                                                                                                                                                                              |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `version`     | none                                                                                                                                                                                                                                                                                                                                                                       | Compiled-in `{adapter_name: "ah-cloud-hetzner", adapter_version: "0.1.0", protocol_version: 1}`.                                                                                                                   |
| `provision`   | If pubkey not uploaded: `POST /v1/ssh_keys` (or look up by fingerprint). → `POST /v1/servers` with name, type, image, location, ssh_keys, user_data, labels, optionally `enable_ipv4: false`. → Poll returned `action` via `GET /v1/actions/{id}` until `success`. → `GET /v1/servers/{id}` to read public/private IPs. → Register daemon-reaper entry from `ttl_seconds`. | Labels atomic at creation. `achieved_enforcement` is `"in_vm"` or `"daemon_reaper"` (HC-2); never `cloud_*`.                                                                                                       |
| `attach_disk` | If spec: `POST /v1/volumes` (location must match server). → Poll. → `POST /v1/volumes/{id}/actions/attach`. → Poll. → In-VM agent mounts `/dev/disk/by-id/scsi-0HC_Volume_<id>`.                                                                                                                                                                                           | Same CV1–CV4 gap: `mount_path` belongs to the in-VM agent. Hetzner volumes are **location-scoped**; protocol must surface or adapter must validate.                                                                |
| `snapshot`    | `POST /v1/servers/{id}/actions/create_image` with `type: "snapshot"`, `description`, `labels`. → Poll action. → Read `image_id` from action `resources`.                                                                                                                                                                                                                   | **Only `snapshot_vm` supported**; `snapshot_volume` returns `not_supported`. Non-destructive (server briefly `off`, then resumes).                                                                                 |
| `restore`     | New-server: `POST /v1/servers` with `image: <snapshot_id>`. In-place: `POST /v1/servers/{id}/actions/rebuild` with same. **Matches AZ-2 in-place-restore shape.**                                                                                                                                                                                                          | Two-shape response (`vm_id` new vs same `vm_id` in-place). Hetzner is the only cloud other than Azure with a clean in-place restore — a _single API call_, cleaner than Azure's three-step disk-swap.              |
| `destroy`     | `DELETE /v1/servers/{id}`. → If adapter created per-session primary IP: `DELETE /v1/primary_ips/{id}`. → If per-session volumes: `DELETE /v1/volumes/{id}`. `billing_hours = ceil((destroyed_at - created_at)/3600); billing_cost = min(billing_hours * hourly_rate, monthly_rate)`.                                                                                       | `force=false` refuses if label `ah/protected=true`. **No work-request to poll.** Billing figure is **authoritative** (HC-3).                                                                                       |
| `list`        | `GET /v1/servers?label_selector=ah/managed=true` (+ caller filters).                                                                                                                                                                                                                                                                                                       | Server-side label filtering **is** supported (vs OCI). Pagination via `page` + `per_page`.                                                                                                                         |
| `get_console` | `POST /v1/servers/{id}/actions/request_console` returns `{wss_url, password}` — a **WebSocket noVNC URL** with one-time password, 60-min lifetime. **No text endpoint, no screenshot endpoint.**                                                                                                                                                                           | Major gap: Hetzner consoles are **WebSocket VNC**, not SSH-tunneled (OCI) and not captured text (AWS). Populates `console_url` + `console_url_expires_at` + `console_password`. AZ-4 `expires_at` semantics apply. |

### Protocol gaps flagged

All five CV1 issues (no callback channel, narrow console field,
`snapshot` split, exit-code-1 lumping, `attach_disk.mount_path` +
`disk_ref` polymorphism + no `build_image`) apply, with Hetzner
specifics: no async event channel at all (poll only); console is
WebSocket-VNC; only `snapshot_vm` is supported.

GCP-1..GCP-5, AZ-1..AZ-5, OCI-1..OCI-5 cross-reference:

- **(GCP-1 cloud-enforced TTL)** **NO** — neither `cloud_delete` nor
  `cloud_deallocate`. `achieved_enforcement` ∈ `{in_vm, daemon_reaper,
none}`; HC-2 below adds that `cloud_deallocate` would not save money
  anyway.
- **(GCP-2 async-by-default)** Partial. Every mutation returns an
  `action`; the adapter chooses whether to wait. The
  `{operation_handle, wait_operation}` shape maps cleanly to Hetzner
  `action` id.
- **(GCP-3 OIDC in-VM identity)** **NO** — Hetzner has no identity
  endpoint (§3). Captured as HC-1.
- **(GCP-4 locality bundle)** Smaller than GCE's: `{location,
datacenter, network_id?}` suffices; no region/zone/subnet/compartment
  hierarchy.
- **(GCP-5 image-family vs concrete)** **No image families.** Hetzner
  public images use mutable names that resolve to "latest patched";
  tenant snapshots are numeric ids only. AH chooses name (drift) vs
  numeric id (reproducible).
- **(AZ-1 / OCI-1 TTL enforcement levels)** Hetzner is the floor:
  always `in_vm` or `daemon_reaper`.
- **(AZ-2 restore-into-existing-VM)** **YES, via `rebuild`** — second
  cloud after Azure to support it, cleaner (one API call).
- **(AZ-3 session group cascade)** **NO** native group-cascade
  primitive. Closest is **label-based sweep**: delete every resource
  with label `ah/session_group_id=<id>`. Adapter-side iteration, not a
  single API call.
- **(AZ-4 console artifacts with TTL)** YES — WebSocket URL has a
  60-minute TTL; `expires_at` is necessary.
- **(AZ-5 generalize-is-destructive)** **NO** — Hetzner snapshots are
  non-destructive. `snapshot_vm` cleanly answers `nondestructive`.
- **(OCI-2 percentComplete)** YES — Hetzner `action.progress: 0–100`
  is directly equivalent.
- **(OCI-3 console multi-shape)** YES — Hetzner populates only
  `console_url` + `console_url_expires_at` + `console_password`.
- **(OCI-4 X.509 in-VM identity)** **NO** — neither OIDC nor X.509.
  Fallback is per-session shared secret injected via `user_data`; the
  protocol's `auth.kind` needs a third value `shared_secret`, and
  Hetzner is the canonical setter (HC-1).
- **(OCI-5 compartment scope)** **NO** — no compartment-or-equivalent.
  A Hetzner project is the closest analog (per-token scope) but cannot
  be created from the API. `session_compartment_id` unsupported.

### Hetzner-specific protocol additions

- **(HC-1) No in-VM cloud-signed identity.** Hetzner metadata cannot
  mint a cloud-signed credential (§3). The protocol's in-VM-agent
  handshake needs `auth: {kind: "shared_secret", value: <opaque>}` as
  a documented fallback. Adapters that cannot produce a signed token
  (Hetzner today; likely DigitalOcean, OVH) set `auth.kind =
"shared_secret"` in `provision` so the daemon does not attempt
  cert/JWT validation. Cross-cuts CV6+CV7.
- **(HC-2) No cloud-side billing pause.** Stopping a Hetzner server
  does **not** pause billing (§1.3). The per-cloud capability report
  needs `stop_pauses_billing: bool`; Hetzner returns `false`. AWS,
  GCE, Azure (deallocate, not stop), OCI return `true`. The daemon
  uses this to avoid silently degrading UX.
- **(HC-3) Pricing is authoritative, not estimated.** Hetzner catalog
  price equals charged price (§5). The cost-report response needs an
  `is_authoritative: bool` bit, `true` for Hetzner, `false` for the
  four prior clouds. The daemon can skip the "reconcile later"
  background job for Hetzner sessions.

These three additions are the **only Hetzner-specific protocol items**
— a much shorter list than CV2 (5), CV3 (5), CV4 (5), reflecting that
Hetzner is mostly a **strict subset** of the prior clouds' capability
surfaces. The only "feature" it adds is billing simplicity (HC-3);
HC-1 and HC-2 are absences worth flagging.

## Conclusion: is Hetzner the right first implementation target?

The campaign spec puts Hetzner at **CV16+** as the first per-adapter
implementation. After this research, **that recommendation holds up
strongly**:

- **Smallest API surface** — adapter implementation is 5–10× smaller
  than AWS or Azure.
- **Simplest auth** — one env var, no profile discovery, no token
  refresh, no consent UX.
- **No marketplace overhead** — skips the CV15 base-image
  distribution complexity for AWS/GCP/Azure/OCI; per-project import
  via `hcloud-upload-image` or boot-upstream + cloud-init works.
- **Authoritative billing** — no cost-reconciliation UX needed.
- **Cheap real-cloud CI** — ~€0.001 per run; a full PR-gating
  real-cloud CI lane is affordable from day one.
- **In-place restore via `rebuild`** — validates the AZ-2 protocol
  shape on a second cloud, increasing confidence in CV13's design.
- **Few protocol additions (3 vs CV2/CV3/CV4's 5)** — most of the
  capability surface is "Hetzner doesn't have this", a useful forcing
  function for CV13 to ensure capability negotiation works for the
  lowest-capability adapter, not just the richest.

Two real risks:

1. **Rate limit (3600/h/token)** — a chatty CV14 reconciliation loop
   could exhaust the budget; mitigated by SDK long-poll waiters and
   bounded poll frequency.
2. **No identity-token endpoint (HC-1)** — the in-VM-agent → daemon
   handshake must support a shared-secret fallback before Hetzner
   ships. A CV13/CV14 dependency, not a CV16 blocker, but should be
   sequenced before Hetzner GA.

Neither is a show-stopper. **Recommendation: confirm Hetzner as the
CV16 first-implementation target.**

## Sources

API & SDKs:
[Hetzner Cloud API](https://docs.hetzner.cloud/),
[OpenAPI spec](https://docs.hetzner.cloud/spec.yml),
[`hcloud` CLI](https://github.com/hetznercloud/cli),
[`hcloud-go`](https://github.com/hetznercloud/hcloud-go),
[`hcloud-python`](https://github.com/hetznercloud/hcloud-python),
[`hcloud-rust` (community)](https://github.com/HenningHolmDE/hcloud-rust).
Lifecycle:
[create server](https://docs.hetzner.cloud/#servers-create-a-server),
[server actions](https://docs.hetzner.cloud/#server-actions),
[actions polling](https://docs.hetzner.cloud/#actions-get-an-action).
Images & snapshots:
[image types](https://docs.hetzner.cloud/#images),
[`create_image`](https://docs.hetzner.cloud/#server-actions-create-image-from-a-server),
[`rebuild`](https://docs.hetzner.cloud/#server-actions-rebuild-a-server-from-an-image),
[`hcloud-upload-image` (community)](https://github.com/apricote/hcloud-upload-image),
[Packer Hetzner Cloud plugin](https://developer.hashicorp.com/packer/integrations/hetznercloud/hcloud).
In-VM metadata:
[metadata service](https://docs.hetzner.cloud/cloud/servers/cloud-init/#metadata-service).
Auth:
[API tokens](https://docs.hetzner.cloud/#authentication).
Pricing:
[`/v1/pricing`](https://docs.hetzner.cloud/#pricing-get-all-prices),
[cloud pricing page](https://www.hetzner.com/cloud).
Mocking:
[`hcloud-mock` (community)](https://github.com/dvob/hcloud-mock),
[`wiremock`](https://docs.rs/wiremock),
[VCR.py](https://vcrpy.readthedocs.io).
Operational:
[rate limiting](https://docs.hetzner.cloud/#rate-limiting),
[labels](https://docs.hetzner.cloud/#labels),
[Backups feature](https://docs.hetzner.cloud/#servers-enable-and-configure-backups-for-a-server).
