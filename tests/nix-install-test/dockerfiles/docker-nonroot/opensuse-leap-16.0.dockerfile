# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# openSUSE Leap 16.0 Dockerfile for docker-nonroot mode testing
# Creates non-root user "testuser" with passwordless sudo access

FROM opensuse/leap:16.0

# The default cdn.opensuse.org mirror is unreliable in CI/Docker environments.
# Switch to download.opensuse.org (the official mirror redirector) for stability.
# Must patch both the service index (which regenerates repos) and the repo files.
RUN sed -i 's|cdn.opensuse.org|download.opensuse.org|g' \
        /usr/share/zypp/local/service/openSUSE/repo/repoindex.xml \
        /etc/zypp/repos.d/*.repo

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
