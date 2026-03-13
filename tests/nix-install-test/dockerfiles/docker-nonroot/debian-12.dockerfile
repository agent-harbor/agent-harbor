# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Debian 12 (Bookworm) Dockerfile for docker-nonroot mode testing
# Creates non-root user "testuser" with passwordless sudo access

FROM debian:12

RUN apt-get update && \
    apt-get install -y --no-install-recommends \
        bash \
        curl \
        git \
        xz-utils \
        ca-certificates \
        procps \
        sudo && \
    useradd -m -s /bin/bash testuser && \
    echo "testuser ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/testuser && \
    chmod 0440 /etc/sudoers.d/testuser && \
    apt-get clean && \
    rm -rf /var/lib/apt/lists/*

USER testuser
WORKDIR /
