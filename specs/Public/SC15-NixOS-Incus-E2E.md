<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: SC15 — NixOS-in-Incus end-to-end harness
status: design — implementation lives under `tests/sc15-incus/`
last_updated: 2026-06-15

---

## Summary

SC15 is the validation milestone for the SC8–SC14 stack: it brings up
a **small, reproducible cluster of NixOS instances under Incus** on a
single Linux host, deploys `ah server start` on one, agent
VMs/containers on others, and drives `ah codex --sandbox-type {vm,
devcontainer}` end-to-end against each substrate the SC13/SC14
adapters added.

The goal is to close the loop on three claims:

1. The BI1 bootstrap-carrier wire (SC8/SC9/SC10) works against more
   than just the host's local Tart orchestrator.
2. The SC13 cloud adapters dispatch correctly when their target HTTP
   endpoints are stood up locally (via wiremock or DevStack-in-Incus
   per `specs/Research/Cloud-VM-Incus-Test-Harness.md`).
3. The SC14 cluster adapters (`kube-pod`, `kubevirt`, `nomad-job`)
   actually drive a real k3s+KubeVirt cluster and a real Nomad
   agent — not just MockServers.

This document is the **harness design**; the actual harness lives in
the `tests/sc15-incus/` tree and is driven by `tests/sc15-incus/run.sh`.

## Background

`specs/Research/Cloud-VM-Incus-Test-Harness.md` (CV12) already
specified **why Incus** (the only mainstream orchestrator with
nested-KVM as a first-class profile flag), the per-adapter profile
shapes (`ah-cv-k8s` ~3-5 GB / ~10 GB / ~3-5 min/cycle, etc.), and the
CI-runner story (`ubuntu-latest-nestedvirt` for K8s+Nomad; self-hosted
Linux + ZFS for OpenStack). SC15 **executes** that design — it does
not redo the research.

The new pieces SC15 adds:

- **NixOS** as the in-Incus distribution. Every node is a NixOS
  instance whose configuration lives in
  `tests/sc15-incus/nixos-configs/`. The base image is built once via
  `nix build .#sc15-base` and pushed to the local Incus image cache
  on harness startup.
- **Multi-node topology**. CV12 designed per-adapter profiles in
  isolation; SC15 stands up several roles **in parallel** on the
  same Incus daemon so end-to-end flows (ah-host → ah-executor with
  AHR push) exercise the cross-node network.
- **An entrypoint driver** (`run.sh` + per-scenario sub-scripts) that
  is **the** way contributors and CI exercise this. Idempotent
  start/stop; tear-down between scenarios; observable logs.

## Topology

A single Incus daemon hosts the following instances. All sit on a
shared `lxdbr0` bridge; instances reach each other by `<name>.lxd`
DNS via Incus' built-in DNS server.

| Role              | Instances | Type             | Purpose                                                                                                                                    |
| ----------------- | --------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| ah-host           | 1         | NixOS container  | Runs `ah server start` (REST API + executor router + VM session launcher); accepts launch requests; collects AHR uploads.                  |
| ah-executor       | 2         | NixOS containers | Enrolled executors that the host's `vm-sessions/launch` dispatches to. One executor per scenario simulates an "agent VM" reachable by SSH. |
| k3s-control-plane | 1         | NixOS container  | k3s server (master). KubeVirt operator installed via `kubectl apply`. Targets `kube-pod` + `kubevirt` scenarios.                           |
| k3s-worker        | 2         | NixOS containers | k3s agents (nested KVM enabled via `security.privileged + raw.qemu`). Where KubeVirt VMIs actually land.                                   |
| nomad-server      | 1         | NixOS container  | `nomad agent -server`. Targets `nomad-job` scenarios.                                                                                      |
| nomad-client      | 2         | NixOS containers | `nomad agent -client`. Run docker / qemu / raw_exec workloads.                                                                             |
| mock-cloud        | 1         | NixOS container  | wiremock + minio + httpmock. Serves fake EC2 / GCP / Azure / OCI / Hetzner / DO / OVH / OpenStack endpoints for the SC13 mock-cloud lane.  |

Total cold-start cost (typical, x86_64 Linux host with 16 GB
memory): ~8 GB disk, ~12 GB RAM with everything online; ~2 minutes
to ready (k3s is the slow path).

Optional roles for follow-up milestones:

- **devstack** (1 NixOS VM, NOT container; requires nested KVM) —
  full DevStack-in-Incus for the OpenStack adapter live test. CV12's
  research notes a ~30 min first boot, so this is the slowest lane
  and lives behind an opt-in flag.
- **harness-windows** / **harness-macos** — out of scope for SC15.

## Scenarios

`tests/sc15-incus/scenarios/<name>.sh` per scenario. Each
script:

1. Asserts the relevant cluster nodes are up (else fails fast with a
   `# SKIP — needs <profile>` line).
2. (Optional) Builds a project image via `ah vm build` against the
   relevant orchestrator, using the in-cluster mock endpoints
   where the real cloud isn't accessible.
3. Launches `ah codex --sandbox-type vm` (or `--sandbox-type
devcontainer`) with the relevant `--vm-orchestrator <id>`.
4. Asserts `status="agent_exited"` AND an AHR file showed up on
   the ah-host's `recordings_index/`.
5. Returns a one-line `PASS sc15:<scenario>` or `FAIL …`.

### Initial scenarios

