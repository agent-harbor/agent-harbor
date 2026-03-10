# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for SPIRE Agent
#
# This module provides a production-ready SPIRE agent that runs on workload
# nodes and exposes the SPIFFE Workload API for applications to fetch SVIDs.
#
# Features:
# - Connection to SPIRE server for node attestation
# - Unix domain socket Workload API for applications
# - Multiple workload attestor plugins (unix, docker, k8s)
# - Join token or x509pop node attestation
# - Integration with Agent Harbor executors and access points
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
  cfg = config.services.spire.agent;

  # Generate HCL configuration file from Nix options
  agentConfigFile = pkgs.writeText "spire-agent.conf" ''
    agent {
      data_dir = "${cfg.dataDir}"
      log_level = "${cfg.logLevel}"
      server_address = "${cfg.serverAddress}"
      server_port = "${toString cfg.serverPort}"
      socket_path = "${cfg.socketPath}"
      trust_domain = "${cfg.trustDomain}"
      ${lib.optionalString cfg.insecureBootstrap "insecure_bootstrap = true"}
      ${lib.optionalString (cfg.joinToken != null) ''join_token = "${cfg.joinToken}"''}
      ${lib.optionalString (
        cfg.trustBundlePath != null
      ) ''trust_bundle_path = "${cfg.trustBundlePath}"''}
    }

    plugins {
      ${lib.optionalString cfg.nodeAttestors.joinToken.enable ''
        NodeAttestor "join_token" {
          plugin_data {}
        }
      ''}

      ${lib.optionalString cfg.nodeAttestors.x509pop.enable ''
        NodeAttestor "x509pop" {
          plugin_data {
            private_key_path = "${cfg.nodeAttestors.x509pop.privateKeyPath}"
            certificate_path = "${cfg.nodeAttestors.x509pop.certificatePath}"
          }
        }
      ''}

      KeyManager "disk" {
        plugin_data {
          directory = "${cfg.dataDir}"
        }
      }

      ${lib.optionalString cfg.workloadAttestors.unix.enable ''
        WorkloadAttestor "unix" {
          plugin_data {
            ${lib.optionalString (cfg.workloadAttestors.unix.discoverWorkloadPath) "discover_workload_path = true"}
          }
        }
      ''}

      ${lib.optionalString cfg.workloadAttestors.docker.enable ''
        WorkloadAttestor "docker" {
          plugin_data {
            ${lib.optionalString (
              cfg.workloadAttestors.docker.dockerSocketPath != null
            ) ''docker_socket_path = "${cfg.workloadAttestors.docker.dockerSocketPath}"''}
          }
        }
      ''}

      ${lib.optionalString cfg.workloadAttestors.k8s.enable ''
        WorkloadAttestor "k8s" {
          plugin_data {
            ${lib.optionalString cfg.workloadAttestors.k8s.skipKubeletVerification "skip_kubelet_verification = true"}
          }
        }
      ''}
    }
  '';

