<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — Nomad (qemu / firecracker drivers) research
milestone: CV9
status: Draft, Research
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **HashiCorp Nomad operating qemu and firecracker
task drivers** inside a user-controlled cluster. Feeds CV13 (adapter
protocol), CV12 (Incus test harness), and the eventual
`ah-cloud-nomad` implementation. Mirrors
[Cloud-VM-Kubernetes.md](Cloud-VM-Kubernetes.md) most closely — the two
are the "local cloud" pair where the user owns the substrate.

Versions referenced (mid-2026): Nomad 1.9.x, `nomad-driver-qemu`
(built-in), `nomad-driver-firecracker` 0.5.x (community plugin,
`github.com/cneira/firecracker-task-driver`), Firecracker 1.10.x,
`nomad-rust-api` 0.3.x, official Go SDK `github.com/hashicorp/nomad/api`,
HCL2 jobspec, Consul 1.20.x and Vault 1.18.x optional siblings.

**Headline contrast with CV8 (Kubernetes).** Three contrasts dominate:

1. **Job submission is RPC-flavoured, not pure declarative.**
   `nomad job run` is closer to AWS's `RunInstances` than to
   `kubectl apply` — the server stores the jobspec, the scheduler emits
   `evaluations` → `allocations`, and the adapter long-polls via
   `Wait-Index`. There is no continuous reconciliation loop the way
   virt-controller drives KubeVirt. KS-1's watch-loop requirement is
   **softened**: long-poll is compatible with synchronous RPCs.
2. **One lifecycle object — but four layers of indirection.** Where
   KubeVirt splits VM/VMI, Nomad has Job → TaskGroup → Allocation →
   Task. The "VM" lives at the Task; job-level
   `pending | running | dead` is a roll-up. Closest analog is K8s
   Deployment → ReplicaSet → Pod → Container, but flatter. Captured as
   **NM-2**.
3. **Driver capability is per-node, not cluster-wide.** KubeVirt's
   KVM requirement is advertised by a uniform node label; Nomad's
   `qemu` driver is built into every agent, but `firecracker` is a
   third-party plugin installed (or not) per-client-node. The `probe`
   op must enumerate clients and produce a per-driver capability bit.
   Captured as **NM-1**.

## 1. Nomad job lifecycle

### 1.1 `nomad job run` — the submission call

There is no separate "VM" API. Nomad treats a qemu or firecracker VM as
just another task type, declared inside a jobspec:

```hcl
# vm.nomad.hcl
job "ah-s42-7f3a" {
  type        = "service"
  datacenters = ["dc1"]
  namespace   = "ah-sessions"
  meta = { "ah.session-id" = "s-42", "ah.managed" = "true",
           "ah.ttl-at" = "2026-06-10T01:00:00Z" }

  group "vm" {
    count = 1
    network { mode = "host"; port "ssh" { static = 0 } }

    task "guest" {
      driver = "qemu"

      artifact {
        source      = "https://ghcr.io/agent-harbor/nomad-vm-x86_64/v1/disk.qcow2"
        destination = "local/disk.qcow2"
        mode        = "file"
      }

      config {
        image_path        = "local/disk.qcow2"
        accelerator       = "kvm"
        graceful_shutdown = true
        args = [
          "-cdrom",  "local/cloud-init.iso",
          "-netdev", "user,id=net0,hostfwd=tcp::${NOMAD_PORT_ssh}-:22",
          "-device", "virtio-net-pci,netdev=net0",
        ]
      }

      template {
        destination = "local/user-data"
        data        = <<-EOH
          #cloud-config
          ssh_authorized_keys: [ "ssh-ed25519 AAAA... ah-host@workstation" ]
          runcmd: [[ systemctl, enable, --now, ah-agent.service ]]
        EOH
      }

      resources { cpu = 2000; memory = 4096 }   # MHz, MiB
    }
  }
}
```

Submission flow:

```bash
nomad job run vm.nomad.hcl              # POST /v1/jobs (HCL → JSON client-side)
nomad job status   ah-s42-7f3a          # roll-up status
nomad alloc status -json <alloc-id>     # task-level truth
nomad job stop     ah-s42-7f3a          # graceful (honours shutdown_delay)
nomad job stop -purge ah-s42-7f3a       # remove job + evaluations
```

