# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Rocky Linux 9 container configured for systemd init.
# For use with: podman run --systemd=always --privileged

FROM rockylinux:9

RUN dnf install -y --allowerasing \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps-ng \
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
    dnf clean all

WORKDIR /
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/sbin/init"]
