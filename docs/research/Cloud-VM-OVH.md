<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — OVHcloud Public Cloud research
milestone: CV6
status: Draft, Research
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **OVHcloud Public Cloud** (the OpenStack-based
product line — not OVH **Private Cloud**, which is VMware vSphere/vCD
and out of scope for AH). Feeds CV13 (adapter protocol) and the eventual
OVH adapter (currently scheduled at CV52+). Mirrors
[Cloud-VM-AWS.md](Cloud-VM-AWS.md), [Cloud-VM-GCP.md](Cloud-VM-GCP.md),
[Cloud-VM-Azure.md](Cloud-VM-Azure.md),
[Cloud-VM-Oracle.md](Cloud-VM-Oracle.md), and
[Cloud-VM-Hetzner.md](Cloud-VM-Hetzner.md) for direct comparison.

Versions referenced (mid-2026): OVH API v1
(`https://eu.api.ovh.com/v1`, `https://ca.api.ovh.com/v1`,
`https://api.us.ovhcloud.com/v1`); `ovh-python` 1.x;
`go-ovh` v1; community `ovhcloud-rs` 0.4.x; underlying OpenStack
APIs **Nova 2.95** (microversion), **Glance v2**, **Cinder v3**,
**Neutron v2**, **Keystone v3** (used in `python-openstackclient`
2024.1+); OVH CLI `ovh-cli` 1.10.x (community Python).

**Headline framing.** OVH ships two unrelated cloud products:

1. **OVH Public Cloud** — an OpenStack distribution. Customers can
   use **OVH-branded REST endpoints** (`/cloud/project/...`) that wrap
   the underlying OpenStack APIs with billing and project bookkeeping,
   **or** talk to the underlying **OpenStack endpoints** directly
   (`compute.<region>.cloud.ovh.net/v2.1/...` for Nova,
   `image.<region>.cloud.ovh.net/v2/...` for Glance) with a Keystone
   token. Anything the wrapper exposes is reachable via OpenStack, but
   billing-scoped operations (creating a project, listing invoices,
   applying a voucher) live **only** in the OVH wrapper.

2. **OVH Private Cloud (Hosted Private Cloud / VMware)** — managed
   vSphere/vCD. Different API (`/dedicatedCloud/...`), enterprise-only,
   **out of scope** for AH's short-lived agent-VM model.

This document focuses on **OVH Public Cloud** and details only
OVH-specific surface (wrapper API, three-token auth, image catalog,
pricing). Lifecycle semantics inherited from upstream OpenStack
(state machine, metadata, snapshot mechanics) are covered in CV10.

## 1. OVH Public Cloud instance lifecycle

### 1.1 `POST /cloud/project/{serviceName}/instance` — the OVH wrapper call

