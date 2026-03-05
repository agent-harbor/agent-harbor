# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified Arch Linux Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM archlinux:latest

RUN pacman -Syu --noconfirm \
        bash \
        curl \
        git \
        xz \
        ca-certificates-utils \
        procps-ng && \
    pacman -Scc --noconfirm

WORKDIR /
