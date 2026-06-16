# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 Family B — `mock-cloud` role overlay. Mirror of
# tests/sc15-incus/nixos-configs/mock-cloud.nix.
#
# Hosts wiremock + minio for the AWS/GCP/Hetzner mock-cloud
# scenarios.

FROM ah-linux-ubuntu-base:dev

RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y \
        curl \
        ca-certificates \
        openjdk-21-jre-headless \
    && rm -rf /var/lib/apt/lists/* \
    && curl -fsSL \
       https://repo1.maven.org/maven2/org/wiremock/wiremock-standalone/3.9.1/wiremock-standalone-3.9.1.jar \
       -o /opt/wiremock-standalone.jar
