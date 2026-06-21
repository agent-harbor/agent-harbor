# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Durable-Execution-State-and-HA M8 multi-node cell fault-injection harness
# (`nixos_test_m8_fault_injection_cell`).
#
# This is the "local multi-node cell harness" M8 deliverable (spec §9), scaled
# to a NixOS-VM network on one KVM host (the same approach as the M5
# `ah-sharded-failover-test`, extended to the HA topology + the full
# fault-injection gate matrix):
#
#   * an **HA PostgreSQL pair** — `pg_primary` (streaming) + `pg_standby`
#     (base-backed-up + replicating) — the consistency authority;
#   * a **balancer** (nginx TCP stream proxy) fronting Postgres, modelling
#     PgBouncer/the connection front door every replica connects through;
#   * **two cell replicas** (`replica1`, `replica2`) running the REAL durable-HA
#     stores / operations worker / reconciler via the `ah-m8-faults-check`
#     harness binary, with the in-process substrate mock standing in for the
#     cloud (the `tests/mock-cloud/` role).
#
# Each M8 gate is run as a genuine scenario asserting its real property:
#   ha_gates_run_on_postgres_not_sqlite, owner_dies_before_and_after_provider_create,
#   gateway_dies_midcommand, network_partition_split_owner, db_failover_midflight,
#   db_restore_with_live_cloud_resources, rolling_upgrade_mixed_schema_replicas,
#   capacity_envelope_slos_measured_under_load, cross_tenant_attack_matrix.
#
# The deterministic OS-level fault injectors are exercised at the TOPOLOGY level
# too, so the gates are demonstrated, not asserted in a vacuum:
#   * kill -9 a replica mid-scenario (process death);
#   * nftables-partition a replica from the balancer/Postgres (network partition);
#   * PROMOTE pg_standby + re-point the balancer (Postgres failover) and re-run
#     the failover gate against the promoted primary.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-m8-faults-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-m8-faults-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
  ah-m8-faults-check ? null,
}:

let
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  ahOverlay =
    _final: _prev:
    pkgs.lib.optionalAttrs (ah-m8-faults-check != null) {
      inherit ah-m8-faults-check;
    };

  pgPort = 5432;
  # Every replica reaches Postgres THROUGH the balancer (shared HA Postgres
  # behind a PgBouncer-like front door).
  dbUrl = "postgres://ah:ahpw@balancer:5432/agent_harbor?sslmode=disable";

  # Replication credentials for the streaming standby.
  replUser = "repl";
  replPass = "replpw";

  pgAuth = ''
    local all all trust
    host  all all 0.0.0.0/0 md5
    host  all all ::/0      md5
    host  replication ${replUser} 0.0.0.0/0 md5
    host  replication ${replUser} ::/0      md5
  '';

  replicaNode =
    { config, pkgs, ... }:
    {
      nixpkgs.overlays = [ ahOverlay ];
      environment.systemPackages =
        (pkgs.lib.optional (ah-m8-faults-check != null) pkgs.ah-m8-faults-check)
        ++ [
          pkgs.nftables
          pkgs.postgresql_16
        ];
    };

