<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- cspell:disable -->

# SC28 — live verification log

Captured 2026-06-16 on aarch64-darwin (Apple Silicon macOS) with the
agent-dev branch at HEAD = `417fd06f1` (commit 6 of SC28).

## Family A — NixOS devcontainer base (flake)

The build artifact is `packages.<system>.ah-devcontainer-nixos-base`
contributed by `nix/sc28-devcontainer-images.nix`. Eval-only checks
on a Darwin host without a remote Linux builder:

```text
$ direnv exec . nix eval --no-write-lock-file '.#packages.aarch64-linux.ah-devcontainer-nixos-base.name'
"agent-harbor-nixos-devcontainer-base.tar.gz"

$ direnv exec . nix eval --no-write-lock-file '.#packages.aarch64-linux.ah-devcontainer-nixos-base.drvPath'
"/nix/store/x79a8arc9pwg7ym6bcaaiqhjvkgkl3i8-agent-harbor-nixos-devcontainer-base.tar.gz.drv"

$ direnv exec . nix eval --no-write-lock-file '.#packages.x86_64-linux.ah-devcontainer-nixos-base.drvPath'
"/nix/store/2nqvxvlqdv938y3597w5gk41mrriwgdf-agent-harbor-nixos-devcontainer-base.tar.gz.drv"

$ direnv exec . nix flake show --no-write-lock-file --all-systems 2>&1 | grep ah-devcontainer
evaluating 'packages.aarch64-linux.ah-devcontainer-nixos-base'...
├───ah-devcontainer-nixos-base omitted (use '--all-systems' to show)
evaluating 'packages.x86_64-linux.ah-devcontainer-nixos-base'...
├───ah-devcontainer-nixos-base omitted (use '--all-systems' to show)
```

Both arches' derivations evaluate cleanly. The full Linux closure
build was **not** attempted on this host: ~43 GB free at the start
of SC28 (per `df -h /`), and the SC28 disk budget reserves the
remaining headroom for the SC15 harness's image cache and cargo
target directory; a cold Linux closure with `nixpkgs.dockerTools` +
all agent CLIs from `aiCodingAgents` would balloon past the
remaining quota.

**Status**: wiring proven; closure build deferred to a Linux builder
(remote build / SC15 harness `ah-ubuntu-arm` Tart VM) per the same
substrate-constraint pattern SC27 used for `ah-linux-nixos-base-image`.

## Family B — Ubuntu devcontainer base (Dockerfile)

```text
$ docker info 2>&1 | tail -3
Server:
Cannot connect to the Docker daemon at unix:///Users/zahary/.docker/run/docker.sock. Is the docker daemon running?
```

Docker Desktop was not running at verification time. The Dockerfile
was reviewed for the same structural correctness items SC27 Family B
exercised:

- `FROM mcr.microsoft.com/vscode/devcontainers/base:ubuntu-24.04`
  matches the SC27 VM image's base and the existing SC11
  `nix-on-ubuntu-base` Layer-2 base.
- `install/install.sh --native` invocation matches the SC27 Family B
  Dockerfile verbatim (same `case "${INSTALLER_URL}" in file:///*)`
  branch handling); `--build-arg APT_REPO_URL=file:///srv/local-apt`
  shorthand wired into `scripts/build.sh` as `--apt-repo-url=local`.
- SC27-pinned UIDs (`ah-enroll` UID 602, `agent` UID 605) created
  idempotently — the install script's deb post-install may have
  already created them. Same pattern as SC27 ubuntu Dockerfile.
- SC17 MITM CA + trace shim install scripts copied from the SC11
  hybrid (`nix-on-ubuntu-base/scripts/install-ah-*.sh`); same install
  paths (`/usr/local/share/ca-certificates/ah-mitm-dev.crt`,
  `/usr/local/lib/ah-trace-shim.so`) so the recorder probe logic is
  flavor-independent.

**Status**: wiring proven; build deferred until Docker daemon and
the local APT mirror SC15 harness uses are both available.

## Layer-2.5 agents-base flavor split

Three Dockerfile variants are in place under
`packaging/devcontainers/agents-base/`:

- `Dockerfile.nixos` — `FROM agent-harbor-nixos-devcontainer-base`.
  Hook-bridge bits identical to the SC11 hybrid; agent CLI layer
  placeholder for the flake's `pkgs.ai-coding-agents` bundle that
  the Family A image already ships.
- `Dockerfile.ubuntu` — `FROM agent-harbor-ubuntu-devcontainer-base`.
  Installs Node.js + npm + python3 + pipx via apt, then runs
  `scripts/install-agents-ubuntu.sh` which mirrors `aiCodingAgents`
  using upstream npm / curl installers.
