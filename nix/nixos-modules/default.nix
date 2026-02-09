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
#   services.agent-harbor.access-point = {
#     enable = true;
#     settings = {
#       port = 3000;
#       databaseUrl = "postgresql://localhost/agent_harbor";
#       deploymentMode = "multi-tenant";
#     };
#   };

{
  imports = [
    ./ah-access-point.nix
  ];
}