| Scenario              | Substrate driven                 | Cluster nodes needed                   | Notes                                                                                   |
| --------------------- | -------------------------------- | -------------------------------------- | --------------------------------------------------------------------------------------- |
| `aws-mock`            | `aws-ec2` against wiremock       | ah-host, mock-cloud                    | Reuses the SC13 mock pattern; verifies real cross-instance HTTP.                        |
| `gcp-mock`            | `gcp-compute` against wiremock   | ah-host, mock-cloud                    | Same pattern; exercises GCP IID enrollment server-side.                                 |
| `hetzner-mock`        | `hetzner-cloud` against wiremock | ah-host, mock-cloud                    | Shortest CV1–CV5 cloud; quick smoke.                                                    |
| `k8s-real-k3s`        | `kube-pod`                       | ah-host, k3s-control-plane, k3s-worker | Real Pod creation; verifies AH_BOOTSTRAP_PAYLOAD_BASE64 env carrier round-trips.        |
| `kubevirt-real`       | `kubevirt`                       | ah-host, k3s-control-plane, k3s-worker | Real VMI creation; verifies cloudInitNoCloud volume binds the secret correctly.         |
| `nomad-real`          | `nomad-job` (docker driver)      | ah-host, nomad-server, nomad-client    | Real job dispatch; Template stanza ships the bootstrap env.                             |
| `devcontainer-direct` | `--sandbox-type devcontainer`    | ah-host, mock-cloud (none required)    | The SC10 path stays alive; ensures the unified `vm-sessions/launch` continues to route. |

A meta-scenario `all` runs every scenario in sequence and prints a
summary.

## Why Incus (vs alternatives)

CV12 already enumerated the comparison; SC15 adopts that finding
without re-litigating. The short version:

- **Rootless, fast**: cold-start a NixOS container in ~5 seconds.
- **Nested KVM** is a first-class profile flag (`security.nesting +
raw.qemu`), which we need for the KubeVirt and Nomad-qemu lanes.
- **NixOS-native**: Incus' NixOS image server publishes ready-to-go
  base images; our NixOS module just layers `ah` + the role-specific
  service on top.
- **Runs on any Linux host**: no K8s required to be pre-installed,
  no Docker daemon required, no host-level KVM passthrough setup
  (the privileged container inherits the host's `/dev/kvm`).

## Live PASS matrix (deferred to Linux build host)

→ See [Linux-Build-Host-Required-Work.md §2](Linux-Build-Host-Required-Work.md)
for the consolidated 6-scenarios × 2-base-families = 12 PASS matrix,
the SC27 base-image artifacts that gate it (§3), and the per-cell
acceptance commands. SC15's per-scenario scripts SKIP cleanly with
POSIX exit 77 on this dev host until those artifacts land.

## Failure modes

- **macOS / Windows hosts** — Incus is Linux-only. Contributors on
  other OSes use one of the CV12-documented fallbacks (push-to-CI,
  remote Linux dev box, Lima/WSL2-hosted Linux microVM). The harness
  scripts ship anyway (they're contributor-facing infrastructure);
  documenting the requirement is enough. CI runs them on Linux.
- **Disk pressure** — k3s + KubeVirt images sum to ~5 GB. The
  harness checks `df -h /var/lib/incus` and aborts with a clear
  message if there's not 20 GB free.
- **Nested-KVM unavailable** (e.g. nested virt disabled in the
  hypervisor running the CI runner) — the KubeVirt and Nomad-qemu
  lanes auto-skip with a clear log message; the Pod and Nomad-docker
  lanes still run.
- **Mock-cloud restart** — wiremock state is ephemeral; scenarios
  must not rely on cross-scenario state.

## CI integration

`.github/workflows/sc15-e2e-incus.yml` (or whatever the repo's
convention dictates — there are already 22 workflows under
`.github/workflows/`, so the naming should follow precedent).

- **Trigger**: `pull_request_target` with a `run-sc15-e2e` label,
  PLUS a nightly scheduled `cron: '0 5 * * *'` (UTC). NOT on every
  PR — the cold start is ~2 min per full run, which would exceed the
  per-PR job-time budget.
- **Runner**: `ubuntu-latest-nestedvirt` (per CV12's recommendation
  once GA; bridge with a self-hosted runner serving the lane until
  then).
- **Caching**: the Incus image cache lives at `/var/lib/incus/images`
  and is restored from GitHub Actions cache keyed on the NixOS
  base-image hash. The `target/` directory is restored from a
  rolling cargo cache to keep build times under 5 min.

## Cross-links

- SC8 — `specs/Public/Cloud-VM-Bootstrap-Wire.md` (BI1 carrier wire)
  — the contract every scenario exercises.
- SC9 — session-diff forwarding — verified via the AHR upload
  assertion in every scenario.
- SC10 — `Project-VM-Recipes.md` devcontainer kind — verified via
  the `devcontainer-direct` scenario.
- SC13 — `Cloud-VM-Adapters.md` — the eight cloud adapters; SC15
  exercises them against mock-cloud + (optionally) DevStack.
- SC14 — Kubernetes (`kube-pod`, `kubevirt`) + Nomad (`nomad-job`)
  — the three cluster adapters whose live path SC15 closes the loop
  on.
- CV12 — `specs/Research/Cloud-VM-Incus-Test-Harness.md` — the
  research that justifies the Incus substrate.
