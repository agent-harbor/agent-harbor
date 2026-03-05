# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified Alpine 3.20 Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM alpine:3.20

RUN apk add --no-cache \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps

WORKDIR /
