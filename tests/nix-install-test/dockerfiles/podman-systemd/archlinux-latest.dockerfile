# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Arch Linux container configured for systemd init.
# For use with: podman run --systemd=always --privileged

FROM archlinux:latest

RUN pacman -Syu --noconfirm \
        bash \
        curl \
        git \
        xz \
        ca-certificates-utils \
        procps-ng \
        systemd && \
    systemctl mask \
        systemd-remount-fs.service \
        dev-hugepages.mount \
        sys-fs-fuse-connections.mount \
        systemd-logind.service \
        getty.target \
        console-getty.service && \
    mkdir -p /test && \
    pacman -Scc --noconfirm

WORKDIR /
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/sbin/init"]
