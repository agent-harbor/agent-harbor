<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: SC29 — Work that requires a Linux build host (consolidated index)
status: tracking index — single source of truth for SC1-SC28 deferrals
that need a Linux build host with substantial disk and/or external services
to actually verify or publish
last_updated: 2026-06-16

---

## 1. Why this doc exists

Every milestone from SC1 through SC28 was driven from an Apple-silicon
macOS developer workstation. The work that landed on this host has been
verified to the maximum extent the host allows: cargo builds and tests
run, Tart VM stages run, the in-process MockServer-driven cloud-adapter
suites run, and the SC15/SC27/SC28 wiring evaluates cleanly via `nix
eval` / Dockerfile review. **What the macOS dev host cannot do** is
produce or verify the live Linux-side artifacts that several recent
milestones target — full Linux closures from the flake, OCI / Incus
images for the two Layer-2 base-image families, `apt.agent-harbor.com`
publications, multi-cloud image registries, real k8s+Nomad clusters, and
real cloud-vendor smoke tests.

This file is the SC29 **consolidated index** of every such item across
SC1-SC28. Each section names:

- the originating milestone + the commit body that flagged the gap;
- the artifact / command that would close it;
- the precise blocker (interpreter mismatch, missing service, missing
  credential, disk-budget exhaustion);
- what "done" looks like — a single command whose exit status is the
  acceptance gate.

When a contributor lands on a Linux build host with the resources
listed below, this is the file they read.

**Recommended host floor:**

- Linux x86_64 or aarch64; nested-KVM enabled in the hypervisor.
- ≥ 200 GB free on the partition holding `/var/lib/incus` +
  `/nix/store` + `~/.cache/cargo` (a cold Linux closure for the
  Family A devcontainer base plus the SC15 image cache + a working
  cargo target dir routinely needs 150 GB+).
- Nix installed and configured with substituters
  (`cache.nixos.org` + `nix-community.cachix.org`).
- Docker daemon (or buildkit) reachable for the Family B Dockerfile
  builds and the SC28 OCI publishes.
- Network reach to the publishing endpoints listed in §5
  (`apt.agent-harbor.com`, `ghcr.io`, the various cloud
  registries).

Per-milestone reports referenced below:

- [SC15-NixOS-Incus-E2E.md](SC15-NixOS-Incus-E2E.md)
- [SC16-Stabilization-Report.md](SC16-Stabilization-Report.md) §"SC17–SC26 reconciliation"
- [Cloud-VM-Adapters.status.md](../docs/archive/milestone-status/Cloud-VM-Adapters.md)
- [Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md)
- [Nix-Devcontainer/Devcontainer-Design.status.md](../docs/archive/milestone-status/Nix-Devcontainer/Devcontainer-Design.md)
- [Project-VM-Recipes.md](Project-VM-Recipes.md)
- `tests/sc15-incus/SC27-LIVE-VERIFICATION.md`
- `packaging/devcontainers/SC28-LIVE-VERIFICATION.md`

## 2. SC15 live scenarios — real-substrate matrix + host-process mock lanes

> **SC29 live-run status (2026-06-18, Linux host).** The deferred
> per-role image wiring is done: `nix/sc15-role-images.nix` exposes
> `nixosConfigurations.sc15-<role>` (with the `ah` overlay),
> `tests/sc15-incus/scripts/build-role-images.sh` builds + imports them
> as `sc15-<role>` Incus aliases, and `run.sh` launches each instance
> from its role image. **Substrate-readiness passes on this host inside
> disposable Incus containers**: k3s control-plane reaches `Ready` and
> runs a busybox pod to `Succeeded`; the Nomad server becomes leader and
> a `raw_exec` batch job runs to `Complete`; `ah-host` runs `ah`. Harness
> fixes that got there: host sysctls for kubelet, `lxdbr0` firewall-trust
> for DHCP, `vxlan` module, bridge `dns.domain=lxd`, nomad `alloc_mounts`
> ReadWritePaths.
>
> **The cloud-adapter wire-shape lanes split out of Incus.** They only
> verify that each SC13 adapter emits the correct create-VM request + BI1
> carrier against a fake cloud API — nothing boots — so they moved to a
> host-process harness, **`tests/mock-cloud/`** (Moto for AWS, wiremock
> for the rest). **All 8 lanes (aws/gcp/azure/oci/hetzner/digitalocean/
> ovh/openstack) pass.** Getting there fixed four real product bugs the
> harness surfaced: `create_vm_orchestrator` ignored the `*_ENDPOINT`
> overrides; the AWS adapter round-tripped a non-`ami-` ImageId (now
> resolves via DescribeImages); `validate_args` rejected the cloud
> orchestrator ids; and the cloud adapters' `reqwest::blocking` client
> panicked inside the async agent path (now driven via `spawn_blocking`).
>
> **Still remaining for the Incus matrix**: the in-cluster agent
> lifecycle (`ah <agent> --sandbox-type vm --vm-orchestrator …` →
> enrollment → bootstrap → agent run → AHR) that the real-substrate
> scenarios assert. `kubevirt-real` needs nested virt and is gated.

