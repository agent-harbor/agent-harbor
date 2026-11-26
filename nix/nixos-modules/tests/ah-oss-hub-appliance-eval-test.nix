# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test of the OSS Hub appliance image configurations
# (specs/One-Click-Cloud-Launchers.md § Appliance Architecture & Persistent
# Volume Layout; milestone M6; nix/ah-oss-hub-appliance.nix and
# nix/ah-oss-hub-images.nix).
#
# It evaluates the flake's `nixosConfigurations.ah-oss-hub-*` for both
# architectures, without booting a VM and without building anything (no
# derivation is realised; the configurations are evaluated for the values the
# spec fixes), and checks that:
#
#   1. the configuration exists, for x86_64-linux and aarch64-linux, and it is
#      the only one: the separate PostgreSQL image (`-postgresql`
#      configurations and package) is retired, one image selects the database
#      at boot (decision A, stage 7);
#   2. the root volume is a 20 GiB ext4 file system and the image output is a
#      UEFI qcow2 disk image of it;
#   3. `/var/lib/ah` is the ext4 file system labelled `ah-data`, mounted
#      `nosuid,nodev` (and `nofail`, so a missing device is not an emergency
#      shell);
#   4. the hub, its first-boot unit, the internal CA, the load balancer
#      (nginx), the data-volume discovery unit and the four cloud-init units
#      exist, and every Agent Harbor unit that touches the volume requires its
#      mount;
#   5. the appliance provisions PostgreSQL in its one configuration, with the
#      hub ordered after it, gated at boot on the selection's
#      `db-postgresql` marker (item 13); the build-time backend stays the
#      module's default `sqlite`;
#   6. the firewall opens 22/tcp, 80/tcp, 443/tcp and 9443/udp and nothing
#      else, sshd refuses passwords, and the boot loader is systemd-boot;
#   7. the public address the launcher writes to /etc/ah/hub-tls.env reaches
#      the hub as its executor gateway URL;
#   8. the first-boot access and payload settings the boot test proves on a
#      booted system (nix/nixos-modules/tests/ah-oss-hub-appliance-boot-test.nix):
#      no root login, the `admin` account, the payload consumer, a dormant
#      enrollment daemon, the discovery unit ordered after cloud-init's config
#      stage and cloud-init leaving the ssh host keys alone;
#   9. the appliance polish found by the first boot check (milestone M6): the
#      EC2 udev rules (`amazon-ec2-utils`, which name an NVMe volume `/dev/sdf`
#      on AWS Nitro), `cloud-init` on the system PATH, the ESP mounted without
#      world access (`umask=0077`) and the payload consumer told not to start
#      the enrollment daemon (`AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER`);
#  10. the provider disk formats (nix/image-formats.nix, milestone M6): for
#      both architectures `packages.<system>` carries the AWS raw disk, the
#      Azure fixed VHD, the GCE tarball, the OCI qcow2, the Hetzner raw.xz and
#      the release directory, each named `ah-oss-hub-<x86_64|arm64>.<ext>`
#      (the names publish-images.sh prints); their derivations are evaluated
#      only (aarch64-linux is never built on an x86_64 host). Their conversions
#      are run by checks.ah-oss-hub-image-formats-test.
#  11. runtime selection (specs/One-Click-Cloud-Launchers.md § Runtime Selection
#      of TLS Mode and Database, stage 2): the appliance turns
#      `services.agent-harbor.fleet-hub.runtimeSelection.enable` on, so the
#      selection oneshot exists and the hub, the first-boot token, nginx, the
#      payload consumer and the gateway-environment unit require it and start
#      after it.
#  12. runtime TLS (stage 3 of the selector): nginx is the load balancer's
#      `runtime` mode (no domain, no certificate and no ACME certificate known
#      at build time), reads its certificate from the TLS slot
#      (`ah-hub-tls-slot.service`, ordered after the selection and the internal
#      CA's unit and before nginx) and redirects port 80 through a generated
#      fragment; the boot-time rules create neither `identity/tls-internal/`
#      nor `acme/`, and no NixOS `security.acme` unit exists.
#  14. runtime ACME (stage 5 of the selector): `ah-hub-acme.service` (lego,
#      HTTP-01) and `ah-hub-acme.timer` are part of the one image, gated by a
#      condition on the `tls-acme` marker (never `enable`), ordered after the
#      selection and the TLS slot, started by the timer alone (no wantedBy on
#      the service), not `Requires=` nginx; the directory is the module's
#      option with Let's Encrypt as the default; port 80 serves the challenge
#      from `/run/ah-hub/acme-challenge` and keeps the 308 redirect.
#  13. runtime database (stage 4a of the selector): PostgreSQL is a runtime
#      choice of the one image. Its units (the data-directory unit, the
#      service, its setup unit) exist in the appliance configuration, require
#      and follow the selection and run only with the `db-postgresql` marker,
#      the SQLite snapshot units only with `db-sqlite`; the hub runs on either
#      (no database marker condition), requires the PostgreSQL units and gets
#      `AH_HUB_POSTGRES_URL` from the selection's `hub.env` alone; no boot-time
#      rule creates `postgresql/`.
#
# No stub: the configurations under test are the real ones, with the flake's
# real `ah` package (an evaluation reads its derivation path and builds none of
# it). What cannot be seen at evaluation time (that the image builds, boots,
# mounts the volume and starts the hub) is covered by `nix build` of the image
# and, once a cloud has run it, by the launcher validation; see the
# milestone's Known limits.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-oss-hub-appliance-eval-test
# or, without building anything, print its findings (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-oss-hub-appliance-eval-test.EVAL_PROBLEMS

