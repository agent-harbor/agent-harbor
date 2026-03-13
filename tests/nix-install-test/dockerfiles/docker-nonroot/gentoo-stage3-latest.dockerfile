# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Gentoo Stage3 Dockerfile for docker-nonroot mode testing
# Creates non-root user "testuser" with passwordless sudo access

FROM gentoo/stage3:latest

RUN emerge --sync && \
    emerge --noreplace \
        app-admin/sudo \
        app-arch/xz-utils \
        dev-vcs/git \
        net-misc/curl \
        sys-process/procps && \
    useradd -m -s /bin/bash testuser && \
    echo "testuser ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/testuser && \
    chmod 0440 /etc/sudoers.d/testuser && \
    rm -rf /var/cache/distfiles/* /var/tmp/portage/*

USER testuser
WORKDIR /