The cloud-adapter wire-shape matrix (host processes, every PR via
`.github/workflows/cloud-adapter-mocks.yml`):

```bash
tests/mock-cloud/run.sh        # → 8/8 PASS (aws gcp azure oci hetzner digitalocean ovh openstack)
```

The remaining Incus acceptance matrix is the real substrates × two base
families (the mock lanes are no longer Incus scenarios):

| Scenario              | Substrate driven            | Family A blocker                               | Family B blocker                              |
| --------------------- | --------------------------- | ---------------------------------------------- | --------------------------------------------- |
| `k8s-real-k3s`        | real k3s control + workers  | NixOS k3s role overlay + `ah-linux-nixos-base` | Ubuntu k3s overlay + `ah-linux-ubuntu-base`   |
| `nomad-real`          | real Nomad server + clients | NixOS nomad overlay + `ah-linux-nixos-base`    | Ubuntu nomad overlay + `ah-linux-ubuntu-base` |
| `devcontainer-direct` | docker dispatch on ah-host  | `ah-linux-nixos-base` + docker in image        | `ah-linux-ubuntu-base` + docker in image      |

`kubevirt-real` is intentionally out of the matrix; it ships in the
harness and stays gated behind `/dev/kvm` per its own SKIP gate.

What "done" looks like for the full matrix (single command):

```bash
./tests/sc15-incus/run.sh --base-family=nixos all   # → exit 0; 6/6 PASS
./tests/sc15-incus/run.sh --base-family=ubuntu all  # → exit 0; 6/6 PASS
```

Per-scenario acceptance (Family A example):

```bash
./tests/sc15-incus/run.sh --base-family=nixos devcontainer-direct  # → exit 0
./tests/sc15-incus/run.sh --base-family=nixos k8s-real-k3s          # → exit 0
./tests/sc15-incus/run.sh --base-family=nixos nomad-real            # → exit 0
```

Originating commits flagging the gap: `b8373aa8d` (retired SC24 cross-
compile workaround; deferred to §3 image build), `2aa3df1ab` (live-
verification log enumerating the two blockers), `ce4dff0d2`, `c02d7f914`.

## 3. SC27 VM base images — Family A (NixOS) and Family B (Ubuntu)

The SC15 harness picks one of two Layer-2 AH base image flavors at
bring-up time. Both must be built and imported into the Incus image
store under the canonical aliases for the SC15 matrix in §2 to PASS.

### Family A — `ah-linux-nixos-base`

- **Source.** `nix/sc27-base-images.nix` exposes
  `nixosConfigurations.ah-linux-nixos-base-{aarch64-linux,x86_64-linux}`.
  Buildable via:
  ```bash
  nix build .#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config.system.build.toplevel
  nixos-generators --format incus -o ah-linux-nixos-base.tar.xz \
      ./result/configuration.nix
  incus image import ah-linux-nixos-base.tar.xz --alias ah-linux-nixos-base
  ```
- **Blocker on the macOS dev host.** No native aarch64-linux builder.
  Either a remote Linux builder must be configured (≥ 200 GB disk to
  warm the closure + the SC15 image cache) or the build runs inside
  the SC15 harness's own Ubuntu Tart VM with Nix installed (also
  ≥ 200 GB recommended because the closure plus cargo target dir
  routinely needs 150 GB).
