# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The local router on a hub replica host: HAProxy on loopback, forwarding to
# whichever node of the hub's PostgreSQL pair is the primary, as Patroni's REST
# health check reports it (specs/Durable-Execution-State-and-HA.md § 10,
# FHA-AREQ2; plan FHA-M6, part of the hub module's replica role).
#
# Why a router: sqlx does not accept libpq's multi-host URLs
# (`host=a,b target_session_attrs=read-write`), so the hub names one endpoint
# and the router moves it. HAProxy polls `GET /primary` on every node's
# Patroni REST API (TLS, verified); only the leader answers 200. When the
# primary changes, the old one is marked down and its connections are cut
# (`on-marked-down shutdown-sessions`), so the hub's pool reconnects and lands
# on the new primary.
#
# The router forwards TCP and does not terminate TLS: the hub's TLS session
# runs end to end to PostgreSQL with `sslmode=verify-full`. The hub connects to
# `serviceName`, which this module resolves to 127.0.0.1, and every database
# node's certificate names `serviceName`, so the hostname check holds whichever
# node answers.
#
# Example:
#
#   services.agent-harbor.hub-database-router = {
#     enable = true;
#     serviceName = "hub-db.example.internal";
#     members = {
#       db-a.address = "10.0.0.11";
#       db-b.address = "10.0.0.12";
#     };
#     tls.caFile = "/run/secrets/hub-db/ca.crt";
#   };
#
# HAProxy's documentation of the settings used:
# https://docs.haproxy.org/3.0/configuration.html#4.2-option%20httpchk and
# https://docs.haproxy.org/3.0/configuration.html#5.2 (server options).

{
  config,
  lib,
  ...
}:

let
  cfg = config.services.agent-harbor.hub-database-router;

  memberType = lib.types.submodule (
    { config, ... }:
    {
      options = {
        address = lib.mkOption {
          type = lib.types.str;
          description = "The node's address, which the router connects to.";
        };
        tlsName = lib.mkOption {
          type = lib.types.str;
          default = config.address;
          defaultText = lib.literalExpression "address";
          example = "db-a.example.internal";
          description = ''
            The DNS name the node's REST API certificate must carry
            (`verifyhost`). HAProxy matches DNS names only, not IP address
            SANs, so set it when `address` is an IP address.
          '';
        };
        port = lib.mkOption {
          type = lib.types.port;
          default = 5432;
          description = "The node's PostgreSQL port.";
        };
        restApiPort = lib.mkOption {
          type = lib.types.port;
          default = 8008;
          description = "The node's Patroni REST API port.";
        };
      };
    }
  );

  serverLine =
    name: m:
    "server ${name} ${m.address}:${toString m.port} check port ${toString m.restApiPort} check-ssl verify required ca-file ${cfg.tls.caFile} check-sni ${m.tlsName} verifyhost ${m.tlsName}";
in
{
  options.services.agent-harbor.hub-database-router = {
    enable = lib.mkEnableOption "the local router to the hub database's primary (HAProxy following Patroni)";

    serviceName = lib.mkOption {
      type = lib.types.str;
      example = "hub-db.example.internal";
      description = ''
        The name the hub connects to. The module maps it to 127.0.0.1 in
        /etc/hosts, and every database node's certificate must name it, so
        that `sslmode=verify-full` holds through the router.
      '';
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 5432;
      description = "The loopback port the router listens on.";
    };

    members = lib.mkOption {
      type = lib.types.attrsOf memberType;
      description = "The database nodes, as in `services.agent-harbor.hub-database.members`.";
    };

    tls.caFile = lib.mkOption {
      type = lib.types.path;
      description = "The CA that signed the nodes' REST API certificates, readable by `haproxy`.";
    };

    checkInterval = lib.mkOption {
      type = lib.types.str;
      default = "2s";
      description = ''
        How often each node's `/primary` is polled. Two failed checks mark a
        node down and two good ones up, so a promotion is followed within
        about two intervals.
      '';
    };

    maxConnections = lib.mkOption {
      type = lib.types.ints.positive;
      default = 1000;
      description = "Concurrent connections the router accepts (the hub's pool plus headroom).";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.members != { };
        message = "services.agent-harbor.hub-database-router.members is empty.";
      }
    ];

    networking.hosts."127.0.0.1" = [ cfg.serviceName ];

    services.haproxy = {
      enable = true;
      config = ''
        global
          maxconn ${toString cfg.maxConnections}

        defaults
          log global
          mode tcp
          retries 2
          timeout connect 4s
          timeout client 30m
          timeout server 30m
          timeout check 3s

        listen hub-database-primary
          bind 127.0.0.1:${toString cfg.port}
          option httpchk GET /primary
          http-check expect status 200
          default-server inter ${cfg.checkInterval} fastinter 1s fall 2 rise 2 on-marked-down shutdown-sessions
          ${lib.concatStringsSep "\n  " (lib.mapAttrsToList serverLine cfg.members)}
      '';
    };
  };
}
