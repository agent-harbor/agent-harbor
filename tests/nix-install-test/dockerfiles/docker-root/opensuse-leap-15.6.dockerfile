# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Simplified openSUSE Leap 15.6 Dockerfile for docker-root mode testing.
# Runs as root without non-root user or systemd handling.

FROM opensuse/leap:15.6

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
