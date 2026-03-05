# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Alpine 3.20 Dockerfile for docker-nonroot mode testing
# Creates non-root user "testuser" with passwordless sudo access

FROM alpine:3.20

RUN apk add --no-cache \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps \
        sudo \
        shadow && \
    adduser -D -s /bin/bash testuser && \
    echo "testuser ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/testuser && \
    chmod 0440 /etc/sudoers.d/testuser

USER testuser
WORKDIR /
