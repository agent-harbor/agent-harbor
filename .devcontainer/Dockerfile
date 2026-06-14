# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 — Layer-3 `agent-harbor` project image.
#
# Per `specs/Public/Nix-Devcontainer/Devcontainer-Design.md §"Layered
# Images"` item 3: extend the agents base by adding the agent-harbor
# project's flake.nix / devshell + project-specific tools.
#
# Layer chain:
#   Layer-1 = mcr.microsoft.com/vscode/devcontainers/base:ubuntu-24.04
#   Layer-2 = agent-harbor-nix-base       (packaging/devcontainers/nix-base)
#   Layer-2.5 = agent-harbor-agents-base  (packaging/devcontainers/agents-base)
#   Layer-3 = THIS image                  (.devcontainer/)
#   Layer-4 = per-commit starting points  (ah vm starting-point, Commit 4)
#
# Before SC11 this Dockerfile was a flat single-image that re-did
# everything from scratch (apt, Nix install, codex CLI, etc.). The
# refactor delegates the heavy lifting to Layer-2 and Layer-2.5:
# only the agent-harbor-specific bits live here.

ARG AGENTS_BASE_IMAGE=agent-harbor-agents-base:latest
FROM ${AGENTS_BASE_IMAGE}

USER vscode
WORKDIR /workspaces/agent-harbor

# ─── 1. Project source bind-mount destination ───────────────────────────────
# devcontainer.json bind-mounts the project source onto this path.
# Pre-creating the directory at image build time keeps the bind mount's
# permissions sane on hosts whose UID doesn't align with the container's
# 1000:1000 vscode user.
USER root
RUN mkdir -p /workspaces/agent-harbor && chown -R vscode:vscode /workspaces
USER vscode

# ─── 2. Project devshell warmup hook (postCreateCommand) ────────────────────
# devcontainer.json's `postCreateCommand` is the canonical place to run
# `nix develop` (which evaluates flake.nix once into the container's
# cache). We expose it as a script so the same warmup can be invoked
# from inside `ah vm build` stages without duplicating the command.
COPY --chmod=755 --chown=vscode:vscode \
    scripts/devshell-warmup.sh /home/vscode/.local/bin/ah-devshell-warmup

# ─── 3. ah-fs-snapshots-daemon registration ─────────────────────────────────
# The agent-harbor project uses `ah-fs-snapshots-daemon` for capturing
# workspace snapshots during agent sessions. The daemon is built from
# source as part of the devshell; we just pre-create its socket dir
# so `start-ah-fs-snapshots-daemon.sh` doesn't have to mkdir on first
# run (which would race with the daemon's own listen attempt).
RUN mkdir -p /tmp/ah-fs-snapshots

# All other heavy lifting (Nix install, agentic CLIs, cache volume
# decls, the tini ENTRYPOINT) is inherited from Layer-2.5 / Layer-2.