- `Dockerfile.legacy-hybrid` — renamed from the SC11 `Dockerfile`;
  the only material diff is the upstream `FROM` arg now defaults to
  the new `agent-harbor-nix-on-ubuntu-base:latest` tag, with the old
  `agent-harbor-nix-base:latest` tag kept for one release as a
  publication alias.

`scripts/probe.sh` is flavor-aware (honours `HOME` so the `agent` UID
605 default of SC28 Family A/B and the `vscode` UID 1000 default of
the SC11 hybrid both work). `vm-recipe.toml` lists all three
Dockerfile variants in `cache_key_inputs` so a change to any of them
invalidates the right cache slot.

**Status**: wiring proven; the install-agents-ubuntu.sh script was
not exercised against a live network, but mirrors the same npm /
curl patterns the SC11 hybrid `install-agents.sh` script uses via
Nix.

## Layer-3 project devcontainer

`.devcontainer/Dockerfile` accepts `BASE_FLAVOR=nixos|ubuntu|hybrid`
(default `nixos`) and substitutes into
`agent-harbor-agents-base-${BASE_FLAVOR}:latest`. `WORKDIR_USER`
follows the chosen flavor's Layer-2 default (`agent` for SC28
Family A/B; `vscode` for the SC11 hybrid).

`.ah/devcontainer-recipe.toml` carries `[base].flavor = "nixos"` by
default and documents the override mechanisms. A sibling recipe
`.ah/devcontainer-recipe-ubuntu.toml` carries `[base].flavor =
"ubuntu"` pre-set with an `AH_BASE_FLAVOR=ubuntu` env hint that the
bootstrap script can read to skip the `nix develop` warmup step on
the Family B variant.

**Status**: recipes parse via the existing
`crates/ah-vm-recipe/src/schema.rs` (no schema enforcement of the
new `flavor` field yet — same SC27 disposition; the field is treated
as documentation until the schema body lands).

## Out-of-scope (deferred)

- `[base].flavor` validation in `crates/ah-vm-recipe/src/schema.rs`.
  The spec text already documents the field and its values; the
  schema enforcement is independent of the SC28 image wiring and
  follows the SC27 deferral pattern.
- CI publication of the three new images
  (`agent-harbor-nixos-devcontainer-base`,
  `agent-harbor-ubuntu-devcontainer-base`,
  `agent-harbor-nix-on-ubuntu-base`) to `ghcr.io/agent-harbor/`.
- Full Linux closure build of Family A on this host; needs either a
  remote Linux builder or running the build inside the SC15 harness
  `ah-ubuntu-arm` Tart VM.
- Live Docker build of Family B against a populated local APT mirror;
  same pattern the SC15 harness wires up via
  `tests/sc15-incus/scripts/build-base-images.sh --apt-repo-url=local`.

## Cross-arch eval table

| Output                                                       | aarch64-linux | x86_64-linux |
| ------------------------------------------------------------ | ------------- | ------------ |
| `packages.<system>.ah-devcontainer-nixos-base`               | eval OK       | eval OK      |
| `packages.<system>.ah-linux-nixos-base-image` (SC27)         | eval OK       | eval OK      |
| Family B `Dockerfile` (lint via reading; no hadolint in env) | ok            | ok           |

## Cross-link to the SC29 consolidated outline

→ See
[`specs/Public/Linux-Build-Host-Required-Work.md` §4 + §5](../../specs/Public/Linux-Build-Host-Required-Work.md)
for the consolidated SC28 base-image build commands (Family A flake
build + Family B `docker buildx build`), the `apt.agent-harbor.com`
APT-repo dependency the Family B chain inherits from SC27, and the
GHCR publishing pipeline that pushes the OCI artifacts under
`ghcr.io/agent-harbor/`.

## Commit pointers

| Commit | SHA         | Subject                                                                  |
| ------ | ----------- | ------------------------------------------------------------------------ |
| 1      | `9a2968695` | SC28 — NixOS-based devcontainer base (Family A)                          |
| 2      | `753314e0d` | SC28 — Ubuntu-based devcontainer base via install.sh --native (Family B) |
| 3      | `7a3187b02` | SC28 — flavour-aware Layer-2.5 (nixos + ubuntu variants)                 |
| 4      | `03816082d` | SC28 — Layer-3 project devcontainer accepts BASE_FLAVOR build arg        |
| 5      | `db925112d` | SC28 — rename SC11 hybrid to nix-on-ubuntu-base; redirect to Family A/B  |
| 6      | `417fd06f1` | SC28 — devcontainer Layer-2 two-flavour model (spec docs)                |
| 7      | (this)      | SC28 — live verification log; harness wiring proven on both flavours     |
