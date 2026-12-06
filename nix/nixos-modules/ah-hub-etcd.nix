# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# One member of the etcd cluster that Patroni uses as its distributed
# configuration store, for the hub's PostgreSQL pair
# (specs/Durable-Execution-State-and-HA.md § 10, FHA-AREQ2; plan FHA-M6).
#
# A quorum needs three members: one on each database host and a witness on a
# third host, which runs this module alone. Every member talks TLS, to its peers
# and to its clients, and requires a client certificate from both
# (`clientCertAuth`, `peerClientCertAuth`): the cluster state decides which
# PostgreSQL node is the primary, so nothing without a certificate the
# deployment's CA signed may read or write it.
#
# Example (all names and addresses are the deployment's):
#
#   services.agent-harbor.hub-etcd = {
#     enable = true;
#     name = "db-a";
#     address = "db-a.example.internal";
#     members = {
#       db-a = "db-a.example.internal";
#       db-b = "db-b.example.internal";
#       witness = "witness.example.internal";
#     };
#     tls = {
#       caFile = "/run/secrets/hub-db/ca.crt";
#       certFile = "/run/secrets/hub-db/etcd.crt";  # SAN: the member's address
#       keyFile = "/run/secrets/hub-db/etcd.key";   # readable by `etcd`
#     };
#   };
#
# The certificate serves both the client and the peer listeners, so it carries
# both the serverAuth and clientAuth extended key usages.
#
# etcd's own documentation of these settings:
# https://etcd.io/docs/v3.6/op-guide/configuration/ and
# https://etcd.io/docs/v3.6/op-guide/security/

{
  config,
  lib,
  ...
}:

let
  cfg = config.services.agent-harbor.hub-etcd;

  peerUrl = host: "https://${host}:${toString cfg.peerPort}";
  clientUrl = host: "https://${host}:${toString cfg.clientPort}";
in
{
  options.services.agent-harbor.hub-etcd = {
    enable = lib.mkEnableOption "an etcd member of the hub database's Patroni cluster store";

    name = lib.mkOption {
      type = lib.types.str;
      example = "db-a";
      description = "This member's name. It must be a key of `members`.";
    };

    address = lib.mkOption {
      type = lib.types.str;
      example = "db-a.example.internal";
      description = ''
        The host name or IP address this member listens on and advertises to
        its peers and clients. The member's certificate must name it.
      '';
    };

    members = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      example = {
        db-a = "db-a.example.internal";
        db-b = "db-b.example.internal";
        witness = "witness.example.internal";
      };
      description = ''
        Every member of the cluster, this one included: name to address. Three
        members tolerate the loss of one; two tolerate none, so the module
        refuses fewer than three.
      '';
    };

    clientPort = lib.mkOption {
      type = lib.types.port;
      default = 2379;
      description = "The client port (Patroni connects here).";
    };

    peerPort = lib.mkOption {
      type = lib.types.port;
      default = 2380;
      description = "The peer port.";
    };

    clusterToken = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-hub-database";
      description = ''
        The initial cluster token. Give each etcd cluster on one network its
        own, so that members of two clusters can never join each other.
      '';
    };

    tls = {
      caFile = lib.mkOption {
        type = lib.types.path;
        description = "The CA that signs every member's and every client's certificate.";
      };
      certFile = lib.mkOption {
        type = lib.types.path;
        description = ''
          This member's certificate, for both the client and the peer listener
          (serverAuth and clientAuth), naming `address`.
        '';
      };
      keyFile = lib.mkOption {
        type = lib.types.path;
        description = "This member's private key, readable by the `etcd` user. Delivered by the deployment, never in the Nix store.";
      };
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Open the client and peer ports. Restrict them to the database and
        witness hosts with the deployment's own firewall rules when the
        network is shared.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = builtins.length (builtins.attrNames cfg.members) >= 3;
        message = "services.agent-harbor.hub-etcd.members: a quorum that survives the loss of one member needs at least three members (both database hosts and a witness).";
      }
      {
        assertion = cfg.members ? ${cfg.name};
        message = "services.agent-harbor.hub-etcd.name (${cfg.name}) is not a key of services.agent-harbor.hub-etcd.members.";
      }
      {
        assertion = (cfg.members.${cfg.name} or cfg.address) == cfg.address;
        message = "services.agent-harbor.hub-etcd: members.${cfg.name} must equal address.";
      }
    ];

    services.etcd = {
      enable = true;
      inherit (cfg) name;
      listenClientUrls = [ (clientUrl cfg.address) ];
      advertiseClientUrls = [ (clientUrl cfg.address) ];
      listenPeerUrls = [ (peerUrl cfg.address) ];
      initialAdvertisePeerUrls = [ (peerUrl cfg.address) ];
      initialCluster = lib.mapAttrsToList (n: host: "${n}=${peerUrl host}") cfg.members;
      initialClusterState = "new";
      initialClusterToken = cfg.clusterToken;

      # TLS on both listeners, and a certificate required of every client and
      # every peer.
      trustedCaFile = cfg.tls.caFile;
      certFile = cfg.tls.certFile;
      keyFile = cfg.tls.keyFile;
      clientCertAuth = true;
      peerTrustedCaFile = cfg.tls.caFile;
      peerCertFile = cfg.tls.certFile;
      peerKeyFile = cfg.tls.keyFile;
      peerClientCertAuth = true;
    };

    networking.firewall.allowedTCPPorts = lib.mkIf cfg.openFirewall [
      cfg.clientPort
      cfg.peerPort
    ];
  };
}