HTTP equivalent: `PUT /v1/jobs` returns an `EvalID`; poll
`GET /v1/evaluation/<id>` until `complete`; then
`GET /v1/job/<id>/allocations` for the running `AllocID`.

### 1.2 State machine — job vs allocation

Job-level `Status`: `pending → running → dead`. `pending` while the
scheduler places allocations; `running` once at least one allocation is
running; `dead` once stopped and all allocations are terminal. Too
coarse for AH lifecycle tracking.

Allocation-level `ClientStatus`:
`pending → running → complete | failed | lost`, with
`DesiredStatus ∈ {run, stop, evict}` set independently by the
scheduler. The adapter must consult **allocation state** to distinguish
"VM still booting" from "VM is up". A `running` job with zero
`running` allocations is Nomad's analog of KubeVirt's
VM-running-but-VMI-Failed (KS-2). Captured as **NM-2**.

### 1.3 Stop semantics and billing

`nomad job stop` sets `Stop = true`; the scheduler issues allocation
stops; the driver sends ACPI shutdown (or kills after `kill_timeout`,
default 5 s). The job remains in state as `dead` until GC (default
4 h, `job_gc_threshold`); `-purge` removes it immediately. Nomad does
not bill (like KubeVirt). The adapter exposes
`stop_pauses_compute_at_layer = "nomad"` and mirrors KS-5.

### 1.4 TTL / auto-termination

Three workable mechanisms:

1. **`stop_after` (1.7+)** on the task — Nomad stops at an absolute
   time, survives client-agent restarts. **AH-preferred** when
   available.
2. **Periodic dispatch + sysbatch reaper** — Nomad-native analog of
   KS-3's in-cluster `CronJob`. A periodic job runs
   `nomad job stop -l ah.ttl-before=<now>` every minute. Captured as
   **NM-3** (`achieved_enforcement: nomad_periodic`).
3. **Daemon-side reaper** — fallback (HC-2 family).

(1) on Nomad ≥ 1.7, (2) otherwise, (3) always available.

## 2. Image build and distribution

Nomad has no "image registry" concept — the `artifact` stanza fetches
files into the task's `local/` alloc-dir at start. Per driver:

### 2.1 qemu driver

Accepts `image_path` (qcow2 or raw). Fetched via `artifact` from
HTTP/HTTPS, S3, GCS, git, file, or any go-getter URL. Recipe:

1. Packer (`qemu` builder) produces a qcow2 from an upstream
   cloud-image base.
2. `virt-customize` bakes in `ah`, the agent systemd units, and
   reverse-tunnel keys.
3. Upload to a long-lived HTTPS endpoint (GHCR layer-as-blob,
   Cloudflare R2, S3-compatible) with a sha256 checksum.
4. The jobspec references the URL plus `checksum = "sha256:..."` so
   Nomad refuses tampered downloads.

### 2.2 firecracker driver

`nomad-driver-firecracker` expects **separate** artifacts: kernel ELF
(`vmlinux`), optional initrd, and rootfs (raw ext4). Same `artifact`
mechanism, three URLs. The driver also needs `firecracker_binary`
pointing to a local `firecracker` executable on the client node — a
client-side prerequisite the jobspec does not ship.

```hcl
task "guest" {
  driver = "firecracker-task-driver"
  artifact { source = "https://.../vmlinux";    destination = "local/vmlinux";    mode = "file" }
  artifact { source = "https://.../rootfs.ext4"; destination = "local/rootfs.ext4"; mode = "file" }
  config {
    KernelImage = "local/vmlinux"
    BootDisk    = "local/rootfs.ext4"
    Vcpus       = 2
    Mem         = 4096
    BootArgs    = "console=ttyS0 reboot=k panic=1 pci=off"
    Network     = "default"
  }
}
```

### 2.3 Distribution recommendation

Ship both formats as plain HTTPS artifacts behind GHCR layer-as-blob
or Cloudflare R2, with sha256 checksums and cosign signatures. Puts
the Nomad lane on the same substrate as CV8.

