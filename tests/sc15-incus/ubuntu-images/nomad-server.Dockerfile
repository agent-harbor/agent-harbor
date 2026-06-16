# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 Family B — `nomad-server` role overlay. Mirror of
# tests/sc15-incus/nixos-configs/nomad-server.nix.

FROM ah-linux-ubuntu-base:dev

RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        curl \
        ca-certificates \
        gpg \
        software-properties-common \
    && curl -fsSL https://apt.releases.hashicorp.com/gpg \
       | gpg --dearmor -o /etc/apt/keyrings/hashicorp.gpg \
    && echo "deb [signed-by=/etc/apt/keyrings/hashicorp.gpg] https://apt.releases.hashicorp.com $(lsb_release -cs) main" \
       > /etc/apt/sources.list.d/hashicorp.list \
    && apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y nomad \
    && rm -rf /var/lib/apt/lists/*

# Server mode systemd unit ships in the nomad package; the harness
# turns it on at bring-up.
