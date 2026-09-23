<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — Incus integration test harness (local-cloud lanes)
status: Draft, Research
milestone: CV12
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign and the **final Phase 1 milestone**. Synthesises the
`§7 Mocking strategies / CV12 (Incus harness) notes` sub-sections of the
three local-cloud research docs ([CV8 Kubernetes+KubeVirt](Cloud-VM-Kubernetes.md),
[CV9 Nomad](Cloud-VM-Nomad.md), [CV10 OpenStack](Cloud-VM-OpenStack.md))
with a survey of Incus capabilities, then designs the per-adapter test
infrastructure — Incus profiles, host requirements, CI integration,
workload pattern, local-dev workflow, alternatives considered, and a
short open-questions list to seed Phase 2 (CV13–CV15).

CV11 ([Public-Cloud Mocks](Cloud-VM-Public-Cloud-Mocks.md)) covers the
mirror-image half of integration testing: HTTP-API fakes for the seven
**public** clouds (AWS, GCP, Azure, OCI, Hetzner, OVH, DO). CV12
covers the **local cloud** half — KubeVirt-on-k3s, Nomad, OpenStack —
where the substrate is open-source software that we run for real
inside a sandbox rather than emulate over HTTP. The two halves
together close out the Phase-1 test-strategy surface so that Phase 2
can finalise the protocol with concrete contract-test and
crash-recovery harnesses already in view.

Versions referenced (newest stable as of 2026-06): Incus 6.x
(LTS-6.0 stream + feature releases 6.5/6.7); k3s `v1.31.x`; KubeVirt
`v1.4.x` + CDI `v1.61.x`; Nomad `1.9.x` + `firecracker-task-driver`
`0.6.x`; DevStack on `master` tracking 2026.1 (Caracal+1); MicroStack
`2024.1`; Kolla-Ansible all-in-one `2026.1`. GitHub Actions
`ubuntu-latest-nestedvirt` is the preview Linux runner with `/dev/kvm`
exposed (announced 2025-Q4, GA expected 2026-Q3 per the GitHub
roadmap).

## 1. Why Incus

Incus is the **LXC/LXD successor maintained by the Linux Containers
project** after Canonical relicensed LXD in 2023. It exposes a single
declarative model that orchestrates **both system containers**
(OS-level isolation, like LXC) **and full KVM-based virtual machines**
(`--vm` flag) from the same CLI, API, profile system, image server,
storage backends, and bridge networking. It is Linux-only on the host
(macOS / Windows users dev-loop differently — see §7) but ships across
every distro that has the necessary kernel features: cgroups, user
namespaces, KVM, and a supported storage backend (ZFS/Btrfs/dir).

For CV12 specifically, four properties make Incus the right substrate:

1. **System containers are fast enough for the K8s/Nomad lanes when
   nested virt is not on the menu** (e.g. the developer is on a stock
   GH-Actions runner or wants a quick contract-only re-run). A
   privileged container with `security.nesting=true` can host k3s and
   `nomad agent -dev` directly without a second hypervisor hop.
2. **Full VMs with nested-KVM passthrough are a one-line profile
   change** (`raw.qemu: -cpu host`, `linux.kernel_modules: kvm`).
   KubeVirt, qemu-with-real-KVM, and DevStack all need a real
   `/dev/kvm` inside the test VM; Incus is the **only mainstream
   orchestrator that ships nested-virt support as a first-class profile
   knob** (Vagrant/libvirt require manual XML; Docker can't do it at
   all).
3. **Snapshots are O(seconds) on ZFS**, so the "boot DevStack once,
   restore-to-snapshot per test" pattern (§6) cuts the OpenStack lane
   from ~30 min per cycle to ~3 min after the first run.
4. **The same harness works locally and in CI** — `incus launch`,
   `incus exec`, `incus file push`, `incus snapshot` all behave
   identically on a developer's Linux box and on a GH-Actions runner.
   No second-system effect.

The trade is **Linux-host-only**. macOS and Windows AH contributors
have to run the local-cloud lanes on Linux CI, on a Linux remote dev
box, or via a Linux microVM (orbstack / Lima / WSL2) on their
workstation. §7 elaborates.

