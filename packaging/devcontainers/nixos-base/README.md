<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC28 Family A — NixOS devcontainer base (`agent-harbor-nixos-devcontainer-base`)

This is the **Family A** AH Layer-2 _devcontainer_ base image, built
from the flake's `packages.<system>.ah-devcontainer-nixos-base`
output (defined in `nix/sc28-devcontainer-images.nix`).

It is the devcontainer analogue of the SC27
[`ah-linux-nixos-base`](../../sc27-base-images/nixos/README.md)
VM image: both are produced by the same flake, both ship the
flake-built `pkgs.ah` derivation, and both pin the `ah-enroll` /
`agent` user UIDs (602 / 605). The difference is the substrate:
the SC27 artifact is a NixOS _system_ (suitable for Incus, Tart,
KubeVirt); the SC28 artifact is a layered _OCI image_ (suitable for
`docker run`, devcontainer.json, k8s Pods).

## Contents

The image carries:

- `pkgs.ah` — the flake-built `agent-harbor` derivation; provides
  `/bin/ah`. The binary resolves its interpreter and shared libraries
  against the image's own `/nix/store`, so it works on any container
  host (Docker Desktop / Podman on Linux/macOS/Windows; `containerd`
  on Linux; etc.) without cross-store fixups.
- The same agent CLI list as SC11 Layer-2.5's `aiCodingAgents` — the
  Layer-2.5 step rolls this into the same Nix profile via `nix profile
install` rather than re-fetching from nixpkgs. See
  `packaging/devcontainers/agents-base/Dockerfile.nixos`.
- `ah-enroll` (UID 602) + `agent` (UID 605) system users mirroring the
  SC27 Family A pin.
- `/usr/local/share/ca-certificates/ah-mitm-dev.crt` — the SC17 MITM
  dev CA placeholder, refreshed into the system trust bundle.
- `/usr/local/lib/ah-trace-shim.so` — the SC17 command-trace shim
  placeholder (a `SHIM_MISSING` marker is left when the shim binary
  is not provided at build time; the recorder degrades to PTY-only).
- `tini` as PID-1, plus the `ah-container-entrypoint.sh` shim that
  runs `ah server bootstrap-from-carrier` once when an
  `AH_BOOTSTRAP_PAYLOAD_BASE64` env carrier is present, then execs
  the requested CMD or `ah server enrollment-agent`.

## Build

```bash
# Build the OCI tarball:
nix build .#ah-devcontainer-nixos-base

# Load into the local docker daemon:
docker load < result

# Verify:
docker run --rm agent-harbor-nixos-devcontainer-base:latest /bin/ah --version
```

Or use the convenience wrapper, which performs the above three
steps and tags the image with the local-dev tag:

```bash
./scripts/build.sh
```

`nix build` of the Linux image from a Darwin host requires a remote
Linux builder (cross-arch builds are not feasible without one).
Configure a builder per
[the nixpkgs docs](https://nixos.org/manual/nix/stable/advanced-topics/distributed-builds.html)
or run the build inside the Tart Linux VM (`ah-ubuntu-arm` in the
SC15 harness setup).

## Use from devcontainer.json

```jsonc
{
  "name": "agent-harbor-nixos-dev",
  "image": "agent-harbor-nixos-devcontainer-base:latest",
  "remoteUser": "agent",
  "runArgs": ["--init"],
}
```

For the agent-harbor project itself the Layer-3 `.devcontainer/`
recipe builds on top of the Layer-2.5 `agent-harbor-agents-base`
(NixOS flavor); see `.ah/devcontainer-recipe.toml` and
`.devcontainer/Dockerfile` for the wiring.

## Relationship to other base images

| Image                                          | OS substrate           | `ah` source                           |
| ---------------------------------------------- | ---------------------- | ------------------------------------- |
| `agent-harbor-nixos-devcontainer-base` (SC28)  | NixOS in OCI image     | flake `pkgs.ah` (NixOS-resolved)      |
| `agent-harbor-ubuntu-devcontainer-base` (SC28) | Ubuntu 24.04 OCI       | `install.sh --native` static-musl deb |
| `agent-harbor-nix-on-ubuntu-base` (SC11 alias) | Ubuntu 24.04 + Nix     | flake `pkgs.ah` (Nix-on-Ubuntu)       |
| `ah-linux-nixos-base` (SC27)                   | NixOS VM (Incus/Tart)  | flake `pkgs.ah` (NixOS-resolved)      |
| `ah-linux-ubuntu-base` (SC27)                  | Ubuntu VM (Incus/Tart) | `install.sh --native` static-musl deb |

The SC11 hybrid (`agent-harbor-nix-on-ubuntu-base`, formerly
`agent-harbor-nix-base`) is kept as a deprecation alias for
operators that prefer Ubuntu-with-Nix; see
`packaging/devcontainers/nix-on-ubuntu-base/README.md`.
