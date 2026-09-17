# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC27 — Family B base image: ah-linux-ubuntu-base.
#
# Builds an Ubuntu 24.04 OCI image that carries the agent-harbor
# native package (static-musl-linked `ah` binary) installed via the
# repo's standard install script. Both the public APT repo URL and a
# local override (file:///srv/local-apt) are supported via build args.
#
# Build (single arch):
#   docker buildx build \
#     --platform linux/arm64 \
#     -t ghcr.io/agent-harbor/ah-linux-ubuntu-base:arm64 \
#     --load .
#
# Build (multi-arch):
#   docker buildx build \
#     --platform linux/amd64,linux/arm64 \
#     -t ghcr.io/agent-harbor/ah-linux-ubuntu-base:latest \
#     --push .
#
# Offline / test (point at a local APT repo mounted as a volume):
#   docker buildx build \
#     --build-arg INSTALLER_URL=file:///srv/installer/install.sh \
#     --build-arg APT_REPO_URL=file:///srv/local-apt \
#     -t ah-linux-ubuntu-base:local \
#     --load .

FROM ubuntu:24.04

# Standard tooling needed by the install script. systemd is needed
# because the resulting image carries systemd units for the
# enrollment daemon + bootstrap oneshot. SC31 adds `fuse3` so the
# in-VM `agentharborfs-daemon` can mount its FUSE adapter.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        ca-certificates \
        curl \
        fuse3 \
        gnupg \
        systemd \
        systemd-sysv \
        sudo \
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

# These default to the public endpoints. Override with --build-arg
# for offline / test builds. The install.sh entry point switches to
# the native package manager path when --native is given and forwards
# APT_REPO_URL to install-native.sh via an env var.
ARG INSTALLER_URL=https://install.agent-harbor.com/install.sh
ARG APT_REPO_URL=https://apt.agent-harbor.com
ARG SKIP_GPG_CHECK=false

ENV APT_REPO_URL=${APT_REPO_URL} \
    SKIP_GPG_CHECK=${SKIP_GPG_CHECK}

# Install agent-harbor via the standard installer (native path).
# The native path resolves the agent-harbor.deb from APT_REPO_URL,
# which produces a static-musl-linked /usr/bin/ah with no /nix/store
# dependencies.
RUN set -eux; \
    case "${INSTALLER_URL}" in \
      file:///*) \
        installer="${INSTALLER_URL#file://}"; \
        bash "${installer}" --native --yes ;; \
      *) \
        curl -fsSL "${INSTALLER_URL}" | bash -s -- --native --yes ;; \
    esac

# Create the SC27-pinned UIDs/groups: ah-enroll (602) and agent (605).
# The .deb may install these already (depending on packaging policy);
# we run idempotently here so the image is consistent regardless of
# what the package post-install hook did.
RUN set -eux; \
    if ! getent group ah-enroll >/dev/null; then groupadd -g 602 ah-enroll; fi; \
    if ! id ah-enroll >/dev/null 2>&1; then \
        useradd -u 602 -g 602 -d /var/lib/ah -s /usr/sbin/nologin --no-create-home ah-enroll; \
    fi; \
    if ! getent group ah-enroll-admin  >/dev/null; then groupadd ah-enroll-admin; fi; \
    if ! getent group ah-enroll-client >/dev/null; then groupadd ah-enroll-client; fi; \
    usermod -a -G ah-enroll-admin,ah-enroll-client ah-enroll; \
    if ! getent group agent >/dev/null; then groupadd -g 605 agent; fi; \
    if ! id agent >/dev/null 2>&1; then \
        useradd -u 605 -g 605 -d /home/agent -m -s /bin/bash agent; \
    fi; \
    install -d -m 0700 -o ah-enroll -g ah-enroll /var/lib/ah; \
    install -d -m 0700 -o ah-enroll -g ah-enroll /var/lib/ah/enrollment-daemon

# Let the ah-enrollment-daemon service account run only the internal
# drop-privs helper as root; that helper immediately switches to the
# unprivileged agent user before executing codex/claude/etc.
RUN { \
        echo 'Defaults:ah-enroll env_keep += "PATH PWD NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"'; \
        echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/bin/ah --log-file /dev/null server drop-privs-exec *'; \
        echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *'; \
    } >/etc/sudoers.d/ah-enroll-agent \
    && chmod 0440 /etc/sudoers.d/ah-enroll-agent

# Drop in the AH systemd units. We ship our own copies here rather
# than relying on the .deb's units, so the same image works whether
# the package's post-install ran systemctl daemon-reload or not.
# SC31 adds `agentharborfs-daemon.service` for the in-VM AgentHarborFS daemon
# (closes the SC30 in-VM AgentHarborFS gap).
COPY ah-server-enrollment-agent.service /etc/systemd/system/
COPY ah-bootstrap-from-carrier.service /etc/systemd/system/
COPY agentharborfs-daemon.service /etc/systemd/system/

# Enable the long-lived enrollment-agent unit + the first-boot
# bootstrap oneshot + the SC31 in-VM AgentHarborFS daemon. The bootstrap
# oneshot has a ConditionPathExists guard so rebooted containers do
# not redo bootstrap work; agentharborfs-daemon orders Before= the
# enrollment-agent so the socket exists by the time
# InVmLocalServices::execute_agent runs.
RUN systemctl enable ah-server-enrollment-agent.service \
        ah-bootstrap-from-carrier.service \
        agentharborfs-daemon.service

# Some environments (Incus, kubernetes) launch this image as a
# container with PID 1 = systemd. Others (docker run) use bash.
# The default CMD is systemd; substrates that need bash override.
CMD ["/usr/sbin/init"]