## 2. Incus capabilities relevant to AH

A condensed map of the Incus surface CV12 touches:

| Capability                         | Surface                                                                                                                                 | CV12 use                                                                                                                                            |
| ---------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Profiles**                       | `incus profile create` / `edit`; YAML doc with `config`, `devices`, `description` keys; instances inherit one or more profiles in order | One profile per adapter (`ah-cv-k8s`, `ah-cv-nomad`, `ah-cv-openstack`); inherits from a common base `ah-cv-base` (network, ssh key, sccache mount) |
| **Image server**                   | Built-in `https://images.linuxcontainers.org` + custom servers via `incus remote add`; images cached locally; can be aliased            | AH publishes pre-baked DevStack / k3s / nomad images to `ghcr.io/agent-harbor/incus-images/` and adds the registry once per runner                  |
| **Storage pools**                  | `dir`, `btrfs`, `zfs`, `lvm`, `ceph`                                                                                                    | ZFS pool `default` (`incus storage create default zfs source=tank/incus`) for cheap snapshots; falls back to `dir` on stock GH runners              |
| **Snapshots**                      | `incus snapshot create <inst> <name>`; `restore`; `delete`; stateful or stateless                                                       | Workload pattern §6 — snapshot DevStack post-`stack.sh`, restore per test                                                                           |
| **`raw.qemu`**                     | Pass arbitrary qemu CLI args into the VM launch                                                                                         | `-cpu host` (nested KVM), `-machine accel=kvm:tcg` (allow-emulation fallback)                                                                       |
| **`security.nesting`**             | Allow nested containers inside a system container                                                                                       | k3s-in-container fallback when KVM is unavailable                                                                                                   |
| **`limits.cpu` / `limits.memory`** | Cgroup-based resource caps                                                                                                              | Per-lane budgets §3                                                                                                                                 |
| **Bridge networking**              | `incusbr0` default bridge, NAT to host                                                                                                  | All lanes default; DevStack's Neutron is given its own `incusbr1` to avoid double-NAT confusion                                                     |
| **Disk devices**                   | Attach host paths, custom pools, ISO images                                                                                             | Mount AH source repo read-only into the VM (`incus config device add … src readonly`) for live-build loops                                          |
| **`cloud-init`**                   | Pass `user.user-data` / `user.network-config` to images that include `cloud-init`                                                       | DevStack and Ubuntu-based k3s/nomad images consume this for first-boot setup                                                                        |
| **Clusters**                       | Multi-host `incus cluster init`                                                                                                         | Out of scope for CV12 (CI uses single-host); noted for future multi-region tests                                                                    |

The "Incus VMs" used below are always **single-instance, single-host,
single-network** — we are using Incus as a _test fixture orchestrator_,
not a production hypervisor. Multi-node Incus clusters are interesting
for future scale-out testing but not for the adapter contract battery.

## 3. Per-adapter Incus profile

Each adapter gets its own profile (committed to
`crates/ah-cloud-adapter-proto/test-helpers/profiles/`) inheriting
from `ah-cv-base` (network, ssh key, sccache mount, AH source bind-
mount). The three lanes:

### 3.1 CV8 K8s+KubeVirt — `ah-cv-k8s`

Per the [CV8 §7.2 / Conclusion notes](Cloud-VM-Kubernetes.md):

- **Substrate**: Ubuntu 24.04 cloud-image as the Incus VM base; k3s
  installed via `curl -sfL https://get.k3s.io | sh -s - --disable=traefik`;
  KubeVirt `v1.4.x` + CDI `v1.61.x` applied from official YAML
  manifests; `csi-driver-host-path` or Longhorn for snapshot ops.
- **Sizing**: ~**3–5 GB RAM**, ~**10 GB disk**, 2 vCPU. Pinned to a
  KubeVirt-supported K8s minor.
- **Nested virt**: `raw.qemu: "-cpu host"`, `limits.kernel_modules:
kvm_intel,kvm_amd`, host `/dev/kvm` exposed. Without these the
  KubeVirt guest VMI falls back to TCG (10–30× slowdown).
