# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Gentoo Stage3 container configured for systemd init.
# For use with: podman run --systemd=always --privileged

FROM gentoo/stage3:latest

RUN emerge --sync && \
    emerge --noreplace \
        app-arch/xz-utils \
        dev-vcs/git \
        net-misc/curl \
        sys-process/procps \
        sys-apps/systemd && \
    systemctl mask \
        systemd-remount-fs.service \
        dev-hugepages.mount \
        sys-fs-fuse-connections.mount \
        systemd-logind.service \
        getty.target \
        console-getty.service && \
    mkdir -p /test && \
    rm -rf /var/cache/distfiles/* /var/db/repos/gentoo

WORKDIR /
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/sbin/init"]
