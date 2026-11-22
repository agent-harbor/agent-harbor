# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11/SC28 — Layer-2 `agent-harbor-nix-on-ubuntu-base` image (renamed
# from `agent-harbor-nix-base` in SC28; old name kept as a publication
# alias for one release).
#
# **DEPRECATION ALIAS.** This is the SC11 hybrid: Ubuntu 24.04 with
# Nix installed on top. SC28 introduced two cleaner Layer-2 flavours
# that new consumers should prefer:
#   * Family A — `agent-harbor-nixos-devcontainer-base`
#     (pure NixOS rootfs; `packaging/devcontainers/nixos-base/`).
#   * Family B — `agent-harbor-ubuntu-devcontainer-base`
#     (Ubuntu without Nix; `packaging/devcontainers/ubuntu-base/`).
#
# Existing consumers of `agent-harbor-nix-base:latest` continue to
# work — the publication CI tags the new
# `agent-harbor-nix-on-ubuntu-base` image with both names for one
# release window. New recipes should declare `[base].flavor = "nixos"`
# or `"ubuntu"` instead of `"hybrid"`.
#
# Per `specs/Nix-Devcontainer/Devcontainer-Design.md §"Layered
# Images"` item 1: standardize Nix, declare cache mount points, ship
# `ah` + the enrollment-agent supervisor as ENTRYPOINT-recommended.
#
# Layer plan (hybrid):
#   Layer-1 = upstream OCI base (mcr.microsoft.com/devcontainers/base:ubuntu-24.04)
#   Layer-2 = THIS image (nix installed, caches declared, ah baked in)
#   Layer-2.5 = `agent-harbor-agents-base-hybrid` (Nix-installed agentic CLIs)
#   Layer-3 = project image (project devshell warmup, FSKit, etc.)
#   Layer-4 = per-commit starting point (Session-Starting-Points.md)
#
# This Dockerfile can be built directly with `docker build` OR consumed
# by `ah vm build` via packaging/devcontainers/nix-on-ubuntu-base/vm-recipe.toml
# (which materialises the same stage as a `RUN` block when the recipe
# driver dispatches `BaseKind::Devcontainer` via Dockerfile generation).

ARG BASE_IMAGE=mcr.microsoft.com/vscode/devcontainers/base:ubuntu-24.04
FROM ${BASE_IMAGE}

# ─── 1. System dependencies ─────────────────────────────────────────────────
# tini → PID-1 supervisor for the enrollment-agent (SC10 ENTRYPOINT shim).
# xz-utils + curl → Nix installer.
# git, sudo, build-essential, pkg-config → minimum a project devshell needs
#   to bootstrap before `nix develop` itself is available.
# socat, util-linux (setpriv, flock) → the entrypoint's daemon supervision.
RUN apt-get update && apt-get install -y --no-install-recommends \
    curl \
    fuse3 \
    git \
    socat \
    sudo \
    tini \
    util-linux \
    xz-utils \
    ca-certificates \
    build-essential \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

# AgentHarborFS mounts use `allow_other`. Normalize the policy rather than editing a
# distro-specific commented default so rebuilding this layer stays idempotent.
RUN set -eux; \
    touch /etc/fuse.conf; \
    sed -i \
        -e '/^[[:space:]]*user_allow_other[[:space:]]*$/d' \
        -e '/^[[:space:]]*user_allow_other[[:space:]]*#/d' \
        /etc/fuse.conf; \
    printf '%s\n' user_allow_other >>/etc/fuse.conf

# ─── 2. Non-root user (`vscode`) at UID 1000 ────────────────────────────────
# Matches the devcontainers base image convention so bind mounts of the
# host's $HOME work without UID remapping headaches.
RUN if ! id -u vscode > /dev/null 2>&1; then \
        groupadd --gid 1000 vscode && \
        useradd --uid 1000 --gid vscode --shell /bin/bash --create-home vscode && \
        echo 'vscode ALL=(ALL) NOPASSWD:ALL' >> /etc/sudoers; \
    fi

USER vscode
WORKDIR /home/vscode

# ─── 3. Nix (single-user) ───────────────────────────────────────────────────
# Single-user install is preferred in containers — see the rationale in
# `.devcontainer/Dockerfile` (containers already provide process isolation;
# no systemd daemon to manage; faster startup; simpler permissions).
RUN curl -L https://nixos.org/nix/install | sh -s -- --no-daemon