- **What "done" looks like.**
  ```bash
  incus image ls | grep ah-linux-nixos-base   # → row present
  ```
  followed by §2's `--base-family=nixos` matrix going green.
- **Originating commits.** `9072a21a0` (flake wiring; closes SC15-A3
  NixOS variant), `17977e6a8` (SC27 spec text — two AH base-image
  flavors), `2aa3df1ab` (live-verification log: blocker enumerated).

### Family B — `ah-linux-ubuntu-base`

- **Source.** `packaging/sc27-base-images/ubuntu/` Dockerfile +
  `install/install.sh --native` against `apt.agent-harbor.com`.
- **Blocker on the macOS dev host.** The Dockerfile fetches
  `agent-harbor_*.deb` from `apt.agent-harbor.com`, which does not
  exist yet (see §5). The alternative — `nfpm pkg --packager deb`
  against a local `cargo build --release --target
aarch64-unknown-linux-musl` plus a local APT mirror — needs the
  aarch64-musl Rust toolchain plus ~6 GB of cargo target/ space the
  current dev host does not have.
- **What "done" looks like.**
  ```bash
  ./tests/sc15-incus/scripts/build-base-images.sh --family=ubuntu \
      --apt-repo-url=local                       # → exits 0
  incus image ls | grep ah-linux-ubuntu-base     # → row present
  ```
- **Originating commits.** `ef0b14225` (Ubuntu base via install.sh
  --native), `3089c1b02` (two-flavor `--base-family=` flag wired
  through `run.sh`), `2aa3df1ab` (live-verification log).

## 4. SC28 devcontainer base images — same two flavours, as OCI images

SC28 mirrors the SC27 VM-image two-flavour pattern into the
devcontainer substrate so that Layer-2.5 (`agents-base`) and Layer-3
(`.devcontainer/`) can flip between Nix-store-backed and apt-deb-
backed `ah` binaries with a single `BASE_FLAVOR={nixos,ubuntu}` build
arg.

### Family A — `agent-harbor-nixos-devcontainer-base`

- **Source.** `nix/sc28-devcontainer-images.nix` exposes
  `packages.<system>.ah-devcontainer-nixos-base`, an OCI image built
  via `pkgs.dockerTools.buildLayeredImage`. Buildable via:
  ```bash
  nix build .#packages.aarch64-linux.ah-devcontainer-nixos-base
  docker load < result
  ```
- **Blocker on the macOS dev host.** Same as SC27 Family A — no
  native aarch64-linux closure builder; disk budget on the dev host
  cannot accommodate the cold Nix closure for `pkgs.dockerTools` +
  the agents bundle.
- **What "done" looks like.**
  ```bash
  docker image inspect agent-harbor-nixos-devcontainer-base:latest \
      | jq '.[0].RepoTags'                       # → array contains tag
  ```
- **Originating commits.** `432f60104` (Family A flake derivation),
  `7f09ddfaa` (SC28 spec text — Layer-2 two-flavour model),
  `18e252438` (live-verification log).

<!-- cspell:ignore buildx -->

### Family B — `agent-harbor-ubuntu-devcontainer-base`

- **Source.** `packaging/devcontainers/ubuntu-base/Dockerfile` +
  `install/install.sh --native` against `apt.agent-harbor.com`.
  Buildable via:
  ```bash
  docker buildx build -t agent-harbor-ubuntu-devcontainer-base:latest \
      packaging/devcontainers/ubuntu-base/
  ```
- **Blocker on the macOS dev host.** Same as SC27 Family B —
  `apt.agent-harbor.com` does not exist yet; needs a populated local
  APT mirror or the live publishing pipeline in §5.
- **What "done" looks like.**
  ```bash
  docker buildx build \
      --build-arg APT_REPO_URL=https://apt.agent-harbor.com \
      packaging/devcontainers/ubuntu-base/      # → exits 0
  ```
- **Originating commits.** `1fdd34f7c` (Family B Dockerfile via
  install.sh --native), `c5fe369bb` (SC11 hybrid renamed to
  `nix-on-ubuntu-base`), `18e252438` (live-verification log).

## 5. Publishing pipeline — `apt.agent-harbor.com`, GHCR, cloud registries

