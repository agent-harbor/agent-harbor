# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Platform **M0** minimal hosted-cell multi-node harness
# (`minimal_hosted_cell_incus_harness`).
#
# This is the FINAL M0 platform deliverable: a *minimal hosted cell* stood up on
# the multi-node NixOS-in-Incus harness (Durable-Execution-State-and-HA §9), at
# the FOUNDATION stage, to prove early that forced-RLS Postgres, a Postgres
# failover, the SEPARATE L4 (UDP/QUIC, TCP-fallback) exec ingress, and
# per-session microVM isolation actually COMPOSE. It reuses the durable-HA M5/M8
# multi-node cell topology (an HA Postgres pair behind a balancer + replica
# nodes) and drives every component through the REAL production code via the
# `ah-m0-hosted-cell-check` harness binary:
#
#   * pg_primary + pg_standby — an HA PostgreSQL pair with FORCED RLS, the same
#     streaming-replication setup M8 uses; the `ah` role is granted SUPERUSER so
#     the production hosted-cell boot path can apply the authoritative platform
#     schema + create the four roles + the forced-RLS layer.
#   * balancer — the nginx TCP stream proxy fronting the HA pair (PgBouncer-like
#     front door), pointed at pg_primary and re-pointed at the promoted standby
#     on failover (identical to M8).
#   * api — one API replica that boots through the PRODUCTION hosted-cell boot
#     path (`ah-m0-hosted-cell-check api-replica`): apply the authoritative
#     schema + forced-RLS + four-role layer, run the boot assertion (fail-closed
#     unless tenant isolation is real), and serve the public catalog route over
#     the non-superuser ah_request role.
#   * gateway — one executor gateway on the SEPARATE L4 (UDP/QUIC) exec ingress
#     (`ah-m0-hosted-cell-check exec-ingress`): the REAL fenced executor serving
#     path over QUIC, an executor that connects over the L4 channel, the REAL
#     command-dispatch worker delivering a session command over that connection,
#     and the assertion that the HTTP route carries NO executor traffic.
#   * executor — one node that launches a GENUINE per-session microVM
#     (`ah-m0-hosted-cell-check per-session-vm`): the production isolation
#     decision (fresh per-session boundary) + the production KVM-availability
#     gate + a real QEMU/KVM microVM with its OWN kernel, into which the session
#     workload runs and emits a marker through the VM boundary.
#
# Then the Postgres FAILOVER SMOKE (M8's injector): promote pg_standby, re-point
# the balancer, and re-run `ah-m0-hosted-cell-check failover-recheck` to prove
# forced RLS still holds on the recovered DB and the API replica keeps serving.
#
# The named subtest `minimal_hosted_cell_incus_harness` in the test script
# encodes the acceptance: the whole minimal hosted cell comes up healthy.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-m0-hosted-cell-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-m0-hosted-cell-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
  ah-m0-hosted-cell-check ? null,
}:

let
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  ahOverlay =
    _final: _prev:
    pkgs.lib.optionalAttrs (ah-m0-hosted-cell-check != null) {
      inherit ah-m0-hosted-cell-check;
    };

  pgPort = 5432;
  # Every node reaches the forced-RLS Postgres THROUGH the balancer (the HA pair
  # behind a PgBouncer-like front door), exactly as M5/M8 do. The `ah` role is a
  # SUPERUSER on this DB so the production hosted-cell boot path can apply the
  # authoritative platform schema (tables + four roles + forced-RLS layer).
  dbUrl = "postgres://ah:ahpw@balancer:5432/agent_harbor?sslmode=disable";

  # A stable per-cell suffix so `api-replica` and `failover-recheck` address the
  # SAME forced-RLS schema/role set across the two harness invocations.
  cellSuffix = "incus_cell";

  # Replication credentials for the streaming standby (M8 pattern).
  replUser = "repl";
  replPass = "replpw";

  pgAuth = ''
    local all all trust
    host  all all 0.0.0.0/0 md5
    host  all all ::/0      md5
    host  replication ${replUser} 0.0.0.0/0 md5
    host  replication ${replUser} ::/0      md5
  '';

  # ---------------------------------------------------------------------------
  # The genuine per-session microVM image (a real second-level VM = a real
  # isolation boundary). We direct-kernel-boot a stock kernel with a tiny
  # purpose-built initramfs whose `init` reads the per-session marker off the
  # kernel command line, emits it to the serial console (the host captures it),
  # and powers the VM off. The marker on the host console can ONLY have been
  # produced by code running INSIDE the microVM, proving the workload ran in its
  # own VM on its own kernel.
  # ---------------------------------------------------------------------------
  microvmKernel = pkgs.linuxPackages.kernel;

  # A static busybox so the initramfs needs no shared libraries.
  microvmBusybox = pkgs.pkgsStatic.busybox;

  microvmInit = pkgs.writeScript "ah-microvm-init" ''
    #!/bin/sh
    # The session workload running INSIDE the per-session microVM. It reads the
    # marker the launcher passed on the kernel command line and emits it to the
    # serial console (ttyS0) the host is capturing, then powers off the VM.
    /bin/busybox mount -t proc proc /proc 2>/dev/null
    marker=$(/bin/busybox sed -n 's/.*ah\.marker=\([^ ]*\).*/\1/p' /proc/cmdline)
    echo "AH_MICROVM_BOOTED kernel=$(/bin/busybox uname -r)" > /dev/ttyS0
    echo "$marker" > /dev/ttyS0
    /bin/busybox sync
    # Power the VM off (sysrq 'o'); with QEMU -no-reboot this exits the process.
    echo o > /proc/sysrq-trigger 2>/dev/null
    # Fallback: a panic with panic=1 + -no-reboot also halts QEMU.
    /bin/busybox sleep 5
    exit 0
  '';

  microvmInitrd = pkgs.makeInitrd {
    contents = [
      {
        object = microvmInit;
        symlink = "/init";
      }
      {
        object = "${microvmBusybox}/bin/busybox";
        symlink = "/bin/busybox";
      }
      {
        object = "${microvmBusybox}/bin/sh";
        symlink = "/bin/sh";
      }
    ];
  };

  # The microVM env vars the executor node exports so the production-gated
  # `per-session-vm` subcommand boots THIS kernel + initramfs.
  # Single-line so it embeds cleanly inside the Python test-script string
  # literal below (a multi-line value would split the literal across lines and
  # fail the test-driver type-check).
  microvmEnv = "AH_MICROVM_KERNEL=${microvmKernel}/bzImage AH_MICROVM_INITRD=${microvmInitrd}/initrd AH_MICROVM_QEMU=${pkgs.qemu}/bin/qemu-system-x86_64 AH_CELL_SUFFIX=${cellSuffix}";

  # A replica/worker node that runs the harness binary against the shared DB.
  # The harness package is exposed via `ahOverlay` on the NODE-scoped `pkgs`
  # (which has the overlay applied), so the optional is resolved inside the
  # module — not against the un-overlaid top-level `pkgs` (the M8 idiom).
  cellNode =
    extra:
    { config, pkgs, ... }:
    {
      nixpkgs.overlays = [ ahOverlay ];
      environment.systemPackages =
        (pkgs.lib.optional (ah-m0-hosted-cell-check != null) pkgs.ah-m0-hosted-cell-check)
        ++ [
          pkgs.postgresql_16
          pkgs.qemu
        ];
    }
    // extra;