- **Cycle time**: ~**3–5 min per provision-snapshot-restore-destroy
  battery** with KVM; ~**30 min with TCG / `--allow-emulation`**.
- **Fallback profile**: `ah-cv-k8s-tcg` for runners without `/dev/kvm`
  (`ubuntu-latest`, Apple Silicon Linux VMs) — same image, drops the
  `-cpu host` line, runs the contract battery only (no perf-sensitive
  load tests).

### 3.2 CV9 Nomad — `ah-cv-nomad`

Per the [CV9 §7.2 / Conclusion notes](Cloud-VM-Nomad.md):

- **Substrate**: Same Ubuntu 24.04 base image as the K8s lane.
  `nomad agent -dev` (server + client merged) as a systemd unit;
  `firecracker-task-driver` pre-installed under `/opt/nomad/plugins/`;
  `firecracker` binary alongside; pre-staged Alpine qcow2 (~1 GB) and
  firecracker `vmlinux` + ext4 rootfs in a profile-local
  `python3 -m http.server` so artifact-stanza fetches are LAN-local.
- **Sizing**: ~**2–3 GB RAM**, ~**5–8 GB disk**, 2 vCPU. Smaller than
  K8s, so K8s and Nomad lanes can co-exist serially in one CI VM.
- **Nested virt**: same `-cpu host` requirement (qemu-KVM and
  firecracker both need real KVM). Firecracker has **no TCG mode**:
  its lane is KVM-only, period.
- **Cycle time**: ~**2 min (qemu+KVM)**, ~**30 s (firecracker)**,
  ~**25 min (qemu+TCG fallback)**.
- **Fallback profile**: `ah-cv-nomad-tcg` runs the qemu-driver
  contract battery without KVM (skips firecracker entirely).
- **Optional**: CSI host-path plugin job pre-deployed; without it the
  qemu lane returns `snapshot: not_supported` (still testable as a
  negative-case assertion).

### 3.3 CV10 OpenStack — `ah-cv-openstack`

Per the [CV10 §7 notes](Cloud-VM-OpenStack.md):

- **Substrate**: Ubuntu 24.04 cloud-image; cloud-init creates `stack`
  user with passwordless sudo, writes `/opt/stack/local.conf`
  (admin/db/rabbit/service passwords + `enabled_services` list:
  Keystone, Nova, Glance, Cinder, Neutron, optionally Heat/Octavia for
  CV14 TTL/cascade tests), clones `opendev.org/openstack/devstack`,
  runs `./stack.sh`.
- **Sizing**: ~**8 GB RAM**, ~**40 GB disk**, 4 vCPU. Heaviest of the
  three by a wide margin.
- **Nested virt**: `raw.qemu: "-cpu host"` mandatory. DevStack on
  pure-TCG works but is unusably slow (`./stack.sh` ≥3 hours).
- **Cycle time**: ~**30–45 min first boot** (the `stack.sh` run),
  then ~**3 min per subsequent provision-snapshot-restore-destroy
  battery** **once the post-`stack.sh` Incus snapshot is cached**.
  The snapshot is the load-bearing optimisation; without it every
  test run pays the full first-boot cost.
- **Alternatives** (documented but not default): MicroStack
  (snap-based, ~4 GB RAM, no Heat/Octavia by default) for resource-
  constrained CI; Kolla-Ansible all-in-one (~12 GB RAM, production-
  flavour) for the CV15 image-build pipeline verification.
- **Apple Silicon and stock GH-Actions runners cannot host this lane**
  even in TCG mode — the cycle time blows past any reasonable PR-gate
  budget.

### 3.4 Concurrency budgets

A 32 GB / 16-vCPU Linux CI host can run, _concurrently_: 1 OpenStack
lane + 1 K8s lane + 1 Nomad lane + ~10 GB headroom. **Or**: 1 K8s + 2
Nomad lanes (~9 GB total) for the cheaper "K8s and Nomad only" PR
gates that skip OpenStack. **Or**: 6 Nomad lanes for high-parallelism
contract-battery sweeps. The rule of thumb is **~1 lane per 4 GB RAM
plus a 4 GB host overhead**.

