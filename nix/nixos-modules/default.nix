# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS modules for Agent Harbor
#
# This module index exports all NixOS modules provided by Agent Harbor.
# Import this in your NixOS configuration to use Agent Harbor services.
#
# Example usage:
#
#   imports = [ /path/to/agent-harbor/nix/nixos-modules ];
#
#   # PostgreSQL database (recommended for production)
#   services.agent-harbor.postgresql = {
#     enable = true;
#     pgbouncer.enable = true;
#     backup.enable = true;
#     monitoring.enable = true;
#   };
#
#   # Access Point REST API server
#   services.agent-harbor.access-point = {
#     enable = true;
#     settings = {
#       port = 3000;
#       databaseUrl = "postgresql://agent-harbor@/agent_harbor?host=/run/pgbouncer";
#       deploymentMode = "multi-tenant";
#     };
#   };

{
  imports = [
    ./ah-access-point.nix
    ./ah-postgresql.nix
    ./ah-load-balancer.nix
    ./ah-autoscaler.nix
    ./ah-observability.nix
  ];
}