ENV PATH="/home/vscode/.nix-profile/bin:${PATH}"
RUN echo 'source /home/vscode/.nix-profile/etc/profile.d/nix.sh' | \
    sudo tee /etc/profile.d/nix.sh

# ─── 4. Nix configuration ──────────────────────────────────────────────────
# Copy the canonical nix.conf (substituters, parallelism, keep-outputs).
RUN mkdir -p /home/vscode/.config/nix
COPY --chown=vscode:vscode scripts/nix.conf /home/vscode/.config/nix/nix.conf

# Helper utilities mirrored from `.devcontainer/scripts/` so projects
# downstream of this image can reuse them without re-declaring them.
RUN mkdir -p /home/vscode/.local/bin
COPY --chmod=755 --chown=vscode:vscode \
    scripts/setup-nix-substituters.sh /home/vscode/.local/bin/setup-nix-substituters
COPY --chmod=755 --chown=vscode:vscode \
    scripts/sync-cargo-caches.sh /home/vscode/.local/bin/sync-cargo-caches
COPY --chmod=755 --chown=vscode:vscode \
    scripts/efficient-copy.sh /home/vscode/.local/bin/efficient-copy

# Wire the host-store substituter at build time so subsequent stages /
# project images benefit from a pre-populated cache when the operator
# bind-mounts `/nix/store:/nix/host-store:ro`.
RUN /home/vscode/.local/bin/setup-nix-substituters

# ─── 5. Pre-create per-package-manager cache directories ────────────────────
# Per `Devcontainer-Cache-Guidelines.md §"Package Manager Patterns"`:
# these are the canonical paths agent-harbor's devcontainer.json mounts
# as named volumes; creating them at image build time guarantees the
# initial directory structure is preserved when volumes attach (Docker
# named-volume "preserve initial contents" semantics).
RUN mkdir -p \
    /home/vscode/.cargo/bin \
    /home/vscode/.cargo/registry \
    /home/vscode/.cargo/git \
    /home/vscode/.cache \
    /home/vscode/.cache/go-build \
    /home/vscode/.cache/pip \
    /home/vscode/.cache/pnpm \
    /home/vscode/.cache/sccache \
    /home/vscode/.npm \
    /home/vscode/.yarn \
    /home/vscode/go/pkg/mod \
    /home/vscode/.m2 \
    /home/vscode/.gradle

# ─── 6. ah binary install (SC10 carrier entrypoint) ─────────────────────────
# Per SC10 (`scripts/dev-vm/stages/devcontainer-install-ah-daemon.sh`):
# install the `ah` binary so the container can run
# `ah server bootstrap-from-carrier` + `ah server enrollment-agent`
# under tini as PID-1.
#
# The binary itself is layered on by Layer-3 / runtime mount in this base
# image (we deliberately do NOT bake a specific `ah` binary here — the
# project recipe at `.ah/devcontainer-recipe.toml` is the one that copies
# the freshly-built host binary in via `[[stage.host_file]]`). What we DO
# bake here is the tini-wrapped entrypoint shim so downstream images don't
# have to redeclare it.
USER root
COPY --chmod=755 scripts/ah-container-entrypoint.sh /usr/local/bin/ah-container-entrypoint.sh

# The shared entrypoint runs the AgentHarborFS branch provider as `agent`
# with its socket in `ah-enroll-client` (Devcontainer-Design.md
# § Requirements on a devcontainer definition, items 5 and 6), so the
# hybrid provides the same accounts as Family B. `ah` and
# `agentharborfs-daemon` arrive with Layer-3; until then the entrypoint
# refuses to start, naming the missing daemon (item 8).
RUN set -eux; \
    if ! getent group ah-enroll >/dev/null; then groupadd -g 602 ah-enroll; fi; \
    if ! id ah-enroll >/dev/null 2>&1; then \
        useradd -u 602 -g 602 -d /var/lib/ah -s /usr/sbin/nologin --no-create-home ah-enroll; \
    fi; \
    if ! getent group ah-enroll-admin >/dev/null; then groupadd -g 603 ah-enroll-admin; fi; \
    if ! getent group ah-enroll-client >/dev/null; then groupadd -g 604 ah-enroll-client; fi; \
    usermod -a -G ah-enroll-admin,ah-enroll-client ah-enroll; \
    if ! getent group agent >/dev/null; then groupadd -g 605 agent; fi; \
    if ! id agent >/dev/null 2>&1; then \
        useradd -u 605 -g 605 -d /home/agent -m -s /bin/bash agent; \
    fi; \
    usermod -a -G ah-enroll-client agent

