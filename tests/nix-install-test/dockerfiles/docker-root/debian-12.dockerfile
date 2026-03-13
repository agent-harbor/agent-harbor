# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified Debian 12 (Bookworm) Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM debian:12

RUN apt-get update && \
    apt-get install -y --no-install-recommends \
        bash \
        curl \
        git \
        xz-utils \
        ca-certificates \
        procps && \
    apt-get clean && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /
