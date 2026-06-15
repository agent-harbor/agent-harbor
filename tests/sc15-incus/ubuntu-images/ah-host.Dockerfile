# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 Family B — `ah-host` role overlay on top of the Layer-2
# `ah-linux-ubuntu-base` image. Mirror of
# tests/sc15-incus/nixos-configs/ah-host.nix for the Ubuntu path.
#
# Runs `ah server start` on REST :3000 + executor-fleet QUIC :4433.

FROM ah-linux-ubuntu-base:dev

# Allow the SSH harness driver to reach the REST + QUIC ports.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        iproute2 \
        iputils-ping \
        curl \
        jq \
    && rm -rf /var/lib/apt/lists/*

# Persistent storage for AHR uploads + sessions.
RUN install -d -m 0700 -o ah-enroll -g ah-enroll /var/lib/ah/recordings \
                                                 /var/lib/ah/sessions

# ah-server systemd unit.
COPY ah-server.service /etc/systemd/system/
RUN systemctl enable ah-server.service

EXPOSE 22/tcp 3000/tcp 4433/udp
