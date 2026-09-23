<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — OpenStack (Nova + Glance) research
milestone: CV10
status: Draft, Research
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is a **generic OpenStack deployment** — public-cloud
operators that resell OpenStack (OVH, Infomaniak, CityNetwork,
OpenMetal, Cleura, telco clouds), private on-prem deployments
(RHOSP, Canonical Charmed OpenStack, Mirantis MOSK, StarlingX), and
developer single-node distributions (DevStack, MicroStack,
Kolla-Ansible all-in-one). Feeds CV13 (adapter protocol), CV12
(Incus harness — DevStack-in-Incus is its flagship integration
lane), and the eventual `ah-cloud-openstack` implementation
(scheduled CV44+). The CV6 OVH research is a sibling that delegates
~85% of its lifecycle surface to this document; the estimate is
reconfirmed in the conclusion. Mirrors prior CV1–CV9 research docs
for direct comparison.

Versions referenced (mid-2026): OpenStack releases **2025.1
"Epoxy"** and **2025.2 "Flamingo"**; Nova v2.1 microversion `2.96`
(Epoxy default); Glance v2; Cinder v3; Neutron v2.0; Keystone v3;
Heat v1; `openstacksdk` 4.x; `python-openstackclient` 8.x;
`openstack-sdk-rust` (community) 0.20.x.

**Headline framing.** OpenStack is the third **"user controls the
substrate"** target in the campaign (after CV8 KubeVirt, CV9 Nomad),
with two distinguishing properties that put it in its own class:

1. **OpenStack is the canonical "cloud-shape" cloud.** Unlike
   KubeVirt's declarative-CRD inversion (KS-1) and Nomad's four-
   layer job/group/alloc/task hierarchy (NM-2), OpenStack is an
   **HTTP RPC cloud with a flat one-object-per-VM model** — Nova
   servers behave like AWS EC2 instances, Glance images like AMIs,
   Cinder volumes like EBS, Keystone tokens like IAM Identity
   Center sessions. Every CV1–CV7 mental model transfers without
   adjustment. This makes OpenStack the cheapest second local cloud
   to add and the **canonical reference** for what "cloud-VM
   lifecycle" means.
2. **Massive operator variance.** Unlike a vendor cloud (one AWS,
   one GCE), there is no single OpenStack — Mitaka (2016) through
   Flamingo (2025.2) all live in production. API microversions,
   available services, default policies, image formats, snapshot
   semantics, and endpoint discovery vary per deployment. The
   adapter must **probe at startup** (like CV8/CV9) and degrade
   gracefully — no "always-present" capability list. **Largest
   intra-cloud variance in the entire campaign.**

## 1. Nova instance lifecycle

### 1.1 `POST /v2.1/servers` — the create call

