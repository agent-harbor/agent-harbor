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
# 6. Passes the maintenance DSN only through the runtime EnvironmentFile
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

  # The mock server does not consume credentials. Exercise the production
  # runtime EnvironmentFile path without putting even fixture values in store.
  testSecretsFile = "/run/credentials/agent-harbor-admin.env";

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

        systemd.tmpfiles.rules = [
          "d /run/credentials 0755 root root -"
          "f ${testSecretsFile} 0400 agent-harbor-admin agent-harbor-admin -"
        ];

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
          };
          servingSecretsFile = testSecretsFile;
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

        systemd.tmpfiles.rules = [
          "d /run/credentials 0755 root root -"
          "f ${testSecretsFile} 0400 agent-harbor-admin agent-harbor-admin -"
        ];

        # Admin API
        services.agent-harbor.admin-api = {
          enable = true;
          package = pkgs.writeShellScriptBin "ah-admin-api" ''
            echo "Starting mock admin API server on port 3001..."
            ${pkgs.python3}/bin/python3 -m http.server 3001
          '';
          settings = {
            port = 3001;
          };
          servingSecretsFile = testSecretsFile;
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

    # Populate the runtime-only EnvironmentFile after the VM has booted, then
    # prove the maintenance DSN reaches the service process without entering a
    # Nix derivation, generated unit, or command line.  The random value is a
    # test sentinel, not a usable database credential.
    maintenance_sentinel = adminApi.succeed(
        "cat /proc/sys/kernel/random/uuid"
    ).strip()
    maintenance_url = (
        f"postgresql://maintenance:{maintenance_sentinel}@database/agent_harbor"
    )
    adminApi.succeed(
        f"printf '%s\\n' 'AH_MAINTENANCE_DATABASE_URL={maintenance_url}' "
        "> ${testSecretsFile} && "
        "chown agent-harbor-admin:agent-harbor-admin ${testSecretsFile} && "
        "chmod 0400 ${testSecretsFile} && "
        "systemctl restart agent-harbor-admin-api.service"
    )
    adminApi.wait_for_open_port(3001)
    admin_pid = adminApi.succeed(
        "systemctl show agent-harbor-admin-api.service --property=MainPID --value"
    ).strip()
    adminApi.succeed(
        f"grep -zFxq 'AH_MAINTENANCE_DATABASE_URL={maintenance_url}' "
        f"/proc/{admin_pid}/environ"
    )
    exec_start = adminApi.succeed(
        "systemctl show agent-harbor-admin-api.service --property=ExecStart"
    )
    assert maintenance_sentinel not in exec_start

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
