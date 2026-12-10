<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC27 Family B — Ubuntu base image (`ah-linux-ubuntu-base`)

This is the **Family B** AH Layer-2 base image: an Ubuntu 24.04
OCI image built by running the standard
[`install/install.sh`](../../../install/install.sh) script in
`--native` mode. The native installer pulls the `agent-harbor`
Debian package from `apt.agent-harbor.com`, which contains a
static-musl-linked `ah` binary with no `/nix/store` references.

Family A (the flake-built NixOS variant) lives under
`packaging/sc27-base-images/nixos/`. See
[`specs/Cloud-VM-Base-Images.md` §3](../../../specs/Cloud-VM-Base-Images.md#3-base-image-contents)
for the cross-family contents matrix.

## Build

Single arch (loads into local docker):

```bash
make ubuntu-image-aarch64  # or ubuntu-image-x86_64
```

Multi-architecture manifest (pushes to a registry):

```bash
make ubuntu-image-multiarch IMAGE=ghcr.io/agent-harbor/ah-linux-ubuntu-base TAG=v1
```

<!-- cspell:ignore multiarch -->

## Offline / test (local APT repo)

Spin up a local APT repo serving `agent-harbor_*.deb` from the
workspace's nfpm output (see `packaging/nfpm/`), bind-mount it into
the build context, then:

```bash
make ubuntu-image-aarch64 \
  INSTALLER_URL=file:///srv/installer/install.sh \
  APT_REPO_URL=file:///srv/local-apt \
  SKIP_GPG_CHECK=true
```

The SC15 harness's
[`scripts/build-base-images.sh`](../../../tests/sc15-incus/scripts/build-base-images.sh)
sets these arguments automatically when `--apt-repo-url=local` is
passed.

## Use from the SC15 harness (Incus)

```bash
# Convert the docker image to an Incus image:
docker save ah-linux-ubuntu-base:dev-arm64 | \
  incus image import - --alias ah-linux-ubuntu-base

# Drive the scenarios:
./tests/sc15-incus/run.sh --base-family=ubuntu devcontainer-direct
./tests/sc15-incus/run.sh --base-family=ubuntu k8s-real-k3s
./tests/sc15-incus/run.sh --base-family=ubuntu nomad-real
```

## Use from kubernetes / docker substrates

The image is a standard OCI image. Push to a registry and reference
it directly from a Pod spec, Nomad jobspec, etc.

## Contents

The image carries the same Layer-2 base components as Family A:

- `/usr/bin/ah` — the static-musl-linked `agent-harbor` CLI
  (from `apt.agent-harbor.com/agent-harbor_*.deb`).
- `ah-server-enrollment-agent.service` — long-lived systemd unit
  that runs `ah server enrollment-agent` and multiplexes Phase-2/3
  enrollments per `Executor-Enrollment.md` §2.2.
- `ah-bootstrap-from-carrier.service` — oneshot that reads the BI1
  carrier at first boot.
- `ah-imds-firewall.service` — boot oneshot that runs
  `install-imds-firewall.sh` (installed as
  `/usr/local/lib/agent-harbor/install-imds-firewall.sh`): the instance
  metadata service is rejected for every account but root and `ah-enroll`
  (`Cloud-VM-Bootstrap-Wire.md` §6). The enrollment agent is bound to it
  and verifies the rules before it starts, so no session runs without it.
  The image needs `CAP_NET_ADMIN` in its network namespace for that.
- `ah-enroll` user (UID 602) and `agent` user (UID 605).
- `ah-enroll-admin`, `ah-enroll-client` groups.
