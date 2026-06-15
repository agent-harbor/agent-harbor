# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 — Layer-2.5 `agent-harbor-agents-base` image.
#
# Per `specs/Public/Nix-Devcontainer/Devcontainer-Design.md §"Layered
# Images"` item 2: build on top of the Nix base, install the agentic
# CLIs via Nix, and prepare per-agent hook bridges.
#
# The list of agents installed here MUST stay in sync with the
# `aiCodingAgents` attribute in `nix/package-sets/tools.nix` (the
# canonical source). The Devcontainer-Design.md says: "The list of
# agents is shared with the agent-harbor Nix package, defined at the
# root of this repository, ensuring consistency".

ARG NIX_BASE_IMAGE=agent-harbor-nix-base:latest
FROM ${NIX_BASE_IMAGE}

USER vscode
WORKDIR /home/vscode

# ─── 1. Build-time tools the Nix profile install needs ──────────────────────
# `xz` was already installed in the Nix base; we just need to make sure
# we're operating with a writable Nix store. The base image declares
# /nix/store as a VOLUME — when downstream consumers mount a named
# volume there, the initial directory structure is preserved, so the
# agentic packages we install in this layer remain visible.

# ─── 2. Install agentic CLIs from nixpkgs ───────────────────────────────────
# Per spec §item 2 this matches `aiCodingAgents` in
# `nix/package-sets/tools.nix`. We install via `nix profile install`
# (single-user store) so the binaries surface on
# /home/vscode/.nix-profile/bin (already on PATH from Layer-2).
#
# Why a per-agent install rather than a single `nix profile install`
# of `aiCodingAgents` itself? Because that attribute is gated on
# platform / arch in tools.nix (e.g. `windsurf` excluded on
# aarch64-linux, `crush` excluded on darwin). Installing one at a
# time means a missing package on a particular arch fails its own
# install line and the layer keeps building — same disposition as
# `nix shell` semantics.
COPY --chmod=755 --chown=vscode:vscode scripts/install-agents.sh /home/vscode/.local/bin/install-agents
RUN /home/vscode/.local/bin/install-agents || \
    (echo "WARN: some agent installs failed; the image is still usable for the agents that did install"; \
     true)

# ─── 3. Per-agent hook bridges ──────────────────────────────────────────────
# Per spec §"Time-Travel Event Emission in Devcontainer": agent built-in
# hooks (Claude Code hooks, Codex hooks) emit SessionMoment events at
# tool boundaries. SC11 ships *stub* hook directories that the AHR
# fusion infrastructure will populate when it migrates from the
# recorder; the stubs ensure the in-container layout is correct so a
# project's hook scripts can be dropped in without extra setup.
#
# Note: the spec says "real wiring lands when the AHR fusion
# infrastructure migrates from the recorder to use these hooks". This
# Dockerfile establishes the per-agent layout only.
RUN mkdir -p \
    /home/vscode/.claude/hooks \
    /home/vscode/.config/codex/hooks \
    /home/vscode/.config/gemini-cli/hooks \
    /home/vscode/.config/cursor-cli/hooks \
    /home/vscode/.config/opencode/hooks \
    /home/vscode/.config/aider/hooks

COPY --chmod=755 --chown=vscode:vscode hooks/ah-emit-session-moment.sh \
    /home/vscode/.local/bin/ah-emit-session-moment
COPY --chmod=644 --chown=vscode:vscode hooks/README.md \
    /home/vscode/.claude/hooks/README.md
COPY --chmod=644 --chown=vscode:vscode hooks/README.md \
    /home/vscode/.config/codex/hooks/README.md

# ─── 4. Credential bridges ───────────────────────────────────────────────────
# Per spec §"Credential Propagation Framework": ENV pass-through is
# handled at `docker run` time (the SC10 DevcontainerSessionLauncher
# does this); netrc / gh hosts.yml / ssh-agent mounts are arranged
# by devcontainer.json on the consumer side. This Dockerfile only
# pre-creates the destination paths so the bind mounts attach cleanly.
RUN mkdir -p \
    /home/vscode/.config/gh \
    /home/vscode/.ssh

# ─── 5. SC17: MITM CA + trace shim inherited from Layer-2 ───────────────────
# Both the MITM dev CA (/usr/local/share/ca-certificates/ah-mitm-dev.crt
# + /etc/ssl/certs/ca-certificates.crt) and the canonical trace-shim
# location (/usr/local/lib/ah-trace-shim.so) come from the Nix base via
# its install-ah-mitm-ca.sh + install-ah-trace-shim.sh stages. We do
# NOT need to re-run those scripts here — `update-ca-certificates`
# already ran on Layer-2 and the shim path is layer-cache-stable.
#
# If a project image wants a fresher shim than the one in the base
# layer (e.g. a debug build with extra logging), it can re-COPY a
# replacement binary on top of /usr/local/lib/ah-trace-shim.so in its
# own stage — the recorder probes a fixed path, not a checksum.

# ─── 6. Entrypoint inherited from Layer-2 ───────────────────────────────────
# The Nix base already declares tini + ah-container-entrypoint.sh as
# ENTRYPOINT; we do not need to redeclare it. Downstream Layer-3 / Layer-4
# images inherit it identically.
