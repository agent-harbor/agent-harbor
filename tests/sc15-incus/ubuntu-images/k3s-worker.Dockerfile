# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 Family B — `k3s-worker` role overlay. Mirror of
# tests/sc15-incus/nixos-configs/k3s-worker.nix.
#
# The harness injects K3S_URL + K3S_TOKEN via incus exec at
# bring-up time; the agent installer below picks them up from env.

FROM ah-linux-ubuntu-base:dev

RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        curl \
        ca-certificates \
        iproute2 \
    && rm -rf /var/lib/apt/lists/*

# Agent install happens at boot (k3s-agent expects K3S_URL/TOKEN).
COPY install-k3s-agent.sh /usr/local/bin/install-k3s-agent.sh
RUN chmod +x /usr/local/bin/install-k3s-agent.sh