## 4. Host requirements

The harness needs a **Linux x86_64 or ARM64 host with KVM access**
(`/dev/kvm` readable by the Incus daemon's user, conventionally
`root` or `incus`). Minimum kernel 5.15 for current Incus releases;
6.x recommended for the latest ZFS-on-Linux. The host must:

- Have **Incus installed** (Debian/Ubuntu/Fedora packages; Nix:
  `pkgs.incus`; Arch: `incus` in `community`).
- Have **`/dev/kvm` accessible** for the KVM lanes — bare-metal Linux
  on Intel ≥ Haswell or AMD ≥ Zen works out of the box. Inside a
  cloud VM, nested virt must be enabled in the provider config:
  - AWS: `*.metal` instance families only (`c5.metal`, `m5.metal`, …).
  - GCP: `--enable-nested-virtualization` flag at node creation; only
    on Intel host CPUs.
  - Azure: `Dv3`/`Dsv3`/`Ev3`/`Esv3` series and later.
  - Hetzner: dedicated (`AX*`) servers; cloud (`CPX*`) does not expose
    nested virt.
  - **GitHub Actions**: `ubuntu-latest` does **not** expose
    `/dev/kvm`; the new `ubuntu-latest-nestedvirt` preview runner
    does (see §5).
- Have **ZFS** (or Btrfs; falls back to `dir` everywhere) for
  fast snapshots — ZFS-on-Linux 2.2+ recommended.
- Have **≥16 GB RAM** for serial execution of all three lanes;
  ≥32 GB for concurrent execution.

The harness intentionally avoids `libvirt` directly — Incus wraps
`qemu-kvm` itself and shares storage pools with neither, so the two
co-existing on one host is fine but confusing. Pick Incus.

### Stock GH-Actions runner constraint

`ubuntu-latest` runs on Azure Standard_D4ads_v5 (or similar) which
**does not pass `/dev/kvm` through to the runner VM** as of 2026-06.
Confirmed via `ls /dev/kvm` returning ENOENT in fresh runs. The K8s
and Nomad lanes will run on `ubuntu-latest` but only in the
`--allow-emulation` / TCG fallback configuration (10–30× slowdown,
contract battery only, no perf assertions). The OpenStack lane is
**not** runnable on `ubuntu-latest` at all.

## 5. CI integration

### 5.1 Runner selection — `ubuntu-latest-nestedvirt` vs self-hosted

Two options for the KVM-required lanes:

**(a) `ubuntu-latest-nestedvirt`** (GitHub preview runner). Announced
2025-Q4, GA target 2026-Q3. Same surface as `ubuntu-latest` but on a
SKU with nested virt enabled (Standard_D4as_v5 or similar). **No
additional setup**: workflows just specify `runs-on:
ubuntu-latest-nestedvirt` and `/dev/kvm` is present. Pricing parity
with `ubuntu-latest` per the preview announcement; GA pricing is
expected to carry a modest premium.

**(b) Self-hosted Linux runner**. AH-controlled bare-metal or
cloud-VM-with-nested-virt host. More control (can pre-warm the
DevStack Incus snapshot once and persist it across runs, cutting
first-boot from ~30 min to ~0), but adds operational burden:
maintenance, security isolation, capacity planning.

**Recommendation**: **Adopt `ubuntu-latest-nestedvirt` once it reaches
GA** as the default for K8s and Nomad lanes — zero operational
overhead, parity with the rest of the AH GH-Actions footprint, and
sufficient cycle time (~5 min) for per-PR gating. **Run the OpenStack
lane on a single self-hosted runner** because (i) its 30-min first-
boot cost amortises across days of CI runs only if the Incus snapshot
persists on the runner's local ZFS pool, and (ii) the ~8 GB RAM /
40 GB disk footprint is awkward on shared GH SKUs. **During the GA
gap** (until 2026-Q3-ish), use a self-hosted runner for all three
lanes; expose `ubuntu-latest-nestedvirt` opt-in via a workflow input
so contributors without self-hosted access can still validate K8s and
Nomad locally on GH PRs.

