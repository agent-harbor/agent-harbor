<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC27 Family A — NixOS base image (`ah-linux-nixos-base`)

This is the **Family A** AH Layer-2 base image built from the
flake's `nixosConfigurations.ah-linux-nixos-base-<arch>` entry.

It carries:

- The flake-built `agent-harbor` Nix package (provides `ah` and
  helpers system-wide).
- `services.openssh` with `PasswordAuthentication no` and
  `PermitRootLogin no`.
- The `ah-enrollment-daemon` systemd unit (enabled by default;
  multiplexes Phase-2/3 enrollments per
  [`Executor-Enrollment.md` §2.2](../../../specs/Executor-Enrollment.md)).
- The `ah-bootstrap-from-carrier.service` oneshot (runs once at
  first boot to read the BI1 carrier and seed `enrollments.toml`).
- The `ah-enroll` system user (UID 602) + the `ah-enroll-admin` and
  `ah-enroll-client` groups.
- The `agent` normal user (UID 605, HOME `/home/agent`).
- cloud-init enabled (so BI1 NoCloud user-data carriers work in any
  cloud that supports them).

Family B (the Ubuntu-via-install-script variant) lives under
`packaging/sc27-base-images/ubuntu/`. See
[`specs/Cloud-VM-Base-Images.md` §3](../../../specs/Cloud-VM-Base-Images.md#3-base-image-contents)
for the cross-family contents matrix.

## Build

```bash
# Build the toplevel NixOS system closure for both arches:
nix build .#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config.system.build.toplevel
nix build .#nixosConfigurations.ah-linux-nixos-base-x86_64-linux.config.system.build.toplevel

# Or use the convenience runner:
nix run .#sc27-build-images
```

`nix build` requires a builder that can produce the target arch.
On a Darwin host without a remote Linux builder the cross-arch
build will fail; configure a remote builder per
[the nixpkgs docs](https://nixos.org/manual/nix/stable/advanced-topics/distributed-builds.html)
or run the build inside the Tart Linux VM
(`ah-ubuntu-arm` in the SC15 harness setup).

## Import into QEMU/KVM

Linux developer hosts use the QEMU disk-image package:

```bash
nix build .#ah-linux-nixos-base-qemu-image
ah vm import --backend qemu result ah-linux-nixos-base
ah vm --orchestrator qemu inspect ah-linux-nixos-base
```

The import command accepts the Nix output directory and discovers the
QCOW2 image inside it. The alias `ah-linux-nixos-base` is the portable
name used by project VM recipes such as `.ah/vm-recipe-linux.toml`.

## Import into Incus

The SC15 harness driver (`tests/sc15-incus/scripts/build-base-images.sh`)
wraps the steps below:

```bash
# Build the rootfs into a tarball (NixOS provides a `tarball`
# attribute on the system closure for image-style builds; we wrap
# the toplevel into a `.tar.xz` here).
nix-store --export $(nix-store -qR result) | xz > ah-linux-nixos-base-aarch64.nar.xz

# (Recommended) Use nixos-generators to produce the rootfs + metadata
# tarballs Incus imports. nixos-generators has no `incus` format; its
# container formats are `lxc` (rootfs) and `lxc-metadata` (metadata),
# which `incus image import <metadata> <rootfs>` consumes directly:
nix run nixpkgs#nixos-generators -- --format lxc --flake .#ah-linux-nixos-base-x86_64-linux \
  -o ./ah-nixos-rootfs
nix run nixpkgs#nixos-generators -- --format lxc-metadata --flake .#ah-linux-nixos-base-x86_64-linux \
  -o ./ah-nixos-meta

# Import into Incus (metadata tarball first, then rootfs tarball):
incus image import \
  ./ah-nixos-meta/tarball/nixos-image-lxc-*.tar.xz \
  ./ah-nixos-rootfs/tarball/nixos-image-lxc-*.tar.xz \
  --alias ah-linux-nixos-base

# Verify (this is the §3 "what done looks like" gate):
incus image list | grep ah-linux-nixos-base
incus launch ah-linux-nixos-base ah-base-smoke && \
  incus exec ah-base-smoke -- ah --version   # → ah <version>
```

## Use from the SC15 harness

```bash
./tests/sc15-incus/run.sh --base-family=nixos devcontainer-direct
./tests/sc15-incus/run.sh --base-family=nixos k8s-real-k3s
./tests/sc15-incus/run.sh --base-family=nixos nomad-real
```

## Other substrates

- **Tart**: the same flake configuration can be packaged into a
  raw disk image via `nixos-generators --format raw` and the
  resulting image converted with `tart create --from-ipsw`. The
  SC15 harness's `scripts/build-base-images.sh` does this when
  `--substrate=tart` is passed.
- **Docker / Kubernetes**: the end-user `pkgs.docker-image` output
  is discontinued (`specs/Packaging.md`, "Discontinued: the Docker
  image"). Container images are the SC28 devcontainer base images
  (`nix/sc28-devcontainer-images.nix`); Kubernetes / KubeVirt
  substrates consume a `containerDisk` source per the publishing
  pipeline in `specs/Cloud-VM-Base-Images.md` §4.