The canonical provisioning call is
[`POST /v2.1/servers`](https://docs.openstack.org/api-ref/compute/?expanded=create-server-detail#create-server)
on the **Nova** compute endpoint discovered from the Keystone service
catalog (`type: compute`, e.g.
`https://compute.gra11.cloud.ovh.net/v2.1/`,
`https://compute.dc1.example.com:8774/v2.1/` for a private cloud,
`http://192.168.42.10/compute/v2.1/` for DevStack). Fields AH cares
about:

Required fields: `name`, `flavorRef`, `imageRef` (unless using
`block_device_mapping_v2` for boot-from-volume — §6.2), `networks`.
Optional fields AH uses: `key_name` (keypair uploaded via
`POST /os-keypairs`); `user_data` (base64 cloud-init, 64 KB);
`metadata` (K/V dict ≤128 entries — **first-class server
metadata**, unlike OVH's wrapper); `availability_zone`;
`block_device_mapping_v2`; `security_groups`; `config_drive`
(forces a metadata CD-ROM); `scheduler_hints` (anti/affinity);
`tags` (microversion ≥ 2.26 — **distinct from metadata**,
searchable server-side via `?tags=`).

Response is `202 Accepted` with the server's UUID and `status:
"BUILD"`. Nova is **synchronous-looking but asynchronously-
completing**: HTTP returns once the row is in the DB; scheduling,
image staging, network plumbing, and qemu launch happen behind the
scenes over seconds-to-minutes.

```bash
# OpenStackClient (canonical CLI)
openstack --os-region-name RegionOne server create ah-s42-7f3a \
  --flavor m1.small --image ubuntu-24.04 \
  --key-name ah-host --user-data cloud-init.yml \
  --network ah-session-net \
  --property ah_session_id=s-42 --property ah_managed=true \
  --tag ah-managed --tag session=s-42 \
  --wait
```

```python
# openstacksdk (recommended for the v0 adapter)
import openstack
conn = openstack.connect(cloud="ah-target")
server = conn.compute.create_server(
    name="ah-s42-7f3a",
    flavor_id=flavor.id, image_id=image.id,
    networks=[{"uuid": net.id}],
    key_name="ah-host", user_data=base64_cloudinit,
    metadata={"ah_session_id": "s-42", "ah_managed": "true"},
    tags=["ah-managed", "session=s-42"],
)
conn.compute.wait_for_server(server, status="ACTIVE", failures=["ERROR"])
```

Raw HTTP equivalent is `POST $NOVA_URL/servers` with header
`X-Auth-Token: $KEYSTONE_TOKEN` and `OpenStack-API-Version: compute
2.96` — useful for adapter unit tests using record-replay (§7.3).

### 1.2 State machine

Nova's two-axis state is **the prototype both Azure (AZ-1
`provisioningState` × `powerState`) and KubeVirt (KS-2 `VM` × `VMI`)
imitate**. `server.status` (`BUILD | ACTIVE | SHUTOFF | PAUSED |
SUSPENDED | RESIZED | REBUILD | REBOOT | SHELVED |
SHELVED_OFFLOADED | RESCUE | ERROR | DELETED | SOFT_DELETED`)
tracks lifecycle stage; the parallel `OS-EXT-STS:task_state`
(`spawning`, `image_snapshot`, `rebuilding`, `deleting`, …) tracks
in-flight operations. `(status, task_state)` is the canonical
liveness probe — `ACTIVE` alone does not mean "no operation in
progress" (a snapshot sets `task_state: image_snapshot` without
leaving ACTIVE). Poll `GET /servers/{id}` at 1–2 Hz or use
`wait_for_server(...)`. Microversion ≥ 2.45 also exposes
`server.locked: bool` — a locked server rejects most mutations.

Headline transitions:

```
BUILD → ACTIVE ⇄ SHUTOFF (os-stop) ⇄ ACTIVE (os-start)
              ⇄ PAUSED  (pause; CPU paused, RAM retained; billing varies)
              ⇄ SUSPENDED (suspend; RAM serialized to disk)
              ⇄ SHELVED → SHELVED_OFFLOADED (shelve; archived to Glance, host released)
              ↘ REBOOT / HARD_REBOOT → ACTIVE
              ↘ REBUILD → ACTIVE (preserves UUID + IPs + ports; swaps image — §6.2)
              ↘ RESIZED → VERIFY_RESIZE → ACTIVE (flavor change)
              ↘ ERROR | SOFT_DELETED → DELETED
```

### 1.3 The action menu

Nova routes all mutations through `POST /servers/{id}/action` with
the action name as the top-level JSON key: `reboot`
(SOFT/HARD), `os-stop` / `os-start`, `pause` / `unpause`,
`suspend` / `resume`, `shelve` / `unshelve` (archives to Glance,
frees the host after `shelved_offload_time`), `lock` / `unlock`,
`rebuild` (in-place re-image — §6.3), `createImage` (live
snapshot — §2.3), `os-getConsoleOutput`.

**The single most important "did I just charge the user for
nothing?" question is whether `os-stop` pauses billing.** The
answer is **operator-defined** — no Nova-level commitment.
OpenMetal, DevStack, most Charmed/Kolla private clouds do not bill
at all (no billing engine). OVH (CV6) does not pause on hourly.
Public resellers vary. CV13 exposes `stop_pauses_billing` as a
per-cloud bit (HC-2 / OVH-2); OpenStack adapters report `unknown`
unless overridden. **For AH session teardown, `DELETE` is the
unambiguously correct default.** `shelve` is the OpenStack-specific
stop-and-keep primitive — could be used as a pause-and-resume tier
on cheap private clouds, but AH defaults to `DELETE` for portability.

### 1.4 TTL / auto-termination

**No native delete-after-N-hours in Nova.** Unlike GCE's
`maxRunDuration` + `instanceTerminationAction=DELETE` (GCP-1).
Two patterns substitute: **Heat stacks** with
`OS::Heat::AutoScalingPolicy` triggered by a wall-clock alarm (Heat
is operator-optional, not present on DevStack defaults), or
**in-VM `shutdown -h +N` + daemon-side reaper** sweeping
`ah_ttl_at` metadata. `achieved_enforcement` ∈ `{in_vm,
daemon_reaper}` default; `heat_stack` when Heat is present (OS-2 —
Heat-flavoured analog of KS-3's `cluster_cronjob`).

## 2. Image build and distribution

### 2.1 Glance — the image service

Glance v2 is OpenStack's image registry. Catalog via `openstack
image list` / `openstack image show`. Images have **format**,
**container format**, **visibility**, **owner project**, **size**,
**status** (queued / saving / active / killed / deleted), **min_disk**
/ **min_ram** flavor constraints, **virtual size** (sparse), and
arbitrary **properties** (`hw_qemu_guest_agent=yes`,
`hw_firmware_type=uefi`, `os_distro=ubuntu`,
`architecture=x86_64`).

```bash
openstack image create ah-base-x86_64-v1 \
  --file ah-base.qcow2 --disk-format qcow2 --container-format bare \
  --min-disk 30 --min-ram 2048 \
  --property hw_qemu_guest_agent=yes \
  --property os_distro=ubuntu --property architecture=x86_64 \
  --tag ah-base
```

### 2.2 Image formats

**`qcow2`** is the AH primary for CV15 publishing — qemu-native,
sparse, supports backing files; default for KVM-backed deployments.
**`raw`** is required by some Cinder backends (Ceph RBD prefers raw

- clone-on-write); convert in CV15 per-target only if the backend
  demands. **`vmdk`**, **`vhd`/`vhdx`**, **`iso`**, and legacy
  `aki`/`ari`/`ami` are out of scope.

Some operators (notably Ceph-backed) enable **automatic image
conversion at upload**: Glance's `[image_conversion]` task
transparently rewrites qcow2 → raw on `image_create`. The adapter
must not assume on-disk format equals upload format — re-read
`disk_format` from Glance after upload.

### 2.3 Snapshot creation

`POST /servers/{id}/action {"createImage": {"name": "...",
"metadata": {...}}}` triggers a **live snapshot** by default
(instance stays `ACTIVE`; `task_state` cycles `image_snapshot →
image_pending_upload → image_uploading → null`). The new image
appears in Glance with `visibility=private`, owned by the same
project, with `base_image_ref`, `instance_uuid`,
`image_type=snapshot`. Time to completion: 30–120 s for a typical
30 GB qcow2 with COW backing; longer for raw + Ceph (full RBD clone).
Cinder volume snapshots are the parallel `POST /v3/{project_id}/
snapshots {volume_id, name}` — covered in §6.

### 2.4 Image visibility — sharing across projects

Glance v2 visibility states are `private` (default; owner project
only), `shared` (owner plus explicit members via `openstack image
add project member` + recipient `--accept`), `community` (visible
to all projects, not in their default list), and `public` (visible
and listed everywhere; admin-role only by default policy). For AH
base-image distribution within a single deployment, **shared** per
project is the right path; **community** if the operator grants the
visibility-change role. Cross-deployment distribution requires
re-uploading per cloud — no Glance federation.

### 2.5 Packer + cloud-native build

`packer-plugin-openstack` is the cross-cloud-OpenStack image build
path. Same plugin works against DevStack, OVH, Cleura, OpenMetal,
any private cloud — only Keystone credentials and target flavor /
network / source-image differ. CV15 uses this as the canonical OS
recipe; per-operator wrappers (CV6 OVH, future per-operator forks)
only change the `clouds.yaml` entry consumed by the Packer source
block.

### 2.6 Glance import from URL — optional but increasingly common

Modern Glance (Pike+) has a [`POST /v2/images/{id}/import`](https://docs.openstack.org/api-ref/image/v2/?expanded=image-import-detail#image-import)
flow with `web-download` method: the cloud fetches the image from a
URL the adapter supplies, avoiding the upload-from-workstation round
trip. Comparable to DO-3 (DigitalOcean URL upload). Not all
operators enable it; capability discovery via `GET /v2/info/import`
returns `import-methods` array. CV13 already proposes `build_image.
from_url: bool` for DO-3 — OpenStack reports `true` when the import
service is present.

## 3. In-VM metadata service

OpenStack's metadata service exposes both the EC2-compatible
(`http://169.254.169.254/latest/meta-data/`, legacy subset) and
OpenStack-native flavours
(`http://169.254.169.254/openstack/latest/meta_data.json`,
preferred). Returned JSON includes `uuid`, `name`, `hostname`,
`availability_zone`, `project_id`, `public_keys`, free-form `meta`
(K/V — AH writes `ah_session_id`, `ah_managed`, `ah_ttl_at` here),
plus `random_seed` and `devices`. User-data is at
`/openstack/latest/user_data` (raw).

**No auth header required** (same as Hetzner / OVH; unlike AWS
PUT-token, GCE `Metadata-Flavor: Google`, Azure `Metadata: true`,
OCI `Authorization: Bearer Oracle`). Served by `nova-api-metadata`,
typically via a Neutron metadata proxy in the tenant's router
namespace, reached over the link-local route on the primary
interface.

**`config_drive` fallback.** Deployments without a working metadata
proxy (provider-network-only, Ironic bare metal) inject the same
JSON via a virtual CD-ROM at `/dev/disk/by-label/config-2`.
cloud-init reads either source. Adapter sets `config_drive=true`
on `create_server` if the operator has flagged the deployment as
metadata-service-less.

**Identity-token endpoint: none.** Nova's metadata service mints
neither signed JWTs nor X.509 cert chains. Same gap as Hetzner
(HC-1) and OVH (OVH-1). The in-VM agent → daemon handshake uses
the **shared-secret** fallback (`auth.kind = "shared_secret"`)
injected via `user_data`. Captured as OS-1 below — restates
HC-1 / OVH-1 without new capability surface. cloud-init is
universally supported by modern distro cloud images (Ubuntu,
Debian, Rocky, AlmaLinux, openSUSE, Fedora CoreOS); custom AH base
images must include and enable it.

## 4. Authentication models for the adapter binary

OpenStack's identity service **Keystone** is the central auth
authority. The wire model is **bearer tokens** issued from a
combination of identity source, project scope, and role assignments.

### 4.1 Keystone v3 token issuance

`POST $OS_AUTH_URL/auth/tokens` with a JSON `auth` body specifying
identity method (`password`, `application_credential`, `token`, or
federation) and scope (project, domain, or system) returns HTTP 201
with the token in the `X-Subject-Token` header and a body containing
`expires_at`, the `catalog` (list of endpoints per service), and the
caller's roles. A scoped token expires in **1 hour by default**
(operator-configurable via `[token]/expiration`); some clouds
default to 4 h or 24 h. Adapters must handle renewal — both
`openstacksdk` and `python-openstackclient` do this transparently.

### 4.2 Auth methods

- **Password** — interactive default. Bad for long-lived adapters
  (stores user password); avoid.
- **Application Credentials** (Queens+) — **recommended for the AH
  adapter.** Created per-user, per-project, with optional `roles`
  (a strict subset of the user's roles), optional `expires_at`,
  optional `access_rules` (Train+; per-method-path allowlist).
  Revocable independently. Survives the user's password change.
- **Token re-scope** — re-scope an existing unscoped token to a
  project/domain; used after federated login.
- **Federation** (SAML, OIDC, Mellon, K2K) — operator-dependent;
  several public OpenStacks integrate with the operator's account
  system this way. Not portable enough for the adapter default.

### 4.3 `clouds.yaml` and environment variables

The de-facto config file is `~/.config/openstack/clouds.yaml` (or
`/etc/openstack/clouds.yaml`), consumed by both `python-openstackclient`
and `openstacksdk`:

```yaml
clouds:
  ah-devstack:
    auth:
      {
        auth_url: http://192.168.42.10/identity/v3,
        project_name: ah,
        project_domain_name: Default,
        username: ah-svc,
        user_domain_name: Default,
        password: '...',
      }
    region_name: RegionOne
    interface: public
    identity_api_version: 3
  ah-ovh:
    auth:
      {
        auth_url: https://auth.cloud.ovh.net/v3/,
        application_credential_id: '...',
        application_credential_secret: '...',
      }
    region_name: GRA11
    auth_type: v3applicationcredential
```

Alternative: the `OS_*` env-var convention
(`OS_AUTH_URL`, `OS_USERNAME`, `OS_PASSWORD`, `OS_PROJECT_NAME`,
`OS_APPLICATION_CREDENTIAL_ID`, `OS_APPLICATION_CREDENTIAL_SECRET`,
`OS_REGION_NAME`, `OS_INTERFACE`, …) — both SDKs read these as a
fallback. The adapter must accept either source.

### 4.4 Recommended profile for AH

One-time `ah-cloud-openstack bootstrap`: from a password-
authenticated session, mint an **application credential** scoped to
the target project with the minimum role set (`compute_operator` +
`image_operator` + `volume_operator` + `network_member`, or just
`member` on clouds without fine-grained roles); optionally attach
`access_rules` (server-enforced per-method-path allowlist). Store
`{auth_url, application_credential_id, application_credential_
secret, region_name, project_id}` in the host secret store. Per-op
runtime: `openstacksdk`'s token-cache helper handles renewal; the
adapter sees only scoped tokens. One application credential per
OpenStack project; multi-project AH runs bootstrap per project.

OpenStack (CV10) has **4 auth shapes** (password, application
credential, token re-scope, federation) with per-service-role
granularity (optional per-method-path via `access_rules`) and
operator-enabled federation (OIDC/SAML/K2K) — sits roughly between
CV4 (OCI) and CV8 (Kubernetes) on the CV1–CV10 auth-surface
spectrum.

OpenStack's application-credential model with `access_rules` is the
closest CV1–CV10 analog of the OVH three-token `accessRules` list,
but **without** the interactive browser-consent step — service
operator can mint creds programmatically. **OVH-4
(bootstrap-is-interactive) explicitly does not apply** to native
OpenStack.

## 5. Cost signals

OpenStack diverges most sharply from CV1–CV9 here: **there is no
standard cost API**. The historical telemetry stack is deprecated
or removed (Ceilometer deprecated as metering backend; Gnocchi
unmaintained since ~2020; Panko removed in Train+; CloudKitty
maintained but niche, mostly at private-cloud operators that bill
internal departments). **No OpenStack-standard "give me the hourly
cost of this flavor" endpoint exists.** CV13 accepts `cost: null`
as a valid response shape for OpenStack adapters (same conclusion
as KS-5 for KubeVirt, but for a different reason — KubeVirt has no
concept of price; OpenStack had one and the ecosystem let it
bit-rot).

The portable path is an **operator-supplied price map**: a
`pricing.yaml` config file (`{flavor_id -> hourly_rate_eur}`);
adapter reads it; absent file → `cost: null`. For operators with a
wrapper pricing API (OVH `GET /cloud/price`, Infomaniak's billing
portal, OpenMetal's price page) the OS adapter delegates to a
per-operator helper — same pattern CV6 holds for OVH. The
adapter's job is to expose `provisioned_at`, `destroyed_at`,
`flavor_id`, `volume_gb`, `snapshot_gb_months`; the daemon
multiplies through the price map. `cost_report.is_authoritative`
is **always `false`** for native OpenStack; per-resource when
wrapped (OVH-3).

## 6. Snapshot + restore

OpenStack ships **two distinct snapshot mechanisms**:
**instance snapshot** (`POST /servers/{id}/action {"createImage":
…}`, root disk packaged as a Glance image — live,
non-destructive, 30–120 s) and **volume snapshot**
(`POST /v3/{project}/snapshots {volume_id, name}`, block-level diff
in the Cinder backend — instant for COW Ceph/LVM/ZFS, minutes for
`dd`-based; `force: true` to snapshot an in-use volume on older
Cinders). Cinder also offers **volume backup**
(`POST /v3/{project}/backups`) — full copy to a separate store
(Swift/NFS/Ceph backup pool), survives volume deletion. For
ephemeral-disk instances only the first path works; for
boot-from-volume both work and the volume snapshot is cheaper.

**Boot-from-volume is the AH default.** `openstack server create
--block-device-mapping vda=ubuntu-24.04:image:30:true` creates a
30 GB Cinder volume from the source image, attaches as `/dev/vda`,
and deletes on instance termination. Unlocks Cinder snapshot/
restore, allows live migration on supporting operators, and avoids
the ephemeral-disk-is-lost-on-host-failure trap.

**Restore — three shapes:** new instance from instance snapshot
(`POST /servers` with `imageRef=<snapshot>`; fresh UUID/IPs); new
volume + new instance from volume snapshot (`POST /v3/volumes
{snapshot_id}` then `POST /servers`; right for fork workflows);
**in-place rebuild** (`POST /servers/{id}/action {"rebuild":
{"imageRef": "<snapshot>"}}`; **preserves UUID, ports, floating
IPs, fixed IPs, MAC addresses, SSH host keys** — maps cleanly to
the protocol's `restore.target_vm_id` (AZ-2) shape). OpenStack is
the **fourth cloud after Azure, Hetzner, OVH and KubeVirt** to
support clean in-place rebuild. For boot-from-volume instances,
the equivalent "detach boot volume, attach fresh volume from
snapshot, reboot" path exists Cinder-side and is typically faster.

**No native snapshot-policy primitive.** AH-side daemon reaper
sweeping by `ah_expire_after=<ISO>` metadata is the portable answer
— same shape as every other cloud in CV1–CV9.

## 7. Mocking strategies (cross-reference CV11 + CV12)

OpenStack has the **richest mock-and-emulator surface in the entire
campaign** because OpenStack itself is open source and a full
single-node deployment fits on a developer workstation.

**DevStack (CV12 primary integration backend).** Boots a full
OpenStack cloud — Keystone + Nova + Glance + Cinder + Neutron +
(optionally) Heat, Swift, Octavia — in a single VM in ~30–45 min
on first boot, libvirt+KVM Nova driver, LVM or Ceph Cinder backend.
**Real APIs, real state machines, real metadata service, real
cloud-init flow.** The CV12 harness runs DevStack inside an Incus
VM with `raw.qemu: "-cpu host"` (nested KVM), ~4 vCPU, ~8 GB RAM,
~40 GB disk; cloud-init installs `git` + Python, creates the
`stack` user with passwordless sudo, writes `/opt/stack/local.conf`
(admin/db/rabbit/service passwords + enabled services), clones
`opendev.org/openstack/devstack`, runs `./stack.sh`. Budget:
**~8 GB RAM, ~40 GB disk, ~30 min first boot, ~3 min per subsequent
provision-snapshot-restore-destroy battery**. Heavier than the CV9
Nomad lane (~2–3 GB) and CV8 KubeVirt lane (~3–5 GB) but affordable
on Linux CI with nested KVM. **Apple Silicon / stock GH-Actions
runners cannot host this lane**. Cache the booted DevStack image as
an Incus snapshot for re-use across test runs.

**Kolla-Ansible all-in-one** (production-flavour, every service in
a container, ~12 GB RAM) is useful for CV15 image-build pipeline
testing. **MicroStack** (snap-based, single-host, ~4 GB RAM, no
Heat/Octavia by default) is a reasonable third option for
resource-constrained CI.

**Unit-test mocks.** `responses` / `vcr.py` (Python) for cassette-
based HTTP record-replay (cassettes recorded once against DevStack,
replayed forever); `httpmock` / `mockito` / `wiremock` for the
Rust port; `openstacksdk`-internal fixtures (`openstack.tests.unit`)
for type-correct fakes; OpenAPI-driven mocks via `prism` (Stoplight)
once Nova/Glance/Cinder ship complete schemas (Antelope+, partial
in 2025.1). Recommendation: **DevStack-in-Incus for the full
battery; `responses`/`vcr.py` cassettes for fast unit tests; SDK
fixtures for type-level correctness**.

**Real-cloud smoke.** Operator's cheapest flavor ~€0.005–0.01/hour;
a full create-snapshot-rebuild-destroy run finishes in 3–5 min,
< €0.001. Comparable to Hetzner / OVH.

## 8. Adapter binary candidate technologies

Five candidate strategies:

- **(a) Python + `openstacksdk`** — official, most complete SDK,
  covers microversion negotiation, handles `clouds.yaml`. Python
  runtime on every workstation; cold start ~600 ms.
- **(b) Shell + `openstack` CLI** (`python-openstackclient`) —
  first-party; ~12 endpoints cover AH; quick prototype. Per-call
  ~300 ms cold start; same Python dep.
- **(c) Rust + `openstack-sdk-rust` (community,
  [github.com/gtema/openstack](https://github.com/gtema/openstack))**
  — single binary; ~50 ms cold start. Community 0.20.x in 2026-06;
  lags first-party SDK ~6 months; no `clouds.yaml` parity yet.
- **(d) Rust + thin custom HTTP client** (`reqwest` + serde) —
  smallest footprint; full control over microversion headers. All
  endpoint shapes hand-rolled; reinvents Keystone token cache.
- **(e) Go + `gophercloud`** — mature, well-tested, single binary,
  good `clouds.yaml` support. Adds Go toolchain to AH's mix.

### Recommendation

**For v0 (CV44+): Strategy (b) — shell + `openstack` CLI.** Matches
CV5 Hetzner and CV6 OVH v0 recommendations. CLI is first-party,
the ~12 endpoints AH touches all have working CLI surface, and
`clouds.yaml` is free. One shell script (~700–900 LoC including
snapshot/rebuild branches and metadata-emission wrappers) is a
working adapter without re-implementing Keystone token refresh or
microversion negotiation. Same Python dep as the Packer image-build
path AH already needs for CV15.

**For the stabilised adapter: migrate to Strategy (a) within a
shared Python package** — the `ah-cloud-openstack-lib` proposed by
CV6 §10 (consumed by both `ah-cloud-openstack` and `ah-cloud-ovh`).
The Rust port (Strategy (c)) becomes viable when
`openstack-sdk-rust` catches up on microversion coverage; revisit
12–18 months after v0 ships. **OpenStack is the only cloud in
CV1–CV10 where the official Python SDK is unambiguously the right
runtime** — AWS/GCE/Azure/OCI all have strong Rust stories.

## 9. Common gotchas

- **Version skew is the headline risk.** Mitaka (2016) through
  Flamingo (2025.2) all live in production. AH must probe and
  degrade: `tags` filtering needs microversion ≥ 2.26 (else fall
  back to slower `metadata` filter); application credentials need
  Queens (2018); `access_rules` need Train (2019); Glance
  `web-download` needs Pike (2017); `os-shelve` may be policy-
  disabled.
- **Project quotas vary wildly.** Defaults (10 instances, 20 cores,
  50 GB volume) suffice for DevStack but block real workloads.
  HTTP 403 + `OverLimit` body identifies the specific quota that
  hit — surface it.
- **Security group + floating IP are separate concerns** — Neutron
  managed, not part of the Nova create call. A new VM may launch
  with only a private IP; adapter must `openstack floating ip
create` + `server add floating ip` to expose SSH. Operators vary
  on whether public IPv4 attaches by default (OVH does; private
  clouds typically do not). Capability bit `requires_floating_ip`.
- **Image format vs Cinder backend mismatch.** Uploading qcow2 to
  Ceph-backed Cinder triggers transparent qcow2 → raw conversion
  at first volume creation (5–60 s overhead). Pre-uploading raw
  avoids the conversion but doubles Glance storage.
- **`os-stop` does not guarantee billing pause** (§1.3). Always
  prefer `DELETE` for session end.
- **`SOFT_DELETED` reclaim window.** Operators with
  `reclaim_instance_interval > 0` keep deleted instances in
  `SOFT_DELETED` for hours; instance still counts against quota.
  Adapter `destroy` may need `forceDelete` to actually free
  resources.
- **Endpoint discovery via service catalog.** Never hard-code Nova/
  Glance/Cinder URLs — read them from the Keystone token's
  `catalog`. Use `interface: public` from outside, `internal` from
  inside.
- **Keypair upload is per-user, not per-project.** A keypair created
  by user A is invisible to user B in the same project. Service
  accounts (one application credential per project) sidestep this.
- **`config_drive` fallback.** Some Ironic / provider-network
  deployments need `config_drive=true` for cloud-init. Safe to set
  unconditionally when the operator's network plumbing is unknown
  — overhead is one extra qemu CD-ROM and ~64 KB.
- **Multi-cloud `clouds.yaml`** is the right primitive — both SDKs
  consume it. Don't invent an AH-specific OpenStack credential
  surface.

## 10. Map to the AH adapter protocol

| AH op         | OpenStack API call(s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Notes                                                                                                                                                                                                                                                                                                                                                                                                                          |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `version`     | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | Compiled-in `{adapter_name: "ah-cloud-openstack", adapter_version: "0.1.0", protocol_version: 1}`. The `probe` op (KS-9) is mandatory here: returns `{nova_microversion, glance_version, cinder_version, neutron_version, has_heat, has_octavia, has_swift, supports_tags, supports_app_creds, supports_app_cred_access_rules, supports_web_download, supports_shelve, requires_floating_ip, stop_pauses_billing: "unknown"}`. |
| `provision`   | If pubkey not uploaded: `POST /v2.1/os-keypairs` (look up by name first; `409` → reuse existing). → If session network missing: `POST /v2.0/networks`, `POST /v2.0/subnets`, `POST /v2.0/routers` + attach. → `POST /v2.1/servers` with `{name, flavorRef, imageRef, networks, key_name, user_data, metadata, tags, block_device_mapping_v2}`. → Poll `GET /servers/{id}` until `status == "ACTIVE"` and `task_state == null`. → If `requires_floating_ip`: `POST /v2.0/floatingips` + `POST /servers/{id}/action {addFloatingIp}`. → Read public + private IPs from `addresses[net_name]`. → Register daemon-reaper entry from `ttl_seconds`.                                                | `achieved_enforcement` ∈ `{in_vm, daemon_reaper, heat_stack}` (OS-2); never `cloud_*`. The `in-place rebuild` capability is captured here for the eventual `restore` call.                                                                                                                                                                                                                                                     |
| `attach_disk` | If spec: `POST /v3/{project}/volumes {size, image_id?, snapshot_id?, source_volid?}`. → Poll `GET /v3/{project}/volumes/{id}` until `status == "available"`. → `POST /v2.1/servers/{id}/os-volume_attachments {volumeId, device?}`. → Poll until `status == "in-use"`. → In-VM agent mounts `/dev/disk/by-id/virtio-...`.                                                                                                                                                                                                                                                                                                                                                                     | Same CV1–CV9 gap: `mount_path` belongs to the in-VM agent. OS volumes are **project-AZ-scoped**; the volume's AZ must match the instance's AZ or attach fails with `400`. Capability bit `hot_plug_supported: true` for KVM-backed Nova, `false` for some Ironic/PowerVM drivers (per-flavor probe).                                                                                                                           |
| `snapshot`    | `POST /v2.1/servers/{id}/action {"createImage": {"name": "ah-snap-<session>-<ts>", "metadata": {"ah_session_id": ..., "ah_kind": "vm-snapshot", "ah_source_vm": <id>}}}`. → Poll `GET /v2/images/{snap_id}` until `status == "active"`. → Return `snapshot_id` (Glance image UUID). For boot-from-volume instances: optionally also `POST /v3/{project}/snapshots {volume_id}`.                                                                                                                                                                                                                                                                                                               | **Non-destructive** live snapshot (instance stays ACTIVE). Volume snapshots use the parallel Cinder path. CV1 protocol split into `snapshot_vm` / `snapshot_volume` is supported natively; same shape as GCP/Azure.                                                                                                                                                                                                            |
| `restore`     | New-vm: `POST /v2.1/servers` with `imageRef=<snapshot uuid>`. New-vm-from-volume-snapshot: `POST /v3/volumes {snapshot_id}` then `POST /v2.1/servers` with `block_device_mapping_v2`. In-place: `POST /v2.1/servers/{id}/action {"rebuild": {"imageRef": "<snapshot>"}}`. **Matches AZ-2 shape.**                                                                                                                                                                                                                                                                                                                                                                                             | Three-shape response. OpenStack is the **fourth cloud** after Azure, Hetzner, OVH to support clean in-place rebuild. For boot-from-volume + Cinder snapshot, the volume-swap variant additionally preserves Cinder identity.                                                                                                                                                                                                   |
| `destroy`     | `DELETE /v2.1/servers/{id}`. → If operator has `reclaim_instance_interval > 0` and `force=true`: `POST /v2.1/servers/{id}/action {"forceDelete": null}`. → If per-session volumes attached without `delete_on_termination`: `DELETE /v3/{project}/volumes/{vid}`. → If session network created by adapter: `DELETE /v2.0/routers/{rid}/interfaces`, `DELETE /v2.0/subnets/{sid}`, `DELETE /v2.0/networks/{nid}`. → If floating IP created by adapter: `DELETE /v2.0/floatingips/{fid}`. → If per-session snapshots not retained: `DELETE /v2/images/{snap_id}`. `billing_hours = ceil((destroyed_at - created_at)/3600)`; **`billing_cost = null` by default** (no first-party pricing — §5). | `force=false` refuses if instance carries `ah_protected=true` metadata. `is_authoritative = false` always for native OpenStack; per-resource when wrapped by an operator with a pricing API (OVH-3).                                                                                                                                                                                                                           |
| `list`        | `GET /v2.1/servers/detail?tags=ah-managed` (microversion ≥ 2.26). → On older microversions: `GET /v2.1/servers/detail?metadata={"ah_managed":"true"}` (slower; some deployments do not index metadata). → Augment with `GET /v3/{project}/volumes/detail` for per-VM volume state if needed.                                                                                                                                                                                                                                                                                                                                                                                                  | Server-side filtering via `tags` is fast on Stein+; metadata filter is the universal fallback. Adapter probes once at startup and picks the right path.                                                                                                                                                                                                                                                                        |
| `get_console` | `POST /v2.1/servers/{id}/action {"os-getConsoleOutput": {"length": 65535}}` → returns boot-log text. **Plus** `POST /v2.1/servers/{id}/remote-consoles {"remote_console": {"protocol": "vnc", "type": "novnc"}}` (microversion ≥ 2.6) → returns `{url, type, protocol}` with a noVNC URL valid for **~5 minutes**.                                                                                                                                                                                                                                                                                                                                                                            | Populates both `console_text` (from `os-getConsoleOutput`) and `console_url` + `console_url_expires_at` (from `remote-consoles`). AZ-4 TTL semantics apply. OCI-3 multi-shape applies. No screenshot endpoint.                                                                                                                                                                                                                 |

### Protocol gaps flagged

All five CV1 issues apply (no callback channel, narrow console
field, `snapshot` split, exit-code-1 lumping, `attach_disk.mount_path`

- `disk_ref` polymorphism + no `build_image`). OpenStack-specifics:

* **No async event channel at all** (poll only; same as Hetzner /
  OVH / Nomad). Some operators run Zaqar (notifications service)
  but it is rarely enabled; not portable enough for the adapter to
  rely on.
* Console is **dual-mode**: text log (boot log only — does not stream)
  - noVNC URL (interactive, ~5 min TTL). The OCI-3 multi-shape
    console response covers this cleanly.
* `snapshot_vm` (non-destructive instance snapshot) and
  `snapshot_volume` (Cinder) are **both first-class** — closest
  match in CV1–CV10 to GCP's three-way image / disk-snapshot /
  machine-image split.
* Server-side filtering via `tags` is fast on Stein+; otherwise
  metadata-filter is the fallback.

Cross-reference with prior items (compressed):

- **GCP-1 / AZ-1 / OCI-1 (TTL)**: `in_vm | daemon_reaper |
heat_stack` — no `cloud_*` primitive.
- **GCP-2 (async-by-default)**: partial; no op handle —
  `task_state` polling substitutes.
- **GCP-3 / OCI-4 (signed in-VM identity)**: **NO** — shared-secret
  fallback (OS-1).
- **GCP-4 (locality bundle)**: `{region, availability_zone,
network_uuid, subnet_uuid}` — the cleanest four-tuple in CV1–CV10.
- **GCP-5 (image-family)**: no image families; record concrete UUID.
- **AZ-1 (two-axis state)**: **YES** — Nova invented this shape.
- **AZ-2 (restore-into-existing-VM)**: **YES, via `rebuild`** —
  oldest in-place-rebuild primitive in any cloud (Nova since 2010).
- **AZ-3 (session group cascade)**: closest is Heat stack when
  present; name-prefix sweep otherwise.
- **AZ-4 / OCI-3 (console TTL + multi-shape)**: YES — `console_text`
  - `console_url` (~5 min TTL).
- **AZ-5 (generalize destructive)**: **NO**.
- **OCI-2 (percentComplete)**: **NO** — task_state is enum.
- **OCI-5 (compartment)**: OpenStack `project` is the analog.
- **HC-2 (stop_pauses_billing)**: **operator-defined** — `unknown`.
- **HC-3 (is_authoritative)**: **FALSE always** native; per-resource
  when wrapped (OVH-3).
- **DO-1 (snapshot disrupts uptime)**: **NO** for instance snapshot.
- **DO-4 (region-scoped images)**: YES, project+deployment-scoped.
- **DO-6 (tags in metadata)**: YES via `meta` in `meta_data.json`.
- **KS-1 (declarative vs RPC)**: **NO** — RPC.
- **KS-3 (cluster_cronjob TTL)**: extended as `heat_stack` (OS-2).
- **KS-7 (network-kind)**: YES — provider/tenant/flat/vlan/vxlan.
- **KS-9 (runtime-probed capabilities)**: **YES, with the largest
  per-cloud variance in CV1–CV10**; `probe` is mandatory.
- **NM-1 (per-driver capabilities)**: per-hypervisor variance
  (libvirt, Ironic, VMware, Hyper-V).

### OpenStack-specific protocol additions

OS-specific additions are **small in number** because OpenStack is
the prototype several prior cloud-specific items copied (Nova
invented the two-axis state machine, the metadata service shape,
the rebuild-in-place primitive). OpenStack's distinctiveness is
_intra-cloud variance_, not new capability surface.

- **(OS-1) Shared-secret in-VM auth** (restates HC-1 / OVH-1) — no
  in-VM cloud-signed identity. `auth.kind = "shared_secret"` is the
  only viable adapter→daemon handshake. Cross-cuts CV5, CV6, CV7,
  CV10.
- **(OS-2) `achieved_enforcement` adds `heat_stack`** (extends
  KS-3). When Heat is present and the operator permits, AH packages
  the session as a Heat stack with a wall-clock-alarm-triggered
  auto-delete; cascades the entire session's resources. Durability
  comparable to `cloud_delete` without cloud-side native TTL.
- **(OS-3) Microversion-gated capabilities are per-cloud default,
  not exception.** The `probe` op should accept an optional **target
  microversion** the adapter pins to (default: highest mutual).
  Strong extension of KS-9: KubeVirt's probe returns a fixed
  snapshot; OpenStack's returns a (snapshot, microversion) tuple,
  re-probable at a lower microversion to widen compatibility. Same
  shape will help any multi-version REST cloud.
- **(OS-4) AZ enters the resource-scoping rule**. Cinder volumes
  are project+AZ scoped (attach fails on AZ mismatch); networks
  project+region; floating IPs project+network. The GCP-4 locality
  bundle should attach `availability_zone` as a **first-class**
  field. Cross-cuts CV1 (AWS AZ) and CV2 (GCE zone) with the same
  shape.
- **(OS-5) Glance image visibility is multi-state, not binary**
  (`private | shared | community | public`). DO-4 captured "images
  are region-scoped"; OpenStack adds the visibility axis. CV13's
  `build_image`/`publish_image` op needs a `visibility` enum;
  AWS / GCP / Azure map to a subset; OpenStack populates all four.

Five additions; three restate or extend prior items. Truly new
surface: **OS-3 (microversion-pinning probe) and OS-5 (four-state
visibility)** — both reflect that OpenStack is multi-version,
multi-operator, multi-deployment, not a fixed surface.

## Conclusion: CV44 target and 85% code-share with OVH

The campaign roadmap puts OpenStack at **CV44+ before OVH at
CV52+** so OVH can be a thin flavored wrapper around the shared
`ah-cloud-openstack-lib`. This research confirms sequencing and
magnitude: lifecycle ops (`provision`, `attach_disk`, `snapshot`,
`restore`, `destroy`, `list`, `get_console`) are entirely
OpenStack-native (Nova/Glance/Cinder/Neutron + Keystone), with the
same API calls, state-machine handling, metadata-service shape,
and in-place-rebuild primitive across **every OpenStack
deployment** — DevStack, OVH, Infomaniak, OpenMetal, Cleura, every
private cloud. This is **~85% of total adapter code volume** for
`ah-cloud-openstack` and **bit-for-bit identical to what
`ah-cloud-ovh` needs**. CV6's 85% estimate is **confirmed**.

The remaining ~15% per adapter is operator-specific:
`ah-cloud-openstack` needs the capability probe (OS-3), optional
Heat-stack TTL plumbing (OS-2), per-operator pricing config loader,
and DevStack-vs-real-operator CI smoke harness selection;
`ah-cloud-ovh` (per CV6 §10) needs three-token signing (~150 LoC),
bootstrap UX (~200 LoC TUI, OVH-4), `GET /cloud/price` (~50 LoC),
and optional wrapper niceties. Auth alignment is excellent: both
adapters ultimately hold Keystone application credentials and talk
to the same endpoints; OVH's three-token wrapper is bootstrap-only.

Two CV44-specific risks (additive to CV6's OVH risks): **operator
variance** (OS-3 — runtime capability discovery, no fixed feature
set) and **lack of a standard cost API** (§5 — `cost: null` is
normal; daemon merges with operator price map). Neither is a
show-stopper. **Recommendation: keep OpenStack at CV44+; ship
`ah-cloud-openstack-lib` as a separately-published package
consumed by `ah-cloud-openstack` from day one (no in-tree-then-
extract refactor); re-validate the 85% number ahead of CV52.**

## Sources

APIs:
[OpenStack release timeline](https://releases.openstack.org/),
[Nova API ref](https://docs.openstack.org/api-ref/compute/),
[Nova microversion history](https://docs.openstack.org/nova/latest/reference/api-microversion-history.html),
[Glance API ref](https://docs.openstack.org/api-ref/image/),
[Cinder API ref](https://docs.openstack.org/api-ref/block-storage/),
[Neutron API ref](https://docs.openstack.org/api-ref/network/),
[Keystone API ref](https://docs.openstack.org/api-ref/identity/v3/),
[Keystone application credentials](https://docs.openstack.org/keystone/latest/user/application_credentials.html),
[Nova metadata service](https://docs.openstack.org/nova/latest/user/metadata.html),
[Heat template guide](https://docs.openstack.org/heat/latest/template_guide/index.html).
SDKs/tooling:
[`openstacksdk`](https://docs.openstack.org/openstacksdk/latest/),
[`python-openstackclient`](https://docs.openstack.org/python-openstackclient/latest/),
[`openstack-sdk-rust`](https://github.com/gtema/openstack),
[`gophercloud`](https://github.com/gophercloud/gophercloud),
[Packer OpenStack plugin](https://developer.hashicorp.com/packer/integrations/hashicorp/openstack).
Deployment/mocking:
[DevStack](https://docs.openstack.org/devstack/latest/),
[MicroStack](https://microstack.run/),
[Kolla-Ansible](https://docs.openstack.org/kolla-ansible/latest/),
[`responses`](https://github.com/getsentry/responses),
[VCR.py](https://vcrpy.readthedocs.io),
[`prism`](https://stoplight.io/open-source/prism).
Cross-refs:
[Cloud-VM-OVH.md](Cloud-VM-OVH.md) (confirms 85% code-share),
[Cloud-VM-Kubernetes.md](Cloud-VM-Kubernetes.md) (KS-9, KS-3
extended here),
[Cloud-VM-Nomad.md](Cloud-VM-Nomad.md) (NM-1 extended to
per-hypervisor here).
