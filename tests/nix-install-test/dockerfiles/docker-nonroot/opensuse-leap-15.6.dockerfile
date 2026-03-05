# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# openSUSE Leap 15.6 Dockerfile for docker-nonroot mode testing
# Creates non-root user "testuser" with passwordless sudo access

FROM opensuse/leap:15.6

RUN zypper refresh && \
    zypper install -y \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps \
        sudo \
        shadow && \
    useradd -m -s /bin/bash testuser && \
    echo "testuser ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/testuser && \
    chmod 0440 /etc/sudoers.d/testuser && \
    zypper clean --all

USER testuser
WORKDIR /
