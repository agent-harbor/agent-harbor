# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for the `mock-cloud` Incus instance.
#
# Role: serve fake EC2 / GCE / Azure / OCI / Hetzner / DO / OVH /
# OpenStack endpoints so the SC13 cloud adapters can be driven
# end-to-end without real cloud credentials.
#
# Each adapter is pointed at a per-cloud port:
#
#   :4566 — wiremock for EC2 (`https://ec2.us-east-1.amazonaws.com`)
#   :4567 — wiremock for GCE
#   :4568 — wiremock for Azure ARM
#   :4569 — wiremock for OCI
#   :4570 — wiremock for Hetzner
#   :4571 — wiremock for DigitalOcean
#   :4572 — wiremock for OVH
#   :4573 — wiremock for OpenStack (Keystone + Nova)
#
# The mappings + canned responses live in
# `tests/sc15-incus/mock-cloud-mappings/*.json` and are copied to
# `/var/lib/wiremock/<cloud>/mappings/` at instance startup by the
# `cluster.nix` aggregator.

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

  mkWiremock = port: cloud: {
    description = "wiremock for ${cloud} on port ${toString port}";
    after = [ "network.target" ];
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      # wiremock needs a full JRE — `jre_minimal` omits modules it
      # loads at runtime (e.g. `java.util.logging.Logger`), which makes
      # it crash-loop with NoClassDefFoundError.
      ExecStart = "${pkgs.jre}/bin/java -jar ${wiremockJar} --port ${toString port} --root-dir /var/lib/wiremock/${cloud}";
      Restart = "on-failure";
      DynamicUser = true;
      StateDirectory = "wiremock/${cloud}";
    };
  };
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
    wiremock-aws = mkWiremock 4566 "aws";
    wiremock-gcp = mkWiremock 4567 "gcp";
    wiremock-azure = mkWiremock 4568 "azure";
    wiremock-oci = mkWiremock 4569 "oci";
    wiremock-hetzner = mkWiremock 4570 "hetzner";
    wiremock-do = mkWiremock 4571 "digitalocean";
    wiremock-ovh = mkWiremock 4572 "ovh";
    wiremock-openstack = mkWiremock 4573 "openstack";
  };

  systemd.tmpfiles.rules = [
    "d /var/lib/wiremock/aws/mappings           0755 wiremock wiremock -"
    "d /var/lib/wiremock/gcp/mappings           0755 wiremock wiremock -"
    "d /var/lib/wiremock/azure/mappings         0755 wiremock wiremock -"
    "d /var/lib/wiremock/oci/mappings           0755 wiremock wiremock -"
    "d /var/lib/wiremock/hetzner/mappings       0755 wiremock wiremock -"
    "d /var/lib/wiremock/digitalocean/mappings  0755 wiremock wiremock -"
    "d /var/lib/wiremock/ovh/mappings           0755 wiremock wiremock -"
    "d /var/lib/wiremock/openstack/mappings     0755 wiremock wiremock -"
  ];
}
