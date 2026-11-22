# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 — Family B devcontainer Layer-2 base: `agent-harbor-ubuntu-devcontainer-base`.
#
# This is the devcontainer analogue of SC27's `ah-linux-ubuntu-base` VM
# image: it carries the static-musl-linked `ah` binary obtained by
# running the standard `install/install.sh` installer in `--native`
# mode. No Nix is installed (intentional — distinct from the SC11
# `nix-on-ubuntu-base` hybrid).
#
# Build (single-arch, loads into local docker):
#   docker buildx build \
#     --platform linux/arm64 \
#     -t agent-harbor-ubuntu-devcontainer-base:dev-arm64 \
#     --load .
#
# Build (multi-arch, push to registry):
#   docker buildx build \
#     --platform linux/amd64,linux/arm64 \
#     -t ghcr.io/agent-harbor/agent-harbor-ubuntu-devcontainer-base:latest \
#     --push .
#
# Offline / test (point at a local APT repo mounted as a bind-mount):
#   docker buildx build \
#     --build-arg INSTALLER_URL=file:///srv/installer/install.sh \
#     --build-arg APT_REPO_URL=file:///srv/local-apt \
#     --build-arg SKIP_GPG_CHECK=true \
#     -t agent-harbor-ubuntu-devcontainer-base:local \
#     --load .
#
# Layer plan:
#   Layer-1 = mcr.microsoft.com/vscode/devcontainers/base:ubuntu-24.04
#   Layer-2 = THIS image (Ubuntu + static-musl `ah` from apt.agent-harbor.com)
#   Layer-2.5 = agent-harbor-agents-base (Dockerfile.ubuntu variant)
#   Layer-3 = project image (.devcontainer/Dockerfile with BASE_FLAVOR=ubuntu)

ARG BASE_IMAGE=mcr.microsoft.com/vscode/devcontainers/base:ubuntu-24.04
FROM ${BASE_IMAGE}

# ─── 1. System dependencies the installer + entrypoint need ─────────────────
# tini → PID-1 supervisor for the enrollment-agent (SC10 ENTRYPOINT shim).
# curl, ca-certificates, gnupg → install.sh fetches GPG key + installer.
# sudo → install.sh runs `sudo apt-get install` even when invoked as root.
# fuse3 → SC31, the FUSE userland, used only by a launch that names
#         `agentharborfs-fuse` (Devcontainer-Design.md § Requirements on a
#         devcontainer definition, item 8).
# git → required tool (item 8).
# socat, util-linux (setpriv, flock) → the entrypoint's daemon supervision.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        fuse3 \
        git \
        gnupg \
        socat \
        sudo \
        tini \
        util-linux \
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

# ─── 2. Override knobs ──────────────────────────────────────────────────────
# Defaults to the public endpoints. Override with `--build-arg` for offline /
# test builds. install.sh switches to the native package manager path when
# `--native` is given and forwards APT_REPO_URL to install-native.sh.
ARG INSTALLER_URL=https://install.agent-harbor.com/install.sh
ARG APT_REPO_URL=https://apt.agent-harbor.com
ARG SKIP_GPG_CHECK=false

ENV APT_REPO_URL=${APT_REPO_URL} \
    SKIP_GPG_CHECK=${SKIP_GPG_CHECK}

# ─── 3. Install agent-harbor via the standard installer (native path) ──────
# The native path resolves the agent-harbor.deb from APT_REPO_URL, which
# produces a static-musl-linked /usr/bin/ah with no /nix/store dependencies.
# We support both `https://...` and `file://...` URLs so an offline test
# bind-mount of the install script + APT repo works without code changes.
RUN set -eux; \
    case "${INSTALLER_URL}" in \
      file:///*) \
        installer="${INSTALLER_URL#file://}"; \
        bash "${installer}" --native --yes ;; \
      *) \
        curl -fsSL "${INSTALLER_URL}" | bash -s -- --native --yes ;; \
    esac

# ─── 4. SC27-pinned UIDs/groups: ah-enroll (602) and agent (605) ───────────
# The .deb may install these already (depending on packaging policy); we run
# idempotently here so the image is consistent regardless of what the
# package post-install hook did. Mirrors the SC27 Family B Dockerfile under
# packaging/sc27-base-images/ubuntu/.
RUN set -eux; \
    if ! getent group ah-enroll >/dev/null; then groupadd -g 602 ah-enroll; fi; \
    if ! id ah-enroll >/dev/null 2>&1; then \
        useradd -u 602 -g 602 -d /var/lib/ah -s /usr/sbin/nologin --no-create-home ah-enroll; \
    fi; \
    if ! getent group ah-enroll-admin  >/dev/null; then groupadd ah-enroll-admin; fi; \
    if ! getent group ah-enroll-client >/dev/null; then groupadd ah-enroll-client; fi; \
    usermod -a -G ah-enroll-admin,ah-enroll-client ah-enroll; \
    # The upstream devcontainer base ships a `ubuntu` user at UID 1000; SC28
    # adds the AH `agent` system user at the canonical SC27 UID 605 alongside
    # so downstream substrates have a stable target.
    if ! getent group agent >/dev/null; then groupadd -g 605 agent; fi; \
    if ! id agent >/dev/null 2>&1; then \
        useradd -u 605 -g 605 -d /home/agent -m -s /bin/bash agent; \
    fi; \
    # The AgentHarborFS daemon runs as agent with its socket in this group
    # (Devcontainer-Design.md § Requirements on a devcontainer definition,
    # item 5), so agent must be a member to give the socket to it.
    usermod -a -G ah-enroll-client agent; \
    install -d -m 0700 -o ah-enroll -g ah-enroll /var/lib/ah; \
    install -d -m 0700 -o ah-enroll -g ah-enroll /var/lib/ah/enrollment-daemon