### 5.2 Image cache pre-population

A naive run of any lane downloads several GB and runs a multi-minute
install. AH publishes **pre-baked Incus VM images** to
`ghcr.io/agent-harbor/incus-images/` as monthly release artifacts:

- `ah-cv-k8s-v1.31-ubuntu-2404-amd64.tar.gz` — Ubuntu base + k3s +
  KubeVirt + CDI pre-installed, ready to `incus launch` and start
  serving the API in ~30 s.
- `ah-cv-nomad-v1.9-ubuntu-2404-amd64.tar.gz` — Ubuntu base + Nomad
  - firecracker-task-driver + Alpine qcow2 + firecracker rootfs.
- `ah-cv-openstack-2026.1-ubuntu-2404-amd64.tar.gz` — post-`stack.sh`
  DevStack snapshot. ~6–8 GB compressed.

Workflows `incus remote add ah-cv-images
https://ghcr.io/agent-harbor/incus-images --protocol oci` once at
runner setup; subsequent `incus launch ah-cv-images:ah-cv-k8s …` is a
local-cache hit after the first download. The CV15 image-distribution
milestone will document the publishing pipeline (Packer + GH-Actions
build matrix).

### 5.3 Matrix workflow shape

```yaml
# .github/workflows/cv-contract-integration.yml
strategy:
  matrix:
    adapter: [k8s, nomad, openstack]
    accel: [kvm, tcg]
    exclude:
      - { adapter: openstack, accel: tcg } # too slow
      - { adapter: nomad, accel: tcg, driver: firecracker }
runs-on: >-
  ${{ matrix.accel == 'kvm'
      && (matrix.adapter == 'openstack' && 'self-hosted-linux-nestedvirt'
                                        || 'ubuntu-latest-nestedvirt')
      || 'ubuntu-latest' }}
```

Per-PR gate runs the `kvm` row; the `tcg` row runs nightly + on
`workflow_dispatch` as a "still-works-without-nested-virt"
regression guard.

## 6. Test workload pattern

For every adapter, the per-test loop is:

1. **Acquire the Incus instance**:
   - First test of the run: `incus launch ah-cv-images:ah-cv-<adapter>
test-<run-id> --profile ah-cv-base --profile ah-cv-<adapter>`;
     wait for ssh; for OpenStack, wait for Keystone health endpoint.
   - Subsequent tests: `incus restore test-<run-id> base` — restores
     the named snapshot taken right after substrate-ready. **Seconds,
     not minutes**.
2. **Run the protocol contract battery** via the adapter binary,
   driven by `crates/ah-cloud-adapter-proto/contract-battery` (CV13).
   The battery iterates the eight ops (`version`, `provision`,
   `attach_disk`, `snapshot`, `restore`, `destroy`, `list`,
   `get_console`) plus the workload A–H matrix carried over from CV11.
3. **Run crash-recovery scenarios** (CV14):
   - `kill -9` the adapter mid-`provision`; restart AH daemon; assert
     orphan reaping within N seconds via `list` + `destroy`.
   - `kill -9` the substrate (k3s-server / nomad-agent / DevStack
     services); assert adapter returns retryable errors and AH
     reconciles when the substrate recovers.
   - Network-partition the adapter from the substrate (`incus exec
test-<run-id> -- nft … drop`); assert timeout handling.
4. **Snapshot rollback** between tests: `incus snapshot restore
test-<run-id> base` is the _teardown_. The Incus instance is
   long-lived per CI run; per-test state is shed by snapshot rollback.
5. **Tear down at run end**: `incus delete test-<run-id> --force`.

The snapshot-rollback teardown is the **second load-bearing
optimisation** alongside the pre-baked image (§5.2). Without it,
tearing down and recreating the Incus VM per test would re-pay the
30 s–5 min boot cost for each of the ~50 contract-battery tests; with
it, total per-adapter runtime for the full battery is dominated by
the _adapter operations under test_, not the harness scaffolding.

## 7. Local-dev workflow

On Linux, contributors run the harness identically to CI:

