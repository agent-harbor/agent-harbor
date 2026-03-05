# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified openSUSE Leap 16.0 Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM opensuse/leap:16.0

# The default cdn.opensuse.org mirror is unreliable in CI/Docker environments.
# Switch to download.opensuse.org (the official mirror redirector) for stability.
# Must patch both the service index (which regenerates repos) and the repo files.
RUN sed -i 's|cdn.opensuse.org|download.opensuse.org|g' \
        /usr/share/zypp/local/service/openSUSE/repo/repoindex.xml \
        /etc/zypp/repos.d/*.repo

# Exit code 106 = ZYPPER_EXIT_INF_REPOS_SKIPPED (some repos unreachable but install succeeded)
# We treat this as success since the required packages were installed
RUN zypper --non-interactive install \
        bash \
        curl \
        git \
        xz \
        ca-certificates \
        procps; \
    exit_code=$?; \
    if [ $exit_code -eq 0 ] || [ $exit_code -eq 106 ]; then \
        zypper clean --all; \
    else \
        exit $exit_code; \
    fi

WORKDIR /
