<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC27 Family B per-role Dockerfile snippets

These extend the Layer-2 `ah-linux-ubuntu-base` image with the
SC15 per-role compositions that NixOS modules under
`tests/sc15-incus/nixos-configs/` provide for Family A.

Each role here mirrors the corresponding `.nix` module:

| Role           | NixOS module (Family A)          | Dockerfile (Family B)     |
| -------------- | -------------------------------- | ------------------------- |
| `ah-host`      | `nixos-configs/ah-host.nix`      | `ah-host.Dockerfile`      |
| `ah-executor`  | `nixos-configs/ah-executor.nix`  | `ah-executor.Dockerfile`  |
| `k3s-control`  | `nixos-configs/k3s-control.nix`  | `k3s-control.Dockerfile`  |
| `k3s-worker`   | `nixos-configs/k3s-worker.nix`   | `k3s-worker.Dockerfile`   |
| `nomad-server` | `nixos-configs/nomad-server.nix` | `nomad-server.Dockerfile` |
| `nomad-client` | `nixos-configs/nomad-client.nix` | `nomad-client.Dockerfile` |
| `mock-cloud`   | `nixos-configs/mock-cloud.nix`   | `mock-cloud.Dockerfile`   |

The SC15 harness's `run.sh --base-family=ubuntu` launches Incus
instances from the Layer-2 `ah-linux-ubuntu-base` image directly
and applies per-role configuration at boot via cloud-init user-data
synthesized from these Dockerfiles (the equivalent of the
NixOS module composition). The Dockerfiles below are also usable
standalone for kubernetes / docker substrates.

For the SC15 incus path the role-specific commands are applied via
`incus exec ... -- bash -c '...'` rather than a full image rebuild
per role — this matches how the Family A path uses one base NixOS
image and overlays role config at boot. The role snippets here are
the canonical record of what each role needs on top of the Layer-2
Ubuntu base.