```sh
nix-shell -p incus zfs
sudo systemctl start incus
sudo incus admin init --auto --storage-backend=zfs \
                       --storage-create-loop=20  # 20 GB loopback ZFS
sudo incus remote add ah-cv-images \
    https://ghcr.io/agent-harbor/incus-images --protocol oci
cargo nextest run -p ah-cloud-kubernetes --test contract \
    --features incus-backend
```

The same `ah-cv-<adapter>` profiles ship under
`crates/ah-cloud-adapter-proto/test-helpers/profiles/` and are loaded
by `incus profile create --from-file` on first run; the contract-
battery harness handles instance lifecycle. AH's existing
`VM-Recipes-for-Multi-OS-Testing.md` already documents Incus as a
first-class test backend, so contributors who have run Multi-OS tests
have the prerequisites.

**macOS / Windows contributors** have three options, none ideal:

1. **Push to a PR**, let CI run the harness — works, slow feedback.
2. **Provision a Linux dev box** (Hetzner AX dedicated, AWS metal,
   home server) and ssh in — works, costs money / hardware.
3. **Run a Linux microVM locally** (Orbstack, Lima, UTM, WSL2) and
   bind-mount the repo into it. Orbstack and Lima on Apple Silicon
   give you a Linux kernel with `/dev/kvm` exposed — but the inner
   KVM is **emulated by Hypervisor.framework, not native**, so nested
   guests run at TCG speeds. Good enough for the K8s and Nomad
   contract batteries (~25 min); not viable for OpenStack.

The roadmap entry in §9 considers shipping a Nix flake that boots
Orbstack/Lima with the right kernel modules and Incus preinstalled
out of the box, narrowing option (3) into a one-command experience.

## 8. Alternatives considered

| Tool                                    | Why not                                                                                                                                                                                                                                                            |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Docker-in-Docker (DinD)**             | No nested KVM; the K8s lane works with k3d (k3s-in-Docker) but KubeVirt needs `/dev/kvm` and DinD does not expose it. Fine for _containerised_ parts of the contract battery but cannot host the VM-creation ops the campaign exists to test.                      |
| **VirtualBox**                          | Slow (TCG-flavoured nested virt), Oracle-licensed, deprecated on macOS Apple Silicon, no first-class snapshot CLI, no profile abstraction. CI integration is awkward.                                                                                              |
| **Bare QEMU + scripts**                 | Works but requires reimplementing everything Incus already does: storage pools, snapshots, profiles, image caching, networking, exec/file APIs. The Nomad team's own CI used this for years and migrated off.                                                      |
| **Vagrant**                             | Heavier than Incus (Ruby + plugin ecosystem); image distribution is per-provider and inconsistent; snapshot ergonomics weaker than ZFS-backed Incus. Vagrantfile-as-config is more verbose than Incus profiles. Was AH's first instinct circa M2 and got replaced. |
| **libvirt directly**                    | No profile system — every VM definition is a hand-rolled XML doc. No image-server abstraction (you `wget` the qcow2 yourself). Snapshots are storage-pool-driver dependent. Incus uses `qemu-kvm` (not libvirt) and gives us all of this for free.                 |
| **Firecracker directly (host-level)**   | Single-purpose microVMs, no system-container fallback for the no-KVM case, no profile abstraction. Right for _what the Nomad firecracker driver tests inside the lane_; wrong for the lane orchestrator itself.                                                    |
| **k3d / kind directly (no Incus wrap)** | Removes one layer but loses the uniform abstraction across the three lanes — we would have a different harness for OpenStack anyway. Keeping all three in Incus profiles is cheaper than maintaining two harnesses.                                                |
| **systemd-nspawn**                      | Linux-only (same as Incus), no first-class VM mode, no profile system, no image server. Subset of what Incus does.                                                                                                                                                 |

The shortlist that remained after this filter was **Incus, Vagrant,
and bare-libvirt+scripts**; Incus won on three dimensions (single
abstraction for container + VM, nested-KVM as a profile flag, ZFS
snapshot story) with no significant loss against either alternative.

## 9. Roadmap / open questions

Items deferred to Phase 2 (CV13–CV15) or to per-adapter implementation
sub-campaigns (CV16+):

