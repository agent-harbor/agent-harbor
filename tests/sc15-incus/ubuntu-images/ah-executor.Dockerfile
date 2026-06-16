# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 Family B — `ah-executor` role overlay. Mirror of
# tests/sc15-incus/nixos-configs/ah-executor.nix.

FROM ah-linux-ubuntu-base:dev

# Docker is required for the devcontainer-launcher path used by
# enrolled executors. The systemd unit definition stays in the
# Layer-2 image; this overlay just installs the runtime.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        docker.io \
        iproute2 \
        curl \
    && rm -rf /var/lib/apt/lists/* \
    && systemctl enable docker.service