Pre-cached vs lazy: Nomad caches per **alloc-dir**, not per client-node;
every fresh task re-downloads unless the operator stages an external
`host_volume` shared cache. Adapter exposes `prefetch_supported: false`
(~30–120 s cold for a 3–5 GB qcow2).

## 3. In-VM metadata service

**Nomad provides no cloud-IMDS analog for VM tasks.** No
`169.254.169.254`, no EC2-compatible endpoint, no per-instance identity
URL. Three paths, all via the `template` stanza or a synthesised
cloud-init ISO:

1. **cloud-init NoCloud ISO baked at start.** A `prestart` hook runs
   `xorriso` to build `user-data` + `meta-data` into
   `local/cloud-init.iso`, then qemu reads it via `-cdrom` (firecracker
   via the drive list). Matches KubeVirt §3.1.
2. **`template` stanza rendering Consul KV / Vault secrets.** The
   adapter writes per-session secrets into Consul KV or Vault KV-v2;
   the jobspec renders them into `local/`; the guest fetches them via
   virtio-9p or the cloud-init ISO. Idiomatic for Consul/Vault sites.
3. **Static `user-data` injection.** The adapter inlines `user_data`
   in the `template` stanza (~64 KB safe) and bakes it into the
   cloud-init ISO. AH default for single-shot sessions.

### 3.1 In-VM identity

Nomad cannot mint a cloud-signed identity token. Options mirror HC-1
and KS-4:

1. **Nomad Workload Identity (1.7+)** — Nomad signs a per-task JWT
   identifying job + namespace + task. Available at
   `${NOMAD_TOKEN_FILE}` _on the client node_, not inside the guest;
   the adapter relays it via cloud-init. Per-boot secret, not
   continuously refreshable — coarser than KS-4's projected SA token.
2. **Per-session shared secret** via cloud-init (HC-1 fallback).
3. **Vault-issued certificate** via the `vault` stanza, where Vault is
   present.

Recommend (1) on Nomad ≥ 1.7, (2) otherwise. Captured as **NM-4**.

## 4. Authentication models for the adapter binary

The adapter speaks to the Nomad HTTP API at `https://nomad.<dc>:4646`.
Auth shapes:

| Auth shape                                                                     | When                                                                                 |
| ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------ |
| **ACL token** (`X-Nomad-Token` / `NOMAD_TOKEN`)                                | Default for ACL-enabled clusters. Per-policy, namespace-scoped.                      |
| **mTLS client cert** (`NOMAD_CLIENT_CERT`, `NOMAD_CLIENT_KEY`, `NOMAD_CACERT`) | Mandatory in production; complements ACL tokens.                                     |
| **OIDC / SSO** (1.5+)                                                          | `nomad login -method` exchanges an OIDC ID token for an ACL token.                   |
| **JWT login** (1.7+)                                                           | Third-party JWT bound to a `nomad-auth-method`, useful for CI runners with GHA OIDC. |

The adapter consumes whatever's on disk (`NOMAD_ADDR`, `NOMAD_TOKEN`,
`NOMAD_CACERT`, …) — the standard `nomad` CLI environment. Go SDK and
`nomad-rust-api` both auto-discover. **No provider-specific auth code.**

### 4.1 Recommended ACL policy

Namespace-scoped policy:

- `namespace "ah-sessions"`: `policy = "write"` on jobs matching
  `ah-*`; `capabilities = ["submit-job", "dispatch-job", "read-job",
"list-jobs", "read-logs", "alloc-exec"]`.
- `node { policy = "read" }` for client/driver probing (NM-1).
- `quota { policy = "read" }` where quotas are used.

Policies compose on `(namespace, capabilities, name-glob)`. Coarser
than K8s RBAC (no per-verb-per-resource axis), finer than Hetzner's
read/read-write binary. Closer to AWS IAM resource-arn-with-wildcards.

| Cloud           | Auth shapes | Granularity                                       | Federation                |
| --------------- | ----------- | ------------------------------------------------- | ------------------------- |
| **Nomad (CV9)** | **4+**      | **Per-capability × per-namespace × per-job-glob** | **Full (any OIDC / JWT)** |

