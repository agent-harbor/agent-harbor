# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11/SC28 — Layer-3 `agent-harbor` project image.
#
# Per `specs/Public/Nix-Devcontainer/Devcontainer-Design.md §"Layered
# Images"` item 3: extend the agents base by adding the agent-harbor
# project's flake.nix / devshell + project-specific tools.
#
# SC28 split the Layer-2 base image into two flavors: NixOS (Family A)
# and Ubuntu (Family B). The Layer-2.5 image inherits the choice via a
# flavor-suffixed name (e.g. agent-harbor-agents-base-nixos vs -ubuntu).
# This Dockerfile defaults to the NixOS flavor; flip BASE_FLAVOR to
# "ubuntu" or "hybrid" to switch:
#
#   docker build --build-arg BASE_FLAVOR=ubuntu .devcontainer/
#   ah vm build --recipe .ah/devcontainer-recipe.toml --build-arg BASE_FLAVOR=ubuntu
#
# Layer chain (SC28 NixOS flavor):
#   Layer-1 = scratch (NixOS-built OCI rootfs)
#   Layer-2 = agent-harbor-nixos-devcontainer-base
#   Layer-2.5 = agent-harbor-agents-base-nixos
#   Layer-3 = THIS image
#   Layer-4 = per-commit starting points
#
# Layer chain (SC28 Ubuntu flavor):
#   Layer-1 = mcr.microsoft.com/vscode/devcontainers/base:ubuntu-24.04
#   Layer-2 = agent-harbor-ubuntu-devcontainer-base
#   Layer-2.5 = agent-harbor-agents-base-ubuntu
#   Layer-3 = THIS image
#   Layer-4 = per-commit starting points
#
# Hybrid (SC11) chain kept as a deprecation alias:
#   Layer-2 = agent-harbor-nix-on-ubuntu-base (renamed from nix-base)
#   Layer-2.5 = agent-harbor-agents-base-hybrid

ARG BASE_FLAVOR=nixos
ARG AGENTS_BASE_IMAGE=agent-harbor-agents-base-${BASE_FLAVOR}:latest
FROM ${AGENTS_BASE_IMAGE}

# The two SC28 flavors run as `agent` (UID 605); the SC11 hybrid still
# runs as `vscode` (UID 1000). The Dockerfile picks `agent` as the
# default; consumers using the hybrid alias override at run time via
# devcontainer.json `remoteUser`.
ARG WORKDIR_USER=agent
USER ${WORKDIR_USER}
WORKDIR /workspaces/agent-harbor

# ─── 1. Project source bind-mount destination ───────────────────────────────
# devcontainer.json bind-mounts the project source onto this path.
# Pre-creating the directory at image build time keeps the bind mount's
# permissions sane on hosts whose UID doesn't align with the container's
# default user.
USER root
RUN mkdir -p /workspaces/agent-harbor \
    && chown -R "${WORKDIR_USER}:${WORKDIR_USER}" /workspaces
USER ${WORKDIR_USER}

# ─── 2. Project devshell warmup hook (postCreateCommand) ────────────────────
# devcontainer.json's `postCreateCommand` is the canonical place to run
# `nix develop` (which evaluates flake.nix once into the container's
# cache). We expose it as a script so the same warmup can be invoked
# from inside `ah vm build` stages without duplicating the command.
#
# On the Ubuntu (Family B) flavor `nix develop` is a no-op (no Nix in
# the image); the script silently skips that step and only warms the
# language-package caches.
USER root
RUN mkdir -p /home/${WORKDIR_USER}/.local/bin \
    && chown -R "${WORKDIR_USER}:${WORKDIR_USER}" /home/${WORKDIR_USER}/.local
USER ${WORKDIR_USER}
COPY --chmod=755 \
    scripts/devshell-warmup.sh /home/${WORKDIR_USER}/.local/bin/ah-devshell-warmup
COPY --chmod=755 \
    scripts/setup-nix-substituters.sh /home/${WORKDIR_USER}/.local/bin/setup-nix-substituters
COPY --chmod=755 \
    scripts/sync-cargo-caches.sh /home/${WORKDIR_USER}/.local/bin/sync-cargo-caches
COPY --chmod=755 \
    scripts/efficient-copy.sh /home/${WORKDIR_USER}/.local/bin/efficient-copy

# ─── 3. ah-fs-snapshots-daemon registration ─────────────────────────────────
# The agent-harbor project uses `ah-fs-snapshots-daemon` for capturing
# workspace snapshots during agent sessions. The daemon is built from
# source as part of the devshell; we just pre-create its socket dir
# so `start-ah-fs-snapshots-daemon.sh` doesn't have to mkdir on first
# run (which would race with the daemon's own listen attempt).
USER root
RUN mkdir -p /tmp/ah-fs-snapshots && chmod 1777 /tmp/ah-fs-snapshots
USER ${WORKDIR_USER}

# Remote AH sessions run agent CLIs from the project checkout. The Layer-3
# warmup uses the lean shell; keep runtime launches in the same Nix devshell so
# review agents inherit tools like `just`, `cargo`, and `yarn`.
ENV AH_NIX_DEVSHELL=lean \
    AH_AGENT_NIX_DEVELOP=auto

# All other heavy lifting (Nix install, agentic CLIs, cache volume
# decls, the tini ENTRYPOINT) is inherited from Layer-2.5 / Layer-2.