{
  pkgs ? import <nixpkgs> { },
  # The flake's nixosConfigurations (attribute name -> nixosSystem).
  configurations ? { },
  # The flake's `packages` (system -> attribute name -> derivation).
  packages ? { },
}:

let
  inherit (pkgs) lib;

  systems = [
    "x86_64-linux"
    "aarch64-linux"
  ];
  nameOf = system: "ah-oss-hub-${system}";

  check = name: ok: lib.optional (!ok) name;

  imageFormats = import ../../image-formats.nix { inherit lib pkgs; };

  # -- 10: package attribute -> provider (the release directory is checked
  # separately).
  formatPackages = {
    ah-oss-hub-image-aws = "aws";
    ah-oss-hub-image-azure = "azure";
    ah-oss-hub-image-gce = "gce";
    ah-oss-hub-image-oci = "oci";
    ah-oss-hub-image-hetzner = "hetzner";
  };
  # The published file name each provider's file must have, spelled out here
  # (not computed by image-formats.nix) so that a rename there is noticed.
  expectedFiles = {
    x86_64-linux = {
      aws = "ah-oss-hub-x86_64.raw";
      azure = "ah-oss-hub-x86_64.vhd";
      gce = "ah-oss-hub-x86_64.tar.gz";
      oci = "ah-oss-hub-x86_64.qcow2";
      hetzner = "ah-oss-hub-x86_64.raw.xz";
    };
    aarch64-linux = {
      aws = "ah-oss-hub-arm64.raw";
      azure = "ah-oss-hub-arm64.vhd";
      gce = "ah-oss-hub-arm64.tar.gz";
      oci = "ah-oss-hub-arm64.qcow2";
      hetzner = "ah-oss-hub-arm64.raw.xz";
    };
  };

  perSystemFormats =
    system:
    let
      pk = packages.${system} or { };
      p = msg: "${system}: ${msg}";
    in
    check (p "the packages of the system do not exist") (packages ? ${system})
    # Retired by decision A (stage 7): one image per architecture, the database
    # is chosen at boot.
    ++ check (p "the retired ah-oss-hub-image-postgresql package exists") (
      !((packages.${system} or { }) ? ah-oss-hub-image-postgresql)
    )
    ++ check (p "the retired ah-oss-hub-postgresql configuration exists") (
      !(configurations ? "ah-oss-hub-postgresql-${system}")
    )
    ++ check (p "ah-oss-hub-image (the qcow2 every format derives from) is missing") (
      pk ? ah-oss-hub-image
    )
    ++ check (p "ah-oss-hub-images-release is missing") (pk ? ah-oss-hub-images-release)
    ++ lib.concatMap (
      attr:
      let
        provider = formatPackages.${attr};
      in
      check (p "${attr} is missing") (pk ? ${attr})
      ++ check (p "${attr}: the published file name is not ${expectedFiles.${system}.${provider}}") (
        imageFormats.fileName system provider == expectedFiles.${system}.${provider}
      )
    ) (lib.attrNames formatPackages);

  perConfiguration =
    system:
    let
      name = nameOf system;
      sys = configurations.${name};
      config = sys.config;
      hubCfg = config.services.agent-harbor.fleet-hub;
      services = config.systemd.services;
      requires = unit: unit.unitConfig.RequiresMountsFor or [ ];
      mountsData = unit: lib.elem "/var/lib/ah" (requires unit);
      data = config.fileSystems."/var/lib/ah";
      root = config.fileSystems."/";
      ports = config.networking.firewall;
      hubAfter = services.ah-fleet-hub.after or [ ];
      p = msg: "${name}: ${msg}";
    in
    if !(configurations ? ${name}) then
      [ "${name}: the nixosConfiguration does not exist" ]
    else
      # -- 2: root volume and image
      check (p "the root is not ext4") (root.fsType == "ext4")
      ++ check (p "the root volume is not 20 GiB (virtualisation.diskSize)") (
        config.virtualisation.diskSize == 20 * 1024
      )
      ++ check (p "the image output is not a UEFI qcow2 disk image") (
        config.image.format == "qcow2" && config.image.efiSupport && config.boot.loader.systemd-boot.enable
      )
      ++ check (p "system.build.image does not name a qcow2 file") (
        lib.hasPrefix "ah-oss-hub-" config.image.fileName && lib.hasSuffix ".qcow2" config.image.fileName
      )
      # -- 3: the data volume
      ++ check (p "/var/lib/ah is not ext4") (data.fsType == "ext4")
      ++ check (p "/var/lib/ah is not the volume labelled ah-data") (
        data.device == "/dev/disk/by-label/ah-data"
      )
      ++ check (p "/var/lib/ah is not mounted nosuid,nodev") (
        lib.elem "nosuid" data.options && lib.elem "nodev" data.options
      )
      ++ check (p "/var/lib/ah is not nofail") (lib.elem "nofail" data.options)
      ++ check (p "the hub's stateDir is not /var/lib/ah") (hubCfg.stateDir == "/var/lib/ah")
      # -- 4: units
      ++ lib.concatMap (unit: check (p "the unit ${unit} is missing") (services ? ${unit})) [
        "ah-fleet-hub"
        "ah-hub-first-boot"
        "ah-hub-tls-internal"
        "ah-hub-volume-mount"
        "ah-hub-gateway-env"
        "nginx"
        "cloud-init-local"
        "cloud-init"
        "cloud-config"
        "cloud-final"
      ]
      ++
        lib.concatMap
          (unit: check (p "${unit} does not require the /var/lib/ah mount") (mountsData services.${unit}))
          [
            "ah-fleet-hub"
            "ah-hub-first-boot"
          ]
      ++ check (p "the hub does not require its first-boot unit") (
        lib.elem "ah-hub-first-boot.service" (services.ah-fleet-hub.requires or [ ])
      )
      ++ check (p "the load balancer is not the hub's TLS front end") (
        config.services.agent-harbor.load-balancer.enable && hubCfg.tls.enable
      )
      ++ check (p "the REST listener is not on loopback") (hubCfg.rest.host == "127.0.0.1")
      ++ check (p "the discovery unit does not run before the hub") (
        lib.elem "ah-fleet-hub.service" services.ah-hub-volume-mount.before
      )
      ++ check (p "cloud-init is not enabled") config.services.cloud-init.enable
      # -- 5: database profile
      ++ check (p "the build-time database backend is not sqlite") (hubCfg.database.backend == "sqlite")
      # PostgreSQL is provisioned by runtime selection (gated at boot, item 13).
      ++ check (p "postgresql is not provisioned") config.services.agent-harbor.postgresql.enable
      ++ check (p "the hub is not ordered after postgresql") (lib.elem "postgresql.service" hubAfter)
      # The cluster lives at /var/lib/ah/postgresql/16; PostgreSQL's own unit
      # sees it through a bind mount (the volume's root is not traversable by
      # the postgres account).
      ++ check (p "the postgresql data directory is not the volume's postgresql/ directory") (
        lib.elem "/var/lib/ah/postgresql:/run/ah-postgresql" (
          services.postgresql.serviceConfig.BindPaths or [ ]
        )
        && lib.hasPrefix "/run/ah-postgresql/" config.services.agent-harbor.postgresql.database.dataDir
        && mountsData services.postgresql
      )
      # -- 6: access
      ++ check (p "the firewall TCP ports are not 22, 80, 443") (
        lib.sort lib.lessThan ports.allowedTCPPorts == [
          22
          80
          443
        ]
      )
      ++ check (p "the firewall UDP ports are not 9443") (ports.allowedUDPPorts == [ 9443 ])
      ++ check (p "sshd allows passwords") (
        config.services.openssh.enable && config.services.openssh.settings.PasswordAuthentication == false
      )
      # -- 8: first-boot access and payload (milestone M6, "Known limits of the
      # image"): the break-glass account, no root login, the payload consumer,
      # and the dormant enrollment daemon the import of its module must leave
      # dormant.
      ++ check (p "sshd permits root login") (config.services.openssh.settings.PermitRootLogin == "no")
      ++ check (p "the admin account is not a key-only wheel user with passwordless sudo") (
        config.users.users.admin.isNormalUser
        && config.users.users.admin.hashedPassword == "!"
        && lib.elem "wheel" config.users.users.admin.extraGroups
        && !config.security.sudo.wheelNeedsPassword
      )
      ++
        check (p "the payload consumer ah-bootstrap-from-carrier is missing or does not require the mount")
          (
            services ? ah-bootstrap-from-carrier
            && mountsData services.ah-bootstrap-from-carrier
            && lib.elem "ah-fleet-hub.service" services.ah-bootstrap-from-carrier.before
          )
      # Decision G (approved 2026-11-26 by operator, relayed by fm-mgr): the
      # creator key is installed whatever the selection did; the consumer stays
      # behind the selection and runs after the key step.
      ++ check (p "the creator key unit is missing, mounts no data volume, or is tied to the selection") (
        services ? ah-hub-creator-key
        && mountsData services.ah-hub-creator-key
        && lib.elem "multi-user.target" services.ah-hub-creator-key.wantedBy
        && lib.elem "cloud-config.service" services.ah-hub-creator-key.after
        && !lib.elem "ah-hub-selection.service" (
          (services.ah-hub-creator-key.after or [ ]) ++ (services.ah-hub-creator-key.requires or [ ])
        )
        && lib.hasSuffix "bootstrap-from-carrier --creator-key-only" services.ah-hub-creator-key.serviceConfig.ExecStart
      )
      ++ check (p "the payload consumer does not run after the creator key step") (
        lib.elem "ah-hub-creator-key.service" services.ah-bootstrap-from-carrier.after
        && lib.elem "ah-hub-selection.service" services.ah-bootstrap-from-carrier.requires
      )
      ++ check (p "the enrollment daemon is not dormant (imported only for its account)") (
        !config.services.agent-harbor.enrollment-daemon.enable
        && (services.ah-enrollment-daemon.wantedBy or [ ]) == [ ]
        && (services.ah-enrollment-daemon.unitConfig.RefuseManualStart or false) == true
        && config.users.users ? ah-enroll
      )
      ++ check (p "the discovery unit does not wait for the config stage (disk_setup)") (
        lib.elem "cloud-config.service" services.ah-hub-volume-mount.after
      )
      ++ check (p "cloud-init regenerates the ssh host keys") (
        config.services.cloud-init.settings.ssh_deletekeys == false
        && config.services.cloud-init.settings.ssh_genkeytypes == [ ]
      )
      # -- 9: appliance polish. The udev rules are what makes `/dev/sdf` exist on
      # a Nitro instance (the volume is `/dev/nvme1n1` to the kernel); only a
      # real instance proves the symlink, here the rules' presence is pinned.
      ++ check (p "the EC2 udev rules (amazon-ec2-utils) are not installed") (
        lib.any (pkg: (pkg.pname or "") == "amazon-ec2-utils") config.services.udev.packages
      )
      ++ check (p "cloud-init is not on the system PATH") (
        lib.any (pkg: (pkg.pname or "") == "cloud-init") config.environment.systemPackages
      )
      ++ check (p "/boot (the ESP) is not mounted umask=0077") (
        lib.elem "umask=0077" (config.fileSystems."/boot".options or [ ])
      )
      # The kernel's /dev/console is the LAST `console=` parameter. Units that
      # log to `journal+console` (the selection unit's refusal, spec Runtime
      # Selection section 6: "on the journal and the serial console") reach a
      # cloud's console log only when the serial device is that last one; found
      # on the real image (milestone M6, REAL IMAGE BOOT, DECISION A).
      ++
        check
          (p "/dev/console is not the serial port (the last console= parameter must be ttyS0 or ttyAMA0)")
          (
            let
              consoles = lib.filter (lib.hasPrefix "console=") config.boot.kernelParams;
            in
            consoles != [ ]
            && lib.hasPrefix "console=tty" (lib.last consoles)
            && !(lib.hasPrefix "console=tty0" (lib.last consoles))
          )
      ++ check (p "the payload consumer does not skip the enrollment daemon trigger") (
        (services.ah-bootstrap-from-carrier.environment.AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER or "") == "1"
      )
      # -- 11: runtime selection
      ++ check (p "runtime selection is not on") hubCfg.runtimeSelection.enable
      ++ check (p "the selection unit is missing") (services ? ah-hub-selection)
      ++ (
        let
          sel = "ah-hub-selection.service";
          follows = unit: lib.elem sel (unit.requires or [ ]) && lib.elem sel (unit.after or [ ]);
        in
        lib.concatMap
          (unit: check (p "${unit} does not require and follow the selection") (follows services.${unit}))
          [
            "ah-fleet-hub"
            "ah-hub-first-boot"
            "ah-hub-tls-internal"
            "ah-hub-sqlite-backup"
            "ah-hub-postgres-dir"
            "postgresql"
            "postgresql-setup"
            "nginx"
            "ah-bootstrap-from-carrier"
            "ah-enrollment-daemon"
            "ah-hub-gateway-env"
          ]
        # -- 13: the database is a runtime choice
        ++
          lib.concatMap
            (
              unit:
              check (p "${unit} is not gated on the db-postgresql marker") (
                lib.toList (services.${unit}.unitConfig.ConditionPathExists or [ ]) == [
                  "/run/ah-hub/selection/db-postgresql"
                ]
              )
            )
            [
              "ah-hub-postgres-dir"
              "postgresql"
              "postgresql-setup"
            ]
        # Decision J (approved 2026-11-26 by operator, relayed by fm-mgr): pgBackRest
        # keeps the PostgreSQL profile's backups, in a repository on the volume,
        # and its units run only when PostgreSQL was selected.
        ++ check (p "pgBackRest backups are not enabled with the repository on the volume") (
          config.services.agent-harbor.postgresql.backup.enable
          && config.services.agent-harbor.postgresql.backup.repositoryPath == "/run/ah-postgresql/pgbackrest"
          && config.services.agent-harbor.postgresql.backup.retentionFull == 2
          && config.services.agent-harbor.postgresql.backup.retentionDiff == 7
        )
        ++
          lib.concatMap
            (
              unit:
              check
                (p "${unit} is not gated on db-postgresql, bound to the volume view and ordered after the directory unit")
                (
                  lib.toList (services.${unit}.unitConfig.ConditionPathExists or [ ]) == [
                    "/run/ah-hub/selection/db-postgresql"
                  ]
                  && lib.elem "/var/lib/ah/postgresql:/run/ah-postgresql" (
                    services.${unit}.serviceConfig.BindPaths or [ ]
                  )
                  && mountsData services.${unit}
                  && lib.elem "ah-hub-postgres-dir.service" (services.${unit}.after or [ ])
                  && lib.elem "ah-hub-selection.service" (services.${unit}.requires or [ ])
                )
            )
            [
              "pgbackrest-stanza-create"
              "pgbackrest-full"
              "pgbackrest-diff"
              "pgbackrest-incr"
            ]
        ++
          lib.concatMap
            (
              timer:
              check (p "${timer} is not gated on db-postgresql") (
                lib.toList (config.systemd.timers.${timer}.unitConfig.ConditionPathExists or [ ]) == [
                  "/run/ah-hub/selection/db-postgresql"
                ]
              )
            )
            [
              "pgbackrest-full"
              "pgbackrest-diff"
              "pgbackrest-incr"
            ]
        ++ check (p "the WAL archive command does not name the configuration file") (
          lib.hasInfix "--config=" config.services.postgresql.settings.archive_command
        )
        # Decision K (approved 2026-11-26 by operator, relayed by fm-mgr): the
        # selection refuses PostgreSQL below the memory minimum, 7 GiB by default.
        ++
          check (p "the selection unit does not pass the PostgreSQL memory minimum (7168 MiB by default)")
            (
              config.services.agent-harbor.fleet-hub.runtimeSelection.postgresMinMemoryMiB == 7168
              && lib.hasInfix "--postgres-min-memory-mib 7168" services.ah-hub-selection.serviceConfig.ExecStart
            )
        ++ check (p "the SQLite snapshot is not gated on db-sqlite") (
          lib.elem "/run/ah-hub/selection/db-sqlite" (
            lib.toList (services.ah-hub-sqlite-backup.unitConfig.ConditionPathExists or [ ])
          )
          && lib.elem "/run/ah-hub/selection/db-sqlite" (
            lib.toList (config.systemd.timers.ah-hub-sqlite-backup.unitConfig.ConditionPathExists or [ ])
          )
        )
        ++ check (p "the hub is gated on a database marker (it must run on either database)") (
          !(lib.any (lib.hasPrefix "/run/ah-hub/selection/db-") (
            lib.toList (services.ah-fleet-hub.unitConfig.ConditionPathExists or [ ])
          ))
        )
        ++ check (p "the hub does not require and follow PostgreSQL and its setup unit") (
          lib.all (u: lib.elem u services.ah-fleet-hub.requires && lib.elem u services.ah-fleet-hub.after) [
            "postgresql.service"
            "postgresql-setup.service"
          ]
        )
        ++ check (p "the hub's unit carries AH_HUB_POSTGRES_URL (only hub.env may)") (
          !(services.ah-fleet-hub.environment ? AH_HUB_POSTGRES_URL)
        )
        ++ check (p "a boot-time rule creates postgresql/ on the volume (sqlite must leave it absent)") (
          !(lib.any (lib.hasInfix "/var/lib/ah/postgresql") config.systemd.tmpfiles.rules)
        )
        ++ check (p "the selection does not run after the volume mount and the config stage") (
          lib.all (u: lib.elem u services.ah-hub-selection.after) [
            "ah-hub-volume-mount.service"
            "cloud-init.service"
            "cloud-config.service"
          ]
        )
        ++ check (p "the hub does not read the selection's environment file") (
          lib.elem "-/run/ah-hub/selection/hub.env" (
            services.ah-fleet-hub.serviceConfig.EnvironmentFile or [ ]
          )
        )
        # Stage 3: nginx serves every realised TLS mode, so it is not gated on
        # a TLS marker, and it reads its certificate from the TLS slot, which
        # follows the selection and the internal CA's unit.
        ++ check (p "nginx is conditional on a TLS marker") (
          !(lib.any (lib.hasPrefix "/run/ah-hub/selection/tls-") (
            lib.toList (services.nginx.unitConfig.ConditionPathExists or [ ])
          ))
        )
        ++ check (p "the TLS slot unit does not require and follow the selection and the internal CA") (
          follows services.ah-hub-tls-slot
          && lib.elem "ah-hub-tls-internal.service" services.ah-hub-tls-slot.after
          && lib.elem "ah-hub-tls-internal.service" services.ah-hub-tls-slot.requires
        )
        ++ check (p "nginx does not require and follow the TLS slot") (
          lib.elem "ah-hub-tls-slot.service" services.nginx.requires
          && lib.elem "ah-hub-tls-slot.service" services.nginx.after
        )
        ++
          check
            (p "the load balancer is not in the runtime mode (domain and certificate unknown at build time)")
            (
              config.services.agent-harbor.load-balancer.tls.mode == "runtime"
              && config.security.acme.certs == { }
              && config.services.agent-harbor.load-balancer.domain == ""
            )
        ++ check (p "nginx does not read its certificate and key from the TLS slot as credentials") (
          lib.sort lib.lessThan services.nginx.serviceConfig.LoadCredential == [
            "tls.crt:/run/ah-hub/tls/fullchain.pem"
            "tls.key:/run/ah-hub/tls/key.pem"
          ]
        )
        ++ check (p "port 80 does not redirect through the generated fragment") (
          let
            http = config.services.nginx.virtualHosts."ah-load-balancer-http";
          in
          lib.hasInfix "include /run/ah-hub/tls/redirect.conf;" http.locations."/".extraConfig
        )
        ++
          check (p "the build-time boot rules create identity/tls-internal or acme/ (custom creates neither)")
            (
              !(lib.any (
                rule: lib.hasInfix "identity/tls-internal" rule || lib.hasInfix "/acme " rule
              ) config.systemd.tmpfiles.rules)
            )
        # Stage 5: the ACME client is part of the one image and runs only with
        # the `tls-acme` marker (a condition, never `enable`), from the timer.
        ++ (
          let
            acmeSvc = services.ah-hub-acme or { };
            acmeTimer = config.systemd.timers.ah-hub-acme or { };
            marker = "/run/ah-hub/selection/tls-acme";
            gated = unit: lib.toList (unit.unitConfig.ConditionPathExists or [ ]) == [ marker ];
          in
          check (p "the ACME service and its timer do not exist in the one image") (
            services ? ah-hub-acme && config.systemd.timers ? ah-hub-acme
          )
          ++
            check
              (p "the ACME service is not gated on the tls-acme marker alone, or does not require and follow the selection")
              (gated acmeSvc && follows acmeSvc)
          ++
            check
              (p "the ACME timer is not gated on the tls-acme marker, or does not require and follow the selection")
              (gated acmeTimer && follows acmeTimer)
          ++
            check (p "the ACME service starts at boot by itself (it must start from the timer: no wantedBy)")
              ((acmeSvc.wantedBy or [ ]) == [ ])
          ++ check (p "the ACME timer is not wanted by timers.target, or does not retry hourly") (
            lib.elem "timers.target" (acmeTimer.wantedBy or [ ])
            && (acmeTimer.timerConfig.OnUnitInactiveSec or "") == "1h"
          )
          # `Requires=` nginx would propagate the restart the unit itself asks
          # for back to the unit.
          ++ check (p "the ACME service requires nginx (a restart would kill it) or does not follow it") (
            !(lib.elem "nginx.service" (acmeSvc.requires or [ ]))
            && lib.elem "nginx.service" (acmeSvc.after or [ ])
          )
          ++
            check (p "the ACME directory is not Let's Encrypt's by default, or is not the unit's environment")
              (
                hubCfg.acme.directoryUrl == "https://acme-v02.api.letsencrypt.org/directory"
                && acmeSvc.environment.AH_ACME_DIRECTORY_URL == hubCfg.acme.directoryUrl
              )
          ++ check (p "the ACME unit is not ordered after the slot unit, or does not require it") (
            lib.elem "ah-hub-tls-slot.service" (acmeSvc.after or [ ])
            && lib.elem "ah-hub-tls-slot.service" (acmeSvc.requires or [ ])
          )
          ++
            check
              (p "the load balancer does not serve the HTTP-01 challenge from the tmpfs webroot, or loses the 308 redirect")
              (
                let
                  http = config.services.nginx.virtualHosts."ah-load-balancer-http";
                  challenge = http.locations."^~ /.well-known/acme-challenge/".extraConfig or "";
                in
                lib.hasInfix "root /run/ah-hub/acme-challenge;" challenge
                && lib.hasInfix "include /run/ah-hub/tls/redirect.conf;" http.locations."/".extraConfig
              )
          # The ACME units are the only ones named after ACME: NixOS's own
          # `security.acme` units (acme-*) are not in the image.
          ++ check (p "a NixOS security.acme unit exists in the appliance") (
            lib.all (n: !(lib.hasPrefix "acme-" n)) (lib.attrNames services)
            && lib.all (n: !(lib.hasPrefix "acme-" n)) (lib.attrNames config.systemd.timers)
          )
        )
      )
      # -- 7: the public address reaches the hub
      ++ check (p "the hub does not read the generated gateway environment") (
        lib.elem "-/run/ah-hub-gateway/gateway.env" (
          services.ah-fleet-hub.serviceConfig.EnvironmentFile or [ ]
        )
      )
      ++ check (p "the hub's executor gateway fallback is not on the fleet port") (
        hubCfg.gatewayUrl == "https://127.0.0.1:9443"
      );

  evalProblems = lib.concatMap perConfiguration systems ++ lib.concatMap perSystemFormats systems;
in
pkgs.runCommand "ah-oss-hub-appliance-eval-test"
  {
    EVAL_PROBLEMS = lib.concatStringsSep "\n" evalProblems;
  }
  ''
    if [ -n "$EVAL_PROBLEMS" ]; then
      printf '%s\n' "$EVAL_PROBLEMS" >&2
      exit 1
    fi
    touch "$out"
  ''
