# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for the `mock-cloud` Incus instance.
#
# Role: serve fake EC2 / GCE / Azure / OCI / Hetzner / DO / OVH /
# OpenStack endpoints so the SC13 cloud adapters can be driven
# end-to-end without real cloud credentials.
#
# Backend per cloud (chosen for fidelity vs. packaging cost — see
# Linux-Build-Host-Required-Work.md §2):
#
#   :4566 — AWS EC2   → Moto (stateful EC2 simulator; nixpkgs python env)
#   :4567 — GCE       → wiremock (templated stub)
#   :4568 — Azure ARM → mock-service-host (stateful; packaged separately)*
#   :4569 — OCI       → wiremock (templated stub)
#   :4570 — Hetzner   → wiremock (templated stub)
#   :4571 — DO        → wiremock (templated stub)
#   :4572 — OVH       → wiremock (templated stub)
#   :4573 — OpenStack → wiremock (Keystone token + Nova; templated stub)
#
# * Azure currently falls back to wiremock until the mock-service-host
#   buildNpmPackage lands; the adapter is pointed at :4568 either way.
#
# Moto is stateful: instances/images persist across calls, so the
# adapter's DescribeImages→RunInstances resolution and the BI1 UserData
# round-trip are simulated realistically. The `moto-aws-seed` oneshot
# registers + tags an `ah-name` AMI so the adapter's base-image
# resolution finds a concrete `ami-…` (a real EC2 API rejects a
# non-`ami-` ImageId, and so does Moto).
#
# wiremock mappings live in `tests/sc15-incus/mock-cloud-mappings/<cloud>/`
# and are copied to `/var/lib/wiremock/<cloud>/mappings/` at instance
# startup by the `cluster.nix` aggregator.

{
  config,
  pkgs,
  lib,
  ...
}:

let
  wiremockJar = pkgs.fetchurl {
    url = "https://repo1.maven.org/maven2/org/wiremock/wiremock-standalone/3.10.0/wiremock-standalone-3.10.0.jar";
    sha256 = "sha256-MnACoA2dXdV4ObCsRPIxBoxiSu5aGmw4bhjnCXQ0Ghk=";
  };

  # Python environment with Moto's server extra (flask + werkzeug).
  # `python3Packages.moto` is library-only; the server is launched via
  # `python -m moto.server`.
  motoEnv = pkgs.python3.withPackages (ps: [
    ps.moto
    ps.flask
    ps.flask-cors
    ps.werkzeug
  ]);

  # Mapping corpora baked into the image from the repo tree. Clouds
  # without a directory here serve no stubs (404) until one is authored.
  mappingsRoot = ../mock-cloud-mappings;
  hasMappings = cloud: builtins.pathExists (mappingsRoot + "/${cloud}");

  mkWiremock = port: cloud: {
    description = "wiremock for ${cloud} on port ${toString port}";
    after = [ "network.target" ];
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      # wiremock needs a full JRE — `jre_minimal` omits modules it
      # loads at runtime (e.g. `java.util.logging.Logger`), which makes
      # it crash-loop with NoClassDefFoundError.
      ExecStart = "${pkgs.jre}/bin/java -jar ${wiremockJar} --port ${toString port} --root-dir /var/lib/wiremock/${cloud}";
      # Seed the baked-in mapping corpus into the (Dynamic-User-owned)
      # StateDirectory before wiremock loads its root-dir.
      ExecStartPre = lib.optional (hasMappings cloud) (
        pkgs.writeShellScript "seed-wiremock-${cloud}" ''
          set -eu
          mkdir -p /var/lib/wiremock/${cloud}/mappings
          ${pkgs.coreutils}/bin/cp -f ${mappingsRoot}/${cloud}/*.json \
            /var/lib/wiremock/${cloud}/mappings/
        ''
      );
      Restart = "on-failure";
      DynamicUser = true;
      StateDirectory = "wiremock/${cloud}";
    };
  };

  # The AH base-image name the adapter resolves by tag (see
  # aws.rs::resolve_base_image — filters DescribeImages on tag-key
  # `ah-name`).
  ahImageName = "agent-harbor-base-x86_64";
in
{
  imports = [ ./common.nix ];

  networking.hostName = "mock-cloud";

  networking.firewall.allowedTCPPorts = [
    22
    4566
    4567
    4568
    4569
    4570
    4571
    4572
    4573
  ];

  systemd.services = {
    # --- AWS: Moto stateful EC2 simulator -------------------------------
    moto-aws = {
      description = "Moto EC2 mock (AWS) on port 4566";
      after = [ "network.target" ];
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        ExecStart = "${motoEnv}/bin/python -m moto.server -p 4566 -H 0.0.0.0";
        Restart = "on-failure";
        DynamicUser = true;
      };
      environment = {
        # Keep Moto deterministic and offline.
        MOTO_PORT = "4566";
      };
    };

    # Register + tag an AH base AMI so the adapter's DescribeImages
    # resolution (tag-key=ah-name) returns a concrete `ami-…`.
    moto-aws-seed = {
      description = "Seed Moto with a tagged AH base AMI";
      after = [ "moto-aws.service" ];
      requires = [ "moto-aws.service" ];
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      path = [ pkgs.curl pkgs.coreutils pkgs.gnugrep pkgs.gnused ];
      script = ''
        set -euo pipefail
        url="http://127.0.0.1:4566/"
        auth="Authorization: AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/ec2/aws4_request"

        # Wait for Moto to accept requests.
        for _ in $(seq 1 30); do
          if curl -sf -o /dev/null -X POST "$url" -H "$auth" \
               --data "Action=DescribeRegions&Version=2016-11-15"; then
            break
          fi
          sleep 1
        done

        # Idempotent: skip if an ah-name image already exists.
        existing="$(curl -s -X POST "$url" -H "$auth" \
          --data "Action=DescribeImages&Version=2016-11-15&Owner.1=self&Filter.1.Name=tag-key&Filter.1.Value.1=ah-name" \
          | grep -oE '<imageId>ami-[0-9a-f]+' | head -n1 || true)"
        if [ -n "$existing" ]; then
          echo "ah-name AMI already present: $existing"
          exit 0
        fi

        ami="$(curl -s -X POST "$url" -H "$auth" \
          --data "Action=RegisterImage&Version=2016-11-15&Name=${ahImageName}&RootDeviceName=/dev/sda1" \
          | grep -oE 'ami-[0-9a-f]+' | head -n1)"
        if [ -z "$ami" ]; then
          echo "RegisterImage returned no AMI id" >&2
          exit 1
        fi
        curl -sf -o /dev/null -X POST "$url" -H "$auth" \
          --data "Action=CreateTags&Version=2016-11-15&ResourceId.1=$ami&Tag.1.Key=ah-name&Tag.1.Value=${ahImageName}&Tag.2.Key=ah-channel&Tag.2.Value=stable"
        echo "seeded AH base AMI: $ami"
      '';
    };

    # --- wiremock-backed clouds ----------------------------------------
    wiremock-gcp = mkWiremock 4567 "gcp";
    wiremock-azure = mkWiremock 4568 "azure";
    wiremock-oci = mkWiremock 4569 "oci";
    wiremock-hetzner = mkWiremock 4570 "hetzner";
    wiremock-do = mkWiremock 4571 "digitalocean";
    wiremock-ovh = mkWiremock 4572 "ovh";
    wiremock-openstack = mkWiremock 4573 "openstack";
  };

  # wiremock dirs are provisioned per-service via `StateDirectory` +
  # `ExecStartPre` (see mkWiremock); no static tmpfiles needed (the
  # services run under DynamicUser).
}
