<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC15 — NixOS-in-Incus E2E harness

This directory contains the test harness described by
[`specs/Public/SC15-NixOS-Incus-E2E.md`](../../specs/Public/SC15-NixOS-Incus-E2E.md).

It brings up a small cluster of AH base-image instances under
Incus on a Linux host, deploys `ah server start` on one, agent
VMs/containers on others, and drives
`ah codex --sandbox-type {vm,devcontainer}` end-to-end against each
substrate the SC13/SC14 cloud + cluster adapters added.

## SC27 — Two AH base-image families

The harness picks one of two AH Layer-2 base-image flavors at
bring-up time via the `--base-family={nixos|ubuntu}` flag
(default: `nixos`):

- **Family A — `ah-linux-nixos-base`**: built from the flake's
  `nixosConfigurations.ah-linux-nixos-base-<arch>` entry. Carries
  the flake-built `pkgs.ah` (no `/nix/store` interpreter mismatch).
  See `packaging/sc27-base-images/nixos/README.md`.
- **Family B — `ah-linux-ubuntu-base`**: built via Dockerfile that
  runs `install/install.sh --native --yes` to pull a
  static-musl-linked `ah` from `apt.agent-harbor.com`. See
  `packaging/sc27-base-images/ubuntu/README.md`.

Build both families locally with:

```bash
./tests/sc15-incus/scripts/build-base-images.sh
```

Per-flavor Incus profile variants live under
`incus-profiles/*-{nixos,ubuntu}.yaml`. Per-flavor role overlays
for Family A are the existing `nixos-configs/*.nix` modules; the
Family B equivalents are Dockerfile snippets under
`ubuntu-images/`.

## Layout

```
tests/sc15-incus/
├── run.sh                  # entrypoint — start cluster, run scenarios, tear down
├── cleanup.sh              # idempotently destroy any lingering instances
├── cluster.nix             # nixos-test-style aggregator (deploys the whole cluster)
├── nixos-configs/          # one .nix per role (see below)
│   ├── ah-host.nix
│   ├── ah-executor.nix
│   ├── k3s-control.nix
│   ├── k3s-worker.nix
│   ├── nomad-server.nix
│   └── nomad-client.nix
├── incus-profiles/         # Incus profile YAML per role
│   ├── ah-host.yaml
│   ├── ah-executor.yaml
│   ├── k3s.yaml            # shared by k3s-control + k3s-worker
│   └── nomad.yaml          # shared by nomad-server + nomad-client
└── scenarios/              # one .sh per E2E scenario (real substrates)
    ├── k8s-real-k3s.sh
    ├── kubevirt-real.sh
    ├── nomad-real.sh
    └── devcontainer-direct.sh
```

> The cloud-adapter **mock** lanes (aws/gcp/azure/oci/hetzner/do/ovh/
> openstack) do not need a NixOS-in-Incus cluster — they only verify the
> adapter's create-VM wire-shape + BI1 carrier against mock cloud APIs.
> Those run as plain host processes under `tests/mock-cloud/` (Moto +
> wiremock). This harness is reserved for **real substrates** that run
> actual agent sessions (k3s, Nomad, KubeVirt, devcontainer).

## Prerequisites

- A Linux host with Incus installed (`nix-shell -p incus zfs` is
  the recommended path; the CV12 research doc covers macOS/Windows
  contributor fallbacks).
- `/dev/kvm` (or nested-KVM in a hypervisor that supports it) for
  the `kubevirt-real` and `nomad-real --driver qemu` scenarios.
  All other scenarios run in plain containers.
- ~20 GB free on the Incus storage pool.

## Quick start

```bash
# SC19: confirm the three substrates (Incus, k3s, Nomad) work on this
# host before bringing up the harness's NixOS cluster.  This single
# script runs a smoke check on each daemon and exits non-zero with a
# clear pointer if any of them is misconfigured.
./tests/sc15-incus/substrate-readiness.sh

# SC27: build the AH Layer-2 base images (both families) and import
# them into the local Incus daemon under their canonical aliases
# (ah-linux-nixos-base and ah-linux-ubuntu-base).
./tests/sc15-incus/scripts/build-base-images.sh

# Bring up the whole cluster + run every scenario (default family: nixos).
./tests/sc15-incus/run.sh

# Pick the Ubuntu base image family (SC27 Family B).
./tests/sc15-incus/run.sh --base-family=ubuntu

# Run a single scenario against a specific family.
./tests/sc15-incus/run.sh --base-family=nixos k8s-real-k3s
./tests/sc15-incus/run.sh --base-family=ubuntu devcontainer-direct

# Cloud-adapter mock lanes (no Incus needed) live separately:
./tests/mock-cloud/run.sh            # all clouds
./tests/mock-cloud/run.sh aws gcp    # a subset

# Stop and remove all instances created by the harness.
./tests/sc15-incus/cleanup.sh
```

> **Note (SC27 closeout):** the SC24 cross-compile lane
> (`scripts/cross-compile/aarch64-linux.sh`) is no longer required by
> SC15 — `--base-family=nixos` builds the harness's NixOS image from
> this repo's flake, eliminating the cross-store interpreter mismatch
> SC26 documented. The script is retained for ad-hoc developer use.

### Nomad CPU fingerprint hint

On hosts whose `/proc/cpuinfo` lacks `cpu MHz` lines (every aarch64
Linux kernel today, plus several recent x86_64 distros), Nomad's CPU
fingerprint probe reports `0 MHz` total CPU and `Resources exhausted on
1 nodes` for every job that requests any CPU. Start the agent with an
explicit hint:

```sh
cat > /etc/nomad-cpu.hcl <<EOF
client { cpu_total_compute = 2000 }
EOF
sudo nomad agent -dev -bind=0.0.0.0 -config /etc/nomad-cpu.hcl
```

The `substrate-readiness.sh` Nomad probe surfaces this failure mode
explicitly so the operator can fix it before any `nomad-real` scenario
attempts to place an allocation.

## Failure mode on non-Linux hosts

The harness scripts ship regardless; on macOS / Windows hosts the
CI runner is responsible for executing them. Contributor dev-loop
options:

1. Push to CI (`run-sc15-e2e` label on a PR).
2. Use a remote Linux dev box (the CV12 research documents the
   `ssh + Incus` flow).
3. Lima / WSL2 / OrbStack-hosted Linux microVM with Incus + AH
   image cache preinstalled.

## Live PASS matrix (deferred to Linux build host)

→ See
[`specs/Public/Linux-Build-Host-Required-Work.md` §2](../../specs/Public/Linux-Build-Host-Required-Work.md)
for the consolidated 6-scenarios × 2-base-families = 12 PASS matrix
and the SC27 base-image artifacts that gate it. `SC27-LIVE-VERIFICATION.md`
in this directory captures the latest live-run log that pinpoints
exactly which artifacts are missing.
