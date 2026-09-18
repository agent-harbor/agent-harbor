<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — Kubernetes (KubeVirt) research
milestone: CV8
status: Draft, Research
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **KubeVirt running inside a user-controlled
Kubernetes cluster**. Feeds CV13 (adapter protocol), CV12 (Incus test
harness — K8s is one of its primary tenants), and the eventual
`ah-cloud-kubernetes` implementation. Mirrors
[Cloud-VM-AWS.md](Cloud-VM-AWS.md), [Cloud-VM-GCP.md](Cloud-VM-GCP.md),
[Cloud-VM-Azure.md](Cloud-VM-Azure.md),
[Cloud-VM-Oracle.md](Cloud-VM-Oracle.md),
[Cloud-VM-Hetzner.md](Cloud-VM-Hetzner.md),
[Cloud-VM-OVH.md](Cloud-VM-OVH.md), and
[Cloud-VM-DigitalOcean.md](Cloud-VM-DigitalOcean.md) for direct
comparison.

Versions referenced (mid-2026): Kubernetes 1.32.x, KubeVirt 1.4.x,
CDI 1.61.x, `virtctl` 1.4.x, `kube-rs` 0.96.x, `kubernetes-python`
31.x, k3s 1.32.x, kind 0.25.x.

**Headline contrast with CV1–CV7.** Kubernetes is a **"local cloud"**
in the same sense as CV9 (Nomad) and CV10 (OpenStack) — the user runs
the cluster, the adapter just speaks to it. Three contrasts dominate:

1. **Declarative CRDs vs RPC.** Every CV1–CV7 adapter sends an RPC
   (`RunInstances`, `instances.insert`) and gets back an id plus an
   operation handle. KubeVirt is declarative: the adapter writes a
   `VirtualMachine` object to the API server; an in-cluster controller
   reconciles asynchronously. There is no "provision succeeded" return
   value — only a stream of `status` updates the adapter must
   **watch**. This inverts the protocol-mapping shape (§10) and forces
   new protocol bits (KS-1, KS-2, KS-3).
2. **Two-object lifecycle (`VM` + `VMI`).** Every other CV has one
   lifecycle object per VM. KubeVirt splits **desired state**
   (`VirtualMachine`, long-lived) from **runtime state**
   (`VirtualMachineInstance`, ephemeral, born on start, destroyed on
   stop). Start/stop semantics, IP allocation, and identity all live
   on the VMI. Closest analog is **Azure's `provisioningState` vs
   `powerState`** (AZ-1) — but split across two resources rather than
   two axes on one.
3. **The cluster _is_ the cloud account.** Auth, quota, region,
   billing, IAM, image distribution, and networking are all properties
   of the user's cluster, not of a global service. No global endpoint,
   no marketplace, no native cost API, no spot tier. Capability
   discovery is **per-cluster runtime probing** — does the cluster
   have KubeVirt installed? CDI? a CSI snapshot class? KVM on the
   nodes? — a model with no CV1–CV7 precedent.

## 1. KubeVirt VirtualMachine lifecycle

### 1.1 The declarative provisioning call

There is no `POST /virtualmachines` RPC. The adapter performs:

```
PUT /apis/kubevirt.io/v1/namespaces/<ns>/virtualmachines/<name>
```

with a `VirtualMachine` manifest. The K8s API server stores it; the
**`virt-controller`** watches, materialises a `VirtualMachineInstance`
(VMI) when `spec.runStrategy` says so, and the **`virt-handler`**
DaemonSet on the chosen node launches the `virt-launcher` pod hosting
the qemu process. Equivalent `kubectl`/`virtctl`:

```bash
kubectl apply -f vm.yaml          # write desired state
virtctl start  ah-s42-7f3a        # patch .spec.running = true (or runStrategy)
virtctl stop   ah-s42-7f3a        # patch .spec.running = false; VMI is deleted
kubectl delete vm ah-s42-7f3a     # delete the VM object; VMI is garbage-collected
```

Minimal AH `VirtualMachine` sketch:

