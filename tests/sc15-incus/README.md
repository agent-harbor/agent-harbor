<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC15 — NixOS-in-Incus E2E harness

This directory contains the test harness described by
[`specs/Public/SC15-NixOS-Incus-E2E.md`](../../specs/Public/SC15-NixOS-Incus-E2E.md).

It brings up a small cluster of NixOS instances under Incus on a
Linux host, deploys `ah server start` on one, agent VMs/containers
on others, and drives `ah codex --sandbox-type {vm,devcontainer}`
end-to-end against each substrate the SC13/SC14 cloud + cluster
adapters added.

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
│   ├── nomad-client.nix
│   └── mock-cloud.nix
├── incus-profiles/         # Incus profile YAML per role
│   ├── ah-host.yaml
│   ├── ah-executor.yaml
│   ├── k3s.yaml            # shared by k3s-control + k3s-worker
│   ├── nomad.yaml          # shared by nomad-server + nomad-client
│   └── mock-cloud.yaml
└── scenarios/              # one .sh per E2E scenario
    ├── aws-mock.sh
    ├── gcp-mock.sh
    ├── hetzner-mock.sh
    ├── k8s-real-k3s.sh
    ├── kubevirt-real.sh
    ├── nomad-real.sh
    └── devcontainer-direct.sh
```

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
# Bring up the whole cluster + run every scenario.
./tests/sc15-incus/run.sh

# Run a single scenario.
./tests/sc15-incus/run.sh aws-mock

# Stop and remove all instances created by the harness.
./tests/sc15-incus/cleanup.sh
```

## Failure mode on non-Linux hosts

The harness scripts ship regardless; on macOS / Windows hosts the
CI runner is responsible for executing them. Contributor dev-loop
options:

1. Push to CI (`run-sc15-e2e` label on a PR).
2. Use a remote Linux dev box (the CV12 research documents the
   `ssh + Incus` flow).
3. Lima / WSL2 / OrbStack-hosted Linux microVM with Incus + AH
   image cache preinstalled.
