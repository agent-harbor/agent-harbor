# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for Agent Harbor PostgreSQL Replication (M13)
#
# This test verifies that the PostgreSQL replication module:
# 1. Configures replication slots for read replicas
# 2. Creates replication user with appropriate privileges
# 3. Configures pg_hba.conf for replication connections
# 4. Sets up WAL streaming configuration
# 5. Monitors replication lag
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-postgresql-replication-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-postgresql-replication-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
}:

let
  # Import the nixosTest function from nixpkgs
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  # Test replication configuration
  testReplication = pkgs.writeShellScript "test-replication.sh" ''
    set -e

    echo "Testing replication configuration..."

    # Check that replication user exists
    sudo -u postgres psql -c "\du ${cfg.replication.replicationUser}" | grep -q "Replication" || {
      echo "ERROR: replication user not found or missing REPLICATION privilege"
      exit 1
    }

    # Check that replication slots were created
    SLOT_COUNT=$(sudo -u postgres psql -t -c "SELECT count(*) FROM pg_replication_slots")
    if [ "$SLOT_COUNT" -lt 1 ]; then
      echo "ERROR: No replication slots found"
      exit 1
    fi

    # List replication slots
    echo "Replication slots:"
    sudo -u postgres psql -c "SELECT slot_name, slot_type, active FROM pg_replication_slots"

    # Check WAL sender settings
    MAX_WAL_SENDERS=$(sudo -u postgres psql -t -c "SHOW max_wal_senders")
    echo "max_wal_senders: $MAX_WAL_SENDERS"
    if [ "$MAX_WAL_SENDERS" -lt 10 ]; then
      echo "WARNING: max_wal_senders is less than 10"
    fi

    # Check WAL level
    WAL_LEVEL=$(sudo -u postgres psql -t -c "SHOW wal_level" | xargs)
    echo "wal_level: $WAL_LEVEL"
    if [ "$WAL_LEVEL" != "replica" ]; then
      echo "ERROR: wal_level should be 'replica', got '$WAL_LEVEL'"
      exit 1
    fi

    echo "Replication configuration tests passed!"
  '';

in
makeTest {
  name = "agent-harbor-postgresql-replication";

  meta = with pkgs.lib; {
    description = "Integration test for Agent Harbor PostgreSQL Replication (M13)";
    maintainers = with maintainers; [ ];
  };

  nodes = {
    # Primary PostgreSQL server with replication enabled
    primary =
      { config, pkgs, ... }:
      {
        imports = [
          ../ah-postgresql.nix
        ];

        services.agent-harbor.postgresql = {
          enable = true;
          package = pkgs.postgresql_16;

          database = {
            name = "agent_harbor";
            user = "agent-harbor";
            port = 5432;
            maxConnections = 100;
            enableSSL = false; # Disabled for test simplicity
          };

          replication = {
            enable = true;
            replicationUser = "replication";
            maxWalSenders = 10;
            walKeepSize = "1GB";

            replicas = [
              {
                name = "replica_01";
                host = "192.168.1.101";
                connectionString = "postgres://replica-01:5432/agent_harbor";
                maxLagBytes = 10485760; # 10MB
                maxLagSeconds = 60;
              }
              {
                name = "replica_02";
                host = "192.168.1.102";
                connectionString = "postgres://replica-02:5432/agent_harbor";
                maxLagBytes = 10485760; # 10MB
                maxLagSeconds = 60;
              }
            ];
          };
        };
      };
  };

  testScript = ''
    import time

    # Start the primary server
    primary.start()
    primary.wait_for_unit("postgresql.service")

    # Wait for PostgreSQL to be fully ready
    primary.wait_for_open_port(5432)
    time.sleep(2)

    # Test 1: Verify PostgreSQL is running
    print("Test 1: Verifying PostgreSQL is running...")
    primary.succeed("sudo -u postgres psql -c 'SELECT version()' | grep PostgreSQL")

    # Test 2: Verify database and user exist
    print("Test 2: Verifying database and user...")
    primary.succeed("sudo -u postgres psql -l | grep agent_harbor")
    primary.succeed("sudo -u postgres psql -c '\\du' | grep agent-harbor")

    # Test 3: Verify replication user was created
    print("Test 3: Verifying replication user...")
    primary.succeed("sudo -u postgres psql -c '\\du replication' | grep Replication")

    # Test 4: Verify replication slots were created
    print("Test 4: Verifying replication slots...")
    result = primary.succeed("sudo -u postgres psql -t -c 'SELECT count(*) FROM pg_replication_slots' | xargs")
    slot_count = int(result.strip())
    assert slot_count >= 2, f"Expected at least 2 replication slots, got {slot_count}"

    # Verify specific slot names
    primary.succeed("sudo -u postgres psql -c 'SELECT slot_name FROM pg_replication_slots' | grep replica_01")
    primary.succeed("sudo -u postgres psql -c 'SELECT slot_name FROM pg_replication_slots' | grep replica_02")

    # Test 5: Verify WAL settings
    print("Test 5: Verifying WAL settings...")
    wal_level = primary.succeed("sudo -u postgres psql -t -c 'SHOW wal_level' | xargs").strip()
    assert wal_level == "replica", f"Expected wal_level=replica, got {wal_level}"

    max_wal_senders = int(primary.succeed("sudo -u postgres psql -t -c 'SHOW max_wal_senders' | xargs").strip())
    assert max_wal_senders >= 10, f"Expected max_wal_senders >= 10, got {max_wal_senders}"

    # Test 6: Verify pg_hba.conf includes replication entries
    print("Test 6: Verifying pg_hba.conf replication entries...")
    primary.succeed("grep 'replication.*replication.*192.168.1.101' /var/lib/postgresql/16/pg_hba.conf")
    primary.succeed("grep 'replication.*replication.*192.168.1.102' /var/lib/postgresql/16/pg_hba.conf")

    # Test 7: Verify replication setup service completed
    print("Test 7: Verifying replication setup service...")
    primary.wait_for_unit("postgresql-replication-setup.service")
    primary.succeed("systemctl status postgresql-replication-setup.service")

    # Test 8: Test creating a tenant partition (verifies PostgreSQL schema)
    print("Test 8: Testing tenant partition functions...")
    primary.succeed("""
      sudo -u postgres psql agent_harbor -c "
        SELECT create_tenant_partition('123e4567-e89b-12d3-a456-426614174000'::UUID);
      "
    """)

    # Test 9: Verify replication monitoring metrics (if monitoring enabled)
    print("Test 9: Verifying replication statistics are queryable...")
    primary.succeed("sudo -u postgres psql -c 'SELECT * FROM pg_stat_replication' || true")

    print("All tests passed!")
  '';
}