# ─── 6a. SC17: MITM dev CA + command-trace shim ─────────────────────────────
# Bake the Agent Harbor MITM dev CA into the guest trust store so the
# in-VM PassthroughRecorder can redirect the agent's HTTPS LLM API calls
# through a local MITM proxy without trust errors. The matching CA
# private key is generated PER SESSION inside the recorder process; only
# the public cert lives in the image. See
# packaging/devcontainers/nix-base/scripts/install-ah-mitm-ca.sh for the
# rationale.
#
# Operator override: pass `--build-arg AH_MITM_CA_PEM_PATH=...` to bake
# your own CA cert instead of the placeholder.
ARG AH_MITM_CA_PEM_PATH=""
COPY --chmod=755 scripts/install-ah-mitm-ca.sh /usr/local/sbin/install-ah-mitm-ca.sh
RUN AH_MITM_CA_PEM_PATH="${AH_MITM_CA_PEM_PATH}" /usr/local/sbin/install-ah-mitm-ca.sh

# Install the command-trace shim at the canonical path the recorder
# probes (LD_PRELOAD=/usr/local/lib/ah-trace-shim.so). Pass
# `--build-arg AH_TRACE_SHIM_PATH=...` to inject a freshly-built shim;
# otherwise the script leaves a SHIM_MISSING marker and the recorder
# degrades to PTY-only recording.
ARG AH_TRACE_SHIM_PATH=""
ARG AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH=""
COPY --chmod=755 scripts/install-ah-trace-shim.sh /usr/local/sbin/install-ah-trace-shim.sh
COPY --chmod=755 scripts/install-agentharborfs-interpose-shim.sh /usr/local/sbin/install-agentharborfs-interpose-shim.sh
RUN AH_TRACE_SHIM_PATH="${AH_TRACE_SHIM_PATH}" /usr/local/sbin/install-ah-trace-shim.sh
RUN AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH="${AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH}" /usr/local/sbin/install-agentharborfs-interpose-shim.sh

USER vscode

# ─── 7. Declared volumes ────────────────────────────────────────────────────
# Per `Devcontainer-Cache-Guidelines.md` + devcontainer.json mounts:
# Nix store + per-package-manager caches. These declarations are advisory
# (Docker `VOLUME` ≠ a hard requirement on consumers), but they preserve
# the build-time directory structure when a named volume is mounted.
VOLUME /nix/store
VOLUME /nix/host-store
VOLUME /home/vscode/.cache
VOLUME /home/vscode/.cargo
VOLUME /home/vscode/.npm
VOLUME /home/vscode/.yarn
VOLUME /home/vscode/.cache/pnpm
VOLUME /home/vscode/.cache/pip
VOLUME /home/vscode/.cache/go-build
VOLUME /home/vscode/go/pkg/mod

# Environment hints for downstream images. These mirror the canonical
# devcontainer.json `containerEnv` block in the design doc.
ENV NIX_CONFIG="experimental-features = nix-command flakes"
ENV ZDOTDIR=/home/vscode/.zsh
ENV AH_CACHE_HOME=/home/vscode/.cache
ENV AH_EXECUTION_ENVIRONMENT=devcontainer
ENV AGENTHARBORFS_INTERPOSE_SOCKET=/tmp/agentharborfs-daemon/agentharborfs.sock

WORKDIR /workspaces

# ─── 8. Entrypoint ──────────────────────────────────────────────────────────
# Per Devcontainer-Design.md §"Layered Images" item 1: a "thin entrypoint
# that sources the project devshell when present". The shim is generic —
# it runs the SC10 `bootstrap-from-carrier` once when the carrier env is
# set, starts the AgentHarborFS branch provider, then runs the given
# command (see the shared script's header).
# No CMD: with no command the entrypoint runs the enrollment agent (carrier
# set), a login shell (on a terminal) or a keep-alive.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ah-container-entrypoint.sh"]
