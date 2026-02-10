# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for exporting NixOS modules and tests.
#
# This module exports:
# - nixosModules.agent-harbor: NixOS service modules for Agent Harbor
# - nixosModules.default: Same as agent-harbor (convenience alias)
# - checks.ah-access-point-test: NixOS VM test for the access point service

{ inputs, ... }:
{
  flake = {
    # Export NixOS modules
    nixosModules = {
      # Main module that imports all Agent Harbor NixOS modules
      agent-harbor = import ./nixos-modules;

      # Convenience alias
      default = import ./nixos-modules;

      # Individual module exports (for selective imports)
      ah-access-point = import ./nixos-modules/ah-access-point.nix;
      ah-postgresql = import ./nixos-modules/ah-postgresql.nix;
      ah-load-balancer = import ./nixos-modules/ah-load-balancer.nix;
      ah-observability = import ./nixos-modules/ah-observability.nix;
      ah-admin-api = import ./nixos-modules/ah-admin-api.nix;
      ah-webui = import ./nixos-modules/ah-webui.nix;
    };
  };

  # Per-system outputs (tests, etc.)
  perSystem =
    { pkgs, system, ... }:
    {
      # NixOS VM tests
      checks = pkgs.lib.optionalAttrs (system == "x86_64-linux" || system == "aarch64-linux") {
        # Test the access point service module
        ah-access-point-test = import ./nixos-modules/tests/ah-access-point-test.nix {
          inherit pkgs system;
        };

        # Test the PostgreSQL service module
        ah-postgresql-test = import ./nixos-modules/tests/ah-postgresql-test.nix {
          inherit pkgs system;
        };

        # Test the load balancer service module
        ah-load-balancer-test = import ./nixos-modules/tests/ah-load-balancer-test.nix {
          inherit pkgs system;
        };

        # Test the observability service module
        ah-observability-test = import ./nixos-modules/tests/ah-observability-test.nix {
          inherit pkgs system;
        };

        # Test the admin API service module
        ah-admin-api-test = import ./nixos-modules/tests/ah-admin-api-test.nix {
          inherit pkgs system;
        };

        # Test the WebUI service module
        ah-webui-test = import ./nixos-modules/tests/ah-webui-test.nix {
          inherit pkgs system;
        };
      };
    };
}