The OVH-branded instance-creation call is
[`POST /cloud/project/{serviceName}/instance`](https://api.ovh.com/console/#/cloud/project/%7BserviceName%7D/instance~POST).
`serviceName` = **OVH project ID** (32-char hex; analogous to a
Hetzner project, GCP project, OCI compartment). Fields AH cares about:

| Field            | Required | Notes for AH                                                                                                                                                       |
| ---------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `name`           | yes      | Hostname; project-unique. AH: `ah-<session_id>-<short_uuid>`.                                                                                                      |
| `flavorId`       | yes      | Flavor UUID (per-region, not global). Lookup via `GET /cloud/project/{sn}/flavor?region=GRA11`. e.g. `s1-2 → small`, `b3-8 → medium`, `t2-le-45 → gpu-A100-small`. |
| `imageId`        | yes      | Glance image UUID. Catalog via `GET /cloud/project/{sn}/image?region=GRA11`; snapshots appear with `visibility: "private"`.                                        |
| `region`         | yes      | OVH region code (`GRA11`, `SBG5`, `BHS5`, `WAW1`, `SGP1`, `SYD1`, …). ~16 regions as of 2026-06.                                                                   |
| `sshKeyId`       | no       | Pre-uploaded SSH key id (§9). No inline pubkey field.                                                                                                              |
| `userData`       | no       | Plain cloud-init (wrapper base64-encodes for Nova). ~64 KB.                                                                                                        |
| `monthlyBilling` | no       | `true` → monthly billing (~36–45% cheaper, locked to calendar month). AH default `false` (hourly). See §5.                                                         |
| `networks`       | no       | Array of `{networkId, ip?}`; defaults to one public + one private.                                                                                                 |
| `groupId`        | no       | Anti/affinity group id.                                                                                                                                            |
| `autobackup`     | no       | `{cron, rotation}`. AH does **not** enable; the AH snapshot policy applies.                                                                                        |

References:
[OVH API console](https://api.ovh.com/console/#/cloud/project/%7BserviceName%7D/instance~POST),
[OVH Public Cloud product page](https://www.ovhcloud.com/en/public-cloud/),
[OpenStack Nova `POST /servers`](https://docs.openstack.org/api-ref/compute/?expanded=create-server-detail#create-server)
(equivalent underlying call).

```bash
# OVH wrapper variant
ovh-cli --format json POST /cloud/project/$OVH_PROJECT_ID/instance \
    name=ah-s42-7f3a \
    flavorId=$FLAVOR_ID \
    imageId=$IMAGE_ID \
    region=GRA11 \
    sshKeyId=$SSH_KEY_ID \
    userData="$(cat cloud-init.yml)" \
    monthlyBilling=false

# OpenStack-native equivalent (after `openstack token issue` against OVH Keystone)
openstack --os-region-name GRA11 server create ah-s42-7f3a \
  --flavor s1-2 --image ubuntu-24.04 \
  --key-name ah-host --user-data cloud-init.yml \
  --property ah_session_id=s-42 --property ah_managed=true
```

Response: JSON with the instance UUID and `status: "BUILD"`. **No
work-request/LRO header layer**, but underlying Nova async semantics
still apply.

### 1.2 State machine

Inherits Nova's state machine directly:

```
BUILD → ACTIVE ⇄ SHUTOFF (after stop) ⇄ ACTIVE (after start)
              ↘ REBUILD → ACTIVE
              ↘ ERROR
              ↘ SOFT_DELETED → DELETED
              ↘ SHELVED / SHELVED_OFFLOADED  (rare on OVH; see §1.3)
```

Plus a parallel `OS-EXT-STS:task_state` field (`spawning`, `networking`,
`deleting`, `image_snapshot`, `rebuilding`). `(status, task_state)` is
the canonical liveness probe.

Wrapper status (`GET /cloud/project/{sn}/instance/{id}`) collapses to
a smaller set: `BUILDING / ACTIVE / SHUTOFF / REBOOTING / RESCUED /
ERROR / DELETING / DELETED`. The wrapper **hides SHELVED**; admin-
shelved instances report `ERROR` at the wrapper layer.

Poll the wrapper at 1–2 Hz, or use `openstacksdk`'s
`wait_for_server(...)`. `ovh-python` has no waiter helper.

### 1.3 Stop semantics — the OVH-specific billing trap

| Action       | Wrapper call                                       | Underlying Nova        | Billing                                          |
| ------------ | -------------------------------------------------- | ---------------------- | ------------------------------------------------ |
| **Reboot**   | `POST .../instance/{id}/reboot {type: soft\|hard}` | `os-reboot`            | full hourly rate continues                       |
| **Stop**     | `POST .../instance/{id}/stop`                      | `os-stop`              | **flavor still billed at full rate** (see below) |
| **Start**    | `POST .../instance/{id}/start`                     | `os-start`             | resumes                                          |
| **Rescue**   | `POST .../instance/{id}/rescue`                    | `rescue`               | full rate; mounts rescue image                   |
| **Snapshot** | `POST .../instance/{id}/snapshot`                  | `createImage`          | brief task_state=image_snapshot                  |
| **Delete**   | `DELETE .../instance/{id}`                         | `DELETE /servers/{id}` | stops billing on next minute boundary            |

OVH's public docs say "stopped instances are not billed", which is
**misleading** for AH: stopping an **hourly-billed** instance pauses
flavor billing only for full hours after the next boundary, while the
**attached boot volume** keeps billing per-GB-hour. A
**monthly-billed** instance does **not** pause billing at all (the
monthly fee is prepaid).

Practical consequence: for AH session teardown, **`DELETE` is the only
correct default** (matches the HC-2 / CV5 conclusion). A `stop` op is
a narrow user affordance. `stop_pauses_billing` is `false` for OVH;
the finer-grained "pause at next hour boundary for hourly only" needs
its own capability bit — captured as OVH-2 below.

### 1.4 TTL / auto-termination

**No native delete-after-N-hours.** No GCE `maxRunDuration`, no Azure
Auto-shutdown, no OCI Resource Scheduler. `autobackup` is the only
scheduled primitive (snapshot, not delete). Same two options as
Hetzner: in-VM `shutdown -h +N` with self-delete callback, or
host-side reaper sweeping by `ah_ttl_at`. `achieved_enforcement` ∈
`{in_vm, daemon_reaper}`.

## 2. Image build and distribution

### 2.1 OVH-curated images vs custom snapshots

`GET /cloud/project/{sn}/image?region=GRA11` returns the catalog with
two `visibility` values:

- `public` — OVH-curated standard distro images (`Ubuntu 22.04 / 24.04`,
  `Debian 12`, `Rocky 9`, `AlmaLinux 9`, `Windows Server 2022`) plus
  OVH-built **App images** (`Plesk`, `Docker`, `GitLab`, `Jitsi`). The
  set is small and refreshes lag distro releases by 2–6 weeks (§9).
- `private` — tenant snapshots. Same Glance backing.

There is **no "marketplace image" concept** in OVH Public Cloud
(unlike AWS/GCP/Azure/OCI marketplaces). OVH App images are charged
at the standard flavor + image price with no per-OS license fee. This
**simplifies CV15** for OVH — no marketplace listing process — but
also eliminates AWS Marketplace's free publish-once-consume-many-
projects path.

### 2.2 Snapshot creation

[`POST /cloud/project/{sn}/instance/{id}/snapshot`](https://api.ovh.com/console/#/cloud/project/%7BserviceName%7D/instance/%7BinstanceId%7D/snapshot~POST)
with `{snapshotName}` triggers Nova `createImage`. Live snapshot:
instance stays `ACTIVE` (task_state=image_snapshot); after 30–120 s
the image appears in Glance with `visibility=private`. Volume
snapshots use the parallel `POST /cloud/project/{sn}/volume/{vid}/snapshot`
(Cinder). AH's `snapshot` op maps to instance-snapshot; volume
snapshots are a separate op (CV13).

### 2.3 Cross-project / cross-region sharing — limited

Glance images in OVH are **project-scoped by default**. The OVH
wrapper has no member-add endpoint; sharing requires Glance directly:
`openstack image add project member <image> <other-project>`, then
`--shared`, accepted by the recipient with `--accept`. Standard
OpenStack behaviour, documented in CV10.

AH base-image publishing across customer accounts thus needs either
(a) an OVH-public-image listing per arch (request via OVH support;
slow, not self-service), or (b) per-tenant import: download an
OVH-public Ubuntu, customise via cloud-init at first boot, snapshot
for caching. AH defaults to (b) for v0.

**Cross-region image copy** also requires OpenStack (`openstack image
save` + `image create` in destination region; ~minutes for a 5 GB
qcow2). AH holds one snapshot per region per channel.

### 2.4 Packer

OVH supports the [`packer-plugin-openstack`](https://developer.hashicorp.com/packer/integrations/hashicorp/openstack)
builder unmodified (it talks Nova + Glance directly with a Keystone
token sourced from OVH). This is the cleanest image-build path and
the recommended primary for CV15-OVH.

## 3. In-VM metadata service

OVH Public Cloud uses the **standard OpenStack metadata service**.
Two equivalent flavours:

- **EC2-compatible** at `http://169.254.169.254/latest/meta-data/`
  (legacy; subset of fields).
- **OpenStack-native** at `http://169.254.169.254/openstack/latest/meta_data.json`
  (preferred; single JSON blob).

```json
{
  "uuid": "8f2c5b...",
  "name": "ah-s42-7f3a",
  "hostname": "ah-s42-7f3a.novalocal",
  "availability_zone": "nova",
  "project_id": "<ovh project hex>",
  "public_keys": { "ah-host": "ssh-ed25519 AAAA..." },
  "meta": { "ah_session_id": "s-42", "ah_managed": "true" }
}
```

**No auth header required** (same as Hetzner; unlike AWS PUT-token,
GCE `Metadata-Flavor: Google`, Azure `Metadata: true`, OCI `Authorization:
Bearer Oracle`). cloud-init reads this on first boot to apply SSH
keys, hostname, and user-data.

Identity-token endpoint: **none**. Nova's metadata service does not
mint signed JWTs or X.509 certs. The in-VM agent → daemon handshake
must use the **shared-secret** fallback introduced for Hetzner (HC-1)
— captured as OVH-1 below.

cloud-init support varies by image: OVH-curated Ubuntu/Debian/Rocky
ship cloud-init; Windows images use cloudbase-init (compatible, with
`runcmd` order quirks); some older OVH App images (Plesk, GitLab)
**disable cloud-init after first boot** and won't honour AH's
reverse-tunnel injection — gotcha §9.

## 4. Authentication models for the adapter binary

This is where OVH **diverges sharply** from every cloud in CV1–CV5.

### 4.1 The OVH three-token model (AK + AS + CK)

The OVH-branded API uses a **three-token signed-request scheme**
loosely inspired by OAuth 1.0a:

- **Application Key (AK)** — identifies a client app registered at
  <https://eu.api.ovh.com/createApp/>. Public-ish.
- **Application Secret (AS)** — paired secret; used to sign requests.
- **Consumer Key (CK)** — per-user, per-application grant with an
  explicit `{method, path}` access-rules list, optional expiry, and
  optional IP restrictions. Created via the interactive
  `/auth/credential` flow:

```bash
curl -XPOST https://eu.api.ovh.com/v1/auth/credential \
  -H "X-Ovh-Application: $OVH_AK" \
  -H "Content-Type: application/json" \
  -d '{
    "accessRules":[
      {"method":"GET","path":"/cloud/project/*"},
      {"method":"POST","path":"/cloud/project/*/instance"},
      {"method":"DELETE","path":"/cloud/project/*/instance/*"},
      {"method":"POST","path":"/cloud/project/*/instance/*/snapshot"},
      {"method":"POST","path":"/cloud/project/*/instance/*/start"},
      {"method":"POST","path":"/cloud/project/*/instance/*/stop"},
      {"method":"GET","path":"/cloud/project/*/snapshot/*"},
      {"method":"DELETE","path":"/cloud/project/*/snapshot/*"},
      {"method":"POST","path":"/me/sshKey"},
      {"method":"GET","path":"/cloud/price"}
    ],
    "redirection":"https://example.com/done"
  }'
# response: { "validationUrl": "https://ovh.com/auth/?credentialToken=...",
#             "consumerKey": "...", "state": "pendingValidation" }
```

The user visits `validationUrl`, logs into OVH, and approves the
scope. Only then does the CK become usable. This is a real **consent
UX** — **no service-account analog exists** for the OVH-branded API.

Every request is signed by:

```
Signature = "$1$" + sha1_hex(AS + "+" + CK + "+" + method + "+" + url
                             + "+" + body + "+" + timestamp)
```

…with headers `X-Ovh-Application`, `X-Ovh-Consumer`,
`X-Ovh-Signature`, `X-Ovh-Timestamp`. The `ovh-python`, `go-ovh`,
and `ovhcloud-rs` SDKs handle this opaquely.

### 4.2 The OpenStack-Keystone path

The OVH wrapper can mint an **OpenStack user**: `POST
/cloud/project/{sn}/user` returns `username` + `password` scoped to a
chosen OpenStack role (`administrator`, `compute_operator`,
`image_operator`, `network_operator`, `objectstore_operator`,
`volume_operator`). With these the adapter authenticates against
**OVH's Keystone** (`https://auth.cloud.ovh.net/v3/`), obtains a
normal Keystone token, and talks Nova/Glance/Cinder/Neutron directly
— CV10 covers this in detail.

This means the adapter can **avoid the three-token scheme entirely**
for lifecycle ops (§10) using OpenStack auth instead. It cannot avoid
the scheme for: listing/creating OVH projects, the pricing API, voucher
application, invoices, payment methods. For an AH adapter that takes
the project as input and only does lifecycle, **the entire happy path
is OpenStack-Keystone-only**; the three-token scheme is needed only
for **bootstrap** (creating an OpenStack user; querying pricing).

### 4.3 Recommended profile for AH

1. **One-time bootstrap** (`ah-cloud-ovh bootstrap`): interactive CK
   mint → `POST /cloud/project/{sn}/user` to create an OpenStack user
   with `compute_operator` + `image_operator` + `volume_operator`
   roles → store `{ovh_ak, ovh_as, ovh_ck, openstack_user,
openstack_password, keystone_url, region}` in the host secret store.
2. **Per-op runtime**: OpenStack auth for every lifecycle call
   (Nova/Glance/Cinder/Neutron). Three-token creds kept only for
   refreshing the pricing cache and re-minting OpenStack passwords.
3. **Per-project scope**: one OpenStack user per OVH `serviceName`.
   Multi-project AH runs bootstrap per project.

Auth-surface comparison:

| Cloud         | Auth shapes                        | Granularity                                                              | Federation                                   |
| ------------- | ---------------------------------- | ------------------------------------------------------------------------ | -------------------------------------------- |
| AWS (CV1)     | 4                                  | Per-action × per-resource × tag conditions                               | Full                                         |
| GCP (CV2)     | 4                                  | Per-method × per-resource IAM                                            | Full                                         |
| Azure (CV3)   | 5                                  | Per-action × per-RG via custom roles                                     | Full                                         |
| OCI (CV4)     | 4                                  | Per-verb × per-compartment policy DSL                                    | Partial                                      |
| Hetzner (CV5) | 1                                  | read vs read-write, per-project                                          | None                                         |
| **OVH (CV6)** | **2 (3-token signed + OpenStack)** | **Per-method-path rule list (3-token) or per-OpenStack-role (Keystone)** | **Limited (OIDC for console only, not API)** |

The **3-token signed-request scheme is the most exotic auth shape in
CV1–CV6** — every other cloud uses bearer tokens, AWS-style signed
requests, or OAuth-issued JWTs. OVH is also the **only cloud where
consent goes through a browser approval flow** as canonical bootstrap.
AH isolates this in a one-shot bootstrap step.

## 5. Cost signals

### 5.1 Pricing — three tiers

OVH bills per resource type in three discount tiers:

- **Hourly** — by the hour, rounded up. Stop-and-go friendly.
- **Monthly** — flat fee, ~36–45% cheaper. **Locks to the calendar
  month**; `DELETE` mid-month does not refund.
- **Reserved (1y/3y)** — committed-use discount on top of monthly
  (~10–25%). Tied to a flavor+region pair.

Region surcharges: `SGP1`/`SYD1`/`BHS5` ~10–20% above EU baseline.
ARM flavors ~15% below x86. GPU billed per-instance-hour, no fractional.

```text
session_cost = ceil(ttl_seconds / 3600) * hourly_rate              # default
             + boot_volume_gb_hours * volume_rate                  # always
             + snapshot_gb_months * snapshot_rate                  # if snapshot kept
             + egress_tb * egress_rate                             # beyond quota
```

With `monthlyBilling=true` the formula collapses to a flat
`monthly_rate`. Break-even is ~14–16 days; the adapter should refuse
this flag for sub-2-week TTLs without explicit opt-in.

### 5.2 Pricing API

[`GET /cloud/price?region=GRA11`](https://api.ovh.com/console/#/cloud/price~GET)
returns the **entire catalog for a region** in one ~30 KB response:
flavors (hourly, monthly), images (always free for OVH-curated, no
per-OS license), volumes, snapshots, public-bandwidth quotas, IPv4
extras. Every price is `{value, currencyCode, text}`.

```bash
curl -s -H "X-Ovh-Application: $OVH_AK" \
        -H "X-Ovh-Consumer: $OVH_CK" \
        ... \
        "https://eu.api.ovh.com/v1/cloud/price?region=GRA11" | jq '.region.GRA11.flavor[] | select(.name=="s1-2")'
```

The pricing API needs the **three-token signed scheme** — it lives
**under the OVH wrapper, not OpenStack** — so the adapter must keep
the CK around for at least the pricing refresh. Cache hours;
refresh daily.

### 5.3 Historical / actual-cost

No Cost-Explorer-style API. Billing history via `GET /me/bill`
(monthly invoice) and `GET /me/order`. AH self-tracks per-instance
from provision/destroy timestamps (same as Hetzner).

Captured as OVH-3: `cost_report.is_authoritative = false` for OVH
**hourly** (rounding + egress + voucher reconciliation at month-end);
`true` for OVH **monthly** (single flat charge known at provision).

## 6. Snapshot + restore

### 6.1 Snapshot semantics

Per §2.2: instance snapshot is **live** (non-destructive),
project-private, per-GB-month priced. Volume snapshots are separate.
**No lifecycle policy** beyond the limited `autobackup` (single
schedule, fixed rotation). AH ignores it and uses a daemon reaper
with `ah_expire_after=<ISO>` tags.

### 6.2 Restore

Two shapes:

- **New instance from snapshot**: `POST /cloud/project/{sn}/instance`
  with `imageId=<snapshot uuid>`. Fresh UUID + IPs.
- **In-place rebuild**: `POST /cloud/project/{sn}/instance/{id}/reinstall`
  preserves UUID + IPs, wipes the disk. Equivalent to Nova `rebuild`
  / Hetzner `rebuild` / Azure in-place restore. OVH is the **third
  cloud after Azure and Hetzner** to support this — increases
  confidence in the AZ-2 protocol shape.

### 6.3 Cross-region copy

Not exposed via the wrapper. Use OpenStack `image save` + `image
create` in destination region (~minutes for 5–10 GB). One-off
CV15-OVH pipeline step, not a runtime operation.

## 7. Mocking strategies (cross-reference CV11 + CV12)

Two complementary paths, neither perfect:

### 7.1 Real OpenStack via DevStack-in-Incus (CV12)

OVH Public Cloud is OpenStack underneath, so DevStack inside Incus
(CV12) accepts every Nova/Glance/Cinder call with the **same** state
machine, metadata service, and cloud-init flow. Right primary backend
for OpenStack-side integration tests. Does **not** cover the OVH
wrapper, three-token auth, pricing API, or project creation.

### 7.2 Custom httpmock fixtures for the OVH wrapper

The wrapper surface AH touches is small (~12 endpoints): instance
create/get/delete/snapshot/start/stop/reinstall, flavor + image lists,
OpenStack-user creation, `GET /cloud/price`, and SSH-key
create/list/delete on `/me/sshKey`. `mockito`/`wiremock` fixtures
generated from one real-cloud recording cover the wrapper without a
live account. **No first-party emulator**; no LocalStack equivalent.
[`python-ovh`'s test suite](https://github.com/ovh/python-ovh/tree/master/tests)
is reusable as fixture material.

### 7.3 Real-cloud testing cost

Cheapest flavor `s1-2` ~€0.008/hour. Full integration run
(create→snapshot→reinstall→delete, ~3 min) ~€0.0004. Comparable to
Hetzner. Real-cloud CI is affordable.

Recommendation: **DevStack-in-Incus for lifecycle correctness;
httpmock fixtures for wrapper-surface + pricing; `--real-cloud` smoke
tests in a dedicated `ah_test=true` project**.

## 8. Adapter binary candidate technologies

| Strategy                       | Tech                                                                                 | Pros                                               | Cons                                             |
| ------------------------------ | ------------------------------------------------------------------------------------ | -------------------------------------------------- | ------------------------------------------------ |
| **(a) Wrapper-first, Rust**    | `ovhcloud-rs` (community)                                                            | Single binary, OVH-native UX.                      | Community 0.x; OpenStack subset duplicates CV10. |
| **(a') Wrapper-first, Python** | `ovh-python` (official)                                                              | First-party; ~50 lines covers AH.                  | Python on every workstation.                     |
| **(a'') Wrapper-first, CLI**   | `ovh-cli` (community)                                                                | Quick prototype.                                   | Per-call ~200 ms; same Python dep.               |
| **(b) OpenStack-first**        | Rust `openstack-sdk` or Python `openstacksdk`                                        | **Shares code with CV10.** Same CV13 contract.     | Still needs an OVH bootstrap + pricing helper.   |
| **(c) Hybrid (recommended)**   | Rust shim: lifecycle via `openstack-sdk`, pricing+project via thin `ovh` HTTP client | Best of both — code share + OVH-only where needed. | Two auth contexts in one binary.                 |

### Recommendation

**For v0 (CV52+): Strategy (a') — Python + `ovh-python`.** Rationale:
the three-token signing is finicky enough that the official SDK is
the right answer (community Rust 0.x is likely to get edge cases
wrong, with unhelpful HTTP 400s). The wrapper API is ~12 endpoints;
one Python script (~600 LoC) is a working adapter without
re-implementing signed-request crypto.

**For the stabilised adapter: migrate to Strategy (c).** Keep
`ovh-python` for the OVH-specific bits but use `openstack-sdk` (Rust)
for lifecycle, sharing Nova/Glance/Cinder/Neutron code with the CV10
OpenStack adapter — the maximum-code-reuse path that matches the
roadmap rationale.

OVH is the **only cloud in CV1–CV6 where a hybrid two-SDK adapter is
recommended**: AWS, GCP, Azure, OCI, Hetzner each have one canonical
SDK; OVH has one for its wrapper plus a strictly more capable
OpenStack surface for everything except billing.

## 9. Common gotchas

- **Consumer Key consent is interactive.** No service-account analog.
  CI tokens are created the same way and stored as CI secrets.
  **Rotation is manual** — no API refreshes a CK without re-running
  the consent flow.
- **CK + AK + AS together are project-overriding.** A leaked AS+CK
  carries the full scope at creation time, often across **all** the
  user's projects (`/cloud/project/*` is a single glob). Use the
  narrowest `accessRules`; scope to `/cloud/project/<project-hex>/*`.
- **Credential dependency is asymmetric.** Rotating AK invalidates
  every CK under it; rotating AS or CK is independent. Record the
  AK→CK link in bootstrap state.
- **OpenStack-user password vs OVH-API CK are independent.** Strategy
  (c) holds both; rotating one does not rotate the other.
- **Some OVH App images disable cloud-init after first boot** (Plesk,
  GitLab, Jitsi). AH's reverse-tunnel bootstrap silently no-ops.
  Stick to OVH-curated **distro** images.
- **Stale image catalogs in some regions.** New distro point releases
  reach EU regions within ~2 weeks but trail in `SGP1`/`SYD1`/`WAW1`
  by another 2–4 weeks. Pin to the most-recent image **per region**.
- **Stopped instance + attached volume keeps billing the volume**;
  the flavor also bills for the rest of the current hour. `DELETE`
  beats `stop` for AH session teardown.
- **`monthlyBilling=true` is locked to the calendar month.** No
  proration on `DELETE`. Never set for sub-week TTLs; the cost report
  should display `minimum_billed_cost` prominently when opted in.
- **SSH keys are OVH-side resources** (`POST /me/sshKey`), uploaded
  once and referenced by id (same shape as Hetzner). Inline pubkeys
  via cloud-init `user_data` also work.
- **Flavor ids are region-local.** Always pair `(region, flavor_id)`.
- **Region codes are not OpenStack AZs.** OVH `GRA11` ≠ Nova `nova`
  AZ. Metadata reads `availability_zone = nova` everywhere; AH writes
  its own `ah_region` field via user-data.
- **Rate limit: ~120 req/min per CK** (undocumented, reproducible) —
  lower than Hetzner's 3600/h. Returns `429 Retry-After`. Throttle
  the pricing-refresh path especially.
- **No global resource view in the Console.** Per-project only;
  multi-project AH operation runs multi-CK sweeps.

## 10. Map to the AH adapter protocol

| AH op         | OVH API call(s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Notes                                                                                                                                                                                                                                                                             |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`     | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Compiled-in `{adapter_name: "ah-cloud-ovh", adapter_version: "0.1.0", protocol_version: 1}`.                                                                                                                                                                                      |
| `provision`   | If pubkey not uploaded: `POST /me/sshKey` (look up by name first; `409` returns existing id). → If OpenStack-only path: `POST /cloud/project/{sn}/user` (one-time bootstrap, stored), then `openstack server create` (Nova). → Else `POST /cloud/project/{sn}/instance` with `name, flavorId, imageId, region, sshKeyId, userData, monthlyBilling: false`. → Poll `GET .../instance/{id}` until `status == "ACTIVE"`. → Read public + private IPs from `ipAddresses[]`. → Register daemon-reaper entry from `ttl_seconds`. | Labels go in `userData` cloud-init `meta_data` (the wrapper has **no first-class metadata K/V** on the instance object — only what cloud-init writes). `achieved_enforcement` ∈ `{in_vm, daemon_reaper}` (OVH-2); never `cloud_*`.                                                |
| `attach_disk` | If spec: `POST /cloud/project/{sn}/volume` (region must match instance). → Poll. → `POST /cloud/project/{sn}/volume/{id}/attach` with `instanceId`. → Poll. → In-VM agent mounts `/dev/disk/by-id/virtio-...`.                                                                                                                                                                                                                                                                                                             | Same CV1–CV5 gap: `mount_path` belongs to the in-VM agent. OVH volumes are **region-scoped**; protocol must surface or adapter must validate.                                                                                                                                     |
| `snapshot`    | `POST /cloud/project/{sn}/instance/{id}/snapshot` with `snapshotName`. → Poll `GET /cloud/project/{sn}/snapshot/{snap_id}` until `status == "active"`. → Return `snapshot_id` (Glance image UUID).                                                                                                                                                                                                                                                                                                                         | **Non-destructive** (live snapshot, instance stays `ACTIVE`). Volume snapshots use the parallel `POST /cloud/project/{sn}/volume/{id}/snapshot` path.                                                                                                                             |
| `restore`     | New-vm: `POST /cloud/project/{sn}/instance` with `imageId=<snapshot uuid>`. In-place: `POST /cloud/project/{sn}/instance/{id}/reinstall` with same. **Matches AZ-2 / HC-restore shape.**                                                                                                                                                                                                                                                                                                                                   | Two-shape response. OVH is the **third cloud** after Azure and Hetzner to support clean in-place rebuild — single API call, single round-trip.                                                                                                                                    |
| `destroy`     | `DELETE /cloud/project/{sn}/instance/{id}`. → If per-session volumes were attached: `DELETE /cloud/project/{sn}/volume/{vid}`. → If per-session snapshots are not retained: `DELETE /cloud/project/{sn}/snapshot/{snap_id}`. `billing_hours = ceil((destroyed_at - created_at)/3600); billing_cost = billing_hours * hourly_rate + volume_hours * volume_rate`.                                                                                                                                                            | `force=false` refuses if instance carries `ah_protected=true` cloud-init metadata. For `monthlyBilling=true` instances, `billing_cost = monthly_rate` regardless of `destroyed_at`. Billing figure is **not authoritative** (OVH-3) for hourly; **is authoritative** for monthly. |
| `list`        | `GET /cloud/project/{sn}/instance` (no server-side label filter; the wrapper returns the full list and the adapter filters by cloud-init metadata returned in `/instance/{id}` detail, which means N+1 queries — or by `name=` prefix `ah-*` which the wrapper supports).                                                                                                                                                                                                                                                  | Server-side **filtering is weak** (vs Hetzner's label_selector). Adapter must page + filter client-side.                                                                                                                                                                          |
| `get_console` | `POST /cloud/project/{sn}/instance/{id}/vnc` returns `{type: "novnc", url: "https://..."}` — a noVNC web console URL with a session token embedded, ~5-minute TTL. **No text console, no screenshot endpoint via the wrapper.** Nova-direct `/servers/{id}/action {"os-getConsoleOutput": {"length": 65535}}` returns the boot text log.                                                                                                                                                                                   | Populates `console_url` + `console_url_expires_at`. AZ-4 TTL semantics apply. Adapter exposes both noVNC (wrapper) and text-log (Nova-direct) when available.                                                                                                                     |

### Protocol gaps flagged

All five CV1 issues apply (no callback channel, narrow console
field, `snapshot` split, exit-code-1 lumping, `attach_disk.mount_path`

- `disk_ref` polymorphism + no `build_image`). OVH-specifics:

* No async event channel at all (poll only; same as Hetzner).
* Console is noVNC web URL (not SSH-tunneled, not captured text via
  wrapper).
* `snapshot_vm` (non-destructive) and `snapshot_volume` (Cinder)
  are both supported — closer to GCP/Azure than to Hetzner's
  vm-only.
* Server-side label filtering is **absent** at the wrapper layer
  (Nova-direct supports `metadata` filtering; wrapper does not).

Cross-reference with prior items (compressed):

- **(GCP-1 cloud-enforced TTL)** **NO** — neither `cloud_delete` nor
  `cloud_deallocate`. `achieved_enforcement` ∈ `{in_vm, daemon_reaper}`.
- **(GCP-2 async-by-default)** Partial. Wrapper hides Nova's
  work-request layer; lifecycle is poll-status-until-target.
- **(GCP-3 OIDC in-VM identity)** **NO** — same as Hetzner (OVH-1).
- **(GCP-4 locality bundle)** `{region}` only; Nova AZ is constant
  `nova` per region. Same shape as Hetzner.
- **(GCP-5 image-family vs concrete)** **No image families.** OVH
  public image **names resolve to "latest patched"** at provision —
  drift unless pinned to a specific UUID.
- **(AZ-1 / OCI-1 TTL enforcement)** Floor: `in_vm` / `daemon_reaper`.
- **(AZ-2 restore-into-existing-VM)** **YES, via `reinstall`** — third
  cloud after Azure and Hetzner.
- **(AZ-3 session group cascade)** **NO** native group-cascade.
  Closest is name-prefix sweep (`name=ah-<group>-*`); adapter-side.
- **(AZ-4 console artifacts with TTL)** YES — noVNC URL ~5-minute TTL.
- **(AZ-5 generalize-is-destructive)** **NO** — snapshots are
  non-destructive.
- **(OCI-2 percentComplete)** **NO at wrapper layer**; Nova-direct
  exposes partial `progress`. Protocol field is `null` for OVH.
- **(OCI-3 console multi-shape)** YES — `console_url` +
  `console_url_expires_at`; Nova-direct also offers text log.
- **(OCI-4 X.509 in-VM identity)** **NO** — shared-secret fallback
  via `user_data` (OVH-1).
- **(OCI-5 compartment scope)** **NO** — OVH project is the closest
  analog. Project creation requires payment-method validation, so AH
  treats project as **input**, not an adapter-managed primitive.
- **(HC-1 shared-secret in-VM auth)** **APPLIES** — restated as OVH-1.
- **(HC-2 stop_pauses_billing=false)** **APPLIES** with monthly-vs-hourly
  nuance — restated as OVH-2.
- **(HC-3 is_authoritative=true)** **DOES NOT APPLY** for hourly
  billing (rounding + invoice reconciliation); inverted as OVH-3.

### OVH-specific protocol additions

The OVH-specific additions are **small in number** because most of
OVH's lifecycle surface is inherited from OpenStack (covered in
CV10) and most of its delta from prior CV1–CV5 clouds restates
Hetzner-shape gaps.

- **(OVH-1) Shared-secret in-VM auth** (restates HC-1) — OVH has no
  in-VM cloud-signed identity (§3). The protocol's `auth.kind =
"shared_secret"` fallback applies. Cross-cuts CV5, CV6, likely CV7.
- **(OVH-2) Stop-pause billing is monthly-vs-hourly dependent**
  (extends HC-2). Hetzner's bool `stop_pauses_billing` is
  insufficient; CV13 should expose a string enum
  `{"never_monthly", "next_hour_boundary_hourly", "never_hourly"}`.
- **(OVH-3) Authoritative-billing flag varies per-instance** (extends
  HC-3 inverted). `monthly` instances → authoritative; `hourly` →
  estimated (month-end reconciliation). CV13's
  `cost_report.is_authoritative` should be **per-resource**, not
  per-cloud.
- **(OVH-4) Bootstrap-is-interactive** (new). OVH is the first cloud
  in CV1–CV6 where adapter bootstrap requires **human browser
  consent** (§4.1). CV13 capabilities response should surface
  `bootstrap_requires_human_consent: bool` so the TUI/daemon prompts
  "open this URL to authorize" rather than failing with a 403.
- **(OVH-5) Dual-surface authentication** (new). OVH is the only
  cloud where one adapter holds two unrelated auth contexts (OVH
  three-token + OpenStack user/pass) and routes ops by surface. CV13
  need not model this directly, but the capability report should
  expose `auth_surfaces: ["ovh-wrapper", "openstack-keystone"]` to
  support code-share with CV10 (the OpenStack adapter could accept
  OVH-Keystone creds for the OpenStack subset, with no OVH code).

Five additions; three are extensions of prior Hetzner items.
**OVH adds little truly new capability surface** beyond CV1–CV5 —
the expected outcome of "OVH Public Cloud is OpenStack underneath".

## Conclusion: is OVH the right CV52+ target, and how much code can be shared with CV10?

The campaign roadmap puts OVH at CV52+ for **code-share with CV10
(OpenStack)**. This research confirms the judgement:

- **Lifecycle ops (provision, start, stop, snapshot, restore, destroy,
  attach_disk, list, get_console) are implementable entirely via
  OpenStack APIs** (Nova/Glance/Cinder/Neutron) with Keystone tokens
  minted from `POST /cloud/project/{sn}/user`. This is **~85% of
  adapter code volume** and is **bit-for-bit identical to the CV10
  adapter**. Share via one crate `crates/ah-cloud-openstack-lib/`
  consumed by both `ah-cloud-openstack` and `ah-cloud-ovh`.
- **OVH-specific code (~15%)**: three-token signing (~150 LoC, or
  zero if delegating to `ovh-python`); the bootstrap UX (~200 LoC
  TUI); `GET /cloud/price` (~50 LoC); optional wrapper niceties
  (project listing, vouchers, invoices) not on the hot path.

**Verdict**: OVH Public Cloud is a **superset** of OpenStack in
capability (adds billing + project bookkeeping) and a **subset** in
lifecycle (anything OVH does, plain OpenStack does via the same APIs).
Sequence **CV10 before CV52+**, as the roadmap proposes; OVH is a
thin flavored wrapper around the OpenStack substrate.

Two risks for CV52+:

1. **Bootstrap UX** (OVH-4) — the only place in CV1–CV6 where the
   adapter cannot be fully non-interactive. CV13 design dependency.
2. **Per-instance billing-mode variability** (OVH-2 + OVH-3) — the
   cost-report shape must distinguish hourly vs monthly per resource
   or AH silently mis-reports for OVH monthly customers.

Neither is a show-stopper. **Recommendation: keep OVH at CV52+, after
CV10 lands, sharing `ah-cloud-openstack-lib`.**

## Sources

OVH-branded API & SDKs:
[OVH API Console](https://api.ovh.com/console/),
[OVH Public Cloud product](https://www.ovhcloud.com/en/public-cloud/),
[`ovh-python`](https://github.com/ovh/python-ovh),
[`go-ovh`](https://github.com/ovh/go-ovh),
[`ovhcloud-rs` (community)](https://github.com/ovh-rs/ovhcloud-rs),
[`ovh-cli` (community Python)](https://github.com/yadutaf/ovh-cli),
[OVH Manager API authentication](https://help.ovhcloud.com/csm/en-api-getting-started-ovhcloud-api),
[`/auth/credential` flow](https://api.ovh.com/console/#/auth/credential~POST).
OpenStack surfaces (underlying):
[OVH OpenStack Horizon](https://horizon.cloud.ovh.net/),
[OVH OpenStack Keystone catalog](https://docs.ovh.com/gb/en/public-cloud/configure_user_access_to_horizon/),
[Nova API ref](https://docs.openstack.org/api-ref/compute/),
[Glance API ref](https://docs.openstack.org/api-ref/image/),
[Cinder API ref](https://docs.openstack.org/api-ref/block-storage/),
[`openstacksdk`](https://docs.openstack.org/openstacksdk/latest/),
[Packer OpenStack plugin](https://developer.hashicorp.com/packer/integrations/hashicorp/openstack).
Lifecycle:
[`POST /cloud/project/{sn}/instance`](https://api.ovh.com/console/#/cloud/project/%7BserviceName%7D/instance~POST),
[`POST .../instance/{id}/snapshot`](https://api.ovh.com/console/#/cloud/project/%7BserviceName%7D/instance/%7BinstanceId%7D/snapshot~POST),
[`POST .../instance/{id}/reinstall`](https://api.ovh.com/console/#/cloud/project/%7BserviceName%7D/instance/%7BinstanceId%7D/reinstall~POST).
Pricing:
[`GET /cloud/price`](https://api.ovh.com/console/#/cloud/price~GET),
[OVH Public Cloud pricing page](https://www.ovhcloud.com/en/public-cloud/prices/).
In-VM metadata:
[OpenStack metadata service](https://docs.openstack.org/nova/latest/user/metadata.html).
Mocking:
[`mockito`](https://docs.rs/mockito),
[`wiremock`](https://docs.rs/wiremock),
[VCR.py](https://vcrpy.readthedocs.io),
DevStack-in-Incus (forward reference: CV12).