The Family B devcontainer base + the Family B VM base + every Ubuntu-
based devcontainer Layer-3 image that consumes the static-musl `ah`
binary need a live `apt.agent-harbor.com` repository. SC28's Family A
devcontainer base needs GHCR push permissions before it can be
consumed by downstream `.devcontainer/Dockerfile` builds without a
local image tag.

### 5.1 `apt.agent-harbor.com` APT repository

- **Required infrastructure.** A signed APT repository hosted on a
  CDN-backed bucket (Cloudflare R2 / S3 + CloudFront), reachable as
  `https://apt.agent-harbor.com/agent-harbor/ubuntu/{stable,latest}`.
  Per-release upload script lives at
  `metacraft/ah-vm-image-templates/cloud-publish/apt-publish.sh`
  (to be authored). Signing key custody: GPG key in 1Password +
  GitHub Actions secret `APT_REPO_SIGNING_KEY` for CI publishes.
- **Promotion lanes.** `latest` (every successful `main` build) →
  `stable` (manual promotion after a smoke-test window) → `x.y`
  (release-branch publishes) → `x.y.z` (per-patch). Each lane is a
  separate `Distribution:` in the APT repository.
- **What "done" looks like.**
  ```bash
  curl -fsSL https://apt.agent-harbor.com/agent-harbor/ubuntu/dists/stable/Release
                                                  # → 200 OK; Release file
  apt-get install agent-harbor                    # → installs from repo
  ```

### 5.2 GHCR — `ghcr.io/agent-harbor/`

- **Required permissions.** GitHub organization
  `agent-harbor`; push permissions for the GHCR namespace; CI
  workflow service account with `packages:write` token. The three
  SC28 devcontainer images (`agent-harbor-nixos-devcontainer-base`,
  `agent-harbor-ubuntu-devcontainer-base`,
  `agent-harbor-nix-on-ubuntu-base`) and the SC11 Layer-2.5 / Layer-3
  derivatives all publish here.
- **Promotion lanes.** Same four-tier model as APT.
- **What "done" looks like.**
  ```bash
  docker pull ghcr.io/agent-harbor/agent-harbor-nixos-devcontainer-base:latest
                                                  # → image pulled
  ```
- **Originating note.** `Devcontainer-Design.status.md` Deliverable 1
  ("GHCR publication: TODO") + Deliverable 5 (CI pipeline — deferred).

### 5.3 Per-cloud image registry uploads (`build_image` op)

[Cloud-VM-Base-Images.md §5](Cloud-VM-Base-Images.md) defines the
`build_image` op contract per cloud. The adapters dispatch correctly
(verified by the SC13/SC14 in-process tests); what is missing is the
actual publishing pipeline that uploads the qcow2 / AMI / GCE Image /
ACG Version / etc. to each cloud's image registry, per the
`metacraft/ah-vm-image-templates/cloud-publish/*.sh` skeletons §5
documents.

What needs to run on a Linux host for each cloud:

| Cloud        | Tool                                       | What "done" looks like                                                                                          |
| ------------ | ------------------------------------------ | --------------------------------------------------------------------------------------------------------------- |
| AWS          | Packer `amazon-ebs` + `aws ec2 copy-image` | `aws ec2 describe-images --filters Name=tag:ah-name,Values=…` returns row for new release                       |
| GCP          | Packer `googlecompute`                     | `gcloud compute images describe-from-family agent-harbor-base-<arch> --project=agent-harbor-public` returns row |
| Azure        | Packer `azure-arm` → ACG                   | `az sig image-version show --gallery-name ahgallery …` returns row                                              |
| Oracle       | Packer `oracle-oci`                        | `oci compute image list --display-name-contains agent-harbor-base-<arch>` returns row                           |
| Hetzner      | `hcloud-upload-image`                      | `hcloud image list -o columns=type,description` includes `agent-harbor-base-<arch>`                             |
| OVH          | OpenStack Glance (qcow2 upload)            | `openstack image list --tag agent-harbor-base-<arch>` returns row                                               |
| DigitalOcean | `POST /v2/images` (URL import)             | `doctl compute image list-user` includes `agent-harbor-base-<arch>`                                             |
| OpenStack    | Glance v2 upload                           | Same as OVH, against operator endpoint                                                                          |
| Kubernetes   | OCI build → GHCR push                      | `crane manifest ghcr.io/agent-harbor/cloud-vm-base-<arch>:<version>` succeeds                                   |
| Nomad        | `dist.agent-harbor.com/cloud-vm/`          | `curl -fI https://dist.agent-harbor.com/cloud-vm/<v>/agent-harbor-base-<arch>.qcow2` 200                        |

