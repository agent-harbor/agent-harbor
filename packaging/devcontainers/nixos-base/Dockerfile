# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 — Family A devcontainer Layer-2 base: `agent-harbor-nixos-devcontainer-base`.
#
# This Dockerfile is intentionally a thin placeholder. The real artifact
# for Family A is built BY THE FLAKE, not by `docker build`: the flake's
# `ah-devcontainer-nixos-base` output uses
# `pkgs.dockerTools.buildLayeredImage` to package a complete NixOS-style
# rootfs whose `/bin/ah` resolves against the image's own Nix store. This
# eliminates the cross-store interpreter mismatch that arises when a
# Nix-built `ah` binary is dropped into a foreign rootfs (the dynamic
# linker path the binary embeds does not exist).
#
# To produce the image:
#
#   nix build .#ah-devcontainer-nixos-base
#   docker load < result
#   docker tag agent-harbor-nixos-devcontainer-base:latest \
#              agent-harbor-nixos-devcontainer-base:dev
#
# Or use the convenience wrapper:
#
#   ./scripts/build.sh
#
# This Dockerfile exists so consumers used to a Dockerfile-based build
# get a clear error pointing at the flake output. Trying to
# `docker build` from this directory yields a tiny image whose CMD
# prints the migration message and exits.

FROM scratch
LABEL org.opencontainers.image.title="agent-harbor-nixos-devcontainer-base (Dockerfile stub)"
LABEL org.opencontainers.image.description="SC28 Family A — the real image is produced by `nix build .#ah-devcontainer-nixos-base`. See scripts/build.sh."
COPY README.md /README.md
CMD ["/README.md"]
