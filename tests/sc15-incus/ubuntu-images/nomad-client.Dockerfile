# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 Family B — `nomad-client` role overlay. Mirror of
# tests/sc15-incus/nixos-configs/nomad-client.nix.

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
    && DEBIAN_FRONTEND=noninteractive apt-get install -y nomad docker.io \
    && rm -rf /var/lib/apt/lists/*

# SC26 fix: the upstream Nomad CPU fingerprint reports 0 MHz on
# every aarch64 kernel today. Pin a sensible default via a drop-in
# config so the client schedules workloads correctly.
RUN mkdir -p /etc/nomad.d \
    && printf 'client { cpu_total_compute = 2000 }\n' > /etc/nomad.d/cpu.hcl
