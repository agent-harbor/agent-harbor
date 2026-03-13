# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# CentOS Stream 9 Dockerfile for docker-nonroot mode testing
# Creates non-root user "testuser" with passwordless sudo access

FROM quay.io/centos/centos:stream9

RUN dnf install -y --allowerasing \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps-ng \
        sudo && \
    useradd -m -s /bin/bash testuser && \
    echo "testuser ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/testuser && \
    chmod 0440 /etc/sudoers.d/testuser && \
    dnf clean all

USER testuser
WORKDIR /
