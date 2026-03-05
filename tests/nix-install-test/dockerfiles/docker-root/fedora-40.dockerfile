# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified Fedora 40 Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM fedora:40

RUN dnf install -y \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps-ng && \
    dnf clean all

WORKDIR /