# Devcontainers normally grant the non-root remote user passwordless
# sudo. Agent Harbor's filesystem snapshot helpers also need a sudo
# path in development containers, so keep the SC28 `agent` user aligned
# with that convention.
RUN echo 'agent ALL=(root) NOPASSWD: ALL' >/etc/sudoers.d/agent \
    && chmod 0440 /etc/sudoers.d/agent

# The enrollment daemon runs as ah-enroll. It may only elevate to run
# Agent Harbor's internal privilege-drop helper, which immediately
# switches to the unprivileged agent user before spawning third-party
# coding agents.
RUN { \
        echo 'Defaults:ah-enroll env_keep += "PATH PWD NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"'; \
        echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/bin/ah --log-file /dev/null server drop-privs-exec *'; \
        echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *'; \
    } >/etc/sudoers.d/ah-enroll-agent \
    && chmod 0440 /etc/sudoers.d/ah-enroll-agent

# ─── 5. SC17 MITM dev CA + command-trace shim ──────────────────────────────
# Same shape as the SC11 nix-on-ubuntu-base hybrid: bake the MITM dev CA
# placeholder into the system trust store + install the trace shim at the
# canonical probe path. Operator overrides:
#   --build-arg AH_MITM_CA_PEM_PATH=/path/to/ca.pem
#   --build-arg AH_TRACE_SHIM_PATH=/path/to/libah_command_trace_shim.so
#   --build-arg AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH=/path/to/libagentharborfs_interpose_shim.so
ARG AH_MITM_CA_PEM_PATH=""
ARG AH_TRACE_SHIM_PATH=""
ARG AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH=""
COPY --chmod=755 scripts/install-ah-mitm-ca.sh /usr/local/sbin/install-ah-mitm-ca.sh
COPY --chmod=755 scripts/install-ah-trace-shim.sh /usr/local/sbin/install-ah-trace-shim.sh
COPY --chmod=755 scripts/install-agentharborfs-interpose-shim.sh /usr/local/sbin/install-agentharborfs-interpose-shim.sh
RUN AH_MITM_CA_PEM_PATH="${AH_MITM_CA_PEM_PATH}" /usr/local/sbin/install-ah-mitm-ca.sh
RUN AH_TRACE_SHIM_PATH="${AH_TRACE_SHIM_PATH}" /usr/local/sbin/install-ah-trace-shim.sh
RUN AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH="${AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH}" /usr/local/sbin/install-agentharborfs-interpose-shim.sh

# ─── 6. ah-container-entrypoint (tini-wrapped) ─────────────────────────────
# The shared entrypoint of every devcontainer base image (a byte-identical
# copy of packaging/devcontainers/shared/ah-container-entrypoint.sh), so the
# Layer-2.5 / Layer-3 images inherit it without redeclaring.
COPY --chmod=755 scripts/ah-container-entrypoint.sh /usr/local/bin/ah-container-entrypoint.sh

# ─── 7. Pre-create per-package-manager cache directories ────────────────────
# Match the layout the SC11 nix-on-ubuntu-base creates so downstream
# devcontainer.json named-volume mounts attach cleanly regardless of which
# Layer-2 flavor is in use. We pre-create the `agent` user's caches in
# addition to vscode's so both default users work.
RUN mkdir -p \
    /home/agent/.cargo/bin \
    /home/agent/.cargo/registry \
    /home/agent/.cargo/git \
    /home/agent/.cache \
    /home/agent/.cache/go-build \
    /home/agent/.cache/pip \
    /home/agent/.cache/pnpm \
    /home/agent/.cache/sccache \
    /home/agent/.npm \
    /home/agent/.yarn \
    /home/agent/go/pkg/mod \
    && chown -R agent:agent /home/agent

# ─── 8. Declared volumes (advisory) ─────────────────────────────────────────
# Per Devcontainer-Cache-Guidelines.md: these are the canonical paths the
# devcontainer.json mounts as named volumes. Declaring them at image build
# time preserves the build-time directory structure when a named volume
# attaches.
VOLUME /home/agent/.cache
VOLUME /home/agent/.cargo
VOLUME /home/agent/.npm
VOLUME /home/agent/.yarn
VOLUME /home/agent/.cache/pnpm
VOLUME /home/agent/.cache/pip
VOLUME /home/agent/.cache/go-build
VOLUME /home/agent/go/pkg/mod

ENV AH_CACHE_HOME=/home/agent/.cache \
    AH_FLAVOR=ubuntu \
    AH_EXECUTION_ENVIRONMENT=devcontainer \
    AGENTHARBORFS_INTERPOSE_SOCKET=/tmp/agentharborfs-daemon/agentharborfs.sock

WORKDIR /workspaces

# ─── 9. Entrypoint ──────────────────────────────────────────────────────────
# tini as PID 1 wrapping the shared entrypoint
# (packaging/devcontainers/shared/ah-container-entrypoint.sh): it starts the
# AgentHarborFS branch provider as `agent`, then runs the given command, or
# with none the enrollment agent (carrier set), a login shell (terminal) or a
# keep-alive. There is no CMD, so "no command" reaches the entrypoint.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ah-container-entrypoint.sh"]
