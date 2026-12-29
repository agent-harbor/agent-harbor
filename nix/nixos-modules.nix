# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for exporting NixOS modules and tests.
#
# This module exports:
# - nixosModules.agent-harbor: NixOS service modules for Agent Harbor
# - nixosModules.default: Same as agent-harbor (convenience alias)
# - darwinModules.agent-harbor: nix-darwin service module for Agent Harbor
# - checks.ah-admin-api-test: NixOS VM test for the Admin API service
# - checks.ah-access-point-test: NixOS VM test for the access point service
# - checks.ah-access-point-inbound-email-eval-test: evaluation test of the
#   access point `[inbound-email]` options
# - checks.ah-breakage-ingest-eval-test: evaluation test of the breakage
#   ingestion service module (units, logins, front proxy, refusals)
# - checks.ah-observability-test: NixOS VM test for observability services
# - checks.ah-fleet-hub-test: NixOS VM test for the OSS fleet hub + declarative enrollment
# - checks.ah-fleet-hub-alone-eval-test: evaluation test of the hub module imported alone
# - checks.ah-fleet-hub-no-idle-exit-eval-test: evaluation test that the hub never idles out
#   and its unit restarts on a clean exit
# - checks.ah-user-daemon-path-eval-test: evaluation test that the per-user startup
#   service finds git, ssh and the profiles on its PATH
# - checks.ah-fleet-hub-volume-eval-test: evaluation test of the hub's appliance mode
# - checks.ah-oss-hub-appliance-eval-test: evaluation test of the OSS Hub appliance
#   image configurations (nix/ah-oss-hub-images.nix), both architectures
# - checks.ah-oss-hub-image-formats-test: runs the provider disk format conversions
#   (nix/image-formats.nix) on a 64 MiB synthetic disk and verifies each output
# - checks.ah-fleet-hub-proxy-address-eval-test: evaluation test of the address the hub's nginx connects from
# - checks.ah-fleet-hub-proxy-address-test: NixOS VM test of that address (throttle, cookie, local users)
# - checks.ah-fleet-hub-volume-test: NixOS VM test of the hub's appliance mode (separate data volume)
# - checks.ah-oss-hub-appliance-boot-test: NixOS VM test that boots the OSS Hub appliance
#   configuration on a launcher's cloud-init document and a blank data volume
# - checks.ah-voice-read-back-desktop-test: NixOS VM test (GNOME and Plasma 6 on
#   Wayland) of the always-on listener's read-back (finding 138). Opt-in: no workflow
#   builds it; run it with `just test-nixos-voice-read-back-desktop`.

