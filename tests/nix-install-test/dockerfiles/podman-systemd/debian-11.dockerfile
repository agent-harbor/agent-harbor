# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Debian 11 (Bullseye) container configured for systemd init.
# For use with: podman run --systemd=always --privileged

FROM debian:11

RUN apt-get update && \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        bash \
        curl \
        git \
        xz-utils \
        ca-certificates \
        procps \
        systemd \
        systemd-resolved && \
    systemctl mask \
        systemd-remount-fs.service \
        dev-hugepages.mount \
        sys-fs-fuse-connections.mount \
        systemd-logind.service \
        getty.target \
        console-getty.service && \
    mkdir -p /test && \
    apt-get clean && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/sbin/init"]
