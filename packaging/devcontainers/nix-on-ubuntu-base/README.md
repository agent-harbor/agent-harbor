<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC11/SC28 hybrid — `agent-harbor-nix-on-ubuntu-base` (deprecated alias)

This is the SC11 hybrid Layer-2 image: Ubuntu 24.04 with Nix
installed on top. SC28 renamed it from `nix-base/` to
`nix-on-ubuntu-base/` to make the substrate explicit (it is **not** a
NixOS image; it is an Ubuntu image with a Nix single-user install).

## Deprecation status

> [!IMPORTANT]
>
> **This image is a deprecation alias.** New consumers should pick
> one of the SC28 Layer-2 flavors:
>
> - **Family A** — [`packaging/devcontainers/nixos-base/`](../nixos-base/README.md):
>   pure NixOS rootfs; `/bin/ah` resolves against the image's own
>   `/nix/store`. Preferred when the project already uses Nix.
> - **Family B** — [`packaging/devcontainers/ubuntu-base/`](../ubuntu-base/README.md):
>   Ubuntu without Nix; `/usr/bin/ah` is a static-musl binary from
>   `apt.agent-harbor.com`. Preferred when the project does not use
>   Nix or wants a smaller image.
>
> The hybrid alias is kept for one release window so existing
> consumers of `agent-harbor-nix-base:latest` do not break. The
> publication CI tags the same image under both names:
>
> - `agent-harbor-nix-on-ubuntu-base:latest` (new canonical name)
> - `agent-harbor-nix-base:latest` (legacy alias; removed in the
>   release after next)

The image carries neither `ah` nor `agentharborfs-daemon`; both come
from the project image built on it (Layer 3). Started on its own, the
image refuses to start and names the missing daemon, because a
container that cannot branch is not an Agent Harbor devcontainer
(`specs/Nix-Devcontainer/Devcontainer-Design.md`, § Requirements on a
devcontainer definition, item 5).

## Old → new name map

| Old name (SC11)            | New name (SC28)                         | Status              |
| -------------------------- | --------------------------------------- | ------------------- |
| `agent-harbor-nix-base`    | `agent-harbor-nix-on-ubuntu-base`       | deprecated alias    |
| `agent-harbor-agents-base` | `agent-harbor-agents-base-hybrid`       | deprecated alias    |
|                            | `agent-harbor-nixos-devcontainer-base`  | SC28 Family A (new) |
|                            | `agent-harbor-ubuntu-devcontainer-base` | SC28 Family B (new) |

## When to keep using the hybrid

The hybrid is reasonable when:

- Your project's `flake.nix` or `devshell` is the canonical source of
  truth for tooling, AND
- You want the Ubuntu apt ecosystem available for ad-hoc OS-level
  packages without rebuilding a NixOS image, AND
- You can tolerate the cross-store interpreter mismatch that arises
  when a Nix-built `ah` binary in this image is exported to a
  non-Nix host (mitigated by `dockerTools.buildLayeredImage` in
  Family A, eliminated in Family B by using static-musl).

For all other cases prefer Family A or Family B.

## Building

```bash
docker build -t agent-harbor-nix-on-ubuntu-base:dev .
```

Or via `ah vm build`:

```bash
ah vm build --recipe vm-recipe.toml
```

## Contents

See the Dockerfile for the full layer manifest. Inherited from the
SC11 implementation:

- Ubuntu 24.04 + tini, curl, git, sudo, build-essential, pkg-config.
- Nix single-user install at `/home/vscode/.nix-profile`.
- Canonical `nix.conf` (substituters, parallelism, keep-outputs).
- Per-package-manager cache directories (`~/.cargo`, `~/.npm`,
  `~/go/pkg/mod`, etc.) pre-created so devcontainer.json named
  volumes preserve the layout.
- SC17 MITM dev CA placeholder + command-trace shim path.
- `tini` + `/usr/local/bin/ah-container-entrypoint.sh` ENTRYPOINT.
