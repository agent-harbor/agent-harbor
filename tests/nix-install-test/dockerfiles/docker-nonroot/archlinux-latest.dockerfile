# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Arch Linux Dockerfile for docker-nonroot mode testing
# Creates non-root user "testuser" with passwordless sudo access

FROM archlinux:latest

RUN pacman -Syu --noconfirm \
        bash \
        curl \
        git \
        xz \
        ca-certificates-utils \
        procps-ng \
        sudo && \
    useradd -m -s /bin/bash testuser && \
    echo "testuser ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/testuser && \
    chmod 0440 /etc/sudoers.d/testuser && \
    pacman -Scc --noconfirm

USER testuser
WORKDIR /