## 5. Cost signals

**No Nomad cost API.** Per-task resources (`cpu`, `memory`, `disk`)
are reported, but there is no price book. Ecosystem is thinner than K8s
— OpenCost does not target Nomad, no Nomad-cost project at scale.

For the adapter: report task `cpu`/`memory`/`disk`; accept optional
`cost_hint_per_mhz_hour`/`cost_hint_per_gib_hour` from config;
`is_authoritative: false` unconditionally. Structurally identical to
CV8 and CV10 — **KS-5 applies verbatim**, no NM-specific concern.

## 6. Snapshot + restore

This is where the two drivers diverge sharply.

### 6.1 qemu driver

**No native snapshot support.** Options:

1. **External `qemu-img snapshot`** against the alloc-dir disk —
   brittle; alloc-dirs are destroyed on stop, so snapshots must be
   relocated to a `host_volume` or external store.
2. **CSI-backed `host_volume` with volume snapshots** (Nomad 1.6+).
   Ceph-CSI / Longhorn-as-CSI snapshots the underlying block volume,
   same model as KubeVirt §6.1. The adapter calls the CSI snapshot API
   out-of-band, not via Nomad.

**Recommendation: degrade gracefully (`snapshot_supported: false`)
unless a CSI volume is attached.**

### 6.2 firecracker driver

Firecracker has a **first-class `CreateSnapshot` API** capturing full
guest RAM + device state to disk in <1 s. The
`nomad-driver-firecracker` plugin exposes this via a `snapshot` task
command (invoked via `nomad alloc exec` or a driver-specific endpoint);
artifacts are a `vmstate` blob + a `memfile` blob in the alloc-dir.

Restore requires a **new task** with the firecracker driver in restore
mode pointing at the snapshot blobs — the adapter implements `restore`
as "submit a new job referencing the prior blobs in `artifact`
stanzas".

**Firecracker is the only Nomad lane where AH `snapshot`/`restore` is
genuinely end-to-end supported.** Captured as **NM-5** — snapshot
support is a **per-driver** capability, not cluster-wide, because the
same cluster can run both drivers with different capabilities. Extends
KS-9 with a driver axis.

### 6.3 Storage durability

Alloc-dirs are ephemeral on either driver. Snapshots must be copied to
a `host_volume` / CSI volume before task stop, or streamed to external
object storage. The `snapshot` op always writes to a persistent
location.

## 7. Mocking strategies (cross-reference CV11 + CV12)

Nomad is the second CV target (after K8s) where real integration
testing is plausible in CI without a paid account.

### 7.1 Adapter-level unit tests

- **`nomad agent -dev`** — single-process Nomad, no ACLs, no
  persistence, ~3 s startup, ~150 MB RAM. **Right for the CV13
  protocol-contract battery on the qemu lane**; with no nested virt,
  qemu falls back to `tcg` (10–30× slower).
- **Community `nomad-mock`** — wiremock-style HTTP fixture. Fine for
  canned responses, inadequate for scheduler-behaviour testing.
- **Go SDK `testutil.TestServer`** — boots `nomad agent -dev` from a
  test binary. Used in Nomad's own CI; requires Go in the AH test
  driver.

### 7.2 Real-Nomad tests in Incus (CV12)

Bring up a single-node Nomad agent (server + client merged) in an
Incus VM with nested KVM.

| Layout                                  | RAM      | Startup | Driver support                               |
| --------------------------------------- | -------- | ------- | -------------------------------------------- |
| `nomad agent -dev` in Incus VM          | 0.5–1 GB | ~5 s    | qemu (TCG fallback)                          |
| `nomad agent -dev` in Incus VM with KVM | 1.5–2 GB | ~5 s    | qemu (KVM); firecracker after plugin install |
| Full Nomad cluster in Incus             | 4–6 GB   | ~60 s   | qemu + firecracker; closest to production    |

**Recommendation: single-node `nomad agent -dev` inside an Incus VM
with nested KVM**, firecracker plugin pre-installed under
`/opt/nomad/plugins/` via the profile's cloud-init. Same `-cpu host`
requirement as CV8, so the **same Incus profile can host both lanes
serially**.

