# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for SPIRE Server
#
# This module provides a production-ready SPIRE server for SPIFFE workload
# identity. It issues X.509 SVIDs to attested workloads for mTLS authentication.
#
# Features:
# - Trust domain configuration
# - Multiple node attestor plugins (join_token, x509pop)
# - SQLite or PostgreSQL datastore backends
# - Declarative registration entry management
# - Integration with Agent Harbor access point and executor identity
#
# See specs/Public/Executor-Enrollment.md for SPIFFE integration details.
# See https://spiffe.io/docs/latest/deploying/spire/ for SPIRE documentation.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.spire.server;

  # Generate HCL configuration file from Nix options
  # SPIRE uses HCL format for configuration
  serverConfigFile = pkgs.writeText "spire-server.conf" ''
    server {
      bind_address = "${cfg.bindAddress}"
      bind_port = "${toString cfg.bindPort}"
      socket_path = "${cfg.socketPath}"
      trust_domain = "${cfg.trustDomain}"
      data_dir = "${cfg.dataDir}"
      log_level = "${cfg.logLevel}"
      ca_key_type = "${cfg.caKeyType}"
      default_x509_svid_ttl = "${cfg.defaultSvidTtl}"
      ca_ttl = "${cfg.caTtl}"
    }

    plugins {
      DataStore "sql" {
        plugin_data {
          database_type = "${cfg.dataStore.type}"
          connection_string = "${cfg.dataStore.connectionString}"
        }
      }

      ${lib.optionalString cfg.nodeAttestors.joinToken.enable ''
        NodeAttestor "join_token" {
          plugin_data {}
        }
      ''}

      ${lib.optionalString cfg.nodeAttestors.x509pop.enable ''
        NodeAttestor "x509pop" {
          plugin_data {
            ca_bundle_path = "${cfg.nodeAttestors.x509pop.caBundlePath}"
          }
        }
      ''}

      KeyManager "${cfg.keyManager.type}" {
        plugin_data {
          ${
            if cfg.keyManager.type == "disk" then
              ''
                keys_path = "${cfg.dataDir}/keys.json"
              ''
            else
              ""
          }
        }
      }
    }
  '';

  # Generate registration entries config for the registration helper
  registrationScript = pkgs.writeShellScript "spire-register-entries" ''
    set -euo pipefail

    SOCKET="${cfg.socketPath}"

    wait_for_server() {
      local max_attempts=30
      local attempt=0
      while [ $attempt -lt $max_attempts ]; do
        if ${pkgs.spire}/bin/spire-server healthcheck -socketPath "$SOCKET" 2>/dev/null; then
          return 0
        fi
        attempt=$((attempt + 1))
        sleep 1
      done
      echo "SPIRE server did not become healthy within 30 seconds"
      return 1
    }

    wait_for_server

    ${lib.concatMapStringsSep "\n" (entry: ''
      echo "Creating registration entry: ${entry.spiffeId}"
      ${pkgs.spire}/bin/spire-server entry create \
        -socketPath "$SOCKET" \
        -parentID "${entry.parentId}" \
        -spiffeID "${entry.spiffeId}" \
        ${lib.concatMapStringsSep " " (s: "-selector \"${s}\"") entry.selectors} \
        ${lib.optionalString (entry.ttl != null) "-ttl ${entry.ttl}"} \
        2>/dev/null || echo "Entry may already exist: ${entry.spiffeId}"
    '') cfg.registrationEntries}

    echo "Registration entries created successfully"
  '';

