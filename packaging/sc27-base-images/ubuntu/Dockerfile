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
# in-VM `agentharborfs-daemon` can mount its FUSE adapter. `iptables`
# is the IMDS firewall's tool (ah-imds-firewall.service); the session
# services refuse to install without one.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        ca-certificates \
        curl \
        fuse3 \
        gnupg \
        iptables \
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

# The session services: the SC27-pinned ah-enroll (602) and agent (605)
# accounts, the sudoers bridge ExecuteAgent uses, the IMDS firewall
# (install-imds-firewall.sh and ah-imds-firewall.service: the instance
# metadata service is rejected for every account but root and ah-enroll,
# and the enrollment agent, which starts the sessions, starts only while
# that guard is active), and the AH systemd units (the enrollment agent, the
# first-boot bootstrap oneshot and, per SC31, the in-VM AgentHarborFS
# daemon), installed and enabled. The same script provisions the AWS
# session base AMI (infra/packer/aws-session-base.pkr.hcl), so the two
# cannot drift apart. The bootstrap oneshot has a
# ConditionPathExists guard so rebooted containers do not redo bootstrap
# work; agentharborfs-daemon orders Before= the enrollment agent so its
# socket exists by the time InVmLocalServices::execute_agent runs.
COPY install-ah-session-services.sh \
     install-imds-firewall.sh \
     ah-imds-firewall.service \
     ah-server-enrollment-agent.service \
     ah-bootstrap-from-carrier.service \
     agentharborfs-daemon.service \
     /tmp/ah-session-services/
RUN AH_INSTALL_AGENTHARBORFS_UNIT=1 \
        bash /tmp/ah-session-services/install-ah-session-services.sh /tmp/ah-session-services \
    && rm -rf /tmp/ah-session-services

# Some environments (Incus, kubernetes) launch this image as a
# container with PID 1 = systemd. Others (docker run) use bash.
# The default CMD is systemd; substrates that need bash override.
CMD ["/usr/sbin/init"]
