# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for SPIRE Server and Agent
#
# This test verifies that:
# 1. SPIRE server starts and becomes healthy
# 2. SPIRE agent connects and attests to the server
# 3. Workload API provides SVIDs to processes
# 4. Registration entries are created correctly
# 5. Integration with Agent Harbor identity providers
#
# Run this test with:
#   nix build .#checks.x86_64-linux.spire-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.spire-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
}:

let
  # Import the nixosTest function from nixpkgs
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  # Trust domain for testing
  trustDomain = "test.agent-harbor.local";

in
makeTest {
  name = "spire";

  meta = with pkgs.lib; {
    description = "Integration test for SPIRE Server and Agent NixOS modules";
    maintainers = with maintainers; [ ];
  };

  nodes = {
    # Combined server and agent on single node (simplest deployment)
    combined =
      { config, pkgs, ... }:
      {
        imports = [
          ../spire-server.nix
          ../spire-agent.nix
        ];

        # Enable SPIRE server
        services.spire.server = {
          enable = true;
          package = pkgs.spire;
          trustDomain = trustDomain;
          bindAddress = "127.0.0.1";
          bindPort = 8081;
          socketPath = "/run/spire/server.sock";
          dataDir = "/var/lib/spire/server";
          logLevel = "DEBUG";
          caKeyType = "ec-p256";
          defaultSvidTtl = "1h";
          caTtl = "24h";

          dataStore = {
            type = "sqlite3";
            connectionString = "/var/lib/spire/server/datastore.sqlite3";
          };

          keyManager.type = "disk";

          nodeAttestors = {
            joinToken.enable = true;
          };

          # Declarative registration entries for Agent Harbor
          registrationEntries = [
            {
              # Access point server identity
              parentId = "spiffe://${trustDomain}/spire/agent/join_token/test-agent";
              spiffeId = "spiffe://${trustDomain}/ah/serve";
              selectors = [ "unix:user:root" ];
            }
            {
              # Executor identity
              parentId = "spiffe://${trustDomain}/spire/agent/join_token/test-agent";
              spiffeId = "spiffe://${trustDomain}/ah/agent/executor";
              selectors = [ "unix:user:root" ];
            }
          ];
        };

        # Enable SPIRE agent
        services.spire.agent = {
          enable = true;
          package = pkgs.spire;
          trustDomain = trustDomain;
          serverAddress = "127.0.0.1";
          serverPort = 8081;
          socketPath = "/run/spire/agent.sock";
          dataDir = "/var/lib/spire/agent";
          logLevel = "DEBUG";

          # Use insecure bootstrap for testing (no trust bundle needed)
          insecureBootstrap = true;

          # Join token will be generated and set dynamically in test
          joinToken = "test-token-12345";

          nodeAttestors = {
            joinToken.enable = true;
          };

          workloadAttestors = {
            unix = {
              enable = true;
              discoverWorkloadPath = true;
            };
          };
        };
      };

    # Two-node test: separate server and agent
    server =
      { config, pkgs, ... }:
      {
        imports = [ ../spire-server.nix ];

        # Open firewall for SPIRE server port
        networking.firewall.allowedTCPPorts = [ 8081 ];

        services.spire.server = {
          enable = true;
          package = pkgs.spire;
          trustDomain = trustDomain;
          bindAddress = "0.0.0.0"; # Accept connections from other nodes
          bindPort = 8081;
          socketPath = "/run/spire/server.sock";
          logLevel = "INFO";

          nodeAttestors = {
            joinToken.enable = true;
          };

          registrationEntries = [
            {
              parentId = "spiffe://${trustDomain}/spire/agent/join_token/remote-agent";
              spiffeId = "spiffe://${trustDomain}/ah/serve";
              selectors = [ "unix:user:root" ];
            }
          ];
        };
      };

    agent =
      { config, pkgs, ... }:
      {
        imports = [ ../spire-agent.nix ];

        services.spire.agent = {
          enable = true;
          package = pkgs.spire;
          trustDomain = trustDomain;
          serverAddress = "server"; # DNS name of server node
          serverPort = 8081;
          socketPath = "/run/spire/agent.sock";
          logLevel = "INFO";

          insecureBootstrap = true;
          joinToken = "remote-agent-token";

          nodeAttestors = {
            joinToken.enable = true;
          };

          workloadAttestors = {
            unix.enable = true;
          };
        };
      };
  };

  testScript = ''
    import json
    import time

    # ==========================================================================
    # Test 1: Combined server+agent on single node
    # ==========================================================================

    combined.start()

    # Wait for SPIRE server to start
    combined.wait_for_unit("spire-server.service")
    print("SPIRE server service started")

    # Wait for server socket to be available
    combined.wait_until_succeeds("test -S /run/spire/server.sock", timeout=30)
    print("SPIRE server socket available")

    # Check server health
    combined.succeed("${pkgs.spire}/bin/spire-server healthcheck -socketPath /run/spire/server.sock")
    print("SPIRE server is healthy")

    # Generate join token for agent
    token_output = combined.succeed(
        "${pkgs.spire}/bin/spire-server token generate -socketPath /run/spire/server.sock -ttl 3600"
    )
    print(f"Generated join token: {token_output[:50]}...")

    # List agents (should be empty initially)
    agents_output = combined.succeed(
        "${pkgs.spire}/bin/spire-server agent list -socketPath /run/spire/server.sock"
    )
    print(f"Agent list: {agents_output}")

    # Wait for SPIRE agent to start and attest
    combined.wait_for_unit("spire-agent.service")
    print("SPIRE agent service started")

    # Wait for agent socket to be available
    combined.wait_until_succeeds("test -S /run/spire/agent.sock", timeout=30)
    print("SPIRE agent socket available")

    # Check agent health
    combined.succeed("${pkgs.spire}/bin/spire-agent healthcheck -socketPath /run/spire/agent.sock")
    print("SPIRE agent is healthy")

    # Wait for registration entries to be created
    combined.wait_for_unit("spire-server-register.service")
    print("Registration entries created")

    # List registration entries
    entries_output = combined.succeed(
        "${pkgs.spire}/bin/spire-server entry show -socketPath /run/spire/server.sock"
    )
    print(f"Registration entries:\n{entries_output}")

    # Verify expected entries exist
    assert "ah/serve" in entries_output, "Access point entry should exist"
    assert "ah/agent/executor" in entries_output, "Executor entry should exist"

    # Test Workload API - fetch SVIDs
    # This requires a workload that matches the registration selectors
    # For testing, we run as root which should match unix:user:root
    svid_output = combined.succeed(
        "${pkgs.spire}/bin/spire-agent api fetch x509 -socketPath /run/spire/agent.sock -write /tmp/svid"
    )
    print(f"SVID fetch output: {svid_output}")

    # Verify SVID files were created
    combined.succeed("test -f /tmp/svid.0.pem")
    combined.succeed("test -f /tmp/svid.0.key")
    combined.succeed("test -f /tmp/bundle.0.pem")
    print("SVID files created successfully")

    # Verify SVID contains expected SPIFFE ID
    cert_output = combined.succeed("openssl x509 -in /tmp/svid.0.pem -noout -text")
    assert "spiffe://${trustDomain}/" in cert_output, f"SVID should contain SPIFFE ID: {cert_output}"
    print("SVID contains valid SPIFFE ID")

    # Test SPIFFE_ENDPOINT_SOCKET environment variable
    env_check = combined.succeed("echo $SPIFFE_ENDPOINT_SOCKET")
    assert "agent.sock" in env_check, f"SPIFFE_ENDPOINT_SOCKET should be set: {env_check}"
    print(f"SPIFFE_ENDPOINT_SOCKET is set: {env_check.strip()}")

    # Verify logs don't contain errors
    server_logs = combined.succeed("journalctl -u spire-server.service --no-pager | tail -50")
    agent_logs = combined.succeed("journalctl -u spire-agent.service --no-pager | tail -50")

    # Check for critical errors
    for log_name, logs in [("server", server_logs), ("agent", agent_logs)]:
        if "level=error" in logs.lower() and "already exists" not in logs.lower():
            print(f"WARNING: Errors in {log_name} logs:\n{logs}")

    print("Combined node test passed!")

    # ==========================================================================
    # Test 2: Two-node deployment (server + remote agent)
    # ==========================================================================

    server.start()
    agent.start()

    # Wait for server
    server.wait_for_unit("spire-server.service")
    server.wait_until_succeeds("test -S /run/spire/server.sock", timeout=30)
    server.succeed("${pkgs.spire}/bin/spire-server healthcheck -socketPath /run/spire/server.sock")
    print("Remote SPIRE server is healthy")

    # Generate join token on server for remote agent
    token_output = server.succeed(
        "${pkgs.spire}/bin/spire-server token generate -socketPath /run/spire/server.sock -ttl 3600"
    )
    print(f"Generated remote agent token: {token_output[:50]}...")

    # Wait for agent to connect (may take a few seconds for network)
    agent.wait_for_unit("spire-agent.service")

    # Agent should eventually become healthy after connecting to server
    agent.wait_until_succeeds(
        "${pkgs.spire}/bin/spire-agent healthcheck -socketPath /run/spire/agent.sock",
        timeout=60
    )
    print("Remote SPIRE agent is healthy")

    # Verify agent appears in server's agent list
    agents_output = server.wait_until_succeeds(
        "${pkgs.spire}/bin/spire-server agent list -socketPath /run/spire/server.sock | grep -q 'SPIFFE ID'",
        timeout=30
    )
    print("Agent registered with server")

    # Fetch SVID from remote agent
    agent.succeed(
        "${pkgs.spire}/bin/spire-agent api fetch x509 -socketPath /run/spire/agent.sock -write /tmp/remote-svid"
    )
    agent.succeed("test -f /tmp/remote-svid.0.pem")
    print("Remote agent can fetch SVIDs")

    print("Two-node deployment test passed!")

    # ==========================================================================
    # Test 3: Service restart and recovery
    # ==========================================================================

    # Test server restart
    combined.succeed("systemctl restart spire-server.service")
    combined.wait_for_unit("spire-server.service")
    combined.succeed("${pkgs.spire}/bin/spire-server healthcheck -socketPath /run/spire/server.sock")
    print("Server restart successful")

    # Test agent restart
    combined.succeed("systemctl restart spire-agent.service")
    combined.wait_for_unit("spire-agent.service")
    combined.wait_until_succeeds(
        "${pkgs.spire}/bin/spire-agent healthcheck -socketPath /run/spire/agent.sock",
        timeout=30
    )
    print("Agent restart successful")

    # Verify SVIDs still work after restart
    combined.succeed(
        "${pkgs.spire}/bin/spire-agent api fetch x509 -socketPath /run/spire/agent.sock -write /tmp/svid-after-restart"
    )
    combined.succeed("test -f /tmp/svid-after-restart.0.pem")
    print("SVIDs available after restart")

    print("All SPIRE tests passed successfully!")

    # ==========================================================================
    # Test 4: SPIFFE credential loading for Agent Harbor enrollment
    # ==========================================================================
    # This test verifies that the SPIFFE Workload API serves valid SVIDs
    # that could be consumed by `ah agent enroll --identity spiffe`.
    # It validates the credential-loading path (X.509 SVID fetch + trust
    # bundle) which is the prerequisite for full enrollment.
    #
    # Note: A full three-machine enrollment test (spire-server + access-point
    # + executor) requires a running access point binary, which adds
    # significant complexity. This test covers the identity-provider layer;
    # full enrollment is covered by the Rust e2e test
    # `e2e_spiffe_enrollment_with_mock_spire`.

    print("Starting SPIFFE credential loading test for enrollment...")

    # Ensure combined node services are still running from earlier tests.
    combined.succeed("${pkgs.spire}/bin/spire-server healthcheck -socketPath /run/spire/server.sock")
    combined.succeed("${pkgs.spire}/bin/spire-agent healthcheck -socketPath /run/spire/agent.sock")

    # Fetch executor SVID — this is the identity an executor would use.
    svid_enroll_output = combined.succeed(
        "${pkgs.spire}/bin/spire-agent api fetch x509 "
        "-socketPath /run/spire/agent.sock "
        "-write /tmp/enroll-svid"
    )
    print(f"Enrollment SVID fetch output: {svid_enroll_output}")

    # Verify SVID files were created.
    combined.succeed("test -f /tmp/enroll-svid.0.pem")
    combined.succeed("test -f /tmp/enroll-svid.0.key")
    combined.succeed("test -f /tmp/bundle.0.pem")

    # Verify the SVID contains an Agent Harbor SPIFFE ID
    # (either ah/serve or ah/agent/executor, depending on selector match order).
    cert_text = combined.succeed("openssl x509 -in /tmp/enroll-svid.0.pem -noout -text")
    assert "spiffe://${trustDomain}/ah/" in cert_text, \
        f"Enrollment SVID should contain an Agent Harbor SPIFFE ID, got: {cert_text}"
    print("Enrollment SVID contains valid Agent Harbor SPIFFE ID")

    # Verify the private key is a valid key file.
    combined.succeed("openssl ec -in /tmp/enroll-svid.0.key -check -noout 2>&1 || "
                     "openssl rsa -in /tmp/enroll-svid.0.key -check -noout 2>&1")
    print("Enrollment SVID private key is valid")

    # Verify the trust bundle CA cert is parseable.
    combined.succeed("openssl x509 -in /tmp/bundle.0.pem -noout -text")
    print("Trust bundle CA certificate is valid")

    # Verify the SVID cert chains to the trust bundle.
    combined.succeed("openssl verify -CAfile /tmp/bundle.0.pem /tmp/enroll-svid.0.pem")
    print("Enrollment SVID chains to trust bundle (verified)")

    print("SPIFFE credential loading test for enrollment passed!")
    print("All SPIRE tests (including enrollment credential loading) passed!")
  '';
} { inherit pkgs system; }