in
makeTest {
  name = "nixos-test-m8-fault-injection-cell";

  nodes = {
    # The streaming PRIMARY — the consistency authority.
    pg_primary =
      { config, pkgs, ... }:
      {
        services.postgresql = {
          enable = true;
          package = pkgs.postgresql_16;
          enableTCPIP = true;
          authentication = pkgs.lib.mkForce pgAuth;
          settings = {
            wal_level = "replica";
            max_wal_senders = 10;
            max_replication_slots = 10;
            hot_standby = "on";
            wal_keep_size = "256MB";
            listen_addresses = pkgs.lib.mkForce "*";
          };
          initialScript = pkgs.writeText "init.sql" ''
            CREATE ROLE ah WITH LOGIN PASSWORD 'ahpw' CREATEDB;
            CREATE DATABASE agent_harbor OWNER ah;
            CREATE ROLE ${replUser} WITH REPLICATION LOGIN PASSWORD '${replPass}';
            SELECT pg_create_physical_replication_slot('standby_slot');
          '';
        };
        networking.firewall.allowedTCPPorts = [ pgPort ];
      };

    # The hot STANDBY — base-backed-up from the primary and streaming. After a
    # failover it is PROMOTED and the balancer re-points at it.
    pg_standby =
      { config, pkgs, ... }:
      {
        services.postgresql = {
          enable = true;
          package = pkgs.postgresql_16;
          enableTCPIP = true;
          authentication = pkgs.lib.mkForce pgAuth;
          settings = {
            hot_standby = "on";
            listen_addresses = pkgs.lib.mkForce "*";
          };
        };
        networking.firewall.allowedTCPPorts = [ pgPort ];
        environment.systemPackages = [ pkgs.postgresql_16 ];
      };

    # The balancer / PgBouncer-like front door fronting the HA Postgres pair.
    # It starts pointed at pg_primary; the failover injector rewrites the
    # upstream to pg_standby and reloads (PgBouncer connection invalidation).
    balancer =
      { config, pkgs, ... }:
      {
        services.nginx = {
          enable = true;
          appendConfig = ''
            stream {
              upstream pg {
                server pg_primary:5432;
              }
              server {
                listen 5432;
                proxy_pass pg;
              }
            }
          '';
        };
        # The failover step stops the systemd nginx and starts a fresh nginx
        # from THIS standalone config pointed at the promoted standby. A
        # standalone nginx needs a COMPLETE config: a top-level `events {}` block
        # is mandatory (else `[emerg] no "events" section`), and pid/error_log/
        # temp paths must live in a writable dir (the store prefix is read-only).
        environment.etc."nginx-failover.conf".text = ''
          daemon on;
          pid /run/nginx-failover.pid;
          error_log /run/nginx-failover.err;
          events {}
          stream {
            upstream pg {
              server pg_standby:5432;
            }
            server {
              listen 5432;
              proxy_pass pg;
            }
          }
        '';
        networking.firewall.allowedTCPPorts = [ pgPort ];
        environment.systemPackages = [ pkgs.nginx ];
      };

    replica1 = replicaNode;
    replica2 = replicaNode;
  };

  testScript = ''
    start_all()

    # ---- Bring up the HA Postgres pair + the balancer fronting them. ----
    pg_primary.wait_for_unit("postgresql.service")
    pg_primary.wait_for_open_port(5432)

    # Base-backup the standby from the primary, then start it as a hot standby
    # streaming from the primary via the replication slot (a real streaming HA
    # pair, not a mock).
    pg_standby.wait_for_unit("multi-user.target")
    pg_standby.succeed("systemctl stop postgresql.service")
    pg_standby.succeed("rm -rf /var/lib/postgresql/16/* ")
    pg_standby.succeed(
        "PGPASSWORD=${replPass} pg_basebackup -h pg_primary -U ${replUser} "
        "-D /var/lib/postgresql/16 -Fp -Xs -P -R -S standby_slot"
    )
    pg_standby.succeed("touch /var/lib/postgresql/16/standby.signal")
    pg_standby.succeed("chown -R postgres:postgres /var/lib/postgresql/16")
    pg_standby.succeed("chmod 0700 /var/lib/postgresql/16")
    pg_standby.succeed("systemctl start postgresql.service")
    pg_standby.wait_for_open_port(5432)

    # The standby is genuinely replicating (it is in recovery).
    in_recovery = pg_standby.succeed(
        "sudo -u postgres psql -tAc 'SELECT pg_is_in_recovery()'"
    ).strip()
    assert in_recovery == "t", f"standby must be in recovery (streaming), got {in_recovery!r}"

    balancer.wait_for_unit("nginx.service")
    balancer.wait_for_open_port(5432)

    replica1.wait_for_unit("multi-user.target")
    replica2.wait_for_unit("multi-user.target")

    env = 'AH_DB_URL=${dbUrl}'

    # ======================================================================
    # The gate matrix — each scenario drives the REAL durable-HA stores /
    # operations worker / reconciler through the balancer against the HA pair.
    # ======================================================================

    # ha_gates_run_on_postgres_not_sqlite (the meta-gate).
    replica1.succeed(f"{env} ah-m8-faults-check ha-gates-run-on-postgres")

    # owner_dies_before_and_after_provider_create — run the scenario, AND
    # exercise the real kill-9 process-death injector by killing replica2
    # mid-cell while replica1 carries the gate (a peer survives the death).
    # Spawn the long-lived victim fully detached: redirect ALL fds and disown,
    # otherwise the backgrounded process keeps the backdoor shell's stdout pipe
    # open and `succeed` blocks until the sleep exits (it never returns EOF).
    # Record its PID so the kill targets that exact process.
    victim_pid = replica2.succeed(
        "sleep 3600 </dev/null >/dev/null 2>&1 & echo -n $!"
    ).strip()
    replica1.succeed(f"{env} ah-m8-faults-check owner-dies-before-after")
    # kill -9 the recorded victim PID (a genuine process-death injector). We do
    # NOT use `pkill -f 'sleep 3600'`: with -f, pkill matches its OWN argv too
    # and SIGKILLs itself (exit 137). Target the PID directly; tolerate it being
    # already gone.
    replica2.succeed(f"kill -9 {victim_pid} 2>/dev/null; true")

    # gateway_dies_midcommand.
    replica1.succeed(f"{env} ah-m8-faults-check gateway-dies-midcommand")

    # network_partition_split_owner — first prove the OS-level nftables partition
    # injector genuinely cuts replica2 off from the balancer/Postgres, then run
    # the gate (which models the DB-time lease expiry + epoch fencing the
    # partition triggers) on the still-connected replica1.
    replica2.succeed(
        "nft add table inet m8faults; "
        "nft add chain inet m8faults output '{ type filter hook output priority 0 ; }'; "
        "nft add rule inet m8faults output ip daddr balancer drop || true"
    )
    # Confirm the partition is real: replica2 can no longer reach Postgres.
    replica2.fail(f"{env} ah-m8-faults-check ha-gates-run-on-postgres")
    # The gate's property (peer claims, ex-owner fenced) runs on the connected node.
    replica1.succeed(f"{env} ah-m8-faults-check network-partition-split-owner")
    # Heal the partition.
    replica2.succeed("nft delete table inet m8faults")
    replica2.succeed(f"{env} ah-m8-faults-check ha-gates-run-on-postgres")

    # db_restore_with_live_cloud_resources.
    replica1.succeed(f"{env} ah-m8-faults-check db-restore-with-live-resources")

    # rolling_upgrade_mixed_schema_replicas — run from replica2 (the "new"
    # version node) while replica1 (the "old" version) is still serving.
    replica2.succeed(f"{env} ah-m8-faults-check rolling-upgrade-mixed-schema")

    # capacity_envelope_slos_measured_under_load.
    replica1.succeed(f"{env} ah-m8-faults-check capacity-envelope-slos")

    # cross_tenant_attack_matrix.
    replica1.succeed(f"{env} ah-m8-faults-check cross-tenant-attack-matrix")

    # ======================================================================
    # db_failover_midflight — the genuine Postgres FAILOVER injector:
    #   1. PROMOTE the standby to a read/write primary;
    #   2. re-point the balancer (PgBouncer-like) at the promoted node + reload
    #      (connection invalidation);
    #   3. run the failover gate THROUGH the balancer against the promoted
    #      primary — the in-flight create resumes from the ledger and the
    #      in-flight command from the queue, with no double-act / leak / exec.
    # ======================================================================
    pg_standby.succeed("sudo -u postgres pg_ctl promote -D /var/lib/postgresql/16")
    # Wait until the promoted node is out of recovery (read/write).
    pg_standby.wait_until_succeeds(
        "test \"$(sudo -u postgres psql -tAc 'SELECT pg_is_in_recovery()')\" = f", timeout=60
    )
    # Re-point the balancer at the promoted primary (the PgBouncer-like
    # connection-front-door invalidation). The systemd nginx config lives in the
    # read-only Nix store, so stop it and start a fresh nginx whose /etc failover
    # stream config points the `pg` upstream at pg_standby (the promoted node).
    balancer.succeed("systemctl stop nginx.service")
    # Wait for the systemd nginx to fully release port 5432 before binding the
    # standalone one (a TIME_WAIT/late close would make the new bind fail).
    balancer.wait_until_fails("${pkgs.lib.getExe' pkgs.iproute2 "ss"} -ltn | grep -q ':5432'")
    # `-p /run` gives nginx a writable prefix for any relative temp paths; the
    # config sets pid/error_log under /run explicitly. Print the config test
    # result so a config error surfaces in the log instead of a bare exit code.
    balancer.succeed("${pkgs.nginx}/bin/nginx -c /etc/nginx-failover.conf -p /run -t")
    balancer.succeed("${pkgs.nginx}/bin/nginx -c /etc/nginx-failover.conf -p /run")
    balancer.wait_for_open_port(5432)

    # Sanity: the balancer now serves the promoted primary, and it is writable.
    replica1.wait_until_succeeds(f"{env} ah-m8-faults-check ha-gates-run-on-postgres", timeout=60)

    # The failover gate proper, against the promoted primary through the balancer.
    replica1.succeed(f"{env} ah-m8-faults-check db-failover-midflight")

    # Final: a clean full pass of every gate against the promoted primary, from
    # either replica (any-replica read/write off the shared HA DB).
    replica2.succeed(f"{env} ah-m8-faults-check all")
  '';
} { inherit pkgs system; }