1. **macOS / Windows contributor dev-loop** (the headline open
   question). Three plausible answers — push-to-CI, remote Linux dev
   box, Orbstack/Lima Linux microVM. The Linux-microVM path is the
   only one that gives a true local edit-test loop. Worth scoping a
   `nix-shell -p ah-cv-darwin-microvm` flake (Orbstack on Apple
   Silicon, WSL2 on Windows) that boots a 4 GB Linux VM with Incus +
   the AH-published image cache preinstalled — closing the gap to a
   ~30 s `cargo nextest` launch on macOS for the K8s and Nomad lanes
   (OpenStack stays Linux-host-only). **Recommend a 2-day spike
   during CV13** before committing.
2. **Single-host Incus cluster vs separate VMs per adapter**: should
   one Incus host serve all three lanes simultaneously (default per
   §3.4), or should each adapter get a fresh host? Affects test
   isolation; the simpler "one host, snapshot-restore between tests"
   model wins on speed but co-mingles `incusbr0` for all three lanes.
   Validate during CV13 contract-battery bring-up.
3. **Snapshot retention policy for cached substrate snapshots**:
   the `base` snapshot taken right after `stack.sh` / k3s startup
   needs invalidation when the substrate is upgraded. Tie to the
   image version in `ghcr.io/agent-harbor/incus-images/` — each image
   tag has a canonical `base` snapshot built once at image-publish
   time and shipped as part of the image, not re-taken per CI run.
   CV15 input.
4. **Long-lived "soak" lanes** vs per-PR lanes: workload H
   (`achieved_enforcement` honesty) and the spot-eviction-at-
   controlled-time gap from CV11 §9 benefit from multi-hour Incus
   instances. Recommend a separate nightly `cv-soak.yml` workflow on
   a self-hosted runner with 4-hour timeouts; out of scope for the
   per-PR gate.
5. **Cross-architecture lanes (ARM64)**: KubeVirt + nested KVM works
   on Graviton / Ampere Altra hosts. AH cares about ARM64 because
   Apple-Silicon developers need it and Hetzner-arm is in the public-
   cloud roadmap. Add an ARM64 row to the §5.3 matrix once
   `ubuntu-latest-arm64-nestedvirt` is available (or earlier on a
   self-hosted Graviton runner). OpenStack on ARM64 is a known
   pain-point (some Nova drivers still ARM-shaky); defer to CV44+.
6. **Image-publishing pipeline** (the CV15 dependency). The §5.2
   pre-baked images are the harness's biggest performance lever; CV15
   needs a `ah-vm-image-templates`-shaped Packer pipeline for each
   `ah-cv-<adapter>` image plus a monthly republish cron. Already
   slotted into CV15's scope.
7. **DevStack `master`-tracking vs pinned-release**: the OpenStack
   research recommends `master` for newest microversions. Pinning per
   image-publish quarter trades currency for reproducibility — pick a
   policy in CV15.
8. **Incus 6.x LTS vs feature stream**: AH should track LTS for the
   harness (6.0 line) for stability; feature-stream Incus (6.5+) is
   only needed if we want OCI-image support for distributing the AH
   images via `ghcr.io` directly (currently 6.5+ feature). Re-evaluate
   when 6.5 enters LTS.

## Summary

- **Incus is the single substrate for all three local-cloud lanes**
  (K8s+KubeVirt, Nomad, OpenStack) because it is the only mainstream
  orchestrator that treats nested-KVM as a first-class profile flag,
  ships a uniform CLI/API for containers and VMs, and has ZFS-backed
  snapshots that make per-test rollback O(seconds).
- **Per-adapter footprints**: K8s ~3–5 GB / ~10 GB / ~3–5 min/cycle;
  Nomad ~2–3 GB / ~5–8 GB / ~2 min/cycle; OpenStack ~8 GB / ~40 GB /
  ~30 min first boot then ~3 min/cycle. Fits comfortably on a
  32 GB / 16-vCPU Linux CI host; fits awkwardly on stock GH-Actions
  `ubuntu-latest` (no `/dev/kvm`).