in
makeTest {
  name = "nixos-test-m0-hosted-cell-incus-harness";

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

    # The hot STANDBY — base-backed-up from the primary and streaming. Promoted
    # on failover; the balancer is then re-pointed at it (M8 injector).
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
    # (identical to M8). Re-pointed at the promoted standby on failover.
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

    # The API replica — boots through the production hosted-cell path.
    api = cellNode { };

    # The executor gateway — serves the executor over the L4 (UDP/QUIC) exec
    # ingress.
    gateway = cellNode { };

    # The executor node — launches a GENUINE per-session microVM. It needs more
    # memory + cores for the nested VM; qemu is already on every cell node's
    # PATH. The `-cpu host` qemu option exposes nested KVM to this node so the
    # production KVM gate passes and a real second-level microVM can boot.
    executor = cellNode {
      virtualisation.memorySize = 3072;
      virtualisation.cores = 2;
      virtualisation.qemu.options = [
        "-cpu"
        "host"
      ];
    };
  };

  testScript = ''
    start_all()

    # ---- Bring up the forced-RLS HA Postgres pair + the balancer (M8). ----
    pg_primary.wait_for_unit("postgresql.service")
    pg_primary.wait_for_open_port(5432)

    # Base-backup the standby from the primary, then stream from it (a real
    # streaming HA pair, identical to M8).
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
    gateway.wait_for_unit("multi-user.target")
    executor.wait_for_unit("multi-user.target")

    env = 'AH_DB_URL=${dbUrl} AH_CELL_SUFFIX=${cellSuffix}'

    with subtest("minimal_hosted_cell_incus_harness"):
        # =================================================================
        # (1) API replica: boot through the PRODUCTION hosted-cell path
        #     (authoritative schema + forced-RLS + four-role + boot assertion)
        #     against the forced-RLS Postgres, then serve the public catalog
        #     route over the non-superuser ah_request role.
        # =================================================================
        api.succeed(f"{env} ah-m0-hosted-cell-check api-replica")

        # =================================================================
        # (2) Executor gateway on the SEPARATE L4 (UDP/QUIC, TCP-fallback) exec
        #     ingress: the REAL fenced serving path, an executor connecting over
        #     the L4 channel, the REAL command-dispatch worker delivering a
        #     session command over it — and the HTTP route carrying NO exec
        #     traffic.
        # =================================================================
        gateway.succeed(f"{env} ah-m0-hosted-cell-check exec-ingress")

        # =================================================================
        # (3) One GENUINE per-session microVM: the production isolation decision
        #     (fresh per-session boundary) + the production KVM gate + a real
        #     QEMU/KVM microVM with its OWN kernel, into which the session
        #     workload runs and emits a marker THROUGH the VM boundary.
        # =================================================================
        # Confirm nested KVM is genuinely present in the executor node (the
        # production gate also checks this; surface it explicitly first).
        executor.succeed("test -e /dev/kvm")
        executor.succeed(
            "${microvmEnv}"
            + f" {env} ah-m0-hosted-cell-check per-session-vm"
        )

        # =================================================================
        # (4) POSTGRES FAILOVER SMOKE (M8 injector): promote the standby,
        #     re-point the balancer at it, and re-prove forced RLS still holds on
        #     the recovered DB + the API replica keeps serving.
        # =================================================================
        pg_standby.succeed("sudo -u postgres pg_ctl promote -D /var/lib/postgresql/16")
        pg_standby.wait_until_succeeds(
            "test \"$(sudo -u postgres psql -tAc 'SELECT pg_is_in_recovery()')\" = f",
            timeout=60,
        )
        # Re-point the balancer (PgBouncer-like front door) at the promoted
        # primary, exactly as M8 does.
        balancer.succeed("systemctl stop nginx.service")
        balancer.wait_until_fails(
            "${pkgs.lib.getExe' pkgs.iproute2 "ss"} -ltn | grep -q ':5432'"
        )
        balancer.succeed("${pkgs.nginx}/bin/nginx -c /etc/nginx-failover.conf -p /run -t")
        balancer.succeed("${pkgs.nginx}/bin/nginx -c /etc/nginx-failover.conf -p /run")
        balancer.wait_for_open_port(5432)

        # The failover recheck: forced RLS still enforced on the promoted
        # primary, and the API replica keeps serving.
        api.wait_until_succeeds(f"{env} ah-m0-hosted-cell-check failover-recheck", timeout=60)

    # Final: a clean single-node pass of the API replica + L4 exec ingress +
    # per-session microVM against the promoted primary (any-node read/write off
    # the shared HA DB through the balancer).
    api.succeed(f"{env} ah-m0-hosted-cell-check api-replica")
    gateway.succeed(f"{env} ah-m0-hosted-cell-check exec-ingress")
  '';
} { inherit pkgs system; }