in
{
  options.services.spire.server = {
    enable = lib.mkEnableOption "SPIRE Server for SPIFFE workload identity";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.spire;
      defaultText = lib.literalExpression "pkgs.spire";
      description = ''
        The SPIRE package to use.
      '';
    };

    trustDomain = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor.local";
      example = "example.org";
      description = ''
        SPIFFE trust domain for this SPIRE server.

        The trust domain is the root of trust for all SPIFFE IDs issued
        by this server. All SVIDs will have the format:
        spiffe://<trust-domain>/<path>

        For production, use a domain you control (e.g., "company.com").
        For development, "agent-harbor.local" is the default.
      '';
    };

    bindAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      example = "0.0.0.0";
      description = ''
        IP address for the SPIRE server to bind to.

        Default: 127.0.0.1 (localhost only).
        Set to 0.0.0.0 to accept connections from other hosts.
      '';
    };

    bindPort = lib.mkOption {
      type = lib.types.port;
      default = 8081;
      description = ''
        TCP port for the SPIRE server gRPC API.

        SPIRE agents connect to this port for node attestation
        and SVID fetching.
      '';
    };

    socketPath = lib.mkOption {
      type = lib.types.str;
      default = "/run/spire/server.sock";
      description = ''
        Unix domain socket path for local administration.

        Used by spire-server CLI commands (entry create, agent list, etc.)
      '';
    };

    dataDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/spire/server";
      description = ''
        Directory for SPIRE server persistent data.

        Contains: SQLite database, CA keys, etc.
      '';
    };

    logLevel = lib.mkOption {
      type = lib.types.enum [
        "DEBUG"
        "INFO"
        "WARN"
        "ERROR"
      ];
      default = "INFO";
      description = ''
        Log level for the SPIRE server.
      '';
    };

    caKeyType = lib.mkOption {
      type = lib.types.enum [
        "rsa-2048"
        "rsa-4096"
        "ec-p256"
        "ec-p384"
      ];
      default = "ec-p256";
      description = ''
        Key type for the SPIRE CA.

        ec-p256 (default) provides good security with fast operations.
        rsa-4096 for maximum compatibility with legacy systems.
      '';
    };

    defaultSvidTtl = lib.mkOption {
      type = lib.types.str;
      default = "1h";
      example = "4h";
      description = ''
        Default TTL for X.509 SVIDs issued to workloads.

        Short TTLs (1h default) limit blast radius of compromised keys.
        SVIDs are automatically rotated before expiry.
      '';
    };

    caTtl = lib.mkOption {
      type = lib.types.str;
      default = "24h";
      example = "168h";
      description = ''
        TTL for the intermediate CA certificate.

        Should be longer than defaultSvidTtl to allow SVID rotation.
      '';
    };

    dataStore = {
      type = lib.mkOption {
        type = lib.types.enum [
          "sqlite3"
          "postgres"
        ];
        default = "sqlite3";
        description = ''
          Datastore backend for SPIRE server.

          sqlite3: Simple, no external dependencies. Good for single-server.
          postgres: Required for HA deployments with multiple SPIRE servers.
        '';
      };

      connectionString = lib.mkOption {
        type = lib.types.str;
        default = "${cfg.dataDir}/datastore.sqlite3";
        example = "postgres://spire:password@localhost:5432/spire?sslmode=disable";
        description = ''
          Connection string for the datastore.

          For sqlite3: path to the SQLite database file.
          For postgres: PostgreSQL connection URI.
        '';
      };
    };

    keyManager = {
      type = lib.mkOption {
        type = lib.types.enum [
          "disk"
          "memory"
        ];
        default = "disk";
        description = ''
          Key manager plugin for CA key storage.

          disk: Keys persisted to disk (survives restarts).
          memory: Keys in memory only (lost on restart, for testing).
        '';
      };
    };

    nodeAttestors = {
      joinToken = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable join token node attestation.

            Join tokens are one-time-use tokens for agent registration.
            Simple to use but requires secure token distribution.

            Generate tokens with: spire-server token generate -ttl 3600
          '';
        };
      };

      x509pop = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Enable X.509 proof-of-possession node attestation.

            Agents prove identity using existing X.509 certificates.
            Useful when you have an existing PKI infrastructure.
          '';
        };

        caBundlePath = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          description = ''
            Path to CA bundle for validating agent certificates.

            Required when x509pop is enabled.
          '';
        };
      };
    };

    registrationEntries = lib.mkOption {
      type = lib.types.listOf (
        lib.types.submodule {
          options = {
            parentId = lib.mkOption {
              type = lib.types.str;
              example = "spiffe://example.org/spire/agent/join_token/abcd1234";
              description = ''
                Parent SPIFFE ID for this entry.

                Usually the SPIFFE ID of the SPIRE agent that will
                attest workloads for this entry.

                For entries attested by any agent, use a pattern with
                the agent's join_token or other attestor path.
              '';
            };

            spiffeId = lib.mkOption {
              type = lib.types.str;
              example = "spiffe://example.org/ah/agent/executor-1";
              description = ''
                SPIFFE ID to assign to matching workloads.
              '';
            };

            selectors = lib.mkOption {
              type = lib.types.listOf lib.types.str;
              default = [ ];
              example = [
                "unix:uid:1000"
                "unix:gid:1000"
              ];
              description = ''
                Workload selectors for this entry.

                Selectors identify which processes receive this SPIFFE ID.
                Common selectors:
                - unix:uid:1000 - Match by Unix UID
                - unix:gid:1000 - Match by Unix GID
                - unix:path:/usr/bin/foo - Match by executable path
                - docker:label:app:myapp - Match Docker containers by label
                - k8s:pod-label:app:myapp - Match Kubernetes pods by label
              '';
            };

            ttl = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              example = "2h";
              description = ''
                Custom TTL for SVIDs issued under this entry.

                If null, uses the server's defaultSvidTtl.
              '';
            };
          };
        }
      );
      default = [ ];
      example = lib.literalExpression ''
        [
          {
            parentId = "spiffe://example.org/spire/agent/join_token/\$AGENT_ID";
            spiffeId = "spiffe://example.org/ah/serve";
            selectors = [ "unix:user:agent-harbor" ];
          }
          {
            parentId = "spiffe://example.org/spire/agent/join_token/\$AGENT_ID";
            spiffeId = "spiffe://example.org/ah/agent/executor";
            selectors = [ "unix:user:executor" ];
          }
        ]
      '';
      description = ''
        Declarative SPIFFE registration entries.

        Registration entries map workload selectors (Unix UID, Docker labels,
        Kubernetes pod labels, etc.) to SPIFFE IDs.

        Entries are created on service start and updated on restarts.
        Use spire-server entry list to view current entries.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "spire";
      description = ''
        System user to run the SPIRE server as.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "spire";
      description = ''
        System group for the SPIRE server.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions
    assertions = [
      {
        assertion = cfg.nodeAttestors.joinToken.enable || cfg.nodeAttestors.x509pop.enable;
        message = ''
          At least one node attestor must be enabled for SPIRE server.
          Enable either nodeAttestors.joinToken or nodeAttestors.x509pop.
        '';
      }
      {
        assertion = !cfg.nodeAttestors.x509pop.enable || cfg.nodeAttestors.x509pop.caBundlePath != null;
        message = ''
          x509pop node attestor is enabled but caBundlePath is not set.
          Provide the CA bundle path for validating agent certificates.
        '';
      }
    ];

    # System user and group
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.group;
      description = "SPIRE server service user";
      home = cfg.dataDir;
      createHome = true;
    };

    users.groups.${cfg.group} = { };

    # State and runtime directories
    systemd.tmpfiles.rules = [
      "d ${cfg.dataDir} 0750 ${cfg.user} ${cfg.group} -"
      "d /run/spire 0755 ${cfg.user} ${cfg.group} -"
    ];

    # Main SPIRE server service
    systemd.services.spire-server = {
      description = "SPIRE Server - SPIFFE Runtime Environment";
      documentation = [ "https://spiffe.io/docs/latest/" ];

      after = [
        "network.target"
      ]
      ++ lib.optional (cfg.dataStore.type == "postgres") "postgresql.service";
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;

        ExecStart = "${cfg.package}/bin/spire-server run -config ${serverConfigFile}";

        # Restart policy
        Restart = "always";
        RestartSec = 5;

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;

        # Filesystem access
        ReadWritePaths = [
          cfg.dataDir
          "/run/spire"
        ];

        # Network access
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];

        # Capabilities
        CapabilityBoundingSet = "";
        AmbientCapabilities = "";

        # Logging
        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "spire-server";
      };
    };

    # Registration entry creation service (runs after server is healthy)
    systemd.services.spire-server-register = lib.mkIf (cfg.registrationEntries != [ ]) {
      description = "SPIRE Server Registration Entry Creation";
      documentation = [ "https://spiffe.io/docs/latest/" ];

      after = [ "spire-server.service" ];
      requires = [ "spire-server.service" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "oneshot";
        User = cfg.user;
        Group = cfg.group;
        ExecStart = registrationScript;
        RemainAfterExit = true;
      };
    };
  };
}
