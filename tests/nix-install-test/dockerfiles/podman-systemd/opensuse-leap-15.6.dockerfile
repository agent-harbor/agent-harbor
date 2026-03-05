# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# openSUSE Leap 15.6 container configured for systemd init.
# For use with: podman run --systemd=always --privileged

FROM opensuse/leap:15.6

RUN zypper --non-interactive install \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps \
        systemd && \
    systemctl mask \
        systemd-remount-fs.service \
        dev-hugepages.mount \
        sys-fs-fuse-connections.mount \
        systemd-logind.service \
        getty.target \
        console-getty.service && \
    mkdir -p /test && \
    zypper clean --all

WORKDIR /
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/sbin/init"]