- **CI runner recommendation**: **adopt
  `ubuntu-latest-nestedvirt` once GA (target 2026-Q3) for K8s and
  Nomad lanes**; keep a **self-hosted Linux runner with persistent
  ZFS pool for the OpenStack lane** so the post-`stack.sh` Incus
  snapshot can amortise across days. Bridge with a single self-hosted
  runner serving all three lanes during the GA gap.
- **Pre-baked Incus images** (`ghcr.io/agent-harbor/incus-images/…`)
  and **snapshot-restore between tests** are the two load-bearing
  performance optimisations; both deferred to CV15 as part of the
  image-distribution conventions.
- **Top open question for Phase 2 (CV13)**: the macOS / Windows
  contributor dev-loop. Recommend a 2-day spike on a `nix-shell -p
ah-cv-darwin-microvm` flake (Orbstack/Lima/WSL2-hosted Linux
  microVM with Incus + AH image cache preinstalled) before locking
  CV13's contract-battery driver design — it's the difference
  between "Linux-only AH contribution to cloud adapters" and "any-OS
  contribution with local test feedback".

CV12 closes Phase 1 of the Cloud-VM-Adapters campaign. The full
Phase-1 picture now in view: **CV1–CV7** mapped the seven public
clouds; **CV8–CV10** mapped the three local-cloud substrates;
**CV11** consolidated the public-cloud mock surface; **CV12** (this
doc) consolidated the local-cloud test-substrate surface. Phase 2
(CV13 adapter protocol, CV14 lifecycle persistence, CV15 image
distribution) can now finalise the design with concrete test
harnesses — one per shape — already specified.

## Sources

Incus:
[official docs](https://linuxcontainers.org/incus/docs/main/),
[`raw.qemu` reference](https://linuxcontainers.org/incus/docs/main/reference/instance_options/#instance-options-raw),
[standard devices](https://linuxcontainers.org/incus/docs/main/reference/standard_devices/),
[storage backends](https://linuxcontainers.org/incus/docs/main/reference/storage_drivers/),
[profiles](https://linuxcontainers.org/incus/docs/main/profiles/),
[snapshots](https://linuxcontainers.org/incus/docs/main/howto/instances_snapshots/),
[image servers](https://linuxcontainers.org/incus/docs/main/image-handling/).

KubeVirt on k3s in Incus: [KubeVirt user guide §
nested virtualization](https://kubevirt.io/user-guide/operations/installation/#nested-virtualization),
[k3s install](https://docs.k3s.io/installation),
[CDI](https://github.com/kubevirt/containerized-data-importer).

Nomad in Incus: [`nomad agent -dev`](https://developer.hashicorp.com/nomad/docs/commands/agent),
[`firecracker-task-driver`](https://github.com/cneira/firecracker-task-driver),
[qemu driver](https://developer.hashicorp.com/nomad/plugins/drivers/qemu).

DevStack in Incus: [DevStack quickstart](https://docs.openstack.org/devstack/latest/),
[MicroStack](https://microstack.run/),
[Kolla-Ansible](https://docs.openstack.org/kolla-ansible/latest/).

GitHub Actions nested virt:
[`ubuntu-latest-nestedvirt` preview announcement (2025-Q4)](https://github.blog/changelog/),
[runner images repo](https://github.com/actions/runner-images).

Cross-references inside AH:
[`Cloud-VM-Adapters.md`](../../specs/Cloud-VM-Adapters.md),
[`Cloud-VM-Kubernetes.md`](Cloud-VM-Kubernetes.md) §7 + Conclusion,
[`Cloud-VM-Nomad.md`](Cloud-VM-Nomad.md) §7 + Conclusion,
[`Cloud-VM-OpenStack.md`](Cloud-VM-OpenStack.md) §7,
[`Cloud-VM-Public-Cloud-Mocks.md`](Cloud-VM-Public-Cloud-Mocks.md) (CV11),
[`VM-Recipes-for-Multi-OS-Testing.md`](../../specs/VM-Recipes-for-Multi-OS-Testing.md)
(existing AH Incus-as-test-substrate precedent).
