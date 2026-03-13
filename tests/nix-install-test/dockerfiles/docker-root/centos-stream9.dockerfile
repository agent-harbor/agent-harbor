# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified CentOS Stream 9 Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM quay.io/centos/centos:stream9

RUN dnf install -y --allowerasing \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps-ng && \
    dnf clean all

WORKDIR /