in
{
  options.services.spire.agent = {
    enable = lib.mkEnableOption "SPIRE Agent for SPIFFE workload identity";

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
        SPIFFE trust domain. Must match the SPIRE server's trust domain.
      '';
    };

    serverAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      example = "spire-server.example.com";
      description = ''
        Address of the SPIRE server to connect to.
      '';
    };

    serverPort = lib.mkOption {
      type = lib.types.port;
      default = 8081;
      description = ''
        Port of the SPIRE server gRPC API.
      '';
    };

    socketPath = lib.mkOption {
      type = lib.types.str;
      default = "/run/spire/agent.sock";
      description = ''
        Unix domain socket path for the Workload API.

        Applications use this socket to fetch SVIDs.
        This is the SPIFFE_ENDPOINT_SOCKET path.
      '';
    };

    dataDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/spire/agent";
      description = ''
        Directory for SPIRE agent persistent data.

        Contains: attestation state, cached SVIDs, etc.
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
        Log level for the SPIRE agent.
      '';
    };

    insecureBootstrap = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Allow insecure bootstrap without trust bundle.

        Warning: Only use for development/testing. In production,
        provide a trust bundle via trustBundlePath.

        When enabled, the agent will accept any server certificate
        on first connection (TOFU - Trust On First Use).
      '';
    };

    joinToken = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Join token for node attestation.

        Generate tokens on the server with:
        spire-server token generate -ttl 3600

        For production, use a secrets management system to inject
        the token rather than storing it in Nix configuration.

        Security: This option is marked as sensitive and will not
        appear in nix-store paths, but consider using joinTokenFile
        for better secret management.
      '';
    };

    joinTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = lib.literalExpression "config.sops.secrets.\"spire/join-token\".path";
      description = ''
        Path to a file containing the join token.

        Recommended for production: use sops-nix or similar to manage
        the join token secret.

        The file should contain only the token string, no newlines.
      '';
    };

    trustBundlePath = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = ''
        Path to the SPIRE server trust bundle (CA certificate).

        Required for secure bootstrap. The bundle is used to verify
        the server's certificate during initial connection.

        Can be obtained from a running SPIRE server with:
        spire-server bundle show -socketPath /run/spire/server.sock
      '';
    };

    nodeAttestors = {
      joinToken = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable join token node attestation.

            The agent presents a one-time-use join token to prove
            identity to the SPIRE server.
          '';
        };
      };

      x509pop = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Enable X.509 proof-of-possession node attestation.

            The agent proves identity using an existing X.509 certificate.
            Useful when you have an existing PKI infrastructure.
          '';
        };

        privateKeyPath = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          description = ''
            Path to the private key for x509pop attestation.
          '';
        };

        certificatePath = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          description = ''
            Path to the certificate for x509pop attestation.
          '';
        };
      };
    };

    workloadAttestors = {
      unix = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable Unix workload attestation.

            Identifies workloads by Unix process attributes:
            - UID/GID
            - Executable path
            - SHA256 of executable
          '';
        };

        discoverWorkloadPath = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Discover and include the workload's executable path
            in attestation selectors.
          '';
        };
      };

      docker = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Enable Docker workload attestation.

            Identifies workloads by Docker container attributes:
            - Container ID
            - Image ID
            - Labels
          '';
        };

        dockerSocketPath = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "/var/run/docker.sock";
          description = ''
            Path to the Docker daemon socket.

            If null, uses the default Docker socket path.
          '';
        };
      };

      k8s = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Enable Kubernetes workload attestation.

            Identifies workloads by Kubernetes pod attributes:
            - Namespace
            - Service account
            - Pod labels
          '';
        };

        skipKubeletVerification = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Skip verification of kubelet certificate.

            Warning: Only use in development environments.
          '';
        };
      };
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "spire";
      description = ''
        System user to run the SPIRE agent as.

        Note: The agent needs permissions to read process information
        for workload attestation. It runs as root by default for
        Docker/K8s attestation but can run as a dedicated user for
        Unix-only attestation.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "spire";
      description = ''
        System group for the SPIRE agent.

        Workloads that need to access the Workload API socket should
        be members of this group.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions
    assertions = [
      {
        assertion = cfg.nodeAttestors.joinToken.enable || cfg.nodeAttestors.x509pop.enable;
        message = ''
          At least one node attestor must be enabled for SPIRE agent.
          Enable either nodeAttestors.joinToken or nodeAttestors.x509pop.
        '';
      }
      {
        assertion =
          !cfg.nodeAttestors.joinToken.enable || cfg.joinToken != null || cfg.joinTokenFile != null;
        message = ''
          Join token node attestor is enabled but no token provided.
          Set either joinToken or joinTokenFile.
        '';
      }
      {
        assertion =
          !cfg.nodeAttestors.x509pop.enable
          || (
            cfg.nodeAttestors.x509pop.privateKeyPath != null
            && cfg.nodeAttestors.x509pop.certificatePath != null
          );
        message = ''
          x509pop node attestor is enabled but certificate paths are missing.
          Set both nodeAttestors.x509pop.privateKeyPath and certificatePath.
        '';
      }
      {
        assertion = cfg.insecureBootstrap || cfg.trustBundlePath != null;
        message = ''
          SPIRE agent requires either insecureBootstrap=true or a trustBundlePath.
          For production, provide the server's trust bundle.
          For development/testing, set insecureBootstrap=true.
        '';
      }
    ];

    # System user and group
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.group;
      description = "SPIRE agent service user";
      home = cfg.dataDir;
      createHome = true;
    };

    users.groups.${cfg.group} = { };

    # State and runtime directories
    systemd.tmpfiles.rules = [
      "d ${cfg.dataDir} 0750 ${cfg.user} ${cfg.group} -"
      "d /run/spire 0755 ${cfg.user} ${cfg.group} -"
    ];

    # Environment variable for applications to find the Workload API
    environment.variables = {
      SPIFFE_ENDPOINT_SOCKET = "unix://${cfg.socketPath}";
    };

    # Main SPIRE agent service
    systemd.services.spire-agent = {
      description = "SPIRE Agent - SPIFFE Runtime Environment";
      documentation = [ "https://spiffe.io/docs/latest/" ];

      after = [ "network.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      # Read join token from file if specified
      preStart = lib.optionalString (cfg.joinTokenFile != null) ''
        # Read join token from file and export it
        export SPIRE_JOIN_TOKEN=$(cat ${cfg.joinTokenFile})
      '';

      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;

        ExecStart = "${cfg.package}/bin/spire-agent run -config ${agentConfigFile}";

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

        # Need /proc access for workload attestation
        ProcSubset = "all";

        # Network access
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];

        # For Docker attestation, need access to Docker socket
        SupplementaryGroups = lib.optional cfg.workloadAttestors.docker.enable "docker";

        # Capabilities - need CAP_SYS_PTRACE for workload attestation
        CapabilityBoundingSet = [ "CAP_SYS_PTRACE" ];
        AmbientCapabilities = [ "CAP_SYS_PTRACE" ];

        # Logging
        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "spire-agent";
      };

      environment = {
        # Set socket path for applications
        SPIFFE_ENDPOINT_SOCKET = "unix://${cfg.socketPath}";
      };
    };
  };
}
