# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Example NixOS configuration for Agent Harbor with SPIRE identity
#
# This configuration sets up a complete SPIRE infrastructure with
# automatic SVID provisioning for Agent Harbor components.
#
# Usage:
#   1. Import this file in your NixOS configuration
#   2. Customize the trust domain and registration entries
#   3. Deploy with nixos-rebuild
#
# See the SPIFFE Deployment Guide for detailed documentation:
#   apps/docs.agent-harbor.com/app/guides/workflows/enrollment/enrollment-spiffe/page.mdx

{
  config,
  pkgs,
  lib,
  ...
}:

let
  # Trust domain for your organization
  # Production: use your organization's domain (e.g., "mycompany.com")
  # Development: use a local domain (e.g., "dev.local")
  trustDomain = "agent-harbor.local";

  # SPIRE server bind address
  # For single-node: "127.0.0.1"
  # For multi-node: "0.0.0.0"
  spireServerBind = "127.0.0.1";

in
{
  # Import Agent Harbor NixOS modules
  # Adjust path to match your Agent Harbor installation
  imports = [
    # Path to Agent Harbor NixOS modules
    # /path/to/agent-harbor/nix/nixos-modules
  ];

  # ==========================================================================
  # SPIRE Server Configuration
  # ==========================================================================
  services.spire.server = {
    enable = true;
    package = pkgs.spire;

    # Trust domain - must be consistent across all SPIRE components
    inherit trustDomain;

    # Server bind configuration
    bindAddress = spireServerBind;
    bindPort = 8081;
    socketPath = "/run/spire/server.sock";

    # Data storage
    dataDir = "/var/lib/spire/server";
    dataStore = {
      type = "sqlite3";
      connectionString = "/var/lib/spire/server/datastore.sqlite3";
    };

    # Logging
    logLevel = "INFO"; # Use "DEBUG" for troubleshooting

    # CA configuration
    caKeyType = "ec-p256"; # P-256 elliptic curve (recommended)
    caTtl = "168h"; # 7 days
    defaultSvidTtl = "1h"; # 1 hour (short-lived for security)

    # Key management
    keyManager.type = "disk";

    # Node attestation - how agents prove their identity to the server
    nodeAttestors = {
      # Join token attestation (simple, good for testing and small deployments)
      joinToken.enable = true;

      # For production, consider:
      # x509pop.enable = true;  # X.509 proof-of-possession
    };

    # Declarative registration entries
    # These define which workloads can receive SVIDs
    registrationEntries = [
      # Access point server identity
      # Allows the access point to receive spiffe://trustDomain/ah/serve
      {
        parentId = "spiffe://${trustDomain}/spire/agent/join_token/main-agent";
        spiffeId = "spiffe://${trustDomain}/ah/serve";
        selectors = [
          "unix:user:agent-harbor" # Process must run as agent-harbor user
        ];
      }

      # Executor identity template
      # Add one entry per executor, or use a wildcard selector
      {
        parentId = "spiffe://${trustDomain}/spire/agent/join_token/main-agent";
        spiffeId = "spiffe://${trustDomain}/ah/agent/executor-1";
        selectors = [
          "unix:user:executor" # Process must run as executor user
        ];
      }

      # Example: Allow any process running as 'ah-executor' user
      # to receive an executor SVID (useful for dynamic executors)
      # {
      #   parentId = "spiffe://${trustDomain}/spire/agent/join_token/main-agent";
      #   spiffeId = "spiffe://${trustDomain}/ah/agent/dynamic";
      #   selectors = [
      #     "unix:user:ah-executor"
      #   ];
      # }
    ];
  };

  # ==========================================================================
  # SPIRE Agent Configuration
  # ==========================================================================
  services.spire.agent = {
    enable = true;
    package = pkgs.spire;

    # Must match server's trust domain
    inherit trustDomain;

    # Server connection
    serverAddress = spireServerBind;
    serverPort = 8081;

    # Agent socket - applications connect here to get SVIDs
    socketPath = "/run/spire/agent.sock";
    dataDir = "/var/lib/spire/agent";

    # Logging
    logLevel = "INFO";

    # Bootstrap configuration
    # For production, use a proper trust bundle:
    #   trustBundlePath = /path/to/trust-bundle.pem;
    # For development/testing:
    insecureBootstrap = true;

    # Join token - must match registration entry parentId
    # For production, use a secrets manager:
    #   joinTokenFile = config.sops.secrets."spire/join-token".path;
    joinToken = "main-agent"; # Simple token for this example

    # Node attestation
    nodeAttestors = {
      joinToken.enable = true;
    };

    # Workload attestation - how agent identifies local workloads
    workloadAttestors = {
      unix = {
        enable = true;
        discoverWorkloadPath = true; # Include executable path in attestation
      };

      # For Docker workloads:
      # docker.enable = true;

      # For Kubernetes:
      # kubernetes.enable = true;
    };
  };

  # ==========================================================================
  # System Configuration
  # ==========================================================================

  # Open firewall for SPIRE server (only if bindAddress is not localhost)
  networking.firewall.allowedTCPPorts = lib.mkIf (spireServerBind != "127.0.0.1") [
    8081 # SPIRE server
  ];

  # Create users for Agent Harbor components
  users.users.agent-harbor = {
    isSystemUser = true;
    group = "agent-harbor";
    description = "Agent Harbor access point";
  };

  users.users.executor = {
    isSystemUser = true;
    group = "agent-harbor";
    description = "Agent Harbor executor";
  };

  users.groups.agent-harbor = { };

  # ==========================================================================
  # Agent Harbor Configuration (Optional)
  # ==========================================================================
  # Uncomment and configure if you want to run Agent Harbor components

  # services.agent-harbor.access-point = {
  #   enable = true;
  #   settings = {
  #     fleetListen = "0.0.0.0:4433";
  #     serverIdentity = "spiffe";
  #     spiffeSocket = "/run/spire/agent.sock";
  #     executorSanUriPrefix = "spiffe://${trustDomain}/ah/agent/";
  #   };
  # };
}
