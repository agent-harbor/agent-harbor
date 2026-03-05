# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# openSUSE Leap 16.0 container configured for systemd init.
# For use with: podman run --systemd=always --privileged

FROM opensuse/leap:16.0

# The default cdn.opensuse.org mirror is unreliable in CI/Docker environments.
# Switch to download.opensuse.org (the official mirror redirector) for stability.
# Must patch both the service index (which regenerates repos) and the repo files.
RUN sed -i 's|cdn.opensuse.org|download.opensuse.org|g' \
        /usr/share/zypp/local/service/openSUSE/repo/repoindex.xml \
        /etc/zypp/repos.d/*.repo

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
