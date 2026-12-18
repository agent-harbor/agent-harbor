<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- cspell:ignore buildx multiarch -->

# SC28 Family B — Ubuntu devcontainer base (`agent-harbor-ubuntu-devcontainer-base`)

This is the **Family B** AH Layer-2 _devcontainer_ base image: an
Ubuntu 24.04 OCI image built by running the standard
[`install/install.sh`](../../../install/install.sh) script in
`--native` mode. The native installer pulls the `agent-harbor`
Debian package from `apt.agent-harbor.com`, which contains a
static-musl-linked `ah` binary with no `/nix/store` references.

It is the devcontainer analogue of the SC27
[`ah-linux-ubuntu-base`](../../sc27-base-images/ubuntu/README.md)
VM image: both share the install path, the `ah-enroll` (UID 602) /
`agent` (UID 605) user pin, and the apt repo override knobs. The
difference is the substrate (OCI image vs full VM disk image).

Family A (the flake-built NixOS variant) lives at
`packaging/devcontainers/nixos-base/`. See
[`specs/Nix-Devcontainer/Devcontainer-Design.md` §"Layered Images"](../../../specs/Nix-Devcontainer/Devcontainer-Design.md)
for the cross-flavour contents matrix.

## Contents

The image carries:

- The static-musl `/usr/bin/ah` from
  `apt.agent-harbor.com/agent-harbor_*.deb`.
- `ah-enroll` (UID 602) + `agent` (UID 605) system users.
- `tini` + `/usr/local/bin/ah-container-entrypoint.sh` (the SC10
  carrier-bootstrap shim that runs `ah server
bootstrap-from-carrier` once when `AH_BOOTSTRAP_PAYLOAD_BASE64`
  is set, then execs the requested CMD).
- `/usr/local/share/ca-certificates/ah-mitm-dev.crt` — SC17 MITM
  dev CA placeholder (the matching private key is minted per
  session inside the recorder process).
- `/usr/local/lib/ah-trace-shim.so` — SC17 command-trace shim
  (or a `SHIM_MISSING` marker; PTY-only recording still works).
- Per-package-manager cache directories under `/home/agent/`
  matching the Devcontainer-Cache-Guidelines.md layout.

## Build

Single-arch (loads into local docker via the wrapper):

```bash
./scripts/build.sh                              # current arch, tag :latest
./scripts/build.sh --platform linux/arm64       # cross-arch
./scripts/build.sh --tag dev                    # extra tag
```

Or directly with `docker buildx`:

```bash
docker buildx build \
  --platform linux/arm64 \
  -t agent-harbor-ubuntu-devcontainer-base:dev-arm64 \
  --load .
```

Multi-architecture manifest (pushes to a registry):

```bash
docker buildx build \
  --platform linux/amd64,linux/arm64 \
  -t ghcr.io/agent-harbor/agent-harbor-ubuntu-devcontainer-base:latest \
  --push .
```

<!-- cspell:ignore multiarch -->

## Offline / test (local APT repo)

Same pattern as the SC27 Family B VM image: spin up a local APT repo
serving `agent-harbor_*.deb` from the workspace's nfpm output (see
`packaging/nfpm/`), bind-mount it into the build context, then:

```bash
./scripts/build.sh --apt-repo-url=local
```

`--apt-repo-url=local` is shorthand for the build args
`INSTALLER_URL=file:///srv/installer/install.sh`,
and `APT_REPO_URL=file:///srv/local-apt` — the same overrides the
SC15 harness's `scripts/build-base-images.sh` uses. The local repository
must be signed: build it with `scripts/build-test-repos.sh` (a throwaway
key) and bundle the installer with
`scripts/bundle-install-script.sh --keys-dir <test-repos>/keys`, so it pins
that key. The install script has no way to skip a key.

## Use from devcontainer.json

```jsonc
{
  "name": "agent-harbor-ubuntu-dev",
  "image": "agent-harbor-ubuntu-devcontainer-base:latest",
  "remoteUser": "agent",
  "runArgs": ["--init"],
}
```

For the agent-harbor project itself the Layer-3 `.devcontainer/`
recipe selects this flavor with `--build-arg BASE_FLAVOR=ubuntu`; see
`.ah/devcontainer-recipe.toml` and `.devcontainer/Dockerfile`.

## Relationship to other base images

See `packaging/devcontainers/nixos-base/README.md` for the full
flavor matrix. Quick summary:

| Image                                          | OS substrate       | `ah` source                           |
| ---------------------------------------------- | ------------------ | ------------------------------------- |
| `agent-harbor-nixos-devcontainer-base` (SC28)  | NixOS in OCI image | flake `pkgs.ah` (NixOS-resolved)      |
| `agent-harbor-ubuntu-devcontainer-base` (SC28) | Ubuntu 24.04 OCI   | `install.sh --native` static-musl deb |
| `agent-harbor-nix-on-ubuntu-base` (SC11 alias) | Ubuntu 24.04 + Nix | flake `pkgs.ah` (Nix-on-Ubuntu)       |
