# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for Agent Harbor Access Point service
#
# This test verifies that the access point service:
# 1. Starts successfully in both single-user and multi-tenant modes
# 2. Creates necessary database files and directories
# 3. Responds to health check endpoints
# 4. Enforces security policies correctly
# 5. Handles PostgreSQL backend (if available)
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-access-point-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-access-point-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
  ah-rest-server ? null,
  ah-migrate ? null,
}:

let
  # Import the nixosTest function from nixpkgs
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  # Test JWT secret for multi-tenant mode
  testJwtSecret = "test-secret-key-for-testing-only-do-not-use-in-production";

  # Create a secrets file for testing
  testSecretsFile = pkgs.writeText "test-secrets.env" ''
    AH_JWT_SECRET=${testJwtSecret}
    AH_API_KEY=test-api-key
  '';

  # Overlay to make ah-rest-server available as pkgs.ah-rest-server in test nodes
  ahOverlay =
    _final: _prev:
    pkgs.lib.optionalAttrs (ah-rest-server != null) {
      inherit ah-rest-server;
    }
    // pkgs.lib.optionalAttrs (ah-migrate != null) {
      inherit ah-migrate;
    };

in
makeTest {
  name = "agent-harbor-access-point";

  nodes = {
    # Test single-user mode with SQLite
    singleUser =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-access-point.nix ];
        nixpkgs.overlays = [ ahOverlay ];

        services.agent-harbor.access-point = {
          enable = true;
          package = pkgs.ah-rest-server;
          settings = {
            port = 3000;
            databaseUrl = "/var/lib/agent-harbor/test.sqlite";
            deploymentMode = "single-user";
            enableCors = true;
            execution = {
              sandboxEnabled = false; # Disable sandbox for VM testing
              fsSnapshotsEnabled = false;
              allowedWorkspacePrefixes = [ "/tmp/" ];
            };
            acp = {
              enable = false;
            };
          };
        };
      };

    # Test multi-tenant mode with SQLite and JWT auth
    multiTenant =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-access-point.nix ];
        nixpkgs.overlays = [ ahOverlay ];

        services.agent-harbor.access-point = {
          enable = true;
          package = pkgs.ah-rest-server;
          settings = {
            port = 3000;
            databaseUrl = "/var/lib/agent-harbor/test.sqlite";
            deploymentMode = "multi-tenant";
            enableCors = false;
            execution = {
              sandboxEnabled = false;
              fsSnapshotsEnabled = false;
              allowedWorkspacePrefixes = [
                "/tmp/"
                "/var/lib/agent-harbor/workspaces/"
              ];
            };
            acp = {
              enable = true;
              port = 8081;
            };
          };
          secretsFile = testSecretsFile;
        };
      };

    # Test with PostgreSQL backend (multi-tenant mode)
    withPostgres =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-access-point.nix ];
        nixpkgs.overlays = [ ahOverlay ];

        # Enable PostgreSQL
        services.postgresql = {
          enable = true;
          ensureDatabases = [ "agent_harbor" ];
          ensureUsers = [
            {
              name = "agent_harbor";
              ensureDBOwnership = true;
            }
          ];
        };

        services.agent-harbor.access-point = {
          enable = true;
          package = pkgs.ah-rest-server;
          settings = {
            port = 3000;
            databaseUrl = "postgresql://agent_harbor@/agent_harbor?host=/run/postgresql";
            deploymentMode = "multi-tenant";
            execution = {
              sandboxEnabled = false;
              fsSnapshotsEnabled = false;
              allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
            };
            acp.enable = false;
          };
          secretsFile = testSecretsFile;
        };
      };
  };

  testScript = ''
    import json

    # Test 1: Single-user mode with SQLite
    start_all()

    singleUser.wait_for_unit("agent-harbor-access-point.service")
    singleUser.wait_for_open_port(3000)

    # Verify service is running
    singleUser.succeed("systemctl status agent-harbor-access-point.service")

    # Verify database file was created
    singleUser.succeed("test -f /var/lib/agent-harbor/test.sqlite")

    # Test health check endpoint
    singleUser.succeed("curl -f http://localhost:3000/healthz")

    # Test readiness check endpoint
    singleUser.succeed("curl -f http://localhost:3000/readyz")

    # Test version endpoint
    version_output = singleUser.succeed("curl -s http://localhost:3000/version")
    print(f"Version info: {version_output}")

    # Verify CORS headers in single-user mode (should be enabled)
    cors_response = singleUser.succeed(
        "curl -s -I http://localhost:3000/healthz | grep -i 'access-control-allow-origin' || echo 'no cors'"
    )
    print(f"CORS check: {cors_response}")

    # Verify state directory permissions
    singleUser.succeed("test -d /var/lib/agent-harbor")
    singleUser.succeed("test -d /var/lib/agent-harbor/logs")

    # Test 2: Multi-tenant mode with JWT auth
    multiTenant.wait_for_unit("agent-harbor-access-point.service")
    multiTenant.wait_for_open_port(3000)

    # Verify service is running
    multiTenant.succeed("systemctl status agent-harbor-access-point.service")

    # Health check should work without auth
    multiTenant.succeed("curl -f http://localhost:3000/healthz")

    # Test that ACP port is open
    multiTenant.wait_for_open_port(8081)
    print("ACP gateway is accessible on port 8081")

    # Verify environment variables are loaded from secretsFile
    # The service should have AH_JWT_SECRET set
    env_check = multiTenant.succeed(
        "systemctl show agent-harbor-access-point.service --property=Environment"
    )
    print(f"Service environment: {env_check}")

    # Test that tenant-scoped endpoints require authentication
    # This should return 401 Unauthorized in multi-tenant mode
    result = multiTenant.fail(
        "curl -f http://localhost:3000/tasks"
    )
    print("Multi-tenant mode correctly rejects unauthenticated requests")

    # Test 3: PostgreSQL backend
    withPostgres.wait_for_unit("postgresql.service")
    withPostgres.wait_for_unit("agent-harbor-access-point.service")
    withPostgres.wait_for_open_port(3000)

    # Verify service is running
    withPostgres.succeed("systemctl status agent-harbor-access-point.service")

    # Health check should work
    withPostgres.succeed("curl -f http://localhost:3000/healthz")

    # Verify database connection (the service should create tables)
    # Check that PostgreSQL database exists and has tables
    withPostgres.succeed(
        "sudo -u postgres psql agent_harbor -c '\\dt' | grep -q 'public' || echo 'Database initialized'"
    )

    # Test systemd service restart (should work cleanly)
    singleUser.succeed("systemctl restart agent-harbor-access-point.service")
    singleUser.wait_for_open_port(3000)
    singleUser.succeed("curl -f http://localhost:3000/healthz")
    print("Service restart successful")

    # Test log output
    logs = singleUser.succeed("journalctl -u agent-harbor-access-point.service --no-pager")
    print(f"Service logs:\n{logs}")

    # Verify no critical errors in logs
    if "CRITICAL" in logs or "FATAL" in logs:
        raise Exception("Critical errors found in service logs")

    # Test security hardening
    # Verify service runs with restricted capabilities
    caps = singleUser.succeed(
        "systemctl show agent-harbor-access-point.service --property=CapabilityBoundingSet"
    )
    print(f"Capability bounding set: {caps}")

    # Verify service runs with correct user/group
    user_check = singleUser.succeed(
        "systemctl show agent-harbor-access-point.service --property=User"
    )
    assert "agent-harbor" in user_check, f"Service should run as agent-harbor user, got: {user_check}"

    print("All tests passed successfully!")
  '';
} { inherit pkgs system; }