```yaml
apiVersion: kubevirt.io/v1
kind: VirtualMachine
metadata:
  name: ah-s42-7f3a
  namespace: ah-sessions
  labels: { ah.session-id: s-42, ah.managed: 'true', ah.ttl-at: '2026-06-10T01-00Z' }
spec:
  runStrategy: Always
  dataVolumeTemplates:
    - metadata: { name: ah-s42-7f3a-root }
      spec:
        source: { registry: { url: 'docker://ghcr.io/agent-harbor/k8s-vm-x86_64:v1' } }
        storage: { resources: { requests: { storage: 30Gi } } }
  template:
    spec:
      domain:
        cpu: { cores: 2 }
        memory: { guest: 4Gi }
        devices:
          disks: [{ name: root, disk: { bus: virtio } }, { name: cloudinit, disk: { bus: virtio } }]
          interfaces: [{ name: default, masquerade: {} }]
      networks: [{ name: default, pod: {} }]
      volumes:
        - { name: root, dataVolume: { name: ah-s42-7f3a-root } }
        - name: cloudinit
          cloudInitNoCloud:
            userData: |
              #cloud-config
              ssh_authorized_keys: [ssh-ed25519 AAAA... ah-host@workstation]
              runcmd: [[systemctl, enable, --now, ah-agent.service]]
```

### 1.2 State machine — and why there are two of them

Desired-state object `VirtualMachine.status.printableStatus`:

```
Stopped → Provisioning → Starting → Running ⇄ Paused
                                  ⇄ Stopping ⇄ Stopped
                                  ↘ Migrating ↘ Terminating ↘ ErrorUnschedulable
```

Runtime-state object `VirtualMachineInstance.status.phase`:

```
Pending → Scheduling → Scheduled → Running → Succeeded | Failed
```

A `Running` VM almost always has a `Running` VMI, but the disagreement
windows (start/stop transitions, eviction, migration) are real and
protocol-relevant. The adapter's "is this VM up?" must consult both
and prefer VMI truth on conflict. Distinct from AZ-1 (Azure's two-axis
state on one object) because the two axes are two separate resources
with independent watch streams. Captured as **KS-2**.

### 1.3 Stop semantics and billing

KubeVirt itself does not bill. `virtctl stop` patches
`spec.runStrategy: Halted`; the VMI is deleted, freeing CPU, RAM, and
the `virt-launcher` pod. A stopped VM holds only PVC storage and the
VM object metadata. **Stop pauses compute "billing"** at the KubeVirt
layer (unlike Hetzner/OCI/GCE), but the underlying cluster may still
bill flat per-node. The adapter should expose
`stop_pauses_compute_at_layer = "kubevirt"` and leave cluster-level
cost to user policy.

### 1.4 TTL / auto-termination

No native `delete-after-N-hours`. Options:

1. **`activeDeadlineSeconds`** on the `virt-launcher` pod — kills the
   VMI but not the VM object; needs `runStrategy: Manual`.
2. **An in-namespace `CronJob`** running `kubectl delete vm -l
ah.ttl-before=<now>`. Idiomatic; gets cleaned up with the namespace.
3. **Daemon-side reaper** (the no-cloud-TTL default).

(2) fits the cluster-native model — it survives total adapter loss.
Captured as **KS-3** so CV13 can surface `achieved_enforcement:
cluster_cronjob` as a fourth value.

## 2. Image build and distribution

### 2.1 Containerized Data Importer (CDI)

KubeVirt does **not** itself fetch disk images. The companion **CDI**
project introduces a `DataVolume` CRD that the `dataVolumeTemplates`
block references. Sources:

- **`registry`**: `docker://ghcr.io/owner/image:tag` — container image
  with `/disk/*.qcow2` payload. **AH-preferred** (single distribution
  channel, cosign-signed, node-cached).
- **`http`**: URL; CDI streams + converts.
- **`pvc` / `snapshot` / `s3` / `gcs`**: clone PVC, restore from
  `VolumeSnapshot`, or pull from object store.
- **`blank`**: empty disk.

