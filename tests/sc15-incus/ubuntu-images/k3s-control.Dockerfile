# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 Family B — `k3s-control` role overlay. Mirror of
# tests/sc15-incus/nixos-configs/k3s-control.nix.

FROM ah-linux-ubuntu-base:dev

# Install k3s server via the upstream installer.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        curl \
        ca-certificates \
        iproute2 \
    && rm -rf /var/lib/apt/lists/* \
    && curl -fsSL https://get.k3s.io | sh -s - server --write-kubeconfig-mode 644
