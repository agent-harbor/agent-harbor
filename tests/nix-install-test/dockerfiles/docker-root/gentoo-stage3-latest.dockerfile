# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified Gentoo Stage3 Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM gentoo/stage3:latest

RUN emerge --sync && \
    emerge --noreplace \
        app-arch/xz-utils \
        dev-vcs/git \
        net-misc/curl \
        sys-process/procps && \
    rm -rf /var/cache/distfiles/*

WORKDIR /