The container-disk format (`containerDisk` images) is the
KubeVirt-canonical channel — see
[`kubevirt-images`](https://github.com/kubevirt/kubevirt-images) and
the official `quay.io/containerdisks/*` series.

### 2.2 Build recipes — Kubernetes Image Builder + Packer

The Kubernetes-SIG **Image Builder** ships Packer templates for
KubeVirt disks. End-to-end:

1. Packer builds a `qcow2` from upstream `cloud-image` + AH
   cloud-init/Ansible.
2. `virt-customize` (libguestfs) bakes in `ah` + agent systemd units.
3. Tiny `Dockerfile` wraps the qcow2 at `/disk/disk.qcow2`.
4. `docker push ghcr.io/agent-harbor/k8s-vm-<arch>:<version>`.
5. AH `provision` references the image via the `registry` source.

This puts AH's K8s distribution on the same substrate as every other
AH container artifact. No marketplace fee, no per-region replication
step, per-cluster cache via kubelet.

### 2.3 Pre-cached vs lazy

Cold pull is ~30–120 s for a 3–5 GB image. For latency-sensitive
sessions, prefetch via DaemonSet job; `PreallocatedDataVolume`
triggers full disk alloc up front (~30 s NVMe, several minutes on
slower CSI). Default is lazy/sparse.

## 3. In-VM metadata service

**No cloud-style `169.254.169.254` IMDS.** No per-instance metadata
URL, no identity-token endpoint. Two supported paths:

- **`cloudInitNoCloud`**: KubeVirt synthesises a NoCloud ISO from
  inline `userData`/`networkData`; guest reads it via the `cidata`
  block device (standard `/var/lib/cloud/seed/nocloud/`).
- **`cloudInitConfigDrive`**: same payload, OpenStack ConfigDrive ISO
  shape — for images built expecting that datasource.

The `downwardMetrics` feature gate exposes a small fixed JSON blob via
virtio-vsock (host/VMI name, host pressure) — not an IMDS analog.

### 3.1 In-VM identity

Like Hetzner (HC-1), KubeVirt cannot mint a cloud-signed identity
token. Paths:

1. **Projected ServiceAccount token via cloud-init.** Adapter creates
   a per-session `ServiceAccount`, binds a minimal `Role`, projects
   the token via a `Secret` referenced by `cloudInitNoCloud.secretRef`
   (so the token never appears in the VM object). Guest reads
   `/etc/ah/identity.token`.
2. **Per-session shared secret** injected the same way (HC-1 fallback).
3. **SPIFFE/SPIRE** if the cluster runs it. Out of scope for AH v0.

Recommend (1) where the adapter has `serviceaccounts` permission,
fall back to (2). Captured as **KS-4**.

## 4. Authentication models for the adapter binary

KubeVirt **dramatically outperforms every public cloud** here. The
adapter speaks to the standard K8s API server, which exposes:

| Auth shape                             | When                                                                                                                                      |
| -------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| **Kubeconfig file** (`~/.kube/config`) | Workstation default. The exec/credential plugin protocol federates with **any** OIDC/SAML provider — Dex, Keycloak, Okta, GitHub, Google. |
| **Service Account token**              | Adapter runs in-cluster. Token mounted at `/var/run/secrets/kubernetes.io/serviceaccount/token`.                                          |
| **OIDC**                               | Cluster admin configures any provider; the adapter needs the JWT.                                                                         |
| **Client cert**                        | Legacy but supported.                                                                                                                     |
| **Token exec** plugin                  | Kubeconfig delegates to a binary printing a token (used by EKS/GKE/AKS to call cloud STS).                                                |

The adapter consumes whatever kubeconfig is on disk — `kube-rs` and
`kubernetes-python` handle the full discovery chain. **No
provider-specific auth code in the adapter.**

### 4.1 Recommended RBAC

For namespace-scoped operation, the adapter needs a `Role` granting:

- `kubevirt.io` → `virtualmachines`, `virtualmachineinstances`: full
  CRUDL+watch.
- `subresources.kubevirt.io` → `virtualmachines/{start,stop,restart}`,
  `virtualmachineinstances/{console,vnc}`: `get`, `create`.
- `cdi.kubevirt.io` → `datavolumes`: get/list/watch/create/delete.
- `snapshot.kubevirt.io` → `virtualmachinesnapshots`,
  `virtualmachinerestores`: get/list/watch/create/delete.
- core → `pods`, `events`: get/list/watch (status surfacing).
- core → `serviceaccounts`, `secrets`: create/get/delete **only if
  §3 path (1) is in use**.

**The most precise IAM model in the campaign** — RBAC composes on
`(apiGroup, resource, verb, namespace, optional resourceName)`. Closer
to OCI compartment policy DSL than Hetzner's read/read-write binary,
and finer than AWS IAM at the resource-instance level (via
`resourceNames`).

Comparison row for the auth-shape table:

| Cloud                | Auth shapes | Granularity                                            | Federation               |
| -------------------- | ----------- | ------------------------------------------------------ | ------------------------ |
| **Kubernetes (CV8)** | **5+**      | **Per-verb × per-resource × per-namespace × per-name** | **Full (any OIDC/SAML)** |

## 5. Cost signals

**No Kubernetes or KubeVirt cost API.** Costs exist at the underlying
cluster — node hours from EKS/GKE/AKS or amortised hardware. Ecosystem
answer is **Kubecost** (commercial + open core) and **OpenCost** (CNCF
Sandbox), both joining cluster resource usage to a user-provided
price book.

For the AH adapter:

- Report VM resource requests (`cpu`, `memory`, `storage`) in
  `provision`/`destroy`. Do not invent a price.
- Accept optional `cost_hint_per_cpu_hour`/`cost_hint_per_gib_hour`
  in adapter config; report estimate if present, `cost: null`
  otherwise.
- Set `is_authoritative: false` unconditionally (per HC-3).

Structurally the same answer CV9 (Nomad) and CV10 (OpenStack) will
reach; opposite of CV5 (Hetzner). Captured as **KS-5**.

## 6. Snapshot + restore

KubeVirt has **first-class snapshot CRDs**:

- **`VirtualMachineSnapshot`** captures the VM spec **and**
  per-volume `VolumeSnapshot`s (using the CSI snapshot API of the
  storage class). Created while the VM is `Running` if the CSI driver
  supports online snapshots; otherwise KubeVirt quiesces the VM
  briefly.
- **`VirtualMachineRestore`** materialises a new `VirtualMachine`
  (or, with `target.name` set to an existing VM, restores in-place).

```yaml
apiVersion: snapshot.kubevirt.io/v1
kind: VirtualMachineSnapshot
metadata:
  name: ah-s42-7f3a-snap-1
spec:
  source: { apiGroup: kubevirt.io, kind: VirtualMachine, name: ah-s42-7f3a }
```

In-place restore (target = source VM) is the **third cloud after
Azure (CV3) and Hetzner (CV5)** to offer this shape cleanly — matches
the AZ-2 protocol design.

### 6.1 CSI dependency

The whole snapshot stack is only as good as the cluster's CSI driver.
The adapter probes at startup (`kubectl get volumesnapshotclasses`)
and degrades gracefully (`snapshot_supported: false`) if none exists.
Rook-Ceph, Longhorn, TopoLVM, AWS EBS CSI, GCE PD CSI support
snapshots; hostpath / dumb-NFS do not.

### 6.2 Lifecycle policies

No native retention controller. AH labels each snapshot at create
(`ah.expire-after: <ISO>`); daemon reaper sweeps. Parallels HC §6.3.

## 7. Mocking strategies (cross-reference CV11 + CV12)

KubeVirt is the **first CV target where real integration testing is
genuinely viable in CI**. Two surfaces:

### 7.1 Adapter-level unit tests

- **`kube-rs`'s [`MockService`/`http_mock`](https://docs.rs/kube/latest/kube/client/struct.Client.html)
  layer** intercepts the HTTP transport for canned responses. Right
  for the CV13 protocol-contract battery.
- **`k8s-openapi` + `wiremock`** for typed transport-level mocks.

### 7.2 Real-K8s tests in Incus (CV12)

Bring up single-node Kubernetes in an Incus VM and install KubeVirt.

| K8s flavour  | RAM        | Startup | KubeVirt fit                               |
| ------------ | ---------- | ------- | ------------------------------------------ |
| **kind**     | 2–3 GB     | ~60 s   | Native; widely used in KubeVirt's own CI   |
| **k3s**      | 0.5–1 GB   | ~20 s   | Native; smaller; needs `--disable=traefik` |
| **k0s**      | 0.7–1.2 GB | ~30 s   | Native; less commonly tested with KubeVirt |
| **minikube** | 3+ GB      | ~90 s   | Native + KubeVirt addon; heaviest          |

**Recommendation: k3s inside an Incus VM** as CV12's K8s lane. Ships a
working CSI provisioner (`local-path`) — sufficient for everything
except snapshots; for snapshots, install **Longhorn** (~1 GB overhead)
or a CSI snapshot sidecar.

### 7.3 Nested virtualisation

KubeVirt requires `/dev/kvm` on the node. Confirmed combinations:

- Bare-metal Linux → Incus VM (KVM, `-cpu host`) → k3s → KubeVirt →
  guest VM. Works on Intel ≥ Haswell, AMD ≥ Zen.
- macOS / Apple Silicon → Incus VM → k3s → KubeVirt. **Does not work**
  (Hypervisor.framework does not expose nested HVF as of macOS 15).
  Linux CI only.
- GitHub Actions `ubuntu-latest`: **does not work** (no nested virt on
  standard runners). Needs `ubuntu-latest-nestedvirt` (private
  preview) or a self-hosted runner.

KubeVirt's **TCG / `--allow-emulation`** fallback runs the protocol
battery without KVM at 10–30× slowdown — the CV12 fallback lane.

### 7.4 Cost

Free. Full provision-snapshot-restore-destroy cycle is ~3–5 min with
KVM, ~30 min with TCG. Cheap enough for per-PR.

## 8. Adapter binary candidate technologies

| Tech                                             | Pros                                                                                                                                 | Cons                                                                                                         |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| **Rust + [`kube-rs`](https://kube.rs/)**         | Mature CNCF-Sandbox-adjacent crate; idiomatic typed CRDs via `kube-derive`; full watch/informer support; same binary across all CVs. | Compile-time CRD types require keeping `kubevirt.io` schemas in sync (mitigated by `CustomResource` derive). |
| **Rust + `k8s-openapi` + hand-rolled CRD types** | Tighter control.                                                                                                                     | Reimplements what `kube-rs` already does.                                                                    |
| **Go + `kubevirt.io/client-go`**                 | First-party; identical types to KubeVirt's own controllers; first SDK to see new fields.                                             | Adds Go toolchain to AH release pipeline (cf. CV5 Go option).                                                |
| **Python + `kubernetes` + `kubevirt-py`**        | Easiest to prototype; `kubectl` parity.                                                                                              | Slowest cold start, hardest to ship as single static binary.                                                 |
| **Shell + `kubectl` + `virtctl`**                | Both binaries are first-party; trivial CI.                                                                                           | `watch` semantics awkward in shell; per-op fork overhead.                                                    |

### Recommendation

**Rust + `kube-rs`** for parity with the rest of the AH adapter stack.
The crate handles kubeconfig discovery (`Config::infer()` — covers all
five §4 shapes), typed CRDs via `#[derive(CustomResource)]`, the
`watcher()`/`reflector()` reconcile loops §10 requires, and
subresource calls (`/start`, `/stop`, `/console`, `/vnc`).

Estimated size: **~1500–2500 lines** for the eight ops plus watch
loop, contract battery, and §3 service-account plumbing — roughly **2×
CV5** despite the more elaborate paradigm, because heavy lifting
(auth, watches, CRD types) is in `kube-rs`. `virtctl` is needed only
for interactive serial/VNC; headless console-buffer capture goes via
the same subresource through `kube-rs`.

## 9. Common gotchas

- **`/dev/kvm` on nodes.** KubeVirt requires KVM. Managed K8s: EKS
  only on `*.metal`; GKE on `enable-nested-virtualization` node pools;
  AKS on `Dv3`/`Dsv3`+. Probe at startup via the
  `kubevirt.io/schedulable` node label.
- **CNI ingress.** Default `masquerade` NATs the VM behind the pod IP;
  a `NetworkPolicy` blocking pod ingress also blocks VM ingress. Ship
  a per-session `NetworkPolicy` admitting the daemon's CIDR.
- **PVC storage-class performance.** `local-path` on HDD times out
  cloud-init; Ceph under load is hundreds of ms. Expose
  `storage_class_hint`.
- **CDI conversion latency.** 5 GB qcow2 → raw on `local-path` is
  30–90 s, several minutes on slower CSI. Causes apparent slow
  `provision`.
- **Subresource RBAC is separate.** `virtualmachines/start` is its own
  subresource — list separately in the `Role` (§4.1). Common silent
  failure.
- **Namespace cascade.** `kubectl delete ns` destroys every VM in it.
  AH refuses to operate on `default` and requires `ah.managed=true`
  on the namespace.
- **List pagination.** Reflector handles `watch`; explicit `list` ops
  must paginate (`limit`+`continue`).
- **`runStrategy` vs `running`.** `spec.running: bool` is superseded
  by `spec.runStrategy: Always | RerunOnFailure | Manual | Halted`.
  CV13 should use `runStrategy` exclusively.
- **Watch disconnects.** Long watches drop on apiserver restart;
  reflectors reconnect, but adapter logic must be idempotent.
- **Live migration.** Node drain migrates the VMI
  (`status.migrationState`); the **VM's IP changes**. Daemon IP cache
  must invalidate on every migration-complete event. Captured as
  **KS-6**.

## 10. Map to the AH adapter protocol

Because KubeVirt is declarative, every op decomposes into **(1) write
the desired-state object, (2) watch until the observed status matches
expectations, (3) return**. The adapter must run a long-lived watcher
per active VM — there is no fire-and-forget RPC equivalent. This
section is therefore longer than CV1–CV7's, and several new protocol
items emerge.

| AH op         | KubeVirt API call(s)                                                                                                                                                                                                                            | Notes                                                                                                                                                                                       |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------- |
| `version`     | none                                                                                                                                                                                                                                            | Compiled-in `{adapter_name, adapter_version, protocol_version}`. Probes cluster at startup: KubeVirt version, CDI presence, snapshot class, KVM-capable nodes — surfaced as `capabilities`. |
| `provision`   | `POST .../datavolumes` (if needed) → `POST .../virtualmachines` `runStrategy: Always` → **watch VM + VMI** until `VMI.phase == Running` and `interfaces[0].ipAddress` populated → register in-cluster `CronJob` for TTL or daemon-reaper entry. | `vm_id = namespace/name`. Returns pod IP by default; LoadBalancer/NodePort optional (KS-7).                                                                                                 |
| `attach_disk` | Reference or create PVC → `PATCH` VM (add `volume` + `disk`) → either `restart` (cold-plug) or `addvolume` subresource (hot-plug) → watch VMI for device.                                                                                       | `mount_path` is in-VM-agent's job (CV1 gap; same answer). Hot-plug bit (KS-8).                                                                                                              |
| `snapshot`    | `POST .../virtualmachinesnapshots` `source.name: <vm>` → watch until `status.readyToUse`.                                                                                                                                                       | CSI driver must support `VolumeSnapshot`. Online if CSI supports it; else brief VM pause.                                                                                                   |
| `restore`     | `POST .../virtualmachinerestores` with `target.name`. → Watch until `complete`. In-place if `target.name == source`.                                                                                                                            | Third campaign cloud after Azure (AZ-2) and Hetzner with clean in-place restore.                                                                                                            |
| `destroy`     | `DELETE .../virtualmachines/<name>` (cascades to VMI) → optionally `DELETE` DataVolumes → watch until both 404 → `compute_minutes = (destroyed_at - vmi.startedAt)/60`.                                                                         | `billing_seconds` is VMI runtime, not VM existence (stopped VMs contribute 0). `is_authoritative: false`.                                                                                   |
| `list`        | `GET .../virtualmachines?labelSelector=ah.managed=true` (+ filters). Optionally join with VMI list to surface `phase`.                                                                                                                          | Server-side label selectors are richer than Hetzner (`in`, `notin`, set-based). KubeVirt has labels only, no flat tags.                                                                     |
| `get_console` | Headless: `GET .../virtualmachineinstances/<name>/console` as WebSocket-upgraded HTTP/2 stream → serial buffer. Interactive: returns `wss://` URL + exec token for `virtctl console`. Also `/vnc` for VNC.                                      | **No persistent console-log resource** like AWS/Azure/GCE. Populate `console_url`, `console_kind: serial                                                                                    | vnc`, `expires_at`. |

### Protocol gaps flagged

All CV1-CV7 issues (no callback channel, console-field polymorphism,
snapshot scope, exit-code-1 lumping, `attach_disk` shape) apply with
KubeVirt twists. New concerns:

- **(KS-1) Declarative ops require watch loops, not RPCs.** CV1–CV7
  adapters are "POST a request, poll an action, return". KubeVirt
  requires server-side reconciliation the adapter observes via
  long-lived `watch`. CV13's v1 should keep `provision` synchronous
  (adapter watches internally) for homogeneity; a streaming mode
  (adapter returns immediately with a watch URL) can land in
  protocol_version 2 if any adapter needs >10-min provisions.

- **(KS-2) Two-resource lifecycle (`VM` + `VMI`).** Unlike AZ-1's
  one-resource two-axis state, KubeVirt splits desired and observed
  into two API objects. The adapter consolidates internally; AH's
  outward state stays `creating | running | stopped | destroyed`. The
  contract battery should include "VM exists, VMI does not" (cold-stop)
  and "VM running, VMI Failed" (crash) edge cases.

- **(KS-3) `achieved_enforcement: cluster_cronjob`.** A fourth value
  alongside `cloud_delete | cloud_deallocate | in_vm | daemon_reaper`
  for TTL honoured by a `CronJob` in-cluster. Durable like
  `cloud_delete` without cloud-side TTL. Likely also applies to CV9,
  CV10.

- **(KS-4) Identity via projected ServiceAccount.** Extends HC-1 with
  `auth: {kind: "k8s_projected_token", audience, service_account}`.
  The in-VM agent treats it like an OIDC token. Cross-cuts CV6+CV7+
  CV9+CV10.

- **(KS-5) Cost is non-authoritative by definition.** Per §5, KubeVirt
  cannot quote a price. `cost: null` is a valid response shape — CV13
  must accept it (Hetzner returns an exact figure per HC-3, Kubernetes
  returns nothing).

- **(KS-6) IP changes on live migration.** Long-running VMIs migrate
  silently and change pod IP. CV13's `provision` response is a
  snapshot; the daemon must accept out-of-band IP updates. Suggests an
  `events`/`update` channel on the adapter — the OCI-side
  no-async-events discussion reaches the same conclusion, but KubeVirt
  makes it acute because migration is routine in healthy clusters.

- **(KS-7) Network-kind discriminator.** Pod IP (default), `NodePort`,
  `LoadBalancer`, `Multus` (multi-NIC), and `Service`-of-`ClusterIP`
  for daemon-bound reverse-SSH all map to different
  `networks`/`interfaces` blocks. CV13's `provision.network` needs
  `kind: default | loadbalancer | node_port | multus | service_clusterip`;
  unsupported kinds return `not_supported`.

- **(KS-8) Hot-plug capability bit.** Whether `attach_disk` requires a
  restart (cold-plug) or completes online (hot-plug) is per-cluster
  (KubeVirt version + CSI driver). Add `hot_plug_supported: bool` to
  adapter capabilities.

- **(KS-9) Runtime-probed capabilities.** Every CV1–CV7 adapter's
  capabilities are fixed at build time. KubeVirt's are discovered at
  startup (CDI present? snapshot class? KVM nodes? `LiveMigration`
  feature gate?). Recommend a `probe` op separate from `version` so
  callers can distinguish compiled capabilities from runtime ones.
  Also applies to CV9 and CV10.

### KubeVirt-specific protocol additions

Summary: **KS-1** declarative vs RPC, **KS-2** two-resource lifecycle,
**KS-3** `cluster_cronjob` TTL, **KS-4** projected-token identity,
**KS-5** no authoritative cost, **KS-6** IP-change on migration,
**KS-7** network-kind discriminator, **KS-8** hot-plug bit, **KS-9**
runtime-probed capabilities.

Nine new items — the **largest set added by any single CV** so far
(GCP/Azure/OCI 5, Hetzner 3, OVH 4, DO ~3). Reflects the paradigm
shift to declarative reconciliation; most will also apply to CV9, CV10,
and the future on-prem `incus`/`libvirt` family, so this is a one-time
investment.

## Conclusion: K8s+KubeVirt's place in the campaign

KubeVirt is **not** a first-implementation candidate — the protocol
investment is substantial and KS-1/KS-6/KS-9 cross-cut CV13's existing
design. It is, however, the **best target for validating that CV13
generalises** — if the protocol can express a declarative-CRD adapter
without warts, it can express anything CV9 or CV10 will throw at it.

Notes for CV12 (Incus harness):

- **k3s in an Incus VM** as the default K8s flavour; pin to a
  KubeVirt-supported K8s minor.
- Install KubeVirt + CDI via official manifests.
- Allow nested KVM in the Incus profile (`raw.qemu: -cpu host`); macOS
  / Apple Silicon and stock GH-Actions runners cannot host this lane.
- Provide a **TCG / `--allow-emulation` fallback** profile that still
  runs the protocol-contract battery; ~30 min runtime budget.
- Budget ~3–5 GB RAM and ~10 GB disk per concurrent K8s lane.
- Install Longhorn or `csi-driver-host-path` for snapshot tests;
  without it the `snapshot` op family is unverifiable.

KubeVirt's relevance is **strategic**: the only CV target where the
user already controls the compute substrate, so the natural home for
self-hosted AH and the bridge to on-prem/private-cloud. Tentative
implementation: after the second public-cloud adapter ships (CV13
battle-tested against RPC first), folding KS-1..KS-9 into
protocol_version 2.

## Sources

KubeVirt:
[user guide](https://kubevirt.io/user-guide/),
[API reference](https://kubevirt.io/api-reference/main/),
[CDI](https://github.com/kubevirt/containerized-data-importer),
[`virtctl`](https://kubevirt.io/user-guide/operations/virtctl_client_tool/),
[KubeVirt-images](https://github.com/kubevirt/kubevirt-images),
[Image Builder](https://github.com/kubernetes-sigs/image-builder).
Lifecycle:
[VM spec](https://kubevirt.io/api-reference/main/definitions.html#_v1_virtualmachine),
[VMI phases](https://kubevirt.io/user-guide/architecture/),
[runStrategy](https://kubevirt.io/user-guide/operations/life_cycle/).
Snapshots:
[VirtualMachineSnapshot](https://kubevirt.io/user-guide/operations/snapshot_restore/),
[VolumeSnapshot](https://kubernetes.io/docs/concepts/storage/volume-snapshots/).
Auth & RBAC:
[authn](https://kubernetes.io/docs/reference/access-authn-authz/authentication/),
[RBAC](https://kubernetes.io/docs/reference/access-authn-authz/rbac/),
[projected tokens](https://kubernetes.io/docs/concepts/storage/projected-volumes/).
Networking:
[KubeVirt networking](https://kubevirt.io/user-guide/network/),
[Multus](https://github.com/k8snetworkplumbingwg/multus-cni).
Clients:
[`kube-rs`](https://kube.rs/),
[`k8s-openapi`](https://docs.rs/k8s-openapi),
[`kubevirt.io/client-go`](https://github.com/kubevirt/client-go),
[`kubernetes-python`](https://github.com/kubernetes-client/python).
Testing:
[kind](https://kind.sigs.k8s.io/),
[k3s](https://k3s.io/),
[KubeVirt CI](https://github.com/kubevirt/kubevirt/tree/main/hack/ci).
Cost:
[OpenCost](https://www.opencost.io/),
[Kubecost](https://www.kubecost.com/).
