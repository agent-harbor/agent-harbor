# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Durable-Execution-State-and-HA M5 system test:
# `nixos_test_sharded_two_replicas_failover`.
#
# Two AH replicas + one shared, highly-available PostgreSQL behind a balancer
# (nginx). A team's session launches/runs, the owner is killed mid-session, a
# peer reclaims the shard, the executor reconnects, with no leak and no
# double-action. The assertions run the REAL M5 stores (ShardStore,
# ExecutorGatewayStore, CommandStore) against the shared Postgres via the
# `ah-m5-failover-check` harness binary — so the failover semantics are
# exercised end-to-end on actual replica nodes, not mocked.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-sharded-failover-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-sharded-failover-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
  ah-m5-failover-check ? null,
}:

let
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  ahOverlay =
    _final: _prev:
    pkgs.lib.optionalAttrs (ah-m5-failover-check != null) {
      inherit ah-m5-failover-check;
    };

  # The shared Postgres connection URL every replica + the balancer points at.
  # `balancer` is the nginx node fronting the Postgres node; replicas connect
  # through it so the test models "shared Postgres behind a balancer".
  dbUrl = "postgres://ah:ahpw@balancer:5432/agent_harbor?sslmode=disable";

in
makeTest {
  name = "nixos-test-sharded-two-replicas-failover";

  nodes = {
    # The shared, highly-available PostgreSQL authority.
    db =
      { config, pkgs, ... }:
      {
        services.postgresql = {
          enable = true;
          enableTCPIP = true;
          authentication = pkgs.lib.mkForce ''
            local all all trust
            host  all all 0.0.0.0/0 md5
            host  all all ::/0      md5
          '';
          initialScript = pkgs.writeText "init.sql" ''
            CREATE ROLE ah WITH LOGIN PASSWORD 'ahpw' CREATEDB;
            CREATE DATABASE agent_harbor OWNER ah;
          '';
        };
        networking.firewall.allowedTCPPorts = [ 5432 ];
      };

    # The balancer fronting the shared Postgres (TCP stream proxy).
    balancer =
      { config, pkgs, ... }:
      {
        services.nginx = {
          enable = true;
          # nginx stream module for raw TCP load balancing to Postgres.
          appendConfig = ''
            stream {
              upstream pg {
                server db:5432;
              }
              server {
                listen 5432;
                proxy_pass pg;
              }
            }
          '';
        };
        networking.firewall.allowedTCPPorts = [ 5432 ];
      };

    # Replica 1 — the initial shard owner.
    replica1 =
      { config, pkgs, ... }:
      {
        nixpkgs.overlays = [ ahOverlay ];
        environment.systemPackages = pkgs.lib.optional (
          ah-m5-failover-check != null
        ) pkgs.ah-m5-failover-check;
      };

    # Replica 2 — the peer that reclaims the shard after replica1 is killed.
    replica2 =
      { config, pkgs, ... }:
      {
        nixpkgs.overlays = [ ahOverlay ];
        environment.systemPackages = pkgs.lib.optional (
          ah-m5-failover-check != null
        ) pkgs.ah-m5-failover-check;
      };
  };

  testScript = ''
    start_all()

    # Bring up the shared Postgres + the balancer fronting it.
    db.wait_for_unit("postgresql.service")
    db.wait_for_open_port(5432)
    balancer.wait_for_unit("nginx.service")
    balancer.wait_for_open_port(5432)

    # The replicas reach Postgres THROUGH the balancer (shared DB behind a LB).
    replica1.wait_for_unit("multi-user.target")
    replica2.wait_for_unit("multi-user.target")

    env = 'AH_DB_URL=${dbUrl}'

    # (0) Initialise the shared schema + replica registry from replica1.
    replica1.succeed(f"{env} ah-m5-failover-check setup")

    # (1) replica1 becomes the team's shard owner, claims the executor gateway,
    #     and enqueues a mid-session command (claimed + sent).
    replica1.succeed(f"{env} ah-m5-failover-check owner replica-1")

    # (2) Kill the owner mid-session: its shard + gateway + command claim leases
    #     expire in DB time with NO graceful release (an ungraceful crash).
    replica1.succeed(f"{env} ah-m5-failover-check kill replica-1")

    # (3) A PEER (replica2) reaches the SAME shared Postgres through the balancer,
    #     reclaims the expired shard + gateway leaderlessly (epoch advances), and
    #     redelivers + completes the in-flight command exactly once.
    replica2.succeed(f"{env} ah-m5-failover-check takeover replica-2")

    # (4) Verify the invariants from EITHER replica (any-replica read off the
    #     shared DB): single current owner (replica2), epoch advanced, gateway
    #     reassigned, command completed exactly once (no double-action), no leak.
    replica2.succeed(f"{env} ah-m5-failover-check verify")
    replica1.succeed(f"{env} ah-m5-failover-check verify")
  '';
} { inherit pkgs system; }