## 6. Live cloud verification — SC13 adapters against real accounts

The SC13 adapters in `crates/ah-cloud-vm/src/{aws,gcp,azure,oci,hetzner,
digitalocean,ovh,openstack}.rs` ship with in-process MockServer-driven
tests that verify wire shapes. Real-cloud smoke tests live behind per-
cloud `live-<cloud>` cargo features and have never been run, because
they require paid accounts + secrets that do not exist in the dev
environment.

For each adapter, the live verification needs (a) credentials in env
and (b) the corresponding base image published per §5.3:

| Adapter         | Credentials needed                                             | Smoke-test command                                                            |
| --------------- | -------------------------------------------------------------- | ----------------------------------------------------------------------------- |
| `aws-ec2`       | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`     | `ah vm build --backend aws-ec2 --recipe <small> && aws ec2 describe-images …` |
| `gcp-compute`   | `GOOGLE_APPLICATION_CREDENTIALS` (service account JSON)        | `ah vm build --backend gcp-compute --recipe <small>` → image in project       |
| `azure-vm`      | `AZURE_*` (tenant, client, secret, subscription)               | `ah vm build --backend azure-vm --recipe <small>` → ACG version published     |
| `oci-compute`   | OCI config file (`~/.oci/config`) + API key                    | `ah vm build --backend oci-compute --recipe <small>` → image in tenancy       |
| `hetzner-cloud` | `HCLOUD_TOKEN`                                                 | `ah vm build --backend hetzner-cloud --recipe <small>` → snapshot in project  |
| `ovh-cloud`     | `OVH_APP_KEY`, `OVH_APP_SECRET`, `OVH_CONSUMER_KEY`            | `ah vm build --backend ovh-cloud --recipe <small>` → Glance image in project  |
| `digitalocean`  | `DO_TOKEN`                                                     | `ah vm build --backend digitalocean --recipe <small>` → custom image          |
| `openstack`     | `OS_AUTH_URL`, `OS_USERNAME`, `OS_PASSWORD`, `OS_PROJECT_NAME` | `ah vm build --backend openstack --recipe <small>` → Glance image             |

(SC13 lists eight public-cloud adapters; the "9 SC13" mention in older
notes counted the GCP+Azure IID enrollment server-side handler as a
separate row.)

The host-process mock lanes (`tests/mock-cloud/`, §2) close the
wire-shape validation loop without paid accounts — the live lane is for
protocol-conformance-against-the-real-API verification, which only
matters once the §5.3 publishing pipeline is producing artifacts.

## 7. K8s + Nomad live verification (SC14)

SC14's three cluster adapters (`kube-pod`, `kubevirt`, `nomad-job`)
have in-process MockServer-driven tests and are exercised against real
k3s + KubeVirt + Nomad inside the SC15 harness (§2) — which is the
end-to-end live verification. What additionally requires a real
external cluster:

- **k3s / production-grade Kubernetes.** A kubeconfig pointing at a
  real cluster (`KUBECONFIG=~/.kube/config`) with a node tagged for
  AH workloads. Smoke test:
  ```bash
  ah vm build --backend kube-pod --recipe <small>     # → exit 0
  kubectl get pods -l app=agent-harbor                # → pod row present
  ```
- **KubeVirt.** Same plus the KubeVirt operator installed:
  ```bash
  ah vm build --backend kubevirt --recipe <small>     # → exit 0
  kubectl get vmi -A                                  # → VMI row present
  ```
- **Nomad.** A reachable Nomad agent (`NOMAD_ADDR=…`,
  `NOMAD_TOKEN=…`):
  ```bash
  ah vm build --backend nomad-job --recipe <small>    # → exit 0
  nomad job status agent-harbor-…                     # → running
  ```

The SC15 harness inside an Ubuntu Tart VM is the **standing** way to
exercise these — the items here are for verifying against a non-toy
cluster (multi-node k3s; KubeVirt on hardware; HA Nomad).

## 8. Pre-existing test-infra failures (B1 follow-up) — Linux-CI confirmation

[SC16-Stabilization-Report.md](SC16-Stabilization-Report.md) §"Caveat
1" documents that 67 of 1529 `ah-cli` integration tests fail under
default parallelism on macOS. SC23 commit `679bfac74` closed the
SQLite DB-path collision class (Caveat 1.1). The "subprocess-spawning
tests missing shared fixtures" class (Caveat 1.2) is unchanged.

**Scope of THIS section.** Verify the suite passes on a Linux CI
runner under the standard nestedvirt parallelism budget. (The
implementation work to fix the per-test isolation pattern is host-
portable and lives separately in
[`Accumulated-Followups.md §3.1 + §3.2`](Accumulated-Followups.md);
this section is the acceptance gate for that work, run on a Linux
CI host.)

The suites involved:

- **`daemon_lifecycle`, `daemon_discovery`, `daemon_recording`,
  `daemon_acp`, `daemon_reconnect`, `daemon_rest`,
  `daemon_footprint`, `daemon_upstream`** — spawn the `ah` binary and
  contend for sockets / PID files / ports. Pass under `-j 1` on
  macOS; need a Linux CI run to confirm the same holds under the CI
  parallelism budget.
- **`acp_*`, `enrollment_*`, `agent_*_parity_test`,
  `standalone_binary_parity_test`, `m13c_tray_feed`,
  `daemon_deployed_version_activation`,
  `sandbox_workspace_agentharborfs_macos`** — same pattern;
  `sandbox_workspace_agentharborfs_macos` is explicitly macOS-only and the
  Linux run will simply skip it.
- **`integration_test_codex_*`** — surfaces as
  `start_mock_llm_api_server` shelling out to
  `target/debug/llm-api-proxy` without a `build-deps` declaration.
  SC23 commit `9612ec434` ships an `AH_LLM_API_PROXY_BIN` env override
  - `cargo build --bin llm-api-proxy` fallback in `ah-agents`; the
    same pattern needs to be applied to the `integration_test_codex_*`
    callers (still ad-hoc shell-out today).

What "done" looks like:

```bash
AH_TEST_RESOURCE_GUARD=1 cargo nextest run -p ah-cli   # exits 0
```

on a Linux CI runner with the standard nestedvirt budget.

> **SC29 live-run status (2026-06-17, Linux host).** Full-suite run:
> 1610 tests, 1563 passed, 7 skipped, **47 failed**. Categorized:
>
> - **Migration class (fixed):** the in-process / spawned daemon opened
>   the user-wide `~/.local/state/agent-harbor/<worktree>/state.db`,
>   which on a dev box carries a migration modified after it was applied
>   → daemon aborts at startup. A fresh DB (clean CI box, or backing up
>   the dev DB) eliminates this. The durable per-test fix is `AH_HOME`
>   isolation (shipped for `daemon_lifecycle`).
> - **Parallelism class (fixed):** ~21 daemon/enrollment/ACP tests pass
>   solo / under `-j1` but flaked under full-workspace parallelism (many
>   concurrent daemon spawns starve the PID-file write). Fixed by the
>   `daemon-spawn-heavy` nextest test-group (max-threads=2) +
>   `daemon_lifecycle` 10s waits → that suite cluster went 27→0 in the
>   affected-suite run.
> - **Host-config requirement (not a test bug):** the 14
>   `sandbox_workspace_agentharborfs_linux` tests request `--fs-provider
agentharborfs-fuse`, which needs `user_allow_other` in `/etc/fuse.conf`
>   (NixOS: `programs.fuse.userAllowOther = true;`). They fail closed
>   with that remediation message until the host enables it.
> - **Intentional (out of scope):** the 12 `sandbox_path_classes` cells
>   are SC22's pinned-to-fail implementation tasks (AF 5.1).
> - **Pre-existing genuine (fail even solo, untouched):** `acp_models_merge`
>   (the external `opencode-local` ACP agent exits before readiness) and
>   3 QUIC-enrollment timing tests (`enrollment_daemon_reconnect`,
>   `enrollment_pool_multiplexer`).

## 9. SC31 — In-VM AgentHarborFS live verification

**Status on macOS dev host (2026-06-16).** All SC31 work landed and
the per-crate cargo + nextest suites pass (25 tests in
`crates/ah-cli/src/server/in_vm_local_services.rs` including the four
SC31 additions). The packaging changes (NixOS module, two Ubuntu
Dockerfiles, the nix-on-ubuntu hybrid Dockerfile, and the Tart macOS
image build script) all syntax/eval-check cleanly, but the
end-to-end live runs need a Linux build host with the prerequisites
SC29 §3 + §4 lay out.

**What "done" looks like:** with the new base images loaded into the
SC15 incus harness (`./tests/sc15-incus/run.sh
--base-family={nixos,ubuntu} devcontainer-direct` or any other
scenario), an `ah codex --sandbox vm --fs-snapshots agentharborfs-fuse`
invocation against an enrolled in-VM session must:

1. **Show `agentharborfs-daemon` running inside the guest.**
   `incus exec <guest> -- ps -p $(incus exec <guest> -- pgrep agentharborfs-daemon)`
   prints the daemon command line with the
   `/var/lib/agentharborfs-daemon/agentharborfs.sock` socket arg.

2. **Show the AgentHarborFS overlay mount on the agent process.** While
   the agent is mid-run,
   `incus exec <guest> -- cat /proc/<pid>/mounts | grep agentharborfs`
   shows the FUSE mount at the dispatcher's session-rooted path.

3. **Return an AgentHarborFS branch diff from the host REST.**
   `curl <host>/api/v1/sessions/<id>/diff` returns the CoW upper
   layer's diff (the prelaunch git HEAD vs the branch HEAD) instead
   of the host workspace's git diff.

4. **Fire AgentHarborFS snapshots from the trace-shim `FileWrite` events.**
   `curl <host>/api/v1/sessions/<id>/recording/events` (or the
   sidecar `cmdtrace.ahr` file) contains one AHR snapshot record per
   file the agent wrote, with the label prefix
   `shim-file-write:<path>:<bytes>` matching the
   `AgentHarborFsSnapshotTrigger` label format.

**Blockers carried over from SC29 §3 + §4:**

- Building the SC27 Family A image with the new
  `services.agentharborfs-daemon` module requires a remote Linux builder
  (or a Linux build host) per the SC29 §3 commands. The macOS host
  can `nix eval` the configuration but cannot produce the rootfs.
- Building the SC27 Family B image requires a populated local APT
  mirror with the updated `agent-harbor-fs` .deb (which itself
  needs a Linux build host to produce the static-musl
  `agentharborfs-daemon` binary that the `agent-harbor-fs`
  symlinkJoin bundles).
- The SC28 Family A devcontainer image (`pkgs.dockerTools.buildLayeredImage`)
  has the same cross-arch closure constraint as SC27 Family A.

When a contributor lands on a Linux build host, the SC31 verification
recipe is exactly the four `curl` / `incus exec` commands above
against any one of the SC15 scenarios with `--base-family` set to a
flavour whose base image carries the agentharborfs-daemon bake.

## See also

- [SC15-NixOS-Incus-E2E.md](SC15-NixOS-Incus-E2E.md) — harness whose
  live PASS matrix §2 tracks.
- [SC16-Stabilization-Report.md](SC16-Stabilization-Report.md) §"SC17–
  SC26 reconciliation" — the per-milestone closeout sweep this index
  consolidates.
- [Cloud-VM-Adapters.status.md](../docs/archive/milestone-status/Cloud-VM-Adapters.md) — per-
  adapter shipped / planned matrix the §6 + §7 live lanes target.
- [Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md) §4 + §5 — per-
  cloud distribution table and `build_image` op contract this index's
  §5.3 references.
- [Nix-Devcontainer/Devcontainer-Design.status.md](../docs/archive/milestone-status/Nix-Devcontainer/Devcontainer-Design.md)
  — devcontainer deliverable status (5 = CI pipeline deferred; tracked
  here under §5).
- [Accumulated-Followups.md](Accumulated-Followups.md) — companion
  index for follow-ups that do **not** need a Linux build host.
- `tests/sc15-incus/SC27-LIVE-VERIFICATION.md`,
  `packaging/devcontainers/SC28-LIVE-VERIFICATION.md` — per-milestone
  live verification logs §3 + §4 derive their blockers from.
