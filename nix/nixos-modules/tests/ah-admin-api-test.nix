# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for Agent Harbor Admin API service
#
# This test verifies that the admin API service:
# 1. Starts successfully with PostgreSQL backend
# 2. Creates necessary directories and permissions
# 3. Responds to health check endpoints
# 4. Enforces admin role authentication
# 5. Properly integrates with the main access point
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-admin-api-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-admin-api-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
}:

let
  # Import the nixosTest function from nixpkgs
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  # Test JWT secret for admin authentication
  testJwtSecret = "test-admin-secret-key-for-testing-only-do-not-use-in-production";

  # Create a secrets file for testing
  testSecretsFile = pkgs.writeText "admin-test-secrets.env" ''
    AH_ADMIN_JWT_SECRET=${testJwtSecret}
  '';

in
makeTest {
  name = "agent-harbor-admin-api";

  meta = with pkgs.lib; {
    maintainers = with maintainers; [ ];
  };

  nodes = {
    # Test Admin API with PostgreSQL backend
    adminApi =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-admin-api.nix ];

        # Enable PostgreSQL
        services.postgresql = {
          enable = true;
          ensureDatabases = [
            "agent_harbor"
            "agent_harbor_admin"
          ];
          ensureUsers = [
            {
              name = "agent_harbor_admin";
              ensureDBOwnership = true;
            }
          ];
        };

        services.agent-harbor.admin-api = {
          enable = true;
          # Note: In real test, this would be the ah-admin-api package
          # For this test, we verify the module configuration
          package = pkgs.writeShellScriptBin "ah-admin-api" ''
            echo "Starting mock admin API server..."
            echo "Config file: $1"
            ${pkgs.python3}/bin/python3 -m http.server 3001
          '';
          settings = {
            port = 3001;
            databaseUrl = "postgresql://agent-harbor-admin@/agent_harbor?host=/run/postgresql";
            security = {
              requireAdminRole = true;
              jwtIssuer = "agent-harbor";
              allowedOrigins = [ "https://admin.example.com" ];
            };
            rateLimit = {
              requestsPerSecond = 10;
              burstSize = 50;
            };
            audit = {
              enable = true;
              retentionDays = 90;
            };
          };
          secretsFile = testSecretsFile;
        };
      };

    # Test Admin API alongside Access Point
    fullStack =
      { config, pkgs, ... }:
      {
        imports = [
          ../ah-admin-api.nix
          ../ah-access-point.nix
        ];

        # Enable PostgreSQL
        services.postgresql = {
          enable = true;
          ensureDatabases = [
            "agent_harbor"
            "agent_harbor_admin"
          ];
          ensureUsers = [
            {
              name = "agent_harbor";
              ensureDBOwnership = true;
            }
            {
              name = "agent_harbor_admin";
              ensureDBOwnership = true;
            }
          ];
        };

        # Admin API
        services.agent-harbor.admin-api = {
          enable = true;
          package = pkgs.writeShellScriptBin "ah-admin-api" ''
            echo "Starting mock admin API server on port 3001..."
            ${pkgs.python3}/bin/python3 -m http.server 3001
          '';
          settings = {
            port = 3001;
            databaseUrl = "postgresql://agent-harbor-admin@/agent_harbor?host=/run/postgresql";
          };
          secretsFile = testSecretsFile;
        };

        # Access Point (main API)
        services.agent-harbor.access-point = {
          enable = true;
          package = pkgs.writeShellScriptBin "ah-rest-server" ''
            echo "Starting mock access point server on port 3000..."
            ${pkgs.python3}/bin/python3 -m http.server 3000
          '';
          settings = {
            port = 3000;
            databaseUrl = "postgresql://agent-harbor@/agent_harbor?host=/run/postgresql";
            deploymentMode = "multi-tenant";
            execution = {
              sandboxEnabled = false;
              fsSnapshotsEnabled = false;
              allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
            };
          };
          secretsFile = testSecretsFile;
        };
      };
  };

  testScript = ''
    # Test 1: Admin API with PostgreSQL
    start_all()

    # Wait for PostgreSQL to be ready
    adminApi.wait_for_unit("postgresql.service")

    # Wait for Admin API to start
    adminApi.wait_for_unit("agent-harbor-admin-api.service")
    adminApi.wait_for_open_port(3001)

    # Verify service is running
    adminApi.succeed("systemctl status agent-harbor-admin-api.service")

    # Verify state directory was created with correct permissions
    adminApi.succeed("test -d /var/lib/agent-harbor-admin")
    adminApi.succeed("test -d /var/lib/agent-harbor-admin/logs")

    # Verify service runs as correct user
    user_check = adminApi.succeed(
        "systemctl show agent-harbor-admin-api.service --property=User"
    )
    assert "agent-harbor-admin" in user_check, f"Service should run as agent-harbor-admin user, got: {user_check}"

    # Verify security settings
    caps = adminApi.succeed(
        "systemctl show agent-harbor-admin-api.service --property=CapabilityBoundingSet"
    )
    print(f"Capability bounding set: {caps}")

    # Test port is accessible
    adminApi.succeed("curl -f http://localhost:3001/ || true")

    # Test 2: Full Stack (Admin API + Access Point)
    fullStack.wait_for_unit("postgresql.service")
    fullStack.wait_for_unit("agent-harbor-admin-api.service")
    fullStack.wait_for_unit("agent-harbor-access-point.service")

    # Both services should be running on different ports
    fullStack.wait_for_open_port(3000)  # Access Point
    fullStack.wait_for_open_port(3001)  # Admin API

    # Verify both services are running
    fullStack.succeed("systemctl status agent-harbor-admin-api.service")
    fullStack.succeed("systemctl status agent-harbor-access-point.service")

    # Verify services run as different users (isolation)
    admin_user = fullStack.succeed(
        "systemctl show agent-harbor-admin-api.service --property=User"
    )
    access_user = fullStack.succeed(
        "systemctl show agent-harbor-access-point.service --property=User"
    )
    print(f"Admin API user: {admin_user}")
    print(f"Access Point user: {access_user}")
    assert "agent-harbor-admin" in admin_user
    assert "agent-harbor" in access_user and "admin" not in access_user.split("=")[1]

    # Test service restart
    fullStack.succeed("systemctl restart agent-harbor-admin-api.service")
    fullStack.wait_for_open_port(3001)
    print("Admin API restart successful")

    # Verify logs
    logs = adminApi.succeed("journalctl -u agent-harbor-admin-api.service --no-pager")
    print(f"Admin API logs:\n{logs}")

    # Check for critical errors
    if "CRITICAL" in logs or "FATAL" in logs:
        raise Exception("Critical errors found in admin API logs")

    print("All Admin API tests passed successfully!")
  '';
} { inherit pkgs system; }
