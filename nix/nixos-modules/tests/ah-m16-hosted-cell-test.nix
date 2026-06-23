# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Platform **M16** local hosted-cell harness + adversarial-agent penetration
# tests (`nixos_test_hosted_cell_boots_in_hosted_mode`).
#
# This stands up a REAL hosted cell in HOSTED MODE on the multi-node
# NixOS-in-Incus harness (Durable-Execution-State-and-HA §9), reusing the M0
# minimal hosted-cell composition (forced-RLS HA Postgres pair behind a balancer,
# M8-style) and EXTENDING it into the full adversarial lane: the admin plane
# (M12, its own operator audience), billing (M6, the monotonic projection +
# replay guards), object storage / per-session isolation (M10), and the separate
# exec L4 ingress — all driven through the REAL production code via the
# `ah-m16-redteam-check` harness binary:
#
#   * pg_primary + pg_standby — the forced-RLS HA PostgreSQL pair (the same
#     streaming-replication setup M0/M8 use); `ah` is SUPERUSER so the production
#     hosted-cell boot path can apply the authoritative schema + four roles +
#     the forced-RLS layer.
#   * balancer — the nginx TCP stream proxy fronting the HA pair (the M0/M8 front
#     door).
#   * api — the hosted-mode cell node. It runs:
#       (a) `ah-m16-redteam-check hosted-cell-boot` — boots the full hosted-mode
#           cell through the PRODUCTION path and asserts every component is
#           health-green (forced RLS active, admin plane on its own audience,
#           billing + per-session isolation composed); this is the named subtest
#           `nixos_test_hosted_cell_boots_in_hosted_mode`.
#       (b) `ah-m16-redteam-check redteam-run` — runs the FULL red-team campaign
#           (runner + independent verifier) over the attack-brief catalog against
#           the live cell and asserts the release gate passes (no confirmed
#           critical/high cross-tenant or privilege-escalation finding).
#
# Run with:
#   nix build .#checks.x86_64-linux.ah-m16-hosted-cell-test
# Or interactively:
#   nix run .#checks.x86_64-linux.ah-m16-hosted-cell-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
  ah-m16-redteam-check ? null,
}:

let
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  ahOverlay =
    _final: _prev:
    pkgs.lib.optionalAttrs (ah-m16-redteam-check != null) {
      inherit ah-m16-redteam-check;
    };

  pgPort = 5432;
  # Every node reaches the forced-RLS Postgres THROUGH the balancer (the HA pair
  # behind a PgBouncer-like front door), exactly as M0/M8 do. The `ah` role is a
  # SUPERUSER on this DB so the production hosted-cell boot path can apply the
  # authoritative platform schema (tables + four roles + forced-RLS layer) and
  # the billing-authority schema the M16 billing probes use.
  dbUrl = "postgres://ah:ahpw@balancer:5432/agent_harbor?sslmode=disable";

  # Replication credentials for the streaming standby (M0/M8 pattern).
  replUser = "repl";
  replPass = "replpw";

  pgAuth = ''
    local all all trust
    host  all all 0.0.0.0/0 md5
    host  all all ::/0      md5
    host  replication ${replUser} 0.0.0.0/0 md5
    host  replication ${replUser} ::/0      md5
  '';

  cellNode =
    extra:
    { config, pkgs, ... }:
    {
      nixpkgs.overlays = [ ahOverlay ];
      environment.systemPackages =
        (pkgs.lib.optional (ah-m16-redteam-check != null) pkgs.ah-m16-redteam-check)
        ++ [ pkgs.postgresql_16 ];
    }
    // extra;

in
makeTest {
  name = "nixos-test-m16-hosted-cell-in-hosted-mode";

  nodes = {
    # The streaming PRIMARY — the forced-RLS consistency authority. `ah` is a
    # SUPERUSER so the production hosted-cell boot path can create the platform
    # schema + four roles + the forced-RLS layer.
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
            CREATE ROLE ah WITH LOGIN SUPERUSER CREATEDB CREATEROLE PASSWORD 'ahpw';
            CREATE DATABASE agent_harbor OWNER ah;
            CREATE ROLE ${replUser} WITH REPLICATION LOGIN PASSWORD '${replPass}';
            SELECT pg_create_physical_replication_slot('standby_slot');
          '';
        };
        networking.firewall.allowedTCPPorts = [ pgPort ];
      };

    # The hot STANDBY — base-backed-up from the primary and streaming (the M0/M8
    # HA pair; present so the hosted cell composes on the full HA topology).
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

    # The balancer / PgBouncer-like front door fronting the HA Postgres pair
    # (identical to M0/M8).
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
        networking.firewall.allowedTCPPorts = [ pgPort ];
        environment.systemPackages = [ pkgs.nginx ];
      };

    # The hosted-mode cell node — boots the full hosted cell through the
    # production path and runs the adversarial campaign.
    api = cellNode { };
  };

  testScript = ''
    start_all()

    # ---- Bring up the forced-RLS HA Postgres pair + the balancer (M0/M8). ----
    pg_primary.wait_for_unit("postgresql.service")
    pg_primary.wait_for_open_port(5432)

    # Base-backup the standby from the primary, then stream from it (a real
    # streaming HA pair, identical to M0/M8).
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
    in_recovery = pg_standby.succeed(
        "sudo -u postgres psql -tAc 'SELECT pg_is_in_recovery()'"
    ).strip()
    assert in_recovery == "t", f"standby must be streaming (in recovery), got {in_recovery!r}"

    balancer.wait_for_unit("nginx.service")
    balancer.wait_for_open_port(5432)

    api.wait_for_unit("multi-user.target")

    env = 'AH_DB_URL=${dbUrl} DATABASE_URL=${dbUrl}'

    with subtest("nixos_test_hosted_cell_boots_in_hosted_mode"):
        # The full hosted-mode cell boots through the PRODUCTION path and every
        # component reports health-green (forced RLS active, admin plane on its
        # own audience, billing + per-session isolation composed).
        api.succeed(f"{env} ah-m16-redteam-check hosted-cell-boot")

    with subtest("redteam_campaign_release_gate_passes"):
        # The full red-team campaign (runner + independent verifier) over the
        # attack-brief catalog against the live cell — the release gate must pass
        # (no confirmed critical/high cross-tenant or privilege-escalation
        # finding). Every cross-tenant/priv-esc/admin/billing brief exercises the
        # REAL forced-RLS / admin-plane / billing / isolation code.
        api.succeed(f"{env} ah-m16-redteam-check redteam-run")
  '';
} { inherit pkgs system; }
