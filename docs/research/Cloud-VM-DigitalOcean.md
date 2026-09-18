<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — DigitalOcean research
milestone: CV7
status: Draft, Research
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **DigitalOcean Droplets** plus the immediately
adjacent products that a VM adapter must touch (Volumes, Reserved IPs,
Spaces, Marketplace 1-Click apps). Feeds CV13 (adapter protocol) and
the eventual `ah-cloud-do` implementation. Mirrors
[Cloud-VM-AWS.md](Cloud-VM-AWS.md), [Cloud-VM-GCP.md](Cloud-VM-GCP.md),
[Cloud-VM-Azure.md](Cloud-VM-Azure.md),
[Cloud-VM-Oracle.md](Cloud-VM-Oracle.md),
[Cloud-VM-Hetzner.md](Cloud-VM-Hetzner.md), and
[Cloud-VM-OVH.md](Cloud-VM-OVH.md) for direct comparison.

Versions referenced (mid-2026): `doctl` 1.115.x, `godo` v2 (official
Go SDK), `pydo` 0.8.x (official Python SDK), community
[`digitalocean-rs`](https://github.com/pandaman64/digitalocean-rs)
0.4.x. One global API endpoint: `https://api.digitalocean.com/v2`.

**Headline contrast with CV1–CV6.** DigitalOcean sits between Hetzner
(the floor) and OCI/Azure on every axis: small API surface, single
global endpoint, one auth shape — but with a **first-party
marketplace**, a **first-party SDK ecosystem in three languages**
(Go, Python, JS), and a **first-party CLI (`doctl`) with zero spec
lag**. Product surface is ~30% larger than Hetzner, adapter LoC is
roughly the same because tooling is better. The closest sibling is
Hetzner; deviations are flagged inline so CV13 capability bits serve
both.

## 1. Droplet lifecycle

### 1.1 `POST /v2/droplets` — the provisioning call

The DigitalOcean API is a **plain JSON REST API documented by an
OpenAPI spec**; no signed-request envelopes (AWS), no work-request
handles (OCI), no LRO `Operation` resources (GCE/Azure). Droplet
creation is one
[`POST /v2/droplets`](https://docs.digitalocean.com/reference/api/api-reference/#operation/droplets_create)
call. Fields the AH adapter needs:

| Field                                                 | Required | Notes for AH                                                                                                                               |
| ----------------------------------------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `name`                                                | yes      | DNS-valid; account-uniqueness **not** enforced. AH uses `ah-<session_id>-<short_uuid>`.                                                    |
| `size`                                                | yes      | Slug: `s-1vcpu-2gb`, `s-2vcpu-4gb`, `c-2` (CPU-opt), `g-2vcpu-8gb` (general-purpose).                                                      |
| `image`                                               | yes      | Distribution slug (`ubuntu-24-04-x64`) or **numeric id** for snapshots/custom images/backups.                                              |
| `region`                                              | yes      | `nyc3`, `sfo3`, `ams3`, `fra1`, `lon1`, `sgp1`, `blr1`, `tor1`, `syd1`. Default `nyc3`.                                                    |
| `ssh_keys`                                            | no       | Array of **DO-side fingerprints or ids** — keys must be uploaded via `POST /v2/account/keys` first (no inline pubkey; §9).                 |
| `user_data`                                           | no       | Plain cloud-init (not base64); **64 KB limit**.                                                                                            |
| `tags`                                                | no       | `Array<String>`, ~32 max. **Flat strings, not key/value** (cf. Hetzner labels). AH writes `ah:session:<id>`, `ah:managed`, `ah:ttl:<iso>`. |
| `vpc_uuid`                                            | no       | Default VPC for region if omitted.                                                                                                         |
| `volumes`                                             | no       | Pre-created volume ids; same region required.                                                                                              |
| `backups`, `monitoring`, `ipv6`, `with_droplet_agent` | no       | Booleans. AH sets `ipv6: true`, others `false`.                                                                                            |

References:
[`POST /v2/droplets`](https://docs.digitalocean.com/reference/api/api-reference/#operation/droplets_create),
[`godo` DropletsService.Create](https://pkg.go.dev/github.com/digitalocean/godo#DropletsService),
[`pydo` droplets.create](https://pydo.readthedocs.io/en/latest/).

```bash
doctl compute droplet create ah-s42-7f3a \
  --size s-2vcpu-4gb --image ubuntu-24-04-x64 --region nyc3 \
  --ssh-keys aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99 \
  --user-data-file cloud-init.yml \
  --tag-names ah:session:s-42,ah:managed,ah:ttl:2026-06-10T01-00Z \
  --enable-ipv6 \
  --wait
```

The response embeds an `action` object the client polls via
[`GET /v2/actions/{id}`](https://docs.digitalocean.com/reference/api/api-reference/#operation/actions_get).
**Essentially identical to Hetzner's `action`** — same `status:
in-progress | completed | errored`, same shallow state graph, same
wait-on-id idiom. SDKs ship waiters (`godo` `client.WaitForActive`,
`pydo` `actions.get` polling helper).

### 1.2 State machine and waiters

```
new → active ⇄ off ⇄ archive
                 ↘ deleting → (gone)
```

The **second-shallowest state graph** in CV1–CV7 (only Hetzner is
simpler). Poll `GET /v2/droplets/{id}` until `status == "active"`.

### 1.3 Stop semantics — the DO billing trap

`actions/{shutdown|power_off|power_on|reboot|power_cycle}` and
`DELETE /v2/droplets/{id}`. **Critical billing trap, shared with
Hetzner**:

`power_off` (hard), `shutdown` (graceful), and even `archive` all
**continue billing in full** — disk reservation is held. **Only
`DELETE` stops billing.** No "stop and deallocate" verb (cf.
GCE/Azure/OCI cure). AH default at session end is `DELETE`, not
`shutdown`. `stop_pauses_billing: false` per HC-2 — captured as DO-2.

### 1.4 TTL / auto-termination

**No native delete-after-N-hours mechanism.** Same two options as
Hetzner: in-VM `shutdown -h +N` + self-delete callback, or host-side
reaper scanning `ah:ttl:<iso> < now` and issuing `DELETE`. Per
AZ-1/OCI-1, `achieved_enforcement` ∈ `{in_vm, daemon_reaper}`. Per
§1.3, `cloud_deallocate` would not save money even if it existed.

## 2. Image build and distribution

### 2.1 Snapshot from a running droplet

[`POST /v2/droplets/{id}/actions`](https://docs.digitalocean.com/reference/api/api-reference/#operation/dropletActions_post)
`type: "snapshot"`. Snapshots are tenant-private, persistent,
**$0.06/GB/mo** (5× Hetzner's €0.012). Droplet enters `off` during
capture (~60–180 s for a 25 GB disk). DO does **not** support
hot/live snapshots — stricter than Hetzner. Captured as DO-3 below.
Recommended build loop: upstream image → cloud-init/Ansible
provisioner → `snapshot` → `droplet delete`. Packer's
[`digitalocean` builder](https://developer.hashicorp.com/packer/integrations/digitalocean/digitalocean)
automates this; tier-1 community plugin maintained by HashiCorp.

### 2.2 Custom image upload from URL

Unlike Hetzner, DO has **native custom image upload**:
[`POST /v2/images`](https://docs.digitalocean.com/reference/api/api-reference/#operation/images_create_custom)
with `url`, `region`, `distribution`. DO downloads the image from the
URL (not a `dd` over SSH). Formats: `raw`, `qcow2`, `vhdx`, `vdi`,
`vmdk`. 5–15 min roundtrip. **Clear advantage over Hetzner**: AH can
host base images on Spaces (or any HTTPS endpoint) and DO pulls
them. No rescue-mode tricks, no community-tool supply-chain risk.
Captured as DO-4.

### 2.3 Distribution — the DO Marketplace (1-Click apps)

Unlike Hetzner, **DO has a first-party marketplace** (1-Click Apps):
~200 **free** images (LAMP, Docker, GitLab, etc.) selectable as
`image: <slug>`, plus **paid** partner apps. Tenant snapshots
**cannot** be self-published without a partner agreement, so the
Marketplace is **not** an open self-serve channel for AH. Realistic
CV15 options match Hetzner:

1. **Per-account custom image import** via §2.2 `POST /v2/images`.
   Cheaper UX than Hetzner (no rescue boot). **Recommended.**
2. **Per-account Packer build**.
3. **Boot upstream + cloud-init** to pull `ah` from a release server.
   Right default for the _first_ AH-on-DO experience.

### 2.4 Per-region image replication

Custom images and snapshots are **region-scoped at creation**.
Cross-region availability requires `POST /v2/images/{id}/actions`
`type: "transfer", region`. **Each region copy is a separate
per-GB-month charge.** More friction than Hetzner (project-scoped,
location-aware at boot), less than Azure Compute Gallery's
replication matrix. Captured as DO-5 (capability bit in §10).

## 3. In-VM metadata service

DO exposes
[link-local metadata](https://docs.digitalocean.com/reference/api/metadata-api/)
at `http://169.254.169.254/metadata/v1/`. **No auth header required**
— like Hetzner, unlike AWS/GCE/Azure/OCI. Plain GET, plain response;
SSRF mitigation is firewall-side only.

Endpoints the AH in-VM agent reads:

```
GET /metadata/v1/id                       # numeric droplet id
GET /metadata/v1/hostname                 # droplet name
GET /metadata/v1/user-data                # cloud-init payload
GET /metadata/v1/region                   # slug, e.g. "nyc3"
GET /metadata/v1/interfaces/public/0/ipv4/address
GET /metadata/v1/interfaces/private/0/ipv4/address
GET /metadata/v1/public-keys              # SSH pubkeys from create
GET /metadata/v1/dns/nameservers
GET /metadata/v1/tags                     # JSON array of strings
GET /metadata/v1.json                     # composite blob
```

Unlike Hetzner, **tags ARE exposed via metadata** at
`/metadata/v1/tags`. The in-VM agent can read its own
`ah:session:<id>` without parsing user-data. Captured as DO-6.

**No native identity-token endpoint** (vs GCE's
`service-accounts/.../identity`, Azure managed-identity, AWS STS via
IMDS, OCI X.509 chain). Same gap as Hetzner; the in-VM-agent →
daemon handshake falls back to per-session shared secret per HC-1.
DO is the second canonical setter.

## 4. Authentication models for the adapter binary

DO has **two auth shapes**:

1. **Personal Access Token (PAT)**. Scope `read` or `read+write`,
   account-wide. ~64-char hex; `Authorization: Bearer <token>`. Env
   `DIGITALOCEAN_TOKEN` (convention used by `godo`, `pydo`, `doctl`,
   Packer, Terraform). A newer **scoped PAT** preview adds
   resource-class scoping (compute, networking, storage) but no
   per-resource conditions. Right auth for the adapter.
2. **OAuth2 authorization code flow** — third-party SaaS acting on
   tenant's behalf. Out of scope; AH does not need OAuth2.

No federation, SSO, OIDC, IAM Identity Center analog, service-
principal-with-certificate, workload-identity-federation,
impersonation, role-assumption, per-resource conditions, or tag
scoping. Essentially Hetzner's API-token model + scoped-PAT preview.

### Recommended profile for AH

1. **One read-write PAT per AH account**, in `DIGITALOCEAN_TOKEN`.
2. **Tag-based naming discipline** identical to Hetzner: every AH
   resource carries `ah:managed`; the adapter refuses to operate on
   any resource lacking it; the daemon reaper filters all destructive
   sweeps by tag. Discipline, not enforcement; recommend a dedicated
   DO Team account for AH.
3. **Per-CI read-only PATs** for smoke tests.

Auth-surface comparison:

| Cloud                  | Auth shapes | Granularity                                                    | Federation |
| ---------------------- | ----------- | -------------------------------------------------------------- | ---------- |
| AWS (CV1)              | 4           | Per-action × per-resource × tag conditions                     | Full       |
| GCP (CV2)              | 4           | Per-method × per-resource IAM                                  | Full       |
| Azure (CV3)            | 5           | Per-action × per-RG via custom roles                           | Full       |
| OCI (CV4)              | 4           | Per-verb × per-compartment policy DSL                          | Partial    |
| Hetzner (CV5)          | 1           | read vs read-write, per-project                                | None       |
| OVH (CV6)              | 2           | per-API-route on the OVH wrapper                               | None       |
| **DigitalOcean (CV7)** | **2**       | **read vs read-write, account-wide (+resource-class preview)** | **None**   |

This is **roughly tied with Hetzner as the simplest auth model in
the campaign**. The adapter has no profile-discovery, no credential
chain, no token refresh, no consent UX — read `DIGITALOCEAN_TOKEN`
and make Bearer-authenticated calls.

## 5. Cost signals

### 5.1 Pricing — per-hour with monthly cap

DO uses the **same "per-hour with monthly cap" model as Hetzner**:
per-hour billing rounded up; every droplet size has a fixed monthly
maximum (`hourly_rate = monthly_rate / 672`); flat per region for
standard tiers, modest regional surcharge for premium CPU-optimized;
egress beyond included allowance at $0.01/GB, ingress free. Like
Hetzner, the adapter can quote a **hard upper bound** on session
cost — not an estimate:

```
session_max_cost = min(ceil(ttl_seconds / 3600) * hourly_rate, monthly_rate)
                 + snapshot_storage_gb_mo * 0.06
                 + volume_storage_gb_mo * 0.10
                 + extra_egress_gb * 0.01   # if applicable
```

The $0.06/GB-mo snapshot rate is **5× Hetzner's €0.012** — image
storage is the one cost lane where DO is meaningfully more expensive
than Hetzner per byte.

### 5.2 Pricing API

No single-call pricing endpoint equivalent to Hetzner's `GET
/v1/pricing`. Closest substitutes:
[`GET /v2/sizes`](https://docs.digitalocean.com/reference/api/api-reference/#operation/sizes_list)
(droplet sizes with `price_monthly`/`price_hourly` USD),
[`GET /v2/account/balance`](https://docs.digitalocean.com/reference/api/api-reference/#operation/account_get_balance)
(MTD usage), and the Billing API
([`/billing_history`](https://docs.digitalocean.com/reference/api/api-reference/#operation/billingHistory_list),
[`/invoices`](https://docs.digitalocean.com/reference/api/api-reference/#operation/invoices_list)).
Pricing-at-provision uses `GET /v2/sizes` cached daily.

```bash
curl -sH "Authorization: Bearer $DIGITALOCEAN_TOKEN" \
  https://api.digitalocean.com/v2/sizes | jq '.sizes[] | select(.slug=="s-2vcpu-4gb")'
```

### 5.3 Historical / actual-cost

Billing API exposes invoice line items with **multi-day delay**;
`account/balance` updates ~daily. For AH: at provision, report the
exact hourly rate and monthly cap from cached `/v2/sizes`; at
destroy, `billing_hours = ceil((destroyed_at - created_at)/3600);
billing_cost = min(billing_hours * hourly_rate, monthly_rate)`. The
adapter's figure is **authoritative** by the same reasoning as
Hetzner (HC-3).

## 6. Snapshot + restore

### 6.1 Snapshot semantics

Two distinct snapshot APIs:

- **Droplet snapshot** (whole-system): `POST /v2/droplets/{id}/actions`
  `type: "snapshot"`. Powers off during capture. Result is an
  **image** with `type: "snapshot"`, reusable as `image` field of
  `POST /v2/droplets`.
- **Volume snapshot**: `POST /v2/volumes/{id}/snapshots`. Does
  **not** require power-off. Result is a `snapshot` resource usable
  as `snapshot_id` in `POST /v2/volumes`.

**Richer than Hetzner**, which lacks GA volume snapshots. DO supports
the full `{snapshot_vm, snapshot_volume}` cross-section.

### 6.2 Restore

- **New droplet from snapshot**: `POST /v2/droplets` with
  `image: <snapshot_id>`. Standard path.
- **In-place restore**: `POST /v2/droplets/{id}/actions`
  `type: "restore", image: <snapshot_id>`. Preserves id, IPs,
  attached volumes; wipes boot disk. **Third cloud after Azure and
  Hetzner with a single-call in-place restore.** Maps to protocol
  `restore` with `target_vm_id`.
- **Volume restore**: `POST /v2/volumes` with `snapshot_id` creates a
  new volume. **No "rewind volume" verb** — in-place requires
  detach/delete/recreate/reattach.

### 6.3 Lifecycle policies

**No native snapshot lifecycle policy.** AH reaps in the daemon
reaper: tag at create with `ah:expire-after:<iso>`; sweep by tag.
**Snapshot tagging is not atomic with create** — requires a
follow-up `POST /v2/tags/{tag}/resources`.

## 7. Mocking strategies (cross-reference CV11)

**No first-party Compute emulator.** Community options: `godo` ships
an httptest mux per service (good enough for Go-side unit tests, not
a wired mock backend); plus general
`wiremock`/`httpmock`/`responses`/`VCR.py` against the public
OpenAPI spec (~7k lines, Droplets ~900). Tractable, same story as
Hetzner.

Recommendation:

1. **Custom httpmock fixtures** for unit tests. Capture once with
   `DIGITALOCEAN_LOG_LEVEL=debug`; replay. Code-generate stubs from
   the OpenAPI spec.
2. **`godo`'s test mux** for Go-side tests.
3. **Real-cloud testing is cheap, ~2× Hetzner**: cheapest droplet
   `s-1vcpu-512mb-10gb` is **$4/month = $0.0059/hour**. A full
   integration run (create → snapshot → restore → delete) costs
   **under $0.01**. Hetzner still wins absolute cost (€0.0061/h
   IPv4-included ≈ $0.0066), but DO is the same order of magnitude.

Default for the CV7 implementation matches Hetzner: real-cloud CI
every PR, dedicated team tagged `ah:test`, daemon reaper sweeping
anything alive after 1 h. Spend is dollars-per-month at high merge
velocity.

## 8. Adapter binary candidate technologies

| Tech                                                                                | Pros                                                    | Cons                                                                      |
| ----------------------------------------------------------------------------------- | ------------------------------------------------------- | ------------------------------------------------------------------------- |
| Rust + community [`digitalocean-rs`](https://github.com/pandaman64/digitalocean-rs) | Single static binary; ~80% v2 coverage.                 | Community, no SLA, lags spec by months; less coverage than `hcloud-rust`. |
| Rust + custom thin client                                                           | ~600 lines covers AH needs; zero supply-chain risk.     | Adapter maintains wire types.                                             |
| Go + official [`godo`](https://github.com/digitalocean/godo)                        | First-party (DO CLI, Terraform, k8s CCM); spec-current. | Go toolchain in release pipeline.                                         |
| Python + official [`pydo`](https://github.com/digitalocean/pydo)                    | First-party, OpenAPI-generated.                         | Python in binary.                                                         |
| Shell + official [`doctl`](https://github.com/digitalocean/doctl)                   | First-party Go binary, ~30 MB, `-o json`.               | ~80–150 ms per-call overhead.                                             |

### Recommendation

**For v0, use `doctl` in a shell-script (or thin Rust wrapper)
adapter** — same rationale as Hetzner: first-party, full API
coverage, ~100 ms cold start per op disappears in the 30–90 s DO
provision time, keeps the adapter ~300–500 LoC.

**For the stabilised adapter, migrate to Rust + a custom thin
client** (not `digitalocean-rs`, which lags too much) at ~600 LoC.
CV7 is the **second cloud after Hetzner where the CLI-first answer
is recommended for v0**.

## 9. Common gotchas

- **`power_off`/`shutdown` do NOT pause billing.** Only `DELETE`
  stops billing (§1.3). Same trap as Hetzner; HC-2 applies.
- **SSH keys are account-side resources.** Like Hetzner (and unlike
  AWS/GCE/Azure/OCI), DO requires `POST /v2/account/keys` first;
  create accepts fingerprints/ids, not inline pubkeys. Adapter
  uploads the AH host pubkey once and caches the fingerprint, or
  uploads every `provision` and relies on 422 dedup.
- **Tags are flat strings.** `[A-Za-z0-9_:\-]+`, no `/`, max 255
  chars. AH uses `:` as KV separator.
- **Custom images are region-scoped; replication is per-region
  per-GB-month.** CV15 image-publishing must fan out per region.
- **Reserved IPs are separate billable resources.** Unassigned IPs
  continue billing ($0.006/hour). `destroy` must release session-
  scoped Reserved IPs.
- **Rate limit: 5000/h/token** (~1.4/s sustained). Higher than
  Hetzner's 3600/h, still low vs AWS/GCE. `429` with `RateLimit-*`
  headers. Poll `actions/{id}` at 1 Hz max.
- **No cross-team resource view.** Each DO Team is a separate
  billing/auth boundary.
- **Volume snapshots are not bootable.** Only droplet snapshots are
  valid `image:` values. Adapter must not confuse the id-spaces
  (both numeric).
- **Region slugs are not opaque.** `nyc1`/`sfo2`/`ams2` are
  deprecated and refuse new droplets. AH default `nyc3`.

## 10. Map to the AH adapter protocol

| AH op         | DigitalOcean API call(s)                                                                                                                                                                                                                                              | Notes                                                                                                                                                                           |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`     | none                                                                                                                                                                                                                                                                  | Compiled-in `{adapter_name: "ah-cloud-digitalocean", adapter_version: "0.1.0", protocol_version: 1}`.                                                                           |
| `provision`   | If pubkey missing: `POST /v2/account/keys`. → `POST /v2/droplets`. → Poll `action` via `GET /v2/actions/{id}`. → `GET /v2/droplets/{id}` for IPs. → Register daemon-reaper from `ttl_seconds`.                                                                        | Tags atomic at create. `achieved_enforcement` ∈ `{in_vm, daemon_reaper}` (HC-2/DO-2).                                                                                           |
| `attach_disk` | `POST /v2/volumes` (region-matched). → `POST /v2/volumes/actions` `type: "attach"`. → Poll. → In-VM agent mounts `/dev/disk/by-id/scsi-0DO_Volume_<name>`.                                                                                                            | `mount_path` is in-VM (CV1 gap). Volumes are region-scoped; by-id path uses volume **name**, not id.                                                                            |
| `snapshot`    | `snapshot_vm`: `POST /v2/droplets/{id}/actions` `type: "snapshot"`. → Poll. → `image_id` from action `resources`. **Powers off during capture (DO-3).** `snapshot_volume`: `POST /v2/volumes/{id}/snapshots` — synchronous, no power-off.                             | Both shapes (DO-9 in §10). CV13 needs `snapshot_disrupts_uptime: bool`.                                                                                                         |
| `restore`     | New-droplet: `POST /v2/droplets` with `image: <snapshot_id>`. In-place: `POST /v2/droplets/{id}/actions` `type: "restore"`. **Third cloud with single-call in-place restore** (after Azure, Hetzner). Volume in-place: detach + delete + recreate + reattach (DO-10). | Two-shape response (`vm_id` new vs same).                                                                                                                                       |
| `destroy`     | `DELETE /v2/droplets/{id}`. → Reserved IP: `DELETE /v2/reserved_ips/{ip}`. → Per-session volumes: `DELETE /v2/volumes/{id}`. Billing = `min(ceil(h)*hourly_rate, monthly_rate)`.                                                                                      | `force=false` refuses if tag `ah:protected`. No work-request (204). Authoritative billing per HC-3.                                                                             |
| `list`        | `GET /v2/droplets?tag_name=ah:managed` + caller filters.                                                                                                                                                                                                              | Server filters **one tag only** (narrower than Hetzner). Pagination `page`+`per_page` (default 25, max 200).                                                                    |
| `get_console` | `POST /v2/droplets/{id}/console` returns `{url, type: "vnc"}` — **WebSocket noVNC URL** through DO's recovery console. Token ~5 min.                                                                                                                                  | Same major gap as Hetzner: WebSocket VNC, not SSH-tunneled (OCI), not captured text (AWS). Populates `console_url` + `console_url_expires_at`; no password (URL is the secret). |

### Protocol gaps flagged

All CV1 issues (no callback channel, narrow console field, `snapshot`
split, exit-code-1 lumping, `attach_disk.mount_path` + `disk_ref`
polymorphism + no `build_image`) apply, with DO specifics: no async
event channel at all (poll only); console is WebSocket-VNC; both
snapshot shapes supported but with asymmetric uptime impact.

Cross-reference summary (full discussion in CV5 §10):

- **GCP-1 (cloud-enforced TTL)** NO — `achieved_enforcement` ∈
  `{in_vm, daemon_reaper}`, never `cloud_*`.
- **GCP-2 (async-by-default)** Partial. Every mutation returns an
  `action`; identical to Hetzner.
- **GCP-3 (OIDC in-VM identity)** NO — second canonical setter of
  HC-1.
- **GCP-4 (locality bundle)** `{region, vpc_uuid?}` suffices.
- **GCP-5 (image families)** No image families. Slug resolves to
  latest patched; snapshot ids are numeric. Matches Hetzner.
- **AZ-1 / OCI-1 (TTL levels)** DO at the Hetzner floor.
- **AZ-2 (restore-into-existing-VM)** YES via `restore` action —
  third cloud after Azure and Hetzner with a single-call in-place
  restore.
- **AZ-3 (session group cascade)** NO native primitive; tag-based
  sweep with `ah:session-group:<id>`. Adapter-side iteration.
- **AZ-4 (console artifacts TTL)** YES — ~5-min URL token; needs
  `expires_at`.
- **AZ-5 (generalize-is-destructive)** Partial — `snapshot_vm`
  forces 60–180 s power-off cycle (DO-3). Worse than Hetzner, better
  than AZ-5 (which destroys the source).
- **OCI-2 (percentComplete)** Partial — `action.status` is
  `in-progress | completed | errored`; **no numeric progress**.
  `progress_percent` is null for DO.
- **OCI-3 (console multi-shape)** YES — populates `console_url` +
  `console_url_expires_at` only (no password; one-time URL token).
- **OCI-4 (X.509 in-VM identity)** NO — fallback is HC-1
  shared-secret.
- **OCI-5 (compartment scope)** NO — DO Team is closest analog,
  not API-creatable. `session_compartment_id` unsupported.
- **HC-1/HC-2/HC-3** All apply verbatim. DO is HC-1's second
  canonical setter.

### DigitalOcean-specific protocol additions

- **(DO-1) Snapshot disrupts uptime.** Droplet snapshots require a
  power-off cycle (§2.1, §6.1). Capability bit
  `snapshot_disrupts_uptime: bool`: DO `true` for `snapshot_vm`,
  `false` for `snapshot_volume`; AWS/GCE/Azure both `false`; Hetzner
  `true` (briefer) for `snapshot_vm`, N/A for volumes.
- **(DO-2) No billing pause on stop.** Identical content to HC-2;
  noted here so per-cloud capability tables for DO can cite a local
  id.
- **(DO-3) Custom image upload from URL.** Unlike Hetzner, DO accepts
  `POST /v2/images` from a public HTTPS URL. The `build_image` op
  (a CV1 protocol gap) should expose `from_url: bool`; DO and AWS
  (`import-image`) `true`, Hetzner `false`. Lets CV15 pick the
  cheapest publish path per cloud.
- **(DO-4) Per-region image replication is explicit and billed.**
  Custom images and snapshots are region-bound; cross-region requires
  `POST /v2/images/{id}/actions` `type: "transfer"`, per-region
  per-GB-month. Capability bit `images_are_region_scoped: bool` —
  `true` for DO/AWS/GCE/Azure, `false` for Hetzner.
- **(DO-5) Tags are flat strings.** Not key/value; AH encodes KV via
  `:` separator. Server-side filtering supports **one tag** per
  query. Capability bit `tag_query_max_predicates: int` — `1` for
  DO, effectively unbounded for Hetzner. Forces adapter-side
  fan-out for multi-tag list.
- **(DO-6) Tags exposed in metadata.** In-VM agent reads
  `/metadata/v1/tags` to discover its own AH session id without
  parsing user-data. Capability bit `metadata_exposes_tags: bool`
  lets CV6's in-VM agent prefer this path when present.

Five additions vs Hetzner's three — DO has slightly more surface
(Marketplace, real volume snapshots, region replication, URL-upload,
metadata tags). None invalidates the Hetzner-derived protocol shape.

## Conclusion: Hetzner or DigitalOcean as the first implementation target?

The campaign currently picks **Hetzner as CV16+ first**. CV7
evaluates whether this changes.

**Verdict: no — confirm Hetzner first, DigitalOcean a strong CV24+
second.** The two are uncannily similar on every capability axis
(one auth shape, no cloud-enforced TTL, no billing-pause on stop, no
in-VM identity token, single global endpoint, shallow state machine,
real-cloud CI under €/¢ per run, in-place restore in one call). The
gating differences favour Hetzner for **v0** and DigitalOcean for
**CV15 image distribution**:

| Axis                         | Hetzner                    | DigitalOcean                                 | v0 winner             |
| ---------------------------- | -------------------------- | -------------------------------------------- | --------------------- |
| API surface size             | Smallest                   | ~30% larger                                  | **Hetzner**           |
| Real-cloud CI cost           | €0.0061/h                  | $0.0059/h                                    | Tie                   |
| Custom image upload          | Community rescue-mode tool | First-party URL upload                       | **DO**                |
| Snapshot downtime            | ~30 s                      | 60–180 s                                     | **Hetzner**           |
| Volume snapshots             | Not GA                     | First-party                                  | **DO**                |
| Per-region image replication | Not required               | Required, per-GB-mo billed                   | **Hetzner**           |
| In-place restore             | `rebuild` (one call)       | `restore` (one call)                         | Tie                   |
| Metadata exposes tags        | No                         | Yes (DO-6)                                   | **DO**                |
| Rate limit                   | 3600/h                     | 5000/h                                       | **DO**                |
| Marketplace overhead         | None                       | Free 1-Click (skippable) + paid (irrelevant) | **Hetzner** (simpler) |

Net: Hetzner narrowly wins v0 simplicity (smaller surface, no
region-replication bookkeeping, briefer snapshot downtime). DO wins
CV15 image publishing (first-party URL upload vs Hetzner's rescue-
mode community tool). The Hetzner-derived protocol extends to DO via
DO-1..DO-5.

**Recommendation: keep Hetzner at CV16+; DigitalOcean at CV24+.**
Shared tooling reuse: tag-scan reaper ~95% portable; in-VM
user-data → daemon-secret handshake ~100%; HC-1 auth kind unchanged;
CLI v0 architecture transplants. DO-specific risks (snapshot
downtime DO-3, region-replication accounting DO-4) are not
show-stoppers and reinforce doing Hetzner first then DO to exercise
the larger surface before AWS/GCE/Azure.

## Sources

API & SDKs:
[DigitalOcean API v2](https://docs.digitalocean.com/reference/api/api-reference/),
[OpenAPI spec](https://developers.digitalocean.com/documentation/v2/),
[`doctl`](https://github.com/digitalocean/doctl),
[`godo`](https://github.com/digitalocean/godo),
[`pydo`](https://github.com/digitalocean/pydo),
[`digitalocean-rs` (community)](https://github.com/pandaman64/digitalocean-rs).
Lifecycle & images:
[create droplet](https://docs.digitalocean.com/reference/api/api-reference/#operation/droplets_create),
[droplet actions](https://docs.digitalocean.com/reference/api/api-reference/#tag/Droplet-Actions),
[custom images](https://docs.digitalocean.com/products/images/custom-images/),
[`POST /v2/images`](https://docs.digitalocean.com/reference/api/api-reference/#operation/images_create_custom),
[volume snapshots](https://docs.digitalocean.com/reference/api/api-reference/#tag/Block-Storage-Actions),
[Packer DO plugin](https://developer.hashicorp.com/packer/integrations/digitalocean/digitalocean).
Metadata & auth:
[metadata API](https://docs.digitalocean.com/reference/api/metadata-api/),
[API tokens](https://docs.digitalocean.com/reference/api/create-personal-access-token/),
[OAuth2](https://docs.digitalocean.com/reference/api/oauth-api/).
Pricing & billing:
[sizes endpoint](https://docs.digitalocean.com/reference/api/api-reference/#operation/sizes_list),
[droplet pricing](https://www.digitalocean.com/pricing/droplets),
[billing API](https://docs.digitalocean.com/reference/api/api-reference/#tag/Billing).
Marketplace & operational:
[1-Click apps](https://marketplace.digitalocean.com/),
[rate limiting](https://docs.digitalocean.com/reference/api/api-reference/#section/Introduction/Rate-Limit),
[tags](https://docs.digitalocean.com/reference/api/api-reference/#tag/Tags),
[regions](https://docs.digitalocean.com/platform/regional-availability/).