{ inputs, self, ... }:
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
      # ah-postgresql and ah-fleet-hub are exported as paths, not `import`ed
      # functions: ah-fleet-hub imports ah-postgresql by path (its `postgresql`
      # database profile sets that module's options), and only a path import is
      # de-duplicated by the module system, so a host importing both exports
      # does not declare services.agent-harbor.postgresql twice.
      ah-postgresql = ./nixos-modules/ah-postgresql.nix;
      ah-load-balancer = import ./nixos-modules/ah-load-balancer.nix;
      # ah-autoscaler removed (Durable-Execution-State-and-HA M7): the
      # custom CPU-threshold node autoscaler is retired. Node/VM-count
      # scaling is delegated to the cloud provider / Karpenter / Cluster
      # Autoscaler / Nomad Autoscaler; AH owns session PLACEMENT + a
      # predictive warm pool (see crates/ah-cli/src/agent/{placement,prewarm}.rs).
      ah-observability = import ./nixos-modules/ah-observability.nix;
      ah-user-daemon = import ./nixos-modules/ah-user-daemon.nix;
      ah-enrollment-daemon = import ./nixos-modules/ah-enrollment-daemon.nix;
      ah-fleet-hub = ./nixos-modules/ah-fleet-hub.nix;
      # The hub's highly available PostgreSQL pair (specs/Durable-Execution-
      # State-and-HA.md § 10, FHA-M6): a database node (Patroni, pgBackRest),
      # an etcd member (database hosts and the witness) and the router a hub
      # replica host runs. Paths, like ah-fleet-hub, which imports the router.
      ah-hub-database = ./nixos-modules/ah-hub-database.nix;
      ah-hub-etcd = ./nixos-modules/ah-hub-etcd.nix;
      ah-hub-database-router = ./nixos-modules/ah-hub-database-router.nix;
      ah-breakage-ingest = import ./nixos-modules/ah-breakage-ingest.nix;
      # The inference node (specs/Inference-Node.md): a control unit and one
      # unit per engine.
      ah-inference-node = ./nixos-modules/ah-inference-node.nix;
    };

    darwinModules = {
      agent-harbor = import ./darwin-module.nix;
      default = import ./darwin-module.nix;
      # The per-user daemon handoff alone (services.agent-harbor.user-daemon),
      # for hosts whose services.agent-harbor options come from another module
      # (infra's nix-darwin fork). Do not import it together with `agent-harbor`
      # or `default`: those already import it, and the option would be declared twice.
      ah-user-daemon = import ./darwin-modules/ah-user-daemon.nix;
    };

    homeManagerModules = {
      agent-harbor = import ./home-manager-module.nix;
      default = import ./home-manager-module.nix;
    };
  };

  # Per-system outputs (tests, etc.)
  perSystem =
    {
      pkgs,
      self',
      system,
      ...
    }:
    {
      # NixOS VM tests
      checks = pkgs.lib.optionalAttrs (system == "x86_64-linux" || system == "aarch64-linux") (
        # Self-Hosted-Fleet M3: the OSS fleet hub module plus declarative
        # executor enrollment on a second machine, against the packaged `ah`
        # (nixos_test_fleet_hub_declarative_enrollment). `just
        # test-nixos-fleet-hub` runs the same test against a local build.
        pkgs.lib.optionalAttrs (self'.packages ? ah) {
          ah-fleet-hub-test = import ./nixos-modules/tests/ah-fleet-hub-test.nix {
            inherit pkgs system;
            ahPackage = self'.packages.ah;
          };
        }
        // pkgs.lib.optionalAttrs (self'.packages ? ah) {
          # One-Click-Cloud-Launchers M1: the hub's appliance mode booted in a
          # VM with a real separate data volume (the evaluation counterpart is
          # ah-fleet-hub-volume-eval-test). `just test-nixos-fleet-hub-volume`
          # runs the same test against a local build.
          ah-fleet-hub-volume-test = import ./nixos-modules/tests/ah-fleet-hub-volume-test.nix {
            inherit pkgs system;
            ahPackage = self'.packages.ah;
          };
        }
        // pkgs.lib.optionalAttrs (self'.packages ? ah) {
          # The address the hub's own nginx connects from: two clients through
          # HTTPS, the throttle and the cookie, and the rule that keeps other
          # local users off the address (the evaluation counterpart is
          # ah-fleet-hub-proxy-address-eval-test). `just
          # test-nixos-fleet-hub-proxy-address` runs it against a local build.
          ah-fleet-hub-proxy-address-test = import ./nixos-modules/tests/ah-fleet-hub-proxy-address-test.nix {
            inherit pkgs system;
            ahPackage = self'.packages.ah;
          };
        }
        // pkgs.lib.optionalAttrs (self'.packages ? ah) {
          # One-Click-Cloud-Launchers M6: the appliance configuration booted
          # with cloud-init on the launchers' documents and a second disk (the
          # evaluation counterpart is ah-oss-hub-appliance-eval-test).
          # `just test-nixos-oss-hub-appliance` runs it against a local build.
          ah-oss-hub-appliance-boot-test = import ./nixos-modules/tests/ah-oss-hub-appliance-boot-test.nix {
            inherit pkgs system;
            ahPackage = self'.packages.ah;
          };
        }
        // pkgs.lib.optionalAttrs (self'.packages ? ah) {
          # The hub database's backups (FHA-M6, t_hub_pg_backup_restore): WAL
          # archiving and a full backup into an encrypted SFTP repository from a
          # node on LUKS, the restore drill, and a point-in-time restore onto a
          # fresh node behind the restore barrier, which the packaged `ah`
          # raises and a hub on the restored database obeys (Durable-HA M20).
          # `just test-nixos-hub-pg-backup-restore` runs it against a local build.
          ah-hub-pg-backup-restore-test = import ./nixos-modules/tests/ah-hub-pg-backup-restore-test.nix {
            inherit pkgs system;
            ahPackage = self'.packages.ah;
          };
        }
        // pkgs.lib.optionalAttrs (self'.packages ? ah-background) {
          # Finding 138: the always-on listener's read-back on GNOME and
          # Plasma 6, both on Wayland. The shipped build (empty notification
          # allowlist) shows the launcher's confirm view everywhere; the
          # read-back candidate build (GNOME on the allowlist, never shipped)
          # is checked for server identity, forged/replaced ActionInvoked and
          # the automation hold; plus arming and a fake GNOME Shell refused.
          # This run gates any non-empty allowlist. Opt-in (no workflow
          # builds it); `just test-nixos-voice-read-back-desktop`.
          # WRITTEN, NOT RUN (see the test's header).
          ah-voice-read-back-desktop-test = import ./nixos-modules/tests/ah-voice-read-back-desktop-test.nix {
            inherit pkgs;
            ahBackgroundPackage = self'.packages.ah-background;
            ahBackgroundCandidatePackage = self'.packages.ah-background.readBackCandidate;
          };
        }
        // {
          # Test the Admin API service module and runtime EnvironmentFile boundary.
          ah-admin-api-test = import ./nixos-modules/tests/ah-admin-api-test.nix {
            inherit pkgs system;
          };

          # Test the access point service module
          ah-access-point-test = import ./nixos-modules/tests/ah-access-point-test.nix {
            inherit pkgs system;
            ah-rest-server = self'.packages.ah-rest-server or null;
            ah-migrate = self'.packages.ah-migrate or null;
          };

          # Evaluation test (no VM) of the access point's `[inbound-email]`
          # options: rendering, evaluation-time refusals and secret handling.
          ah-access-point-inbound-email-eval-test =
            import ./nixos-modules/tests/ah-access-point-inbound-email-eval-test.nix
              {
                inherit pkgs system;
              };

          # Evaluation test (no VM, a stub binary) of the breakage ingestion
          # service module: the four units and their users, the per-process
          # environments, the peer-authenticated logins, the front proxy's
          # address-free ingest log and route set, the internal operator
          # origin, and the evaluation-time refusals (BI7).
          ah-breakage-ingest-eval-test = import ./nixos-modules/tests/ah-breakage-ingest-eval-test.nix {
            inherit pkgs system;
          };

          # Evaluation test (no VM, a stub binary): the fleet hub module is the
          # only Agent Harbor module imported, as infra and the dotfiles import
          # it, and it also imports cleanly beside ah-postgresql.nix.
          ah-fleet-hub-alone-eval-test = import ./nixos-modules/tests/ah-fleet-hub-alone-eval-test.nix {
            inherit pkgs system;
          };

          # Evaluation test (no VM, a stub binary): the hub never idles out
          # (`--idle-timeout 0`) and its unit restarts on a clean exit.
          ah-fleet-hub-no-idle-exit-eval-test =
            import ./nixos-modules/tests/ah-fleet-hub-no-idle-exit-eval-test.nix
              {
                inherit pkgs system;
              };

          # Evaluation test (no VM, a stub binary): the per-user startup
          # service finds git, ssh and the profiles on its PATH.
          ah-user-daemon-path-eval-test = import ./nixos-modules/tests/ah-user-daemon-path-eval-test.nix {
            inherit pkgs system;
          };

          # Evaluation test (no VM, a stub binary) of the fleet hub's appliance
          # mode: the /var/lib/ah hierarchy, RequiresMountsFor on every unit
          # that touches the volume, the sqlite/postgresql profiles, the
          # first-boot bootstrap token and the classic layout left untouched
          # (One-Click-Cloud-Launchers M1).
          ah-fleet-hub-volume-eval-test = import ./nixos-modules/tests/ah-fleet-hub-volume-eval-test.nix {
            inherit pkgs system;
          };

          # Evaluation test (no VM, nothing built) of the OSS Hub appliance image
          # configurations for both architectures: the 20 GiB root, the ah-data
          # volume at /var/lib/ah (nosuid,nodev), the hub/load balancer/PostgreSQL
          # units, cloud-init, the firewall (One-Click-Cloud-Launchers M6).
          ah-oss-hub-appliance-eval-test = import ./nixos-modules/tests/ah-oss-hub-appliance-eval-test.nix {
            inherit pkgs;
            configurations = self.nixosConfigurations;
            inherit (self) packages;
          };

          # Conversion check of the OSS Hub image's provider disk formats (raw,
          # fixed VHD, GCE tarball, raw.xz) on a 64 MiB synthetic disk, through
          # the same functions the release outputs use (nix/image-formats.nix;
          # One-Click-Cloud-Launchers M6).
          ah-oss-hub-image-formats-test = import ./nixos-modules/tests/ah-oss-hub-image-formats-test.nix {
            inherit pkgs;
          };

          # Evaluation test (no VM, a stub binary) of the TLS modes of the load
          # balancer (acme / internal-ca / custom) and of the fleet hub's
          # selection among them and its internal-CA first boot
          # (One-Click-Cloud-Launchers M2).
          ah-load-balancer-tls-modes-eval-test =
            import ./nixos-modules/tests/ah-load-balancer-tls-modes-eval-test.nix
              {
                inherit pkgs system;
              };

          # Evaluation test (no VM, a stub binary): in every configuration with
          # nginx in front of the hub, the hub trusts exactly the address nginx
          # connects from.
          ah-fleet-hub-proxy-address-eval-test =
            import ./nixos-modules/tests/ah-fleet-hub-proxy-address-eval-test.nix
              {
                inherit pkgs system;
              };

          # The inference node module: one unit per engine, with its own
          # CPUWeight= and Nice= (specs/Inference-Node.md IN-AREQ8).
          ah-inference-node-test = import ./nixos-modules/tests/ah-inference-node-test.nix {
            inherit pkgs;
            ah-inference-node = self'.packages.ah-inference-node;
          };

          # Test the PostgreSQL service module
          ah-postgresql-test = import ./nixos-modules/tests/ah-postgresql-test.nix {
            inherit pkgs;
            inherit system;
          };

          # The hub's PostgreSQL pair (FHA-M6, t_hub_pg_failover): Patroni with
          # etcd, synchronous replication, the router; the primary powered off.
          ah-hub-pg-failover-test = import ./nixos-modules/tests/ah-hub-pg-failover-test.nix {
            inherit pkgs system;
          };

          # The hub database's alert rules (FHA-M6): promtool's syntax check
          # and unit tests, a firing and a quiet case for every alert.
          ah-hub-database-alerts-test = import ./nixos-modules/tests/ah-hub-database-alerts-test.nix {
            inherit pkgs;
          };

          # Evaluation test (no VM) of the hub database modules (FHA-M6): the
          # settings the requirements fix, the refusals, the router and the
          # fleet hub's postgresql-cluster profile.
          ah-hub-database-eval-test = import ./nixos-modules/tests/ah-hub-database-eval-test.nix {
            inherit pkgs system;
          };

          # Test the load balancer service module
          ah-load-balancer-test = import ./nixos-modules/tests/ah-load-balancer-test.nix {
            inherit pkgs;
            inherit system;
          };

          # Durable-Execution-State-and-HA M5: two AH replicas + shared Postgres
          # behind a balancer; owner-kill mid-session → peer reclaims the shard,
          # the executor reconnects, no leak, no double-action
          # (nixos_test_sharded_two_replicas_failover).
          ah-sharded-failover-test = import ./nixos-modules/tests/ah-sharded-failover-test.nix {
            inherit pkgs system;
            ah-m5-failover-check = self'.packages.ah-m5-failover-check or null;
          };

          # Test the observability stack module
          ah-observability-test = import ./nixos-modules/tests/ah-observability-test.nix {
            inherit pkgs system;
          };

          # Durable-Execution-State-and-HA M8: the multi-node cell fault-injection
          # harness — HA Postgres pair (primary + streaming standby) behind a
          # balancer, two cell replicas running the REAL durable-HA stores/
          # workers/reconciler via `ah-m8-faults-check`, with deterministic fault
          # injectors (kill -9, nftables partition, standby promotion/failover)
          # covering the full M8 gate matrix
          # (nixos_test_m8_fault_injection_cell).
          ah-m8-faults-test = import ./nixos-modules/tests/ah-m8-faults-test.nix {
            inherit pkgs system;
            ah-m8-faults-check = self'.packages.ah-m8-faults-check or null;
          };

          # Platform M0: the minimal hosted-cell multi-node Incus/NixOS harness —
          # forced-RLS Postgres (HA pair behind a balancer, M8-style) + one API
          # replica booted through the production hosted-cell path + one executor
          # gateway on the SEPARATE L4 (UDP/QUIC, TCP-fallback) exec ingress + one
          # genuine per-session microVM, plus a Postgres failover smoke. Proves
          # the L4 exec ingress + per-session microVM isolation compose at the M0
          # foundation stage (minimal_hosted_cell_incus_harness).
          ah-m0-hosted-cell-test = import ./nixos-modules/tests/ah-m0-hosted-cell-test.nix {
            inherit pkgs system;
            ah-m0-hosted-cell-check = self'.packages.ah-m0-hosted-cell-check or null;
          };

          # Platform M16: the local hosted-cell adversarial-pen-test harness — the
          # forced-RLS HA Postgres pair behind a balancer (M0/M8-style) + a
          # hosted-mode cell node that boots the full hosted cell through the
          # production path (forced RLS + admin plane on its own audience + billing
          # + per-session isolation, health-green) and runs the red-team campaign
          # (runner + independent verifier) over the attack-brief catalog, asserting
          # the release gate passes. Reuses the M0 hosted-cell composition and
          # extends it into the full adversarial lane
          # (nixos_test_hosted_cell_boots_in_hosted_mode).
          ah-m16-hosted-cell-test = import ./nixos-modules/tests/ah-m16-hosted-cell-test.nix {
            inherit pkgs system;
            ah-m16-redteam-check = self'.packages.ah-m16-redteam-check or null;
          };
        }
      );
    };
}