### 7.3 Nested virtualisation

Identical caveats to CV8: bare-metal Linux Intel ≥ Haswell / AMD ≥ Zen
works; macOS / Apple Silicon does not; stock `ubuntu-latest` does not.
qemu's `accelerator = "tcg"` runs the contract battery in ~25 min;
**firecracker has no TCG mode** — its lane is KVM-only, period.

### 7.4 Cost

Free. Full provision-snapshot-restore-destroy is ~2 min (qemu KVM),
~30 s (firecracker), ~25 min (qemu TCG). Cheap per-PR.

## 8. Adapter binary candidate technologies

| Tech                                                                   | Pros                                                                       | Cons                                                                                     |
| ---------------------------------------------------------------------- | -------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| **Rust + [`nomad-rust-api`](https://crates.io/crates/nomad-rust-api)** | Pure-Rust, fits AH's stack.                                                | Community-maintained, lags 6–12 months; missing 1.9 Workload Identity endpoints (0.3.x). |
| **Rust + hand-rolled `reqwest`**                                       | Tight control; ~8 endpoints; matches CV1 style.                            | Reimplements pagination, retries, Wait-Index long-poll.                                  |
| **Go + `hashicorp/nomad/api`**                                         | First-party; identical types to the CLI; first SDK for new fields.         | Adds Go toolchain (cf. CV5/CV8).                                                         |
| **Shell + `nomad` CLI**                                                | Official, mature, single static binary; operators recognise its semantics. | Pagination + long-poll awkward; per-op fork overhead; needs `-json` + `jq`.              |
| **Python + `python-nomad`**                                            | Easiest to prototype.                                                      | Slowest cold start; community lib in maintenance-mode.                                   |

### Recommendation

**Shell + `nomad` CLI for v0**, transitioning to Rust + hand-rolled
`reqwest` once the contract battery stabilises. Rationale mirrors CV5:
the CLI covers every op AH needs (`job run/stop/status`, `alloc
status`, `node status -json`, `namespace list`, `acl token self`), and
v0 ships sooner. `nomad-rust-api` becomes attractive once it covers
Workload Identity (NM-4); track upstream.

Estimated size: **~600–900 lines** of shell + JSON-shaping (≈1.5× CV5
because of NM-2's task-driver traversal). The Rust port lands around
**1200–1800 lines**, smaller than CV8 (~1500–2500) because the API
surface is tighter and the watch-loop is one long-poll endpoint, not a
fan-out of CRD informers.

## 9. Common gotchas

- **`firecracker` driver is not built-in.** Operators install the
  plugin binary under each client's `plugin_dir` and restart the
  agent. A missing plugin produces silent placement failures
  (`allocation status: failed, task driver not found`). The `probe` op
  must enumerate clients and inspect `Drivers`. Captured as **NM-1**.
- **HCL2 vs JSON jobspec.** `nomad job run` parses HCL2 client-side
  and POSTs JSON to `/v1/jobs`. The JSON shape (documented at
  `api-docs/json-jobs`) is not 1:1 with HCL — `Datacenters` is a JSON
  string array but a HCL bare-word list, etc. There is no Rust HCL2
  parser. **AH should emit JSON directly** and skip HCL2.
- **ACL scope is namespace + name-glob, not per-resource.** Cannot
  grant write on `vm-A` but not `vm-B` in the same namespace unless
  their names differ by glob. Job-naming `ah-<session>-<short>` lets
  one `name = "ah-*"` policy cover all AH jobs.
- **Allocation eviction.** The scheduler may evict allocations for
  higher-priority work; the qemu/firecracker process is killed and
  re-scheduled, **IP changes**. Same KS-6 issue as KubeVirt live
  migration. Captured as **NM-6**.
- **`artifact` checksums.** Without `checksum`, Nomad refuses HTTP
  (non-HTTPS), and upstream URL changes silently break provisions. Pin
  by digest.
- **Periodic dispatch quirks.** NM-3's reaper requires
  `periodic { cron = "* * * * *", prohibit_overlap = true }`;
  forgetting `prohibit_overlap` stacks reapers.
- **`stop_after` is relative pre-1.7.** Older clusters fall back to
  the periodic-reaper.
- **CSI plugins are themselves Nomad jobs.** Unlike K8s cluster-level
  CSI, Nomad's CSI controller + node plugins are jobs the adapter does
  not manage. If absent, `snapshot` on the qemu lane returns
  `not_supported`.
- **Resource units.** `cpu = 2000` is **MHz**, not cores — easy
  porting bug from CV1–CV8. Convert at the protocol boundary.
- **Namespace defaults.** Jobs without `namespace` go to `default`. AH
  refuses to operate on `default` and requires
  `meta.ah.managed = "true"`.
- **`nomad job stop` is async.** `destroy` must poll `/v1/job/<id>`
  until `Status == "dead"` and **all** allocations are terminal.
- **Wait-Index.** Long-polling `/v1/job/<id>?wait=5m&index=<n>`
  requires resubmitting the new `X-Nomad-Index` from the response
  header — forgetting it produces immediate stale returns.

## 10. Map to the AH adapter protocol

Nomad is RPC-flavoured (each op is a single HTTP call) with
async-completion (each op returns an `EvalID` / index the adapter
polls or long-polls until the desired state lands). Shape closer to
CV1 than CV8 — KS-1's watch-loop inversion does not apply; Wait-Index
long-poll is compatible with synchronous adapter ops.

| AH op         | Nomad API call(s)                                                                                                                                                                                                                                      | Notes                                                                                                                                                                                                                            |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`     | none                                                                                                                                                                                                                                                   | Compiled-in IDs. Probes cluster at startup: `GET /v1/agent/self` (version), `GET /v1/nodes` + per-node `GET /v1/node/<id>` (per-driver capability), `GET /v1/plugins` (CSI) — surfaced as `capabilities`. Populates NM-1 / NM-5. |
| `provision`   | `PUT /v1/jobs` with JSON jobspec → poll `GET /v1/evaluation/<id>` until `complete` → `GET /v1/job/<id>/allocations` → poll allocation until `ClientStatus == "running"` and a port is published. Register `stop_after` (1.7+) or schedule NM-3 reaper. | `vm_id = namespace/job-id`. Returns host port + client-node IP. KS-7 network-kind applies (`host`, `bridge`, `cni`, Consul Connect Service).                                                                                     |
| `attach_disk` | `PATCH` jobspec adding `volume` + `volume_mount` → `PUT /v1/jobs` → Nomad **restarts the allocation** (cold-plug).                                                                                                                                     | **No hot-plug for either driver.** `hot_plug_supported: false` unconditionally; qemu plugin has no hot-plug RPC, firecracker plugin does not expose it. Under NM-5.                                                              |
| `snapshot`    | qemu: out-of-band CSI `VolumeSnapshot` (if CSI volume attached); else `not_supported`. firecracker: `POST /v1/client/allocation/<alloc-id>/exec` invoking plugin's `snapshot` command → `vmstate` + `memfile` to persistent path.                      | Driver-discriminated per NM-5.                                                                                                                                                                                                   |
| `restore`     | qemu: CSI `VolumeRestore` + job re-submit. firecracker: `PUT /v1/jobs` with a new job referencing snapshot artifacts + `RestoreFromSnapshot = true`.                                                                                                   | **Always a new job** — no in-place restore for either driver. Different from AZ-2, KubeVirt §6, Hetzner. Captured as **NM-7**.                                                                                                   |
| `destroy`     | `DELETE /v1/job/<id>?purge=true` → poll until 404 and all allocations terminal.                                                                                                                                                                        | `billing_seconds = (destroyed_at - alloc.StartedAt)/60` — alloc-level, not job-level. `is_authoritative: false`.                                                                                                                 |
| `list`        | `GET /v1/jobs?meta=true&prefix=ah-` + filter `meta.ah.managed == "true"` client-side. Optionally join with allocations.                                                                                                                                | Nomad's prefix filter is name-only; meta filtering is client-side. Less rich than K8s selectors.                                                                                                                                 |
| `get_console` | qemu: serial console is a UNIX socket in alloc-dir; AH uses `nomad alloc exec <alloc-id> -- socat - /alloc/serial.sock` for headless capture. firecracker: same pattern via plugin's `console` exec.                                                   | `console_url` = the exec invocation, `console_kind: serial`, `expires_at` = alloc lifetime. No VNC, no persistent log resource.                                                                                                  |

### Protocol gaps flagged

Most CV1–CV8 issues apply. New or Nomad-specific:

- **(NM-1) Per-driver capabilities, not per-cluster.** Unlike KubeVirt
  (one runtime, uniformly labelled), Nomad clusters can have qemu on
  every client but firecracker on only some, plus arbitrary other
  drivers. `probe` returns
  `drivers: {<name>: {available_on_n_nodes, version, capabilities}}`.
  Extends KS-9 with per-node and per-driver axes.

- **(NM-2) Four-layer object hierarchy.** Job → TaskGroup → Allocation
  → Task is deeper than KubeVirt's VM/VMI. Adapter consolidates
  internally; AH's outward state stays
  `creating | running | stopped | destroyed`. Contract battery should
  include "job running, zero allocations placed" and "allocation lost,
  rescheduling" edge cases.

- **(NM-3) `achieved_enforcement: nomad_periodic`.** A fifth value
  alongside `cloud_delete | cloud_deallocate | in_vm | daemon_reaper |
cluster_cronjob`. CV13 should accept periodic-dispatch as a
  first-class TTL mechanism.

- **(NM-4) Identity via Nomad Workload Identity.** Extends KS-4 with
  `auth: {kind: "nomad_workload_identity", audience}`. Distinct from
  K8s projected SA tokens — Nomad's WI is per-task (renewed on task
  restart), not continuously refreshable. The in-VM agent must handle
  short-lived tokens.

- **(NM-5) Snapshot/hot-plug capability is per-driver.** qemu: no
  native snapshot; firecracker: first-class snapshot. Same cluster,
  two answers. `snapshot: {qemu: false, firecracker: true}`. Hot-plug
  bit (KS-8) follows the same shape, currently `false` for both.

- **(NM-6) IP changes on eviction.** Same protocol implication as
  KS-6 (out-of-band IP updates), different trigger — scheduler
  eviction rather than planned live migration.

- **(NM-7) `restore` is always to a new resource.** Neither driver
  supports in-place restore. CV13's `restore` response must support
  `new_vm_id != original_vm_id` as a normal outcome, not an
  AZ-2/KubeVirt special case.

### Summary

**NM-1** per-driver capabilities, **NM-2** four-layer hierarchy,
**NM-3** `nomad_periodic` TTL, **NM-4** Workload Identity per-task
token, **NM-5** per-driver snapshot/hot-plug, **NM-6** IP-change on
eviction, **NM-7** restore-is-new.

Seven new items — fewer than KubeVirt's nine because KS-1, KS-5, KS-7
and KS-9 apply verbatim. The new items mostly **refine KS-9** along
driver/node axes plus introduce NM-7 as Nomad-unique.

## Conclusion: Nomad's place in the campaign

Nomad is the **cleaner of the two local-cloud lanes** from a
protocol-fit perspective. Synchronous RPCs with long-poll completion
fit CV13's RPC-shaped v1 better than KubeVirt's pure-watch model; KS-1's
declarative inversion does not apply; NM-2's hierarchy is internal to
the adapter; the firecracker snapshot path is the single best snapshot
story in any local-cloud target.

Three takeaways for CV13:

- **The primitives that satisfy CV1 satisfy Nomad.** RPC + poll +
  return. Long-poll-with-Wait-Index is an adapter implementation
  detail.
- **Per-driver capability advertisement (NM-1 / NM-5) generalises.**
  Same shape will help future `libvirt` and Incus-as-cloud adapters;
  not a Nomad-only investment.
- **Lowest implementation cost in the local-cloud family.** Shell + CLI
  v0 ships at CV5's tempo; the Rust port is smaller than CV8's.

Ordering: a **good second local-cloud implementation** after K8s,
validating the KS-9 → NM-1 extension. Could ship before K8s if a
contributor lands `nomad-rust-api` Workload Identity coverage —
plausible third or fourth overall, ahead of OpenStack (CV10).

Notes for CV12 (Incus harness):

- **Single-node `nomad agent -dev` in an Incus VM** as the default
  lane; share the K8s lane's profile where possible (`-cpu host`,
  nested KVM, ~3–5 GB RAM, ~10 GB disk).
- Pre-install the `firecracker-task-driver` plugin under
  `/opt/nomad/plugins/` plus the `firecracker` binary via the
  profile's cloud-init.
- Allow nested KVM (`raw.qemu: -cpu host`); macOS / Apple Silicon and
  stock GH-Actions runners cannot host the firecracker lane.
- Provide a **`tcg` qemu fallback** profile for the no-KVM case; ~25
  min for the qemu battery, skips firecracker entirely (no TCG mode).
- Pre-stage a small qcow2 (~1 GB Alpine + `ah agent`) and matching
  firecracker `vmlinux` + ext4 rootfs in a profile-local HTTP server
  (`python3 -m http.server` in the VM) so artifact fetches do not need
  external network.
- Optional: pre-deploy a CSI host-path plugin job for the qemu
  snapshot lane; otherwise `snapshot` returns `not_supported` on the
  qemu side (testable but not exhaustively).
- Budget ~2–3 GB RAM, ~5–8 GB disk per concurrent Nomad lane —
  **smaller than CV8**, so K8s and Nomad lanes can co-exist in one CI
  VM.

Nomad's relevance is **operational**: the path of least resistance for
HashiCorp-standardised sites, and the lowest-overhead local-cloud
option for small AH self-hosted deployments. CV8 proves the
declarative model; CV9 proves the RPC-with-long-poll model — the two
together cover the design space for every future on-prem adapter.

## Sources

Nomad:
[official docs](https://developer.hashicorp.com/nomad/docs),
[API](https://developer.hashicorp.com/nomad/api-docs),
[jobspec JSON](https://developer.hashicorp.com/nomad/api-docs/json-jobs),
[ACL policies](https://developer.hashicorp.com/nomad/docs/other-specifications/acl-policy),
[Workload Identity](https://developer.hashicorp.com/nomad/docs/concepts/workload-identity).
Drivers:
[qemu driver](https://developer.hashicorp.com/nomad/docs/drivers/qemu),
[firecracker-task-driver](https://github.com/cneira/firecracker-task-driver),
[task driver plugin SDK](https://developer.hashicorp.com/nomad/docs/concepts/plugins/task-drivers).
Firecracker:
[snapshot API](https://github.com/firecracker-microvm/firecracker/blob/main/docs/snapshotting/snapshot-support.md),
[microVM design](https://github.com/firecracker-microvm/firecracker/blob/main/docs/design.md).
Storage:
[CSI in Nomad](https://developer.hashicorp.com/nomad/docs/concepts/plugins/csi),
[host volumes](https://developer.hashicorp.com/nomad/docs/concepts/plugins/host-volume).
Auth:
[ACL system](https://developer.hashicorp.com/nomad/docs/secure/acl),
[OIDC login](https://developer.hashicorp.com/nomad/docs/secure/authentication/oidc),
[mTLS](https://developer.hashicorp.com/nomad/docs/secure/traffic/tls).
Clients:
[`nomad` CLI](https://developer.hashicorp.com/nomad/docs/commands),
[Go SDK](https://pkg.go.dev/github.com/hashicorp/nomad/api),
[`nomad-rust-api`](https://crates.io/crates/nomad-rust-api),
[`python-nomad`](https://github.com/jrxFive/python-nomad).
Testing:
[`nomad agent -dev`](https://developer.hashicorp.com/nomad/docs/commands/agent),
[testutil](https://pkg.go.dev/github.com/hashicorp/nomad/testutil),
[periodic jobs](https://developer.hashicorp.com/nomad/docs/job-specification/periodic).
Cost:
[OpenCost (unsupported for Nomad)](https://www.opencost.io/docs/integrations).
