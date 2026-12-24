# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test that BOOTS the OSS Hub appliance configuration the cloud
# launchers use (nix/ah-oss-hub-appliance.nix, the `ah-oss-hub-<system>` profile
# of nix/ah-oss-hub-images.nix; specs/One-Click-Cloud-Launchers.md § Appliance
# Architecture, § First-boot UserData; milestone M6) with cloud-init consuming a
# NoCloud seed that carries the cloud-config document a launcher sends, and a
# second, blank disk standing for the attached data volume.
#
# The evaluation test (ah-oss-hub-appliance-eval-test.nix) checks how the
# configuration renders; this one checks what the booted system does with the
# launcher's document, which is where the four defects of the first boot were
# found (milestone M6, "Known limits of the image"):
#
#   1. /var/lib/ah/bootstrap.json (the hub's own `BootstrapPayload`) is consumed
#      by `ah server bootstrap-from-carrier` (Cloud-VM-Bootstrap-Wire.md §§4, 9):
#      the service-owned copy is staged, the enrollment registry is seeded and
#      the transient handoff is gone;
#   2. the payload survives the data volume's mount: cloud-init writes files
#      before it formats the volume, so a file written under /var/lib/ah lands on
#      the root file system and is hidden when the volume is mounted over it;
#   3. the Hetzner document writes ah-hub-volume-mount.service into
#      /etc/systemd/system, which NixOS keeps generated and read-only, so cloud-init
#      must finish without errors although the image ships that unit itself;
#   4. SSH: the payload names the break-glass user `admin` and the operator's
#      key; the image provides that account, key-only, with sudo (the spec's
#      `ssh <user>@<host> sudo ah server bootstrap-token`).
#
# Three machines, each given the real launcher document and a real second disk:
#
# * `hetzner`: packaging/cloud-launchers/hetzner/cloud-init.yaml (the document
#   the Hetzner console and launch-hcloud.sh use; the crate's validation test
#   keeps it equal to `render_launcher_cloud_config`). The volume is a blank
#   virtio-scsi disk whose vendor/product/serial make udev name it
#   /dev/disk/by-id/scsi-0HC_Volume_<id>, as Hetzner does; the document has no
#   fs_setup, so ah-hub-volume-mount.service must find it, format it and mount it.
# * `aws`: packaging/cloud-launchers/terraform/aws/user-data.yaml.tftpl (the AWS
#   document; its `fs_setup` formats /dev/sdf). The same blank disk is linked as
#   /dev/sdf by a udev rule of this test. That rule is the one piece of the
#   machine that is not the shipped image: on AWS the `/dev/sdf` name of an NVMe
#   volume comes from the provider's udev rules (`amazon-ec2-utils`, which the
#   image ships and the checks below find installed), whose `ebsnvme-id` reads
#   the name from the identify data a real EBS volume returns. QEMU's emulated
#   disks return none, so real Nitro naming is not reproducible in a VM and the
#   `/dev/sdf` link here only stands in for it (milestone M3, "Known limits"):
#   what is tested is the image's behaviour once the name exists, plus that the
#   shipped rules are present.
# * `retained`: the AWS document with a disk that already carries an `ah-data`
#   file system and a sentinel file, as a retained volume re-attached to a new
#   instance does. It must be mounted as it is: same UUID, sentinel intact, and
#   cloud-init must not even try to format it (the volume is formatted only
#   when blank). It then also covers decision L (approved 2026-11-26): a
#   different launch's root-owned handoff on the volume keeps the volume's
#   staged state and still installs its creator key.
# * `recoverold` and `recovernew` (milestone M8, the test
#   retained_volume_recovery_boots_the_same_hub; spec § Recovering a hub onto a
#   retained data volume): ONE writable data volume, a raw file in the test
#   driver's shared directory, attached to two instances in turn, as a
#   launcher's `existing_data_volume_id` attaches a retained volume to a new
#   instance. `recoverold` boots on it blank, is claimed (its bootstrap token
#   redeemed for an API key that writes a draft) and is powered off;
#   `recovernew`, a fresh root disk with another launcher document (another
#   vm_id and creator key, PostgreSQL asked for), boots on the written volume
#   and must be the same hub: same file system, the record applied with the
#   new document's drift logged (internal CA and SQLite stay), the claim, the
#   owner's key hash, the internal CA's root and the enrollment state byte for
#   byte, the owner's API key and its draft still served, no bootstrap token,
#   the first-boot unit skipped, and the new creator key accepted for `admin`.
#   The volume also carries an unconsumed handoff of the former launch (as a
#   refused boot leaves it): the new launch's handoff replaces it, and the
#   former creator key is refused. A probe then puts a handoff on the root
#   file system under the mount, as cloud-init leaves it when it writes before
#   the mount, and restarts the mount unit: this launch's copy must replace
#   the one on the volume.
#
# Runtime selection (specs/One-Click-Cloud-Launchers.md § Runtime Selection of
# TLS Mode and Database, § 8 scenarios internal-ca/sqlite and the refusals that
# need no further mode; stage 2 of the selector). The three machines above carry
# a launcher document whose `hub-launcher.env` asks for the defaults, so they
# also show, on the booted image: the selection record on the volume (internal
# CA, SQLite, source launcher document, mode 0600, owned by the hub's account),
# the tmpfs markers, nginx serving the internal CA's chain, the bootstrap token
# minted after the selection, and, on `aws`, a reboot that keeps the choice and
# does not rewrite the record. Two more machines carry a document the selector
# must refuse and show the fail-closed behaviour of § 6:
#
# * `refused`: the AWS document with a key the contract does not know
#   (`AH_FUTURE_KEY`); then, in place, a malformed line;
# * `absent`: the AWS document whose `hub-launcher.env` is written under another
#   name, so the file the selector reads does not exist after cloud-init's
#   config stage.
#
# Each refusal asserts the unit failed with a message naming the key, that no
# listener exists on 80, 443, 9443 or the hub's and PostgreSQL's ports (read
# from `ss -lntu`, not from firewall rules), that the hub, nginx, the CA, the
# token unit and the payload consumer never started, that no record, CA, token
# or PostgreSQL directory exists, and that sshd and cloud-init are up. The
# operator can then log in as `admin` (spec section 6, decision G approved
# 2026-11-26): the creator key is installed by `ah-hub-creator-key.service`,
# which does not depend on the selection, so the test logs in over ssh with the
# operator's key, reads the refusal with `sudo ah server status`, and asserts
# the enrolling consumer did not start and no payload was staged.
#
# Operator-supplied certificate (spec § 8 scenario custom, § 6 refusals for it;
# stage 3 of the selector). Two more machines carry a document that names
# certificate and key files, which the document's own `write_files` puts on the
# instance (the operator's files; the launcher only passes their paths):
#
# * `custom`: a throwaway CA and a server certificate (made in this file with
#   openssl; nothing of it is a real credential) at /etc/ah/tls, with
#   AH_PUBLIC_DOMAIN=hub.example.test and the mode left at `auto`, so the
#   precedence "custom files first" is what selects. nginx must serve exactly
#   the operator's chain (compared certificate by certificate), the client
#   trusts only the throwaway CA, port 80 answers 308 to the domain, no
#   `identity/tls-internal` and no `acme/` exist, the ACME units were never
#   started, the token carries no `_fp_` suffix, the hub is healthy, the files
#   are read again at each nginx start (replaced, then nginx restarted) and a
#   reboot keeps the record byte for byte;
# * `customrefused`: the same files plus a wrong key, a PKCS#1 and a SEC1 key
#   and a chain in the wrong order; each spec § 6 refusal for custom is shown
#   in place by rewriting hub-launcher.env and restarting the selection (a
#   refusal writes no record, so the next case selects again), and the last
#   cases are ACME without an email and ACME without a domain (§ 6).
#
# ACME as a runtime choice (spec § 8 scenario acme, § 3 acme column; stage 5 of
# the selector). Two more machines: `acme` runs pebble, the ACME test server
# shipped with nixpkgs (nixos/tests/common/acme/server: pebble on `acme.test`,
# its directory at https://acme.test/dir, validation of HTTP-01 on port 80 of
# the target name, `PEBBLE_VA_NOSLEEP` set), and `acmehub` is the appliance
# image given the AWS document with `AH_PUBLIC_DOMAIN=hub.example.test` and an
# email, mode left at `auto`. The domain resolves to `acmehub` through the
# `acme` machine's /etc/hosts (nixpkgs' module derives that only from
# `security.acme` certificates, which the hub does not use). The ACME directory
# is the module's `acme.directoryUrl` option, not the document, and lego trusts
# pebble's test CA through `acme.extraEnvironment` (`LEGO_CA_CERTIFICATES`).
# The scenario boots the hub while pebble is stopped, so the first order fails
# (started by the timer, 30 s after boot): the unit fails and says why, port
# 443 serves the placeholder certificate and never the internal CA's, and
# port 80 already answers a planted challenge file and 308 for everything
# else. Pebble is then started and the unit run again (the timer's hourly
# retry is configured, not waited for): the certificate on 443 is the one
# pebble issued (and a client that trusts pebble's root, fetched from its
# management API, verifies it for the domain); no internal CA exists; the
# token has no `_fp_` suffix. The unit is run twice more: a run that finds a
# fresh certificate changes nothing and does not restart nginx, a run with
# `AH_ACME_RENEW_DAYS` forced beyond the certificate's life renews it (new
# serial) and restarts nginx onto it. A reboot serves the issued certificate
# from the first request (no placeholder) and keeps the record.
#
# PostgreSQL as a runtime choice (spec § 8 scenario postgresql, § 2 and § 6 for
# the other database's data; stage 4a of the selector). The launcher's
# `database_backend` parameter (stage 4b) writes `AH_DATABASE_BACKEND` into
# every document, so these machines take their value from the real template's
# `${database_backend}` placeholder, as the launcher's parameter does, and no
# helper edits the document. Four more machines:
#
# * `pgsql`: the AWS document with `database_backend` = `postgresql` (internal
#   CA). The record names PostgreSQL, the `db-postgresql` marker exists and
#   `db-sqlite` does not, the cluster is on the volume
#   (`postgresql/16/PG_VERSION`, `0700` `postgres`), PostgreSQL, its
#   data-directory unit and its setup unit started after the selection and the
#   hub after them, the hub reads `AH_HUB_POSTGRES_URL` from the selector's
#   `hub.env`, a REST write lands in PostgreSQL (and not in the per-host SQLite
#   file) and survives a hub restart, the SQLite snapshot timer never started,
#   and a reboot keeps the record byte for byte and the same cluster (system
#   identifier);
# * `pgcustom`: the same choice with the operator's certificate (custom plus
#   PostgreSQL): nginx serves the operator's chain and the hub runs on
#   PostgreSQL;
# * `pgvolsqlite`: a retained volume that holds a PostgreSQL cluster, asked for
#   SQLite (the parameter's default) by the document: the selection is refused, naming
#   the database key; nothing starts, and the cluster is neither migrated nor
#   touched;
# * `sqlitevolpg`: a retained volume that holds SQLite hub state, asked for
#   PostgreSQL: refused likewise, the SQLite file untouched and no
#   `postgresql/` created. The volume's root is owned by a uid that is not
#   this image's `ah` and has an unusual mode (another image wrote it): the
#   refused boot leaves both as they were, and no boot-time tmpfiles rule
#   names the volume.
#
# Changing the choice on purpose (spec § 5, `ah server hub-select --reset`; at
# the end of the `aws` machine's run, after its reboot): the command refuses
# while the hub runs and leaves the record alone; with the hub stopped it
# removes the record and nothing else (the SQLite file, the internal CA and
# the launcher file stay) and a second run is a no-op; the next selection
# resolves the edited input again, so PostgreSQL next to the SQLite data is
# refused (no record, no `postgresql/`, the hub does not start); once the
# database is corrected the new record holds the new input, `ah server status`
# shows no drift, the CA's root is unchanged and the hub is healthy.
#
# The PostgreSQL profile's memory settings are sized for the specified 8 GiB
# hosts; the test machines have 3 GiB, so the test lowers `sharedBuffers`,
# `effectiveCacheSize` and `maxConnections` as ah-fleet-hub-volume-test.nix does
# for its `pghub` (a fact of the VM, not of the image).
#
# No mocks of the system under test: the real appliance configuration, systemd,
# cloud-init, udev, ext4, nginx, sshd and the real `ah` binary. The test-only
# facts are the machine layout, the snakeoil SSH key pair, the documentation
# address 203.0.113.7 standing for the instance's public address, and the
# udev rule above. The `ah` binary is the packaged one (flake check) or a
# locally built one (tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh appliance);
# the build-time PostgreSQL profile is covered by
# ah-fleet-hub-volume-test.nix; here the database is the launcher document's
# choice.
#
# Run it against a locally built `ah` with
# `tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh appliance`, or against the
# packaged one with
# `nix build .#checks.x86_64-linux.ah-oss-hub-appliance-boot-test`.

{
  repo ? ../../..,
  system ? builtins.currentSystem,
  pkgs ? (builtins.getFlake "git+file://${toString repo}").inputs.nixpkgs.legacyPackages.${system},
  # A locally built `ah` executable (run-fleet-hub-test.sh)…
  ahBinary ? null,
  # … or a package providing bin/ah (the flake check).
  ahPackage ? null,
  # Store paths of the shared libraries `ahBinary` links against.
  runtimeLibraryPath ? [ ],
}:

let
  inherit (pkgs) lib;

  ahPkg = import ./ah-vm-test-package.nix {
    inherit
      pkgs
      ahPackage
      ahBinary
      runtimeLibraryPath
      ;
    testName = "oss-hub-appliance-boot-test";
  };

  applianceModule = ../../ah-oss-hub-appliance.nix;
  launcherDir = ../../../packaging/cloud-launchers;

  # The appliance configuration evaluated on its own, to read the data volume's
  # mount exactly as the image declares it. The test VM framework replaces
  # `fileSystems` wholesale (qemu-vm.nix: mkVMOverride of
  # `virtualisation.fileSystems`), so the declaration is handed over again here
  # and the image's own value, not a copy of it, is what the VM mounts.
  applianceEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
    inherit system;
    modules = [
      applianceModule
      { services.agent-harbor.fleet-hub.package = ahPkg; }
    ];
  };
  dataMount = applianceEval.config.fileSystems."/var/lib/ah";

  keys = import (pkgs.path + "/nixos/tests/ssh-keys.nix") pkgs;
  operatorKey = keys.snakeOilEd25519PublicKey;
  # The instance's public address as the launcher would put first in AH_TLS_SANS.
  publicAddress = "203.0.113.7";

  # -- The launcher documents, with the launcher's own parameters substituted ---
  hetznerDocument =
    builtins.replaceStrings
      [
        "__AH_VM_ID__"
        "__AH_SSH_PUBLIC_KEY__"
        "__AH_SSH_CIDR__"
        "__AH_TLS_SANS__"
        "__AH_TLS_MODE__"
        "__AH_PUBLIC_DOMAIN__"
        "__AH_ACME_EMAIL__"
        "__AH_CUSTOM_CERTIFICATE_FILE__"
        "__AH_CUSTOM_KEY_FILE__"
        "__AH_DATABASE_BACKEND__"
      ]
      [
        "ah-hub-hetzner"
        operatorKey
        "127.0.0.0/8"
        publicAddress
        "auto"
        ""
        ""
        ""
        ""
        "sqlite"
      ]
      (builtins.readFile (launcherDir + "/hetzner/cloud-init.yaml"));

  awsDocumentWith =
    {
      vmId ? "ah-hub-aws",
      mode ? "auto",
      domain ? "",
      email ? "",
      certificateFile ? "",
      keyFile ? "",
      databaseBackend ? "sqlite",
      sshPublicKey ? operatorKey,
    }:
    builtins.replaceStrings
      [
        "\${vm_id}"
        "\${ssh_public_key}"
        "\${ssh_cidr}"
        "\${tls_sans}"
        "\${tls_mode}"
        "\${public_domain}"
        "\${acme_email}"
        "\${custom_certificate_file}"
        "\${custom_key_file}"
        "\${database_backend}"
      ]
      [
        vmId
        sshPublicKey
        "127.0.0.0/8"
        publicAddress
        mode
        domain
        email
        certificateFile
        keyFile
        databaseBackend
      ]
      (builtins.readFile (launcherDir + "/terraform/aws/user-data.yaml.tftpl"));
  awsDocument = awsDocumentWith { };

  # The operator's files, as the document would find them on the instance: the
  # launcher passes only paths, so the test's document carries the files in its
  # own `write_files` (the marker is replaced by `mkSeed`).
  tlsDir = "/etc/ah/tls";
  withOperatorFiles =
    document: builtins.replaceStrings [ "fs_setup:" ] [ "@@EXTRA_WRITE_FILES@@\nfs_setup:" ] document;
  customDocument = withOperatorFiles (awsDocumentWith {
    vmId = "ah-hub-custom";
    domain = "hub.example.test";
    certificateFile = "${tlsDir}/server-chain.crt";
    keyFile = "${tlsDir}/server.key";
  });
  # The first refusal of the series: a key that is not the certificate's. The
  # script rewrites hub-launcher.env for the others.
  customRefusedDocument = withOperatorFiles (awsDocumentWith {
    vmId = "ah-hub-customrefused";
    certificateFile = "${tlsDir}/server-chain.crt";
    keyFile = "${tlsDir}/other.key";
  });

  # A throwaway CA and certificates for the custom scenario (made at build
  # time; real credentials never appear in the test). `server` and `renewed`
  # are two certificates of the same CA for the same names with different
  # keys: the test replaces the first by the second to show that the files are
  # read again at each nginx start. All keys are PKCS#8, which is what the
  # selector can match against the certificate; `pkcs1.key` and `sec1.key` are
  # the two forms it refuses with the conversion command.
  tlsFixtures = pkgs.runCommand "ah-custom-tls-fixtures" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    mkdir -p "$out"
    cd "$out"
    ec() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1"; }
    ec ca.key
    openssl req -x509 -new -key ca.key -sha256 -days 36500 \
      -subj "/CN=Operator Test CA" \
      -addext "basicConstraints=critical,CA:TRUE" \
      -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.crt
    leaf() {
      ec "$1.key"
      openssl req -new -key "$1.key" -subj "/CN=hub.example.test" -out "$1.csr"
      printf 'subjectAltName=DNS:hub.example.test,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' > "$1.ext"
      openssl x509 -req -in "$1.csr" -CA ca.crt -CAkey ca.key -set_serial "$2" \
        -days 36500 -sha256 -extfile "$1.ext" -out "$1.crt"
      cat "$1.crt" ca.crt > "$1-chain.crt"
    }
    leaf server 101
    leaf renewed 102
    ec other.key
    cat ca.crt server.crt > wrong-order-chain.crt
    openssl genrsa -traditional -out pkcs1.key 2048
    openssl ecparam -name prime256v1 -genkey -noout -out sec1.key
    rm -f ./*.csr ./*.ext ca.key
  '';

  # The refusal variants of the AWS document (see the header). The unknown key
  # goes in front of the first key of `hub-launcher.env`; the absent file is the
  # same entry under another path, so cloud-init writes it where the selector
  # does not look.
  awsDocumentUnknownKey =
    builtins.replaceStrings
      [ "      AH_TLS_MODE=auto" ]
      [ "      AH_FUTURE_KEY=1\n      AH_TLS_MODE=auto" ]
      awsDocument;
  awsDocumentAbsentEnv =
    builtins.replaceStrings
      [ "path: /etc/ah/hub-launcher.env" ]
      [ "path: /etc/ah/hub-launcher.env.not-here" ]
      awsDocument;

  # The PostgreSQL documents: the launcher's `database_backend` parameter, set
  # to `postgresql`, through the real template.
  awsDocumentPostgres = awsDocumentWith {
    vmId = "ah-hub-pgsql";
    databaseBackend = "postgresql";
  };
  customPostgresDocument = withOperatorFiles (awsDocumentWith {
    vmId = "ah-hub-pgcustom";
    domain = "hub.example.test";
    certificateFile = "${tlsDir}/server-chain.crt";
    keyFile = "${tlsDir}/server.key";
    databaseBackend = "postgresql";
  });

  # The ACME scenario: the document gives a public domain and an email, the
  # mode stays `auto`, so the precedence "a domain selects ACME" does the work.
  acmeDomain = "hub.example.test";
  acmeDocument = awsDocumentWith {
    vmId = "ah-hub-acme";
    domain = acmeDomain;
    email = "ops@example.test";
  };

  # A NoCloud seed (https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html):
  # a file system labelled `cidata` holding user-data and meta-data.
  # `files` are written by the document's own `write_files` at the line that
  # holds `@@EXTRA_WRITE_FILES@@` (see `withOperatorFiles`), base64 encoded so
  # a PEM needs no YAML indentation.
  mkSeed =
    name: userData: files:
    pkgs.runCommand "ah-hub-seed-${name}.iso"
      {
        nativeBuildInputs = [
          pkgs.xorriso
          pkgs.gawk
        ];
      }
      ''
        mkdir seed
        : > extra.yaml
        ${lib.concatMapStringsSep "\n" (file: ''
          {
            printf '  - path: %s\n    permissions: "0600"\n    owner: root:root\n    encoding: b64\n    content: ' ${lib.escapeShellArg file.path}
            base64 -w0 ${file.source}
            printf '\n'
          } >> extra.yaml
        '') files}
        awk 'BEGIN { while ((getline line < "extra.yaml") > 0) extra = extra line "\n" }
             $0 == "@@EXTRA_WRITE_FILES@@" { printf "%s", extra; next }
             { print }' ${pkgs.writeText "user-data" userData} > seed/user-data
        printf 'instance-id: iid-ah-hub-%s\nlocal-hostname: ah-hub\n' ${name} > seed/meta-data
        xorriso -as genisoimage -output "$out" -volid cidata -joliet -rock seed
      '';

  operatorFiles =
    names:
    map (n: {
      path = "${tlsDir}/${n.target}";
      source = "${tlsFixtures}/${n.source}";
    }) names;
  customFiles = operatorFiles [
    {
      target = "server-chain.crt";
      source = "server-chain.crt";
    }
    {
      target = "server.key";
      source = "server.key";
    }
  ];
  customRefusedFiles = operatorFiles [
    {
      target = "server-chain.crt";
      source = "server-chain.crt";
    }
    {
      target = "server.key";
      source = "server.key";
    }
    {
      target = "other.key";
      source = "other.key";
    }
    {
      target = "wrong-order-chain.crt";
      source = "wrong-order-chain.crt";
    }
    {
      target = "pkcs1.key";
      source = "pkcs1.key";
    }
    {
      target = "sec1.key";
      source = "sec1.key";
    }
  ];

  # The blank data volume: a sparse raw file with no signature. `snapshot=on`
  # (below) keeps the store file untouched; writes go to a throw-away overlay.
  blankVolume = pkgs.runCommand "ah-data-blank.raw" { } ''
    truncate -s 256M "$out"
  '';

  # PostgreSQL 16 needs more room than the blank volume (initdb, 16 MiB WAL
  # segments).
  blankPostgresVolume = pkgs.runCommand "ah-data-blank-postgres.raw" { } ''
    truncate -s 1024M "$out"
  '';

  # Retained volumes that hold the OTHER database's data (spec § 2: a volume
  # that already holds data). `PG_VERSION` is what the selector reads as a
  # PostgreSQL cluster; the SQLite file carries a migration row, which is what
  # makes a plain SQLite file hub state.
  retainedPostgresVolume =
    pkgs.runCommand "ah-data-retained-postgres.raw" { nativeBuildInputs = [ pkgs.e2fsprogs ]; }
      ''
        mkdir -p content/postgresql/16
        echo 16 > content/postgresql/16/PG_VERSION
        truncate -s 256M "$out"
        mkfs.ext4 -q -L ah-data -d content "$out"
      '';
  retainedRootOwner = "4242:4242";
  retainedRootMode = "40751";
  retainedSqliteVolume =
    pkgs.runCommand "ah-data-retained-sqlite.raw"
      {
        nativeBuildInputs = [
          pkgs.e2fsprogs
          pkgs.sqlite
        ];
      }
      ''
        mkdir -p content/db
        sqlite3 content/db/daemon.sqlite \
          "CREATE TABLE ah_schema_migrations (version INTEGER NOT NULL); INSERT INTO ah_schema_migrations VALUES (1); CREATE TABLE sessions (id TEXT); INSERT INTO sessions VALUES ('earlier-instance');"
        truncate -s 256M "$out"
        # The root as another image's hub left it: an owner that is not this
        # image's `ah` (the account has no fixed uid) and a mode no rule here
        # sets. `mkfs.ext4 -d` does not copy the source directory's mode to
        # the root, so debugfs sets it.
        mkfs.ext4 -q -L ah-data -E root_owner=${retainedRootOwner} -d content "$out"
        debugfs -w -R 'sif / mode 0${retainedRootMode}' "$out"
        debugfs -w -R 'sif / uid ${lib.head (lib.splitString ":" retainedRootOwner)}' "$out"
        debugfs -w -R 'sif / gid ${lib.last (lib.splitString ":" retainedRootOwner)}' "$out"
      '';

  # A volume retained from an earlier instance: an ext4 file system labelled
  # `ah-data` with a fixed UUID and a sentinel file.
  retainedUuid = "5a1ad0c0-7e57-4c0d-9e5a-0ddc0ffee123";
  retainedVolume =
    pkgs.runCommand "ah-data-retained.raw" { nativeBuildInputs = [ pkgs.e2fsprogs ]; }
      ''
        mkdir content
        echo retained-from-an-earlier-instance > content/sentinel
        truncate -s 256M "$out"
        mkfs.ext4 -q -L ah-data -U ${retainedUuid} -d content "$out"
      '';

  # One appliance machine: the image's configuration, the launcher's seed, the
  # volume disk.
  mkNode =
    {
      name,
      seed,
      # A volume image in the store, attached with `snapshot=on` (writes go to a
      # throw-away overlay)…
      volume ? null,
      # … or the name of a writable raw file in the test driver's shared
      # directory ($SHARED_DIR, the same directory for every machine of the
      # test), which a machine started later attaches with what an earlier one
      # wrote: the data volume that outlives its instance (milestone M8). The
      # test script creates the file before the first of those machines boots.
      sharedVolume ? null,
      vendor ? "HC",
      sdfLink ? false,
      postgres ? false,
      # The PostgreSQL memory minimum is on only where a test asks for it: the
      # test machines are far smaller than the 8 GiB class it protects.
      memoryCheck ? false,
      # A further module of this one machine (the ACME scenario's directory).
      extra ? { },
    }:
    { lib, ... }:
    {
      imports = [
        applianceModule
        extra
      ];
      services.agent-harbor.fleet-hub.package = ahPkg;
      services.agent-harbor.fleet-hub.runtimeSelection.postgresMinMemoryMiB = lib.mkIf (!memoryCheck) 0;
      # The appliance and the test framework both give the host name at
      # `mkDefault` priority; the framework's per-machine name is the one wanted.
      networking.hostName = lib.mkOverride 900 name;

      # Two facts of the VM framework, not of the image: its root is a bare virtio
      # disk (no partition for growpart to grow) and every machine has an extra
      # unmanaged eth1 on the test vlan that never comes online. The packaged
      # disk image's own layout (growPartition, ESP) is covered only by booting
      # that image (milestone M6, "Known limits of the image").
      boot.growPartition = lib.mkForce false;
      systemd.network.wait-online.anyInterface = true;

      # The PostgreSQL profile's defaults are sized for the specified 8 GiB
      # hosts (see the header); the nodes that run PostgreSQL get more memory
      # and the lowered settings of ah-fleet-hub-volume-test.nix's `pghub`.
      services.agent-harbor.postgresql.database = {
        sharedBuffers = "128MB";
        effectiveCacheSize = "512MB";
        maxConnections = 100;
      };

      virtualisation = {
        memorySize = if postgres then 3072 else 2048;
        # The image's 20 GiB root is sparse here; a smaller one keeps the test's
        # scratch image small.
        diskSize = lib.mkForce 4096;
        fileSystems."/var/lib/ah" = {
          inherit (dataMount) device fsType options;
        };
        qemu.drives = [
          {
            name = "seed";
            file = "${seed}";
            driveExtraOpts = {
              format = "raw";
              readonly = "on";
            };
          }
        ];
        # The data volume as a virtio-scsi disk with a provider-style identity
        # (vendor HC, product Volume, serial 12345678 -> by-id scsi-0HC_Volume_12345678).
        qemu.options = [
          "-device virtio-scsi-pci,id=scsi-ah"
          (
            if sharedVolume != null then
              "-drive file=\"$SHARED_DIR\"/${sharedVolume},format=raw,if=none,id=ahvol"
            else
              "-drive file=${volume},format=raw,if=none,id=ahvol,snapshot=on"
          )
          "-device scsi-hd,bus=scsi-ah.0,drive=ahvol,vendor=${vendor},product=Volume,serial=12345678"
        ];
      };

      # Synthetic stand-in for the shipped EC2 rules' `/dev/sdf` link (see the
      # `aws` machine above): real Nitro naming cannot be reproduced in QEMU.
      services.udev.extraRules = lib.optionalString sdfLink ''
        SUBSYSTEM=="block", ENV{DEVTYPE}=="disk", ENV{ID_SERIAL}=="0${vendor}_Volume_12345678", SYMLINK+="sdf"
      '';

      environment.systemPackages = with pkgs; [
        curl
        openssl
        openssh
        e2fsprogs
        util-linux
        sqlite
        # `psql` for the checks of PostgreSQL's content (the image's cluster is 16).
        postgresql_16
      ];
    };
in
let
  # The ACME scenario's two machines (see the header). `acme` is pebble; the
  # test domain must resolve to `acmehub` there, for pebble's HTTP-01 request.
  acmeNodes = {
    acme =
      { nodes, ... }:
      {
        imports = [ (pkgs.path + "/nixos/tests/common/acme/server") ];
        networking.hosts.${nodes.acmehub.networking.primaryIPAddress} = [ acmeDomain ];
        environment.systemPackages = [
          pkgs.curl
          pkgs.openssl
        ];
      };
    acmehub = mkNode {
      name = "acmehub";
      seed = mkSeed "acmehub" acmeDocument [ ];
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
      extra =
        { lib, nodes, ... }:
        {
          # A fact of the VM network, not of the image: the appliance's
          # networkd unit asks DHCP on every `en*`/`eth*` link, which is right
          # for a cloud NIC and leaves the test vlan's `eth1`, where pebble is,
          # without an address (no DHCP server there). This machine gives that
          # link the static address the framework assigned and keeps DHCP on
          # the user-mode `eth0` only.
          systemd.network.networks."10-wired".matchConfig.Name = lib.mkForce "eth0";
          systemd.network.networks."20-vlan" = {
            matchConfig.Name = "eth1";
            address = [ "${nodes.acmehub.networking.primaryIPAddress}/24" ];
          };
          # The directory is a NixOS option, not a launcher key. lego verifies
          # pebble's web front end against the test CA through its own
          # environment variable (the option under test, `acme.extraEnvironment`).
          services.agent-harbor.fleet-hub.acme = {
            directoryUrl = "https://${nodes.acme.test-support.acme.caDomain}/dir";
            # Interpolated, not `toString`: the string must carry the store
            # path's context so that the file is in the machine's closure.
            extraEnvironment.LEGO_CA_CERTIFICATES = "${nodes.acme.test-support.acme.caCert}";
          };
        };
    };
  };

  baseNodes = {
    hetzner = mkNode {
      name = "hetzner";
      seed = mkSeed "hetzner" hetznerDocument [ ];
      volume = blankVolume;
    };
    aws = mkNode {
      name = "aws";
      seed = mkSeed "aws" awsDocument [ ];
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    retained = mkNode {
      name = "retained";
      seed = mkSeed "retained" awsDocument [ ];
      volume = retainedVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    refused = mkNode {
      name = "refused";
      seed = mkSeed "refused" awsDocumentUnknownKey [ ];
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    absent = mkNode {
      name = "absent";
      seed = mkSeed "absent" awsDocumentAbsentEnv [ ];
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    custom = mkNode {
      name = "custom";
      seed = mkSeed "custom" customDocument customFiles;
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    pgsql = mkNode {
      name = "pgsql";
      seed = mkSeed "pgsql" awsDocumentPostgres [ ];
      volume = blankPostgresVolume;
      vendor = "AWS";
      sdfLink = true;
      postgres = true;
    };
    pgcustom = mkNode {
      name = "pgcustom";
      seed = mkSeed "pgcustom" customPostgresDocument customFiles;
      volume = blankPostgresVolume;
      vendor = "AWS";
      sdfLink = true;
      postgres = true;
    };
    # Decision K (approved 2026-11-26 by operator, relayed by fm-mgr): PostgreSQL
    # on an instance below the memory minimum (this VM has 2 GiB; the module's
    # threshold is its default) is refused, fail-closed.
    pgsmall = mkNode {
      name = "pgsmall";
      seed = mkSeed "pgsmall" awsDocumentPostgres [ ];
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
      memoryCheck = true;
    };
    pgvolsqlite = mkNode {
      name = "pgvolsqlite";
      seed = mkSeed "pgvolsqlite" (awsDocumentWith { vmId = "ah-hub-pgvolsqlite"; }) [ ];
      volume = retainedPostgresVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    sqlitevolpg = mkNode {
      name = "sqlitevolpg";
      seed = mkSeed "sqlitevolpg" (awsDocumentWith {
        vmId = "ah-hub-sqlitevolpg";
        databaseBackend = "postgresql";
      }) [ ];
      volume = retainedSqliteVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    # Milestone M8, retained_volume_recovery_boots_the_same_hub: one data
    # volume, two instances. `recoverold` launches on it blank and is claimed;
    # `recovernew` is a new instance (a fresh root disk) launched with another
    # launcher document (another vm_id, another creator key, PostgreSQL asked
    # for) on the same, now written, volume.
    recoverold = mkNode {
      name = "recoverold";
      seed = mkSeed "recoverold" (awsDocumentWith { vmId = "ah-hub-recoverold"; }) [ ];
      sharedVolume = "ah-data-recovery.raw";
      vendor = "AWS";
      sdfLink = true;
    };
    recovernew = mkNode {
      name = "recovernew";
      seed = mkSeed "recovernew" (awsDocumentWith {
        vmId = "ah-hub-recovernew";
        databaseBackend = "postgresql";
        sshPublicKey = keys.snakeOilPublicKey;
      }) [ ];
      sharedVolume = "ah-data-recovery.raw";
      vendor = "AWS";
      sdfLink = true;
    };
    customrefused = mkNode {
      name = "customrefused";
      seed = mkSeed "customrefused" customRefusedDocument customRefusedFiles;
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "ah-oss-hub-appliance-boot-test";

  nodes = baseNodes // acmeNodes;

  testScript =
    { nodes, ... }:
    ''
      import json
      import re

      VOL = "/var/lib/ah"
      KEY = "${keys.snakeOilEd25519PrivateKey}"
      # The creator key of the second launch on a retained volume (M8).
      RECOVERY_KEY = "${keys.snakeOilPrivateKey}"
      PG_BIN = "${applianceEval.config.services.agent-harbor.postgresql.package}/bin"
      PUBLIC_ADDRESS = "${publicAddress}"
      RETAINED_UUID = "${retainedUuid}"
      FIX = "${tlsFixtures}"
      TLS_DIR = "${tlsDir}"
      CUSTOM_DOMAIN = "hub.example.test"
      FIX_NOTE = "/etc/ah/tls/server-chain.crt"

      ADMIN_SSH = (
          "ssh -i /root/operator-key -o BatchMode=yes -o StrictHostKeyChecking=no "
          "-o UserKnownHostsFile=/dev/null -o PasswordAuthentication=no admin@127.0.0.1 "
      )

      problems = []

      def expect(machine, what, command, timeout=60):
          """Record, instead of raising, so one run lists every defect."""
          status, output = machine.execute(command, timeout=timeout)
          if status != 0:
              problems.append(f"[{machine.name}] {what}: `{command}` exited {status}: {output.strip()[-400:]}")
          return output

      def poll_cmd(command, tries=60):
          return f"for i in $(seq {tries}); do {command} && exit 0; sleep 2; done; exit 1"

      def boot(machine, allow_reboot=False):
          machine.start(allow_reboot=allow_reboot)
          machine.wait_for_unit("multi-user.target", timeout=600)
          # cloud-init's four stages are done when its status says so.
          machine.execute("cloud-init status --wait", timeout=300)

      def check_volume(machine):
          expect(machine, "the data volume is a mount of its own", f"mountpoint -q {VOL}")
          opts = machine.execute(f"findmnt -no OPTIONS {VOL}")[1].strip().split(",")
          for want in ("nosuid", "nodev"):
              if want not in opts:
                  problems.append(f"[{machine.name}] {VOL} is not mounted {want}: {opts}")
          mounts = machine.execute(f"findmnt -rn -M {VOL} -o SOURCE,FSTYPE")[1].strip().splitlines()
          if len(mounts) != 1:
              problems.append(f"[{machine.name}] {VOL} is mounted {len(mounts)} times (stacked mounts): {mounts}")
          expect(machine, "the volume is ext4", f"test \"$(findmnt -no FSTYPE {VOL} | head -1)\" = ext4")
          expect(machine, "the volume is labelled ah-data", f"test \"$(blkid -s LABEL -o value $(findmnt -no SOURCE {VOL} | head -1))\" = ah-data")

      def check_cloud_init(machine):
          result = machine.execute("cat /run/cloud-init/result.json")[1]
          try:
              errors = json.loads(result)["v1"]["errors"]
          except Exception:
              errors = [f"no readable result.json: {result.strip()[-200:]}"]
          if errors:
              problems.append(f"[{machine.name}] cloud-init reported errors: {errors}")

      def check_host_keys(machine):
          # NixOS's sshd-keygen owns the host keys; cloud-init must leave them be.
          expect(machine, "cloud-init does not regenerate the ssh host keys", "grep -q 'ssh_deletekeys: false' /etc/cloud/cloud.cfg")
          expect(machine, "no host key generation failed", "! journalctl -b --no-pager | grep -q 'Failed generating key type'")

      def check_bootstrap_consumed(machine):
          staged = VOL + "/enrollment-daemon/bootstrap.json"
          expect(machine, "the payload is staged for the enrollment daemon", f"test -s {staged}")
          expect(machine, "the enrollment registry is seeded", f"grep -Eq 'bootstrap[-_]source = \".*/enrollment-daemon/bootstrap.json\"' {VOL}/enrollment-daemon/enrollments.toml")
          expect(machine, "the transient handoff is consumed", f"test ! -e {VOL}/bootstrap.json")
          # A file under /var/lib/ah on the ROOT file system is hidden by the mount.
          expect(
              machine,
              "no payload is left on the root file system under the mount",
              "mkdir -p /mnt/rootview && mount --bind / /mnt/rootview && "
              "test ! -e /mnt/rootview/var/lib/ah/bootstrap.json; "
              "rc=$?; umount /mnt/rootview; exit $rc",
          )

      def trust_instance_ca(machine):
          """The throwaway CA the client trusts is the last certificate of the chain
          the instance was GIVEN (its seed), not the fixtures derivation's copy: the
          fixtures' keys are random per build, and a seed image served from the Nix
          cache can hold an earlier build's CA."""
          machine.succeed(
              "awk '/BEGIN CERTIFICATE/{n++} {b[n]=b[n] $0 \"\\n\"} END{printf \"%s\", b[n]}' "
              f"{TLS_DIR}/server-chain.crt > /root/ca.crt && grep -q 'BEGIN CERTIFICATE' /root/ca.crt"
          )

      def check_admin(machine):
          expect(machine, "sshd refuses root login (Cloud-VM-Bootstrap-Wire.md section 6)", "sshd -T | grep -qx 'permitrootlogin no'")
          expect(machine, "sshd refuses passwords", "sshd -T | grep -qx 'passwordauthentication no'")
          expect(machine, "the enrollment daemon stays dormant", "! systemctl is-active --quiet ah-enrollment-daemon.service")
          expect(machine, "the admin user exists", "id admin")
          expect(machine, "the admin account has no password", "passwd -S admin | grep -Eq '^admin (L|NP) '")
          machine.copy_from_host(KEY, "/root/operator-key")
          machine.succeed("chmod 600 /root/operator-key")
          ssh = ADMIN_SSH
          expect(machine, "ssh as admin with the operator's key", ssh + "id -un | grep -qx admin", timeout=120)
          expect(machine, "admin may sudo", ssh + "sudo -n true")
          token = expect(machine, "admin retrieves the bootstrap token with sudo", ssh + "sudo -n ah server bootstrap-token", timeout=120)
          if "bootstrap_v1_" not in token:
              problems.append(f"[{machine.name}] `sudo ah server bootstrap-token` printed no token: {token.strip()[-200:]}")
          expect(
              machine,
              "ssh with a different key is refused",
              "ssh-keygen -q -t ed25519 -N \"\" -f /root/other-key && ! " + ssh.replace("/root/operator-key", "/root/other-key") + "true",
          )

      def check_different_payload(machine):
          """Decision L (approved 2026-11-26 by operator, relayed by fm-mgr).

          A new launch on a retained volume: its root-owned handoff holds another
          vm_id and another creator key. The volume keeps its staged state and
          registry, the new key is installed, the handoff is scrubbed and the
          unit does not fail. (The new instance is emulated by the handoff
          cloud-init would have written; the code path is the same.)"""
          staged = VOL + "/enrollment-daemon/bootstrap.json"
          registry = VOL + "/enrollment-daemon/enrollments.toml"
          machine.copy_from_host(KEY, "/root/operator-key")
          machine.succeed("chmod 600 /root/operator-key")
          before = expect(machine, "the staged state before the new launch", f"sha256sum {staged} {registry}")
          machine.succeed("ssh-keygen -q -t ed25519 -N \"\" -f /root/new-launch-key")
          machine.succeed(
              "new=$(cut -d' ' -f1,2 /root/new-launch-key.pub) && "
              f"sed -E \"s|(\\\"ssh_authorized_key\\\": *\\\")[^\\\"]*|\\1$new|; s|(\\\"vm_id\\\": *\\\")[^\\\"]*|\\1ah-hub-new-launch|\" {staged} > /root/new-handoff.json && "
              f"install -m 0600 -o root -g root /root/new-handoff.json {VOL}/bootstrap.json && "
              "grep -q ah-hub-new-launch /root/new-handoff.json && grep -q \"$(cut -d' ' -f2 /root/new-launch-key.pub)\" /root/new-handoff.json"
          )
          expect(machine, "the payload consumer succeeds with a different payload on the volume", "systemctl restart ah-bootstrap-from-carrier.service", timeout=120)
          expect(machine, "the unit is not failed", "! systemctl is-failed --quiet ah-bootstrap-from-carrier.service")
          after = expect(machine, "the staged state after the new launch", f"sha256sum {staged} {registry}")
          if before != after:
              problems.append(f"[{machine.name}] the volume's staged state changed for a different payload:\n{before}\n{after}")
          expect(machine, "the different handoff is scrubbed", f"test ! -e {VOL}/bootstrap.json")
          expect(machine, "ssh as admin with the NEW launch's key", ADMIN_SSH.replace("/root/operator-key", "/root/new-launch-key") + "id -un | grep -qx admin", timeout=120)
          expect(machine, "ssh as admin with the volume's first key still works", ADMIN_SSH + "id -un | grep -qx admin", timeout=120)
          expect(machine, "the hub keeps serving", "systemctl is-active --quiet ah-fleet-hub.service")

      def check_polish(machine):
          """The appliance polish of the first boot check (milestone M6)."""
          # The EC2 udev rules are installed (they name a Nitro NVMe volume
          # /dev/sdf); that they work on a real instance is not testable here.
          expect(machine, "the EC2 NVMe udev rules are installed", "test -e /etc/udev/rules.d/70-ec2-nvme-devices.rules")
          expect(machine, "the EC2 rules call ebsnvme-id", "grep -q ebsnvme-id /etc/udev/rules.d/70-ec2-nvme-devices.rules")
          expect(machine, "the EC2 rules parse (udevadm verify)", "udevadm verify /etc/udev/rules.d/70-ec2-nvme-devices.rules")
          expect(machine, "cloud-init is on the system PATH", "command -v cloud-init")
          # The payload consumer must not start the (refused, dormant) enrollment
          # daemon: no refused start in the journal, no failed trigger.
          expect(machine, "the payload consumer skips the enrollment daemon trigger", "systemctl show -p Environment ah-bootstrap-from-carrier.service | grep -q AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER=1")
          expect(machine, "no refused start of the enrollment daemon in the journal", "! journalctl -b --no-pager | grep -q 'ah-enrollment-daemon.service may be requested by dependency only'")
          expect(machine, "the payload consumer logged no failed daemon trigger", "! journalctl -b --no-pager -u ah-bootstrap-from-carrier | grep -q 'trigger_enrollment_daemon failed'")
          # The ESP's `umask=0077` mount is pinned by the evaluation test: this
          # framework mounts its own virtual disk layout, not the image's ESP.

      def check_services(machine):
          machine.execute("systemctl start ah-fleet-hub.service nginx.service", timeout=300)
          expect(machine, "the hub is active", "systemctl is-active ah-fleet-hub.service")
          expect(machine, "nginx is active", "systemctl is-active nginx.service")
          expect(machine, "the REST health endpoint answers on loopback", poll_cmd("curl -fsS http://127.0.0.1:3001/api/v1/healthz"), timeout=180)
          expect(machine, "the health endpoint answers through nginx over TLS", poll_cmd("curl -fsSk https://127.0.0.1/api/v1/healthz"), timeout=180)
          expect(
              machine,
              "the launcher's public address reached the executor gateway URL",
              f"grep -qx 'AH_EXECUTOR_GATEWAY_URL=https://{PUBLIC_ADDRESS}:9443' /run/ah-hub-gateway/gateway.env",
          )
          # The operator's `sudo ah server status` finds the hub's PID file in
          # the state directory without any environment, and names its pid.
          main_pid = machine.execute("systemctl show -p MainPID --value ah-fleet-hub.service")[1].strip()
          # The hub writes its PID file once its listeners are up, a moment after
          # the health endpoint first answers: wait for it, as an operator would.
          status_cmd = ADMIN_SSH + "sudo -n ah server status"
          expect(machine, "`sudo ah server status` reports the hub running", poll_cmd(f"{status_cmd} | grep -qx running", tries=30), timeout=180)
          status = machine.execute(status_cmd, timeout=120)[1]
          if "running" not in status.splitlines()[:1] or f"pid={main_pid}" not in status:
              problems.append(f"[{machine.name}] `sudo ah server status` did not report the hub (MainPID {main_pid}): {status.strip()[-300:]}")
          failed = machine.execute("systemctl --failed --no-legend --plain")[1].strip()
          if failed:
              problems.append(f"[{machine.name}] failed units:\n{failed}")

      def check_status(machine, wanted, forbidden=(), admin=False, exit_code=None):
          """`ah server status` on the appliance (RUNTIME SELECTOR STAGE 6; spec
          section 3): every regular expression of `wanted` matches a whole line of
          its output and none of `forbidden` does. `admin` runs it the operator's
          way, over ssh with sudo; otherwise as root on the console. `exit_code`
          is the exit status the case needs (0 hub running and databases answer,
          1 otherwise)."""
          cmd = (ADMIN_SSH + "sudo -n ah server status") if admin else "ah server status"
          status, output = machine.execute(cmd + " 2>&1", timeout=120)
          lines = output.splitlines()
          for pattern in wanted:
              if not any(re.fullmatch(pattern, line) for line in lines):
                  problems.append(f"[{machine.name}] `ah server status` has no line matching {pattern!r}:\n{output.strip()[-1200:]}")
          for pattern in forbidden:
              if any(re.fullmatch(pattern, line) for line in lines):
                  problems.append(f"[{machine.name}] `ah server status` has a line matching {pattern!r}:\n{output.strip()[-1200:]}")
          if exit_code is not None and status != exit_code:
              problems.append(f"[{machine.name}] `ah server status` exited {status}, wanted {exit_code}:\n{output.strip()[-600:]}")
          return output

      RUN = "/run/ah-hub/selection"
      RECORD = VOL + "/config/hub-selection.toml"

      def unit_prop(machine, unit, prop):
          return machine.execute(f"systemctl show -p {prop} --value {unit}")[1].strip()

      ACME_UNITS = (
          "ah-hub-acme.service", "ah-hub-acme.timer",
          "acme-hub.example.test.service", "acme-hub.example.test.timer", "acme-order-renew-hub.example.test.service",
      )

      def check_no_acme(machine):
          """Spec section 3: in every mode but `acme` the ACME units are inactive
          and were never started, and nothing contacted an ACME directory."""
          for unit in ACME_UNITS:
              state = unit_prop(machine, unit, "ActiveState")
              entered = unit_prop(machine, unit, "ActiveEnterTimestampMonotonic")
              if state in ("active", "activating", "reloading") or entered not in ("", "0"):
                  problems.append(f"[{machine.name}] {unit} was started outside acme mode (state {state}, entered {entered})")
          listed = machine.execute("systemctl list-units --all --plain --no-legend 'acme-*' 'ah-hub-acme*'")[1].strip()
          for line in listed.splitlines():
              fields = line.split()
              if len(fields) >= 3 and fields[2] in ("active", "activating"):
                  problems.append(f"[{machine.name}] an ACME unit is active outside acme mode: {line}")
          expect(machine, "nothing contacted an ACME directory", "! journalctl -b --no-pager | grep -Eqi 'acme-v02|letsencrypt|lego'")

      def check_selection(machine, custom=False, database="sqlite", claimed=False):
          """Spec scenarios internal-ca/sqlite, custom/sqlite, and the same with
          postgresql: the choice, its record and markers."""
          mode = "custom" if custom else "internal-ca"
          postgres = database == "postgresql"
          expect(machine, "the selection unit succeeded", "systemctl is-active ah-hub-selection.service")
          expect(machine, f"the record names {mode}", f"grep -qx 'tls_mode = \"{mode}\"' {RECORD}")
          expect(machine, f"the record names {database}", f"grep -qx 'database = \"{database}\"' {RECORD}")
          expect(machine, "the record's source is the launcher document", f"grep -qx 'source = \"launcher-document\"' {RECORD}")
          expect(machine, "the record is 0600 and the hub account's", f"test \"$(stat -c '%a %U' {RECORD})\" = '600 ah'")
          expect(machine, "the record holds no secret", f"! grep -Eqi 'secret|token|password|PRIVATE' {RECORD}")
          if custom:
              expect(machine, "the record names the domain", f"grep -qx 'domain = \"{CUSTOM_DOMAIN}\"' {RECORD}")
              expect(machine, "the record names the certificate file", f"grep -qx 'custom_cert_file = \"{TLS_DIR}/server-chain.crt\"' {RECORD}")
              expect(machine, "the record names the key file", f"grep -Eqx 'custom_key_file = \"{TLS_DIR}/(server|other)[.]key\"' {RECORD}")
          other = "db-sqlite" if postgres else "db-postgresql"
          wanted = ("tls-custom" if custom else "tls-internal-ca", "db-postgresql" if postgres else "db-sqlite", "selection.env", "hub.env")
          for marker in wanted:
              expect(machine, f"the marker {marker} exists", f"test -e {RUN}/{marker}")
          for marker in ("tls-acme", other, "refusal") + (("tls-internal-ca",) if custom else ("tls-custom",)):
              expect(machine, f"the marker {marker} does not exist", f"test ! -e {RUN}/{marker}")
          if postgres:
              check_postgres_selected(machine, domain=CUSTOM_DOMAIN if custom else None)
          else:
              expect(machine, "hub.env names no PostgreSQL database", f"! grep -q AH_HUB_POSTGRES_URL {RUN}/hub.env")
              expect(machine, "no PostgreSQL directory was created", f"test ! -e {VOL}/postgresql")
              expect(machine, "no PostgreSQL process runs (no process of the postgres account)", "! pgrep -u postgres")
              for unit in ("ah-hub-postgres-dir.service", "postgresql.service", "postgresql-setup.service"):
                  state = unit_prop(machine, unit, "ActiveState")
                  entered = unit_prop(machine, unit, "ActiveEnterTimestampMonotonic")
                  if state in ("active", "activating") or entered not in ("", "0"):
                      problems.append(f"[{machine.name}] {unit} started although SQLite was selected (state {state}, entered {entered})")
              expect(machine, "the SQLite snapshot timer is the selected database's", "systemctl is-active ah-hub-sqlite-backup.timer")
              # The snapshot itself, run once here: its timer is hourly, so
              # whether a machine of this test lives through the top of an
              # hour is up to the clock (issues/2026-12-24-the-hourly-sqlite-
              # snapshot-fails-because-its-sandbox-cannot-write-the-log-lock.org).
              expect(machine, "the SQLite snapshot unit runs", "systemctl start ah-hub-sqlite-backup.service", timeout=180)
              expect(machine, "the SQLite snapshot ran (its conditions held)", "test \"$(systemctl show -p ConditionResult --value ah-hub-sqlite-backup.service)\" = yes")
              expect(machine, "the SQLite snapshot succeeded", "test \"$(systemctl show -p Result --value ah-hub-sqlite-backup.service)\" = success")
              expect(machine, "a SQLite snapshot exists", f"ls {VOL}/db/backups/daemon-*.sqlite.zst")
          # What each TLS mode creates on the volume (spec section 2): the
          # internal CA its directory, `acme/` only ACME; custom creates neither.
          expect(machine, "no acme/ directory exists", f"test ! -e {VOL}/acme")
          check_no_acme(machine)
          if custom:
              expect(machine, "no identity/tls-internal directory exists", f"test ! -e {VOL}/identity/tls-internal")
              expect(machine, "no CA file exists anywhere on the volume", f"test -z \"$(find {VOL} -name 'root-ca*' -o -name 'server-chain.crt' -o -name 'tls-internal' | head -1)\"")
              for unit in ("ah-hub-tls-internal.service", "ah-hub-tls-internal-renew.service", "ah-hub-tls-internal-renew.timer"):
                  state = unit_prop(machine, unit, "ActiveState")
                  entered = unit_prop(machine, unit, "ActiveEnterTimestampMonotonic")
                  if state in ("active", "activating") or entered not in ("", "0"):
                      problems.append(f"[{machine.name}] {unit} started in custom mode (state {state}, entered {entered})")
              expect(machine, "the slot links the operator's certificate", f"test \"$(readlink /run/ah-hub/tls/fullchain.pem)\" = {TLS_DIR}/server-chain.crt")
          else:
              expect(machine, "the internal CA exists on the volume", f"test -s {VOL}/identity/tls-internal/root-ca.crt")
              expect(machine, "the slot links the internal CA's chain", f"test \"$(readlink /run/ah-hub/tls/fullchain.pem)\" = {VOL}/identity/tls-internal/server-chain.crt")
              expect(machine, "the slot links the internal CA's key", f"test \"$(readlink /run/ah-hub/tls/key.pem)\" = {VOL}/identity/tls-internal/server.key")
          # The units that mint the token, make the certificate and serve it
          # ran after the selection, and nginx after the slot.
          selected = int(unit_prop(machine, "ah-hub-selection.service", "ActiveEnterTimestampMonotonic"))
          slot_at = int(unit_prop(machine, "ah-hub-tls-slot.service", "ActiveEnterTimestampMonotonic") or 0)
          units = ["ah-hub-tls-slot.service", "ah-hub-first-boot.service", "ah-fleet-hub.service", "nginx.service", "ah-bootstrap-from-carrier.service"]
          if claimed:
              # The token was redeemed: the first-boot unit is skipped by its
              # condition (the hub is claimed), which is not a selection failure.
              units.remove("ah-hub-first-boot.service")
          if not custom:
              units.insert(0, "ah-hub-tls-internal.service")
          for unit in units:
              started = int(unit_prop(machine, unit, "ExecMainStartTimestampMonotonic") or 0)
              if not (0 < selected < started):
                  problems.append(f"[{machine.name}] {unit} did not start after the selection (selection active at {selected}, unit started at {started})")
          nginx_at = int(unit_prop(machine, "nginx.service", "ExecMainStartTimestampMonotonic") or 0)
          if not (0 < slot_at <= nginx_at):
              problems.append(f"[{machine.name}] nginx did not start after the TLS slot (slot active at {slot_at}, nginx at {nginx_at})")

      def psql(machine, sql):
          """The result of `sql` as the hub's role over the local socket; a
          failure is recorded and answers an empty string, so one run lists every
          defect."""
          status, output = machine.execute(f"sudo -u ah psql -h /run/postgresql -d ah -tA -c \"{sql}\" 2>&1")
          if status != 0:
              problems.append(f"[{machine.name}] psql `{sql}` exited {status}: {output.strip()[-300:]}")
              return ""
          return output.strip()

      def hub_env_lines(domain):
          """The lines hub.env holds when PostgreSQL is selected: the URL over the
          local socket and, when a domain is selected, the host the hub answers
          (crates/ah-cli/src/server/hub_selection.rs, write_runtime_outputs:
          `AH_DAEMON_ALLOWED_HOSTS=<domain>` follows the URL)."""
          lines = ["AH_HUB_POSTGRES_URL=postgresql:///ah?host=/run/postgresql&port=5432&user=ah"]
          if domain:
              lines.append(f"AH_DAEMON_ALLOWED_HOSTS={domain}")
          return lines

      def check_postgres_selected(machine, domain=None):
          """Spec section 2, postgresql: the cluster is on the volume, the units
          run in order after the selection and the hub reads its URL from hub.env.
          `domain` is the selected domain, if any."""
          n = machine.name
          env = machine.execute(f"cat {RUN}/hub.env")[1]
          # Exactly these lines, in this order, and nothing else.
          if env != "".join(line + "\n" for line in hub_env_lines(domain)):
              problems.append(f"[{n}] hub.env is not the hub's PostgreSQL URL over the local socket (plus the allowed host when a domain is selected): {env!r}")
          expect(machine, "the cluster is on the volume", f"test -s {VOL}/postgresql/16/PG_VERSION")
          expect(machine, "postgresql/ and its cluster are 0700 postgres", f"test \"$(stat -c '%a %U:%G' {VOL}/postgresql {VOL}/postgresql/16 | tr '\\n' ' ')\" = '700 postgres:postgres 700 postgres:postgres '")
          expect(machine, "the volume's root stays the hub account's private directory", f"test \"$(stat -c '%a %U:%G' {VOL})\" = '700 ah:ah'")
          for unit in ("ah-hub-postgres-dir.service", "postgresql.service", "postgresql-setup.service", "ah-fleet-hub.service"):
              expect(machine, f"{unit} is active", f"systemctl is-active {unit}")
          expect(machine, "PostgreSQL runs (processes of the postgres account)", "pgrep -u postgres")
          selected = int(unit_prop(machine, "ah-hub-selection.service", "ActiveEnterTimestampMonotonic"))
          chain = ["ah-hub-postgres-dir.service", "postgresql.service", "postgresql-setup.service", "ah-fleet-hub.service"]
          entered = [int(unit_prop(machine, unit, "ActiveEnterTimestampMonotonic") or 0) for unit in chain]
          if not (0 < selected < entered[0] <= entered[1] <= entered[2] <= entered[3]):
              problems.append(f"[{n}] the PostgreSQL units and the hub did not start in order after the selection: selection {selected}, {dict(zip(chain, entered))}")
          # The hub's process has every line of hub.env (the URL among them) as
          # one variable each; nothing else carries the URL. Line by line: the
          # file has more than one line when a domain is selected.
          pid = unit_prop(machine, "ah-fleet-hub.service", "MainPID")
          expect(machine, "the hub process has every line of hub.env in its environment", f"test -s {RUN}/hub.env && while IFS= read -r line; do tr '\\0' '\\n' < /proc/{pid}/environ | grep -qxF -- \"$line\" || exit 1; done < {RUN}/hub.env")
          expect(machine, "the unit's own environment names no PostgreSQL URL", "! systemctl show -p Environment --value ah-fleet-hub.service | grep -q AH_HUB_POSTGRES_URL")
          # PostgreSQL's backups are pgBackRest's; the SQLite snapshot never ran.
          for unit in ("ah-hub-sqlite-backup.timer", "ah-hub-sqlite-backup.service"):
              state = unit_prop(machine, unit, "ActiveState")
              entered = unit_prop(machine, unit, "ActiveEnterTimestampMonotonic")
              if state in ("active", "activating") or entered not in ("", "0"):
                  problems.append(f"[{n}] {unit} started although PostgreSQL was selected (state {state}, entered {entered})")
          expect(machine, "no SQLite snapshot exists", f"test -z \"$(ls -A {VOL}/db/backups 2>/dev/null)\"")

      def check_pgbackrest(machine):
          """Decision J (approved 2026-11-26 by operator, relayed by fm-mgr): the
          PostgreSQL profile keeps its backups with pgBackRest, in a repository on
          the data volume. Writes data, takes a backup, writes more, archives its
          WAL, restores into a FRESH directory and a second server on another
          port, and checks the data there."""
          n = machine.name
          repo = VOL + "/postgresql/pgbackrest"
          pgbr = "ah-hub-pgbackrest --stanza=agent-harbor"
          expect(machine, "the backup units exist and the timers are armed", "systemctl list-timers --all --no-legend | grep -c pgbackrest | grep -qx 3")
          expect(machine, "the stanza was created at boot", "systemctl is-active --quiet pgbackrest-stanza-create.service")
          expect(machine, "the repository is on the data volume", f"test -d {repo} && test \"$(stat -c %U {repo})\" = postgres && findmnt -no TARGET --target {repo} | grep -qx {VOL}")
          psql(machine, "CREATE TABLE backup_probe (id int PRIMARY KEY, note text)")
          psql(machine, "INSERT INTO backup_probe VALUES (1, 'before the backup')")
          expect(machine, "a full backup succeeds", "systemctl start pgbackrest-full.service", timeout=300)
          psql(machine, "INSERT INTO backup_probe VALUES (2, 'after the backup, in archived WAL')")
          expect(machine, "the current WAL segment is closed for archiving", "sudo -u postgres psql -h /run/postgresql -d ah -tA -c 'SELECT pg_switch_wal()'")
          expect(machine, "the WAL segment reaches the repository", poll_cmd(f"{pgbr} info | grep -q 'wal archive min/max'"), timeout=120)
          info = expect(machine, "info lists one full backup", f"{pgbr} info")
          if "full backup:" not in info:
              problems.append(f"[{n}] pgbackrest info lists no full backup: {info[-400:]}")
          # Retention is the module's: two full and seven differential backups.
          expect(machine, "retention is configured", "grep -q 'repo1-retention-full=2' /etc/pgbackrest/pgbackrest.conf && grep -q 'repo1-retention-diff=7' /etc/pgbackrest/pgbackrest.conf")
          # Restore into a fresh directory (the documented way to inspect a backup
          # without touching the live cluster) and start a second server on it.
          target = VOL + "/postgresql/restore-test"
          expect(machine, "the restore target is a fresh directory", f"install -d -m 0700 -o postgres -g postgres {target}")
          expect(machine, "pgbackrest restores the backup and its archived WAL", f"{pgbr} --pg1-path=/run/ah-postgresql/restore-test restore", timeout=300)
          sock = "/run/ah-restore-test"
          expect(machine, "the second server's socket directory", f"install -d -m 0700 -o postgres -g postgres {sock}")
          expect(
              machine,
              "a second server starts on the restored files",
              f"systemd-run --quiet --unit=ah-restore-test-pg --collect -p User=postgres -p Group=postgres "
              f"-p BindPaths={VOL}/postgresql:/run/ah-postgresql "
              f"{PG_BIN}/postgres -D /run/ah-postgresql/restore-test -p 5433 -k {sock} -c listen_addresses= -c archive_mode=off",
          )
          expect(machine, "the restored server finishes recovery", poll_cmd(f"{PG_BIN}/pg_isready -h {sock} -p 5433"), timeout=200)
          rows = machine.execute(f"sudo -u postgres psql -h {sock} -p 5433 -d ah -tA -c \"SELECT id || ':' || note FROM backup_probe ORDER BY id\" 2>&1")[1].strip()
          if rows != "1:before the backup\n2:after the backup, in archived WAL":
              problems.append(f"[{n}] the restored database does not hold the data: {rows!r}")
          machine.execute("systemctl stop ah-restore-test-pg.service")
          machine.execute(f"rm -rf {target} {sock}")

      def pg_system_id(machine):
          return psql(machine, "SELECT system_identifier FROM pg_control_system()")

      def check_postgres_hub(machine):
          """The hub runs on PostgreSQL: a REST write lands there and survives a
          hub restart (the checks of ah-fleet-hub-volume-test.nix's pghub), and
          the per-host SQLite file does not hold it. Redeems the bootstrap token
          (read it before)."""
          n = machine.name
          rest = "http://127.0.0.1:3001"
          expect(machine, "the hub answers on PostgreSQL", poll_cmd(f"curl -fsS {rest}/api/v1/healthz"), timeout=180)
          if psql(machine, "SELECT current_user") != "ah":
              problems.append(f"[{n}] the hub's role is not `ah`")
          tables = psql(machine, "SELECT count(*) FROM pg_tables WHERE schemaname = 'public' AND tablename IN ('sessions', 'executor_gateways', 'issued_svids', 'drafts')")
          if tables != "4":
              problems.append(f"[{n}] the hub schema is not in PostgreSQL (found {tables} of 4 tables)")
          token = read_token(machine)
          body = json.dumps({"bootstrap_token": token, "device_name": "vm-test"})
          status, out = machine.execute(f"curl -sS -o /tmp/redeem.json -w '%{{http_code}}' -X POST -H 'Content-Type: application/json' -d '{body}' {rest}/api/v1/auth/bootstrap-token/redeem")
          if out.strip() != "200":
              problems.append(f"[{n}] the bootstrap token did not redeem on PostgreSQL: {out.strip()} {machine.execute('cat /tmp/redeem.json')[1][-200:]}")
              return
          key = json.loads(machine.succeed("cat /tmp/redeem.json"))["api_key"]
          draft = json.dumps({"prompt": "state in postgres", "repo": {"mode": "none"}, "agents": [], "runtime": {"type": "local"}, "delivery": {"mode": "patch"}})
          reply = machine.succeed(f"curl -sS -X POST -H 'Content-Type: application/json' -H 'Authorization: ApiKey {key}' -d '{draft}' {rest}/api/v1/drafts")
          draft_id = json.loads(reply)["id"]
          if psql(machine, f"SELECT count(*) FROM drafts WHERE id = '{draft_id}'") != "1":
              problems.append(f"[{n}] the REST write is not in PostgreSQL")
          sqlite_has = machine.succeed(f"sqlite3 {VOL}/db/daemon.sqlite \"SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'drafts'\"").strip()
          if sqlite_has != "0" and machine.succeed(f"sqlite3 {VOL}/db/daemon.sqlite 'SELECT COUNT(*) FROM drafts'").strip() != "0":
              problems.append(f"[{n}] the REST write landed in the per-host SQLite file")
          machine.succeed("systemctl restart ah-fleet-hub.service")
          expect(machine, "the hub answers again after the restart", poll_cmd(f"curl -fsS {rest}/api/v1/healthz"), timeout=300)
          if psql(machine, f"SELECT count(*) FROM drafts WHERE id = '{draft_id}'") != "1":
              problems.append(f"[{n}] the draft did not survive a hub restart")
          code = machine.succeed(f"curl -sS -o /dev/null -w '%{{http_code}}' -H 'Authorization: ApiKey {key}' {rest}/api/v1/drafts/{draft_id}").strip()
          if code != "200":
              problems.append(f"[{n}] GET of the draft after the restart answered {code}")
          return draft_id

      def read_token(machine):
          out = machine.execute("ah server bootstrap-token", timeout=120)[1]
          found = re.findall(r"bootstrap_v1_[A-Za-z0-9_]+", out)
          if len(found) != 1:
              problems.append(f"[{machine.name}] `ah server bootstrap-token` printed {len(found)} tokens: {out.strip()[-200:]}")
              return ""
          return found[0]

      def check_token(machine, root=None):
          """Spec section 3: the initial token has the root's `_fp_<sha256>` suffix
          under the internal CA and no suffix in any other mode."""
          token = read_token(machine)
          if root is None:
              if "_fp_" in token:
                  problems.append(f"[{machine.name}] the token carries a `_fp_` suffix without an internal CA: {token[:60]}...")
          else:
              want = machine.execute(f"openssl x509 -in {root} -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -hex | sed 's/.*= //'")[1].strip()
              if not token.endswith("_fp_" + want):
                  problems.append(f"[{machine.name}] the token does not end in _fp_<sha256 SPKI of the root> ({want}): ...{token[-90:]}")

      def check_tls_chain(machine):
          """nginx serves the internal CA's chain (spec section 3, internal-ca column)."""
          tls = VOL + "/identity/tls-internal"
          served = machine.execute("openssl s_client -connect 127.0.0.1:443 </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256", timeout=60)[1].strip()
          on_disk = machine.execute(f"openssl x509 -in {tls}/server-chain.crt -noout -fingerprint -sha256")[1].strip()
          if not served or served != on_disk:
              problems.append(f"[{machine.name}] nginx does not serve the internal CA's server certificate: served {served!r}, on disk {on_disk!r}")
          expect(machine, "the served certificate verifies under the hub's own root", f"openssl s_client -connect 127.0.0.1:443 -CAfile {tls}/root-ca.crt -verify_return_error </dev/null 2>&1 | grep -q 'Verify return code: 0'")
          # Spec section 3: port 80 answers 308 to HTTPS, to the name the request used
          # when no domain was given (stage 3: the runtime nginx mode).
          got = machine.execute("curl -s -o /dev/null -w '%{http_code} %{redirect_url}' 'http://127.0.0.1/x?y=1'")[1].strip()
          if got != "308 https://127.0.0.1/x?y=1":
              problems.append(f"[{machine.name}] port 80 did not answer 308 to https://127.0.0.1/x?y=1: {got!r}")

      def snapshot_record(machine):
          return machine.execute(f"sha256sum {RECORD}; stat -c '%Y %i' {RECORD}")[1].strip()

      LISTEN_FORBIDDEN = {80, 443, 9443, 3001, 5432, 6432}

      def check_refused(machine, key, problem=None, ssh=True, record_written=False, since=None, retained=()):
          """Spec section 6: the selection failed closed. `problem` is a text the
          message must also hold (it names the file or the remedy). With
          `record_written` (a choice the selector accepts and the unit refuses
          afterwards) the record and the selector's markers exist, and nothing
          else the spec lists does."""
          n = machine.name
          expect(machine, "the selection unit failed", "systemctl is-failed ah-hub-selection.service")
          # `since` (epoch seconds): only the messages of the case just run.
          window = f"--since @{since} " if since else ""
          message = machine.execute(f"journalctl -b --no-pager -o cat {window}-u ah-hub-selection.service")[1]
          last = message.strip().splitlines()[-12:]
          if f"ah-hub-selection refused: {key}:" not in message:
              problems.append(f"[{n}] the journal does not show a refusal naming {key!r}: {message.strip()[-600:]}")
          elif problem is not None and not any(f"ah-hub-selection refused: {key}:" in line and problem in line for line in message.splitlines()):
              problems.append(f"[{n}] the refusal naming {key!r} does not say {problem!r}: {chr(10).join(last)[-600:]}")
          # What is listening, from the kernel (`ss`), not from the firewall rules.
          listening = machine.execute("ss -H -lntu")[1]
          ports = set()
          for line in listening.splitlines():
              fields = line.split()
              if len(fields) >= 5 and ":" in fields[4]:
                  ports.add(int(fields[4].rsplit(":", 1)[1]))
          bad = ports & LISTEN_FORBIDDEN
          if bad:
              problems.append(f"[{n}] listeners on {sorted(bad)} in a refused boot:\n{listening}")
          if 22 not in ports:
              problems.append(f"[{n}] sshd is not listening in a refused boot:\n{listening}")
          for unit in ("ah-fleet-hub.service", "nginx.service", "ah-hub-tls-slot.service", "ah-hub-postgres-dir.service", "postgresql.service", "postgresql-setup.service", "pgbouncer.service", "ah-hub-first-boot.service", "ah-hub-tls-internal.service", "ah-hub-tls-internal-renew.timer", "ah-hub-sqlite-backup.timer", "pgbackrest-stanza-create.service", "pgbackrest-full.timer", "pgbackrest-diff.timer", "pgbackrest-incr.timer", "ah-bootstrap-from-carrier.service"):
              state = unit_prop(machine, unit, "ActiveState")
              entered = unit_prop(machine, unit, "ActiveEnterTimestampMonotonic")
              if state in ("active", "activating") or entered not in ("", "0"):
                  problems.append(f"[{n}] {unit} started in a refused boot (state {state}, entered {entered})")
          check_no_acme(machine)
          absent = [VOL + "/identity/tls-internal", VOL + "/acme", VOL + "/identity/tls-internal/root-ca.crt", VOL + "/identity/tls-internal/server.key", "/run/ah-bootstrap/initial-token", VOL + "/bootstrap/bootstrap-token.hash", "/run/ah-hub/tls/fullchain.pem", "/run/ah-hub/tls/key.pem", "/run/ah-hub/tls/redirect.conf", "/run/ah-hub/acme-challenge"]
          # `retained` names what a retained volume already held: it must still be
          # there, and the refusal must have added nothing next to it.
          for path in (VOL + "/postgresql", VOL + "/db"):
              if path not in [VOL + "/" + r.split("/")[0] for r in retained]:
                  absent.append(path)
          if not record_written:
              absent += [RECORD, "/run/ah-hub/selection/tls-internal-ca", "/run/ah-hub/selection/tls-custom", "/run/ah-hub/selection/db-sqlite", "/run/ah-hub/selection/hub.env"]
          for path in absent:
              expect(machine, f"{path} does not exist", f"test ! -e {path}")
          if record_written:
              expect(machine, "the selector's record exists", f"test -s {RECORD}")
          else:
              expect(machine, "the refusal is left for `ah server status`", f"grep -q 'ah-hub-selection refused' {RUN}/refusal")
          if retained:
              # Nothing is migrated, deleted or created: the volume holds the
              # fixture and what the refused boot itself writes (config/, which
              # holds no record, and cloud-init's payload).
              listing = machine.execute(f"cd {VOL} && find . -mindepth 1 -not -path './config*' -not -path './lost+found*' -not -name bootstrap.json | sort")[1].split()
              want = sorted("./" + "/".join(path.split("/")[:i]) for path in retained for i in range(1, len(path.split("/")) + 1))
              if listing != sorted(set(want)):
                  problems.append(f"[{n}] the refused boot changed the retained volume: {listing} (fixture {sorted(set(want))})")
          expect(machine, "sshd is active", "systemctl is-active sshd.service")
          expect(machine, "sshd is configured as on a booted hub", "sshd -T | grep -qx 'permitrootlogin no'")
          # `cloud-init status` exits 2 for a done-but-degraded boot (the recoverable
          # warnings every machine of this test logs), so the text decides.
          status_text = machine.execute("cloud-init status 2>&1")[1]
          if "status: done" not in status_text and "status: degraded" not in status_text:
              problems.append(f"[{n}] cloud-init did not finish: {status_text.strip()[-200:]}")
          expect(machine, "the break-glass account exists", "id admin")
          if not ssh:
              return
          # Decision G (approved 2026-11-26 by operator, relayed by fm-mgr): the
          # creator key is installed whatever the selection did, so the operator
          # can log in as admin, read the refusal and correct the file, while the
          # hub, and the consumer that enrolls, stay down (spec section 6).
          machine.copy_from_host(KEY, "/root/operator-key")
          machine.succeed("chmod 600 /root/operator-key")
          expect(machine, "ssh as admin works in a refused boot", ADMIN_SSH + "id -un | grep -qx admin", timeout=120)
          expect(machine, "the creator key step ran and succeeded in a refused boot", "systemctl is-active --quiet ah-hub-creator-key.service")
          expect(machine, "the enrolling payload consumer did not start in a refused boot", "! systemctl is-active --quiet ah-bootstrap-from-carrier.service")
          expect(machine, "a refused boot staged no payload", f"test ! -e {VOL}/enrollment-daemon/bootstrap.json")
          expect(machine, "the hub stays down in a refused boot", "! systemctl is-active --quiet ah-fleet-hub.service")
          status = machine.execute(ADMIN_SSH + "sudo -n ah server status 2>&1", timeout=120)
          if "ah-hub-selection refused" not in status[1]:
              problems.append(f"[{n}] `ah server status` run by admin over ssh does not print the refusal: {status}")

      # -- custom mode (spec scenario 2) --------------------------------------------

      def pem_blocks(text):
          """The PEM certificates of `text`, in order."""
          blocks, current = [], None
          for line in text.splitlines():
              if line.startswith("-----BEGIN CERTIFICATE-----"):
                  current = [line]
              elif current is not None:
                  current.append(line)
                  if line.startswith("-----END CERTIFICATE-----"):
                      blocks.append("\n".join(current))
                      current = None
          return blocks

      def served_chain(machine):
          """The certificates nginx sends on 443 (the "Certificate chain" part of
          s_client's output: it repeats the leaf as "Server certificate" after it)."""
          out = machine.execute(f"openssl s_client -connect 127.0.0.1:443 -servername {CUSTOM_DOMAIN} -showcerts </dev/null 2>/dev/null", timeout=60)[1]
          return pem_blocks(out.split("Server certificate")[0])

      def check_serves_operator_chain(machine, path):
          """nginx serves EXACTLY the operator's chain (certificate by certificate),
          and a client that trusts only the throwaway CA accepts it for the domain."""
          want = pem_blocks(machine.execute(f"cat {path}")[1])
          got = served_chain(machine)
          if not want or got != want:
              problems.append(f"[{machine.name}] nginx does not serve the operator's chain {path}: served {len(got)} certificate(s), file has {len(want)}")
          served_leaf = machine.execute(f"openssl s_client -connect 127.0.0.1:443 -servername {CUSTOM_DOMAIN} </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256", timeout=60)[1].strip()
          file_leaf = machine.execute(f"openssl x509 -in {path} -noout -fingerprint -sha256")[1].strip()
          if not served_leaf or served_leaf != file_leaf:
              problems.append(f"[{machine.name}] the served leaf is not the operator's: served {served_leaf!r}, file {file_leaf!r}")
          if machine.execute("openssl s_client -connect 127.0.0.1:443 -servername " + CUSTOM_DOMAIN + " -CAfile /root/ca.crt -verify_hostname " + CUSTOM_DOMAIN + " </dev/null 2>&1 | grep -q 'Verify return code: 0'")[0] != 0:
              print("--- [" + machine.name + "] the served chain did not verify:\n" + machine.execute("date -u; sha256sum /root/ca.crt " + FIX_NOTE + "; openssl x509 -in /root/ca.crt -noout -subject -dates; openssl s_client -connect 127.0.0.1:443 -servername " + CUSTOM_DOMAIN + " -CAfile /root/ca.crt -showcerts </dev/null 2>&1 | grep -v '^[A-Za-z0-9+/=]*$' | head -60")[1])
          expect(machine, "the served chain verifies under the throwaway CA for the domain", f"openssl s_client -connect 127.0.0.1:443 -servername {CUSTOM_DOMAIN} -CAfile /root/ca.crt -verify_hostname {CUSTOM_DOMAIN} -verify_return_error </dev/null 2>&1 | grep -q 'Verify return code: 0'")
          expect(machine, "a client that trusts only the throwaway CA reaches the hub over TLS", f"curl -fsS --cacert /root/ca.crt --resolve {CUSTOM_DOMAIN}:443:127.0.0.1 https://{CUSTOM_DOMAIN}/api/v1/healthz")

      def check_custom_port_80(machine):
          """Spec section 3: `308` to https://<domain>, whatever name the request used."""
          for host in (CUSTOM_DOMAIN, "other.example.test", "127.0.0.1"):
              got = machine.execute("curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -H 'Host: " + host + "' 'http://127.0.0.1/x?y=1'")[1].strip()
              if got != f"308 https://{CUSTOM_DOMAIN}/x?y=1":
                  problems.append(f"[{machine.name}] port 80 (Host: {host}) did not answer 308 to https://{CUSTOM_DOMAIN}/x?y=1: {got!r}")
          # A POST keeps its method across a 308 (that is why it is not a 301).
          code = machine.execute("curl -s -o /dev/null -w '%{http_code}' -X POST -d a=b http://127.0.0.1/x")[1].strip()
          if code != "308":
              problems.append(f"[{machine.name}] a POST to port 80 did not answer 308: {code!r}")

      def check_volume_mount_unit(machine):
          """ah-hub-volume-mount.service runs on every boot of every hub machine
          here (each has a data volume), refused boots included, and must succeed
          whichever of it and systemd's own fsck and mount of the label gets to
          the volume first
          (issues/2026-11-24-ah-hub-volume-mount-races-the-cloud-init-write-of-bootstrap-json.org).
          Checked on every machine: a failure that no later check happened to
          notice went unreported before."""
          expect(machine, "ah-hub-volume-mount.service finished", poll_cmd("test \"$(systemctl show -p ActiveState --value ah-hub-volume-mount.service)\" != activating", tries=150), timeout=320)
          expect(machine, "ah-hub-volume-mount.service is not failed", "! systemctl is-failed --quiet ah-hub-volume-mount.service")
          expect(machine, "ah-hub-volume-mount.service succeeded", "test \"$(systemctl show -p Result --value ah-hub-volume-mount.service)\" = success")
          # A unit that never started is inactive with Result=success too; the
          # oneshot unit has RemainAfterExit, so a run that succeeded leaves it active.
          expect(machine, "ah-hub-volume-mount.service ran and stays active", "test \"$(systemctl show -p ActiveState --value ah-hub-volume-mount.service)\" = active")

      def finish(machine):
          check_volume_mount_unit(machine)
          # Journal and cloud-init logs belong to the evidence of a failing run.
          if problems:
              for cmd in (
                  "cloud-init status --long",
                  "journalctl -b --no-pager -u cloud-init -u cloud-config -u cloud-final -u ah-hub-volume-mount -u ah-fleet-hub -u ah-hub-first-boot -u ah-hub-selection -u ah-bootstrap-from-carrier -u sshd | grep -v 'cloud-init\\[' | tail -150",
                  "cat /home/admin/.ssh/authorized_keys; ssh-keygen -y -f /root/operator-key; ssh -vv -i /root/operator-key -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null admin@127.0.0.1 true 2>&1 | tail -40",
                  "cat /var/lib/ah/enrollment-daemon/enrollments.toml; ls -laR /home/admin; getent passwd admin; sshd -T | grep -i 'authorizedkeysfile\\|permitroot'",
                  "lsblk -o NAME,SIZE,LABEL,FSTYPE,MOUNTPOINTS,SERIAL; ls -l /dev/disk/by-id /dev/disk/by-label",
                  f"ls -la {VOL} {VOL}/enrollment-daemon",
              ):
                  print(f"--- [{machine.name}] {cmd}\n" + machine.execute(cmd)[1])

      # ------------------------------------------------------------------ hetzner
      boot(hetzner)
      check_cloud_init(hetzner)
      check_host_keys(hetzner)
      check_volume(hetzner)
      expect(hetzner, "the volume was formatted when blank (ah-hub-volume-mount said so)", "journalctl -b -u ah-hub-volume-mount --no-pager | grep -q 'creating an ext4 file system labelled ah-data'")
      check_bootstrap_consumed(hetzner)
      check_polish(hetzner)
      check_admin(hetzner)
      check_services(hetzner)
      check_selection(hetzner)
      # RUNTIME SELECTOR STAGE 6: the operator's `sudo ah server status` shows the
      # choice, the internal CA's root, the selected database's health, no drift.
      check_status(
          hetzner,
          [
              r"running",
              r"tls: internal-ca",
              r"tls root fingerprint: [0-9a-f]{64}",
              r"tls root expires: \d{4}-\d\d-\d\dT\S+ \(in \d+ days\)",
              r"tls certificate expires: \d{4}-\d\d-\d\dT\S+ \(in \d+ days\)",
              r"database: sqlite",
              r"database connectivity: ok \(.*\)",
              r"selection: recorded \S+, from the launcher document",
              r"selection drift: none",
          ],
          forbidden=[r"selection: refused", r"acme: .*", r"tls domain: .*", r"database connectivity: FAILED.*"],
          admin=True,
          exit_code=0,
      )
      check_token(hetzner, root=f"{VOL}/identity/tls-internal/root-ca.crt")
      check_tls_chain(hetzner)
      finish(hetzner)
      hetzner.shutdown()

      # ---------------------------------------------------------------------- aws
      boot(aws, allow_reboot=True)
      check_cloud_init(aws)
      check_host_keys(aws)
      check_volume(aws)
      expect(aws, "cloud-init formatted the blank /dev/sdf", "journalctl -b -u cloud-config --no-pager | grep -qi 'creating file system ah-data'")
      check_bootstrap_consumed(aws)
      check_polish(aws)
      check_admin(aws)
      check_services(aws)
      expect(aws, "the launcher document carries the database parameter's default", "grep -qx 'AH_DATABASE_BACKEND=sqlite' /etc/ah/hub-launcher.env")
      check_selection(aws)
      check_token(aws, root=f"{VOL}/identity/tls-internal/root-ca.crt")
      check_tls_chain(aws)
      # Drift (spec section 5): the launcher file is edited after the first boot.
      # `status` shows the keys and that the recorded choice stays in force; the
      # edit stays through the reboot below, where the selection unit ignores it.
      aws.succeed("cp -p /etc/ah/hub-launcher.env /root/hub-launcher.env.orig && sed -i 's/^AH_PUBLIC_DOMAIN=.*/AH_PUBLIC_DOMAIN=drifted.example.test/' /etc/ah/hub-launcher.env")
      check_status(
          aws,
          [r"tls: internal-ca", r"database: sqlite", r"selection drift: changed AH_PUBLIC_DOMAIN; the recorded choice stays in force"],
          forbidden=[r"selection drift: none", r"tls: acme"],
          exit_code=0,
      )
      # A reboot keeps the choice and does not rewrite the record (spec section 5).
      before_reboot = snapshot_record(aws)
      # The root is never replaced (spec section 5); the server certificate is
      # re-issued on a boot (milestone M6 boot finding, not part of the selection),
      # so only the root is compared.
      root = aws.execute(f"sha256sum {VOL}/identity/tls-internal/root-ca.crt")[1]
      aws.reboot()
      aws.wait_for_unit("multi-user.target", timeout=600)
      aws.execute("cloud-init status --wait", timeout=300)
      if snapshot_record(aws) != before_reboot:
          problems.append(f"[aws] the record changed across a reboot: {before_reboot!r} -> {snapshot_record(aws)!r}")
      expect(aws, "the second boot applied the record", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -q 'from the record'")
      expect(aws, "the second boot logged the drift", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -q 'AH_PUBLIC_DOMAIN'")
      check_selection(aws)
      expect(aws, "the hub runs again (its PID file is written a moment after the listeners are up)", poll_cmd("ah server status | grep -qx running", tries=30), timeout=180)
      check_status(aws, [r"tls: internal-ca", r"selection drift: changed AH_PUBLIC_DOMAIN; the recorded choice stays in force"], exit_code=0)
      aws.succeed("cp -p /root/hub-launcher.env.orig /etc/ah/hub-launcher.env")
      check_status(aws, [r"selection drift: none"], forbidden=[r"selection drift: changed.*"], exit_code=0)
      expect(aws, "the hub is healthy after the reboot", poll_cmd("curl -fsS http://127.0.0.1:3001/api/v1/healthz"), timeout=180)
      expect(aws, "nginx serves TLS after the reboot", poll_cmd("curl -fsSk https://127.0.0.1/api/v1/healthz"), timeout=180)
      if aws.execute(f"sha256sum {VOL}/identity/tls-internal/root-ca.crt")[1] != root:
          problems.append("[aws] the internal CA's root changed across a reboot")
      check_tls_chain(aws)
      failed = aws.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[aws] failed units after the reboot:\n{failed}")
      # Changing the choice on purpose (spec section 5, `ah server hub-select
      # --reset`; the hub's own PID file decides whether it may run). Every step
      # is the operator's: the real command, as root on the console.
      reset_record = snapshot_record(aws)
      status, output = aws.execute("ah server hub-select --reset 2>&1")
      if status == 0 or "the hub is running" not in output:
          problems.append(f"[aws] --reset did not refuse while the hub runs (exit {status}): {output.strip()[-400:]}")
      if snapshot_record(aws) != reset_record:
          problems.append("[aws] a refused --reset changed the record")
      # The operator edits the input (a domain and a database that the volume's
      # SQLite data refuses), stops the hub and resets.
      # A domain alone would make the automatic precedence ask for ACME, so the
      # mode is forced to the internal CA and the domain is an ignored parameter.
      aws.succeed("sed -i '/^AH_TLS_MODE=/d; s/^AH_PUBLIC_DOMAIN=.*/AH_PUBLIC_DOMAIN=reset.example.test/; s/^AH_DATABASE_BACKEND=.*/AH_DATABASE_BACKEND=postgresql/' /etc/ah/hub-launcher.env && echo AH_TLS_MODE=internal-ca >> /etc/ah/hub-launcher.env")
      expect(aws, "the hub stops", "systemctl stop ah-fleet-hub.service")
      status, output = aws.execute("ah server hub-select --reset 2>&1")
      if status != 0 or "removed" not in output or "database sqlite" not in output:
          problems.append(f"[aws] --reset of a stopped hub failed (exit {status}): {output.strip()[-400:]}")
      expect(aws, "the record is gone and only the record", f"test ! -e {RECORD} && test -s {VOL}/db/daemon.sqlite && test -f {VOL}/identity/tls-internal/root-ca.crt && test ! -e {VOL}/postgresql")
      status, output = aws.execute("ah server hub-select --reset 2>&1")
      if status != 0 or "nothing to remove" not in output:
          problems.append(f"[aws] a second --reset is not a no-op (exit {status}): {output.strip()[-400:]}")
      # The next selection resolves the input again: PostgreSQL next to the
      # SQLite data is refused (the database is never migrated), no record, the
      # hub does not start.
      aws.execute("systemctl restart ah-hub-selection.service")
      expect(aws, "the selection of PostgreSQL next to SQLite data failed", "systemctl is-failed ah-hub-selection.service")
      message = aws.execute("journalctl -b --no-pager -o cat -u ah-hub-selection.service")[1]
      if "ah-hub-selection refused: AH_DATABASE_BACKEND:" not in message:
          problems.append(f"[aws] the journal does not show the refusal naming AH_DATABASE_BACKEND: {message.strip()[-600:]}")
      expect(aws, "a refused selection after a reset writes no record and creates no PostgreSQL directory", f"test ! -e {RECORD} && test ! -e {VOL}/postgresql")
      expect(aws, "the hub did not start", "! systemctl is-active ah-fleet-hub.service")
      # The operator corrects the database; the selection records the new input.
      aws.succeed("sed -i 's/^AH_DATABASE_BACKEND=.*/AH_DATABASE_BACKEND=sqlite/' /etc/ah/hub-launcher.env")
      expect(aws, "the selection succeeds after the correction", "systemctl restart ah-hub-selection.service")
      expect(aws, "the new record holds the new input", f"grep -q 'reset.example.test' {RECORD}")
      expect(aws, "the hub starts", "systemctl start ah-fleet-hub.service")
      expect(aws, "the hub runs again", poll_cmd("ah server status | grep -qx running", tries=30), timeout=180)
      check_status(aws, [r"tls: internal-ca", r"database: sqlite", r"selection drift: none"], forbidden=[r"selection drift: changed.*"], exit_code=0)
      if aws.execute(f"sha256sum {VOL}/identity/tls-internal/root-ca.crt")[1] != root:
          problems.append("[aws] the internal CA's root changed across a reset")
      expect(aws, "the hub is healthy after the reset", poll_cmd("curl -fsS http://127.0.0.1:3001/api/v1/healthz"), timeout=180)
      failed = aws.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[aws] failed units after the reset:\n{failed}")
      finish(aws)
      aws.shutdown()

      # ----------------------------------------------------------------- retained
      boot(retained)
      check_cloud_init(retained)
      check_host_keys(retained)
      check_volume(retained)
      expect(retained, "the retained volume keeps its UUID (not reformatted)", f"test \"$(blkid -s UUID -o value $(findmnt -no SOURCE {VOL} | head -1))\" = {RETAINED_UUID}")
      expect(retained, "the retained volume keeps its content", f"grep -qx retained-from-an-earlier-instance {VOL}/sentinel")
      # fs_setup must leave a file system it finds alone (spec § First-boot
      # UserData), whether or not the image has mounted the volume yet. With
      # `partition: none` cloud-init ran `mkfs.ext4 -F` on this volume and only
      # the earlier mount refused it, so the check reads cloud-init's attempt,
      # not only the surviving UUID.
      expect(retained, "cloud-init did not try to format the retained volume", "! journalctl -b -u cloud-config --no-pager | grep -qi 'creating file system ah-data'")
      expect(retained, "cloud-init found the retained file system and skipped formatting", "journalctl -b -u cloud-config --no-pager | grep -q 'Found filesystem match, skipping formatting'")
      check_bootstrap_consumed(retained)
      check_polish(retained)
      check_selection(retained)
      check_different_payload(retained)
      finish(retained)
      retained.shutdown()

      # ------------------------------------------------------------------ refused
      # An unknown key, then (in place, the unit fails identically on every boot
      # until the input is corrected, spec section 6) a malformed line.
      boot(refused)
      check_volume(refused)
      check_refused(refused, "AH_FUTURE_KEY")
      # `ah server status` says why (spec section 6): the message, no choice.
      check_status(
          refused,
          [r"not running", r"selection: refused", r"ah-hub-selection refused: AH_FUTURE_KEY: .*"],
          forbidden=[r"tls: .*", r"database.*", r"selection drift.*"],
          exit_code=1,
      )
      refused.succeed("printf 'AH_TLS_MODE internal-ca\\n' > /etc/ah/hub-launcher.env")
      refused.execute("systemctl restart ah-hub-selection.service", timeout=120)
      check_refused(refused, "line 1")
      check_volume_mount_unit(refused)
      refused.shutdown()

      # ------------------------------------------------------------------- absent
      boot(absent)
      check_volume(absent)
      expect(absent, "cloud-init wrote no hub-launcher.env", "test ! -e /etc/ah/hub-launcher.env")
      check_refused(absent, "/etc/ah/hub-launcher.env")
      check_status(absent, [r"not running", r"selection: refused", r"ah-hub-selection refused: /etc/ah/hub-launcher.env: .*"], forbidden=[r"tls: .*"], exit_code=1)
      check_volume_mount_unit(absent)
      absent.shutdown()

      # ------------------------------------------------------------------- custom
      # Spec scenario 2: the operator's certificate and key, delivered by the
      # launcher document's own write_files, named by AH_TLS_CUSTOM_*_FILE, with a
      # domain and the mode left at `auto`.
      boot(custom, allow_reboot=True)
      check_cloud_init(custom)
      check_host_keys(custom)
      check_volume(custom)
      check_bootstrap_consumed(custom)
      trust_instance_ca(custom)
      custom.copy_from_host(FIX + "/server-chain.crt", "/root/fixture-chain.crt")
      expect(custom, "the operator's certificate is where the document put it, byte for byte", f"cmp {TLS_DIR}/server-chain.crt /root/fixture-chain.crt")
      expect(custom, "the operator's key is root-only", f"test \"$(stat -c '%a %U' {TLS_DIR}/server.key)\" = '600 root'")
      expect(custom, "the document asks for the defaults of the mode (auto) with the files", f"grep -qx 'AH_TLS_MODE=auto' /etc/ah/hub-launcher.env && grep -qx 'AH_TLS_CUSTOM_CERT_FILE={TLS_DIR}/server-chain.crt' /etc/ah/hub-launcher.env")
      check_admin(custom)
      check_services(custom)
      check_selection(custom, custom=True)
      check_status(
          custom,
          [
              r"running",
              r"tls: custom",
              r"tls certificate subject: .*CN=hub\.example\.test.*",
              r"tls certificate expires: \d{4}-\d\d-\d\dT\S+ \(in \d+ days\)",
              r"database: sqlite",
              r"database connectivity: ok \(.*\)",
              r"selection: recorded \S+, from the launcher document",
              r"selection drift: none",
          ],
          forbidden=[r"tls root fingerprint: .*", r"acme: .*"],
          exit_code=0,
      )
      check_token(custom)
      check_serves_operator_chain(custom, f"{TLS_DIR}/server-chain.crt")
      check_custom_port_80(custom)
      expect(custom, "the REST health endpoint answers on loopback", poll_cmd("curl -fsS http://127.0.0.1:3001/api/v1/healthz"), timeout=180)
      failed = custom.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[custom] failed units:\n{failed}")
      # The files are read at each nginx start (spec section 5): the operator
      # replaces them, nginx is restarted, and serves the new ones. The record
      # does not change (the paths are what is recorded, not the contents).
      first_leaf = custom.execute("openssl s_client -connect 127.0.0.1:443 -servername hub.example.test </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256", timeout=60)[1].strip()
      record_before = snapshot_record(custom)
      custom.copy_from_host(FIX + "/renewed-chain.crt", TLS_DIR + "/server-chain.crt")
      custom.copy_from_host(FIX + "/renewed.key", TLS_DIR + "/server.key")
      expect(custom, "the replaced key is root-only", f"chmod 600 {TLS_DIR}/server.key")
      expect(custom, "nginx restarts onto the replaced files", "systemctl restart nginx.service", timeout=120)
      expect(custom, "nginx is active after the restart", "systemctl is-active nginx.service")
      check_serves_operator_chain(custom, f"{TLS_DIR}/server-chain.crt")
      second_leaf = custom.execute("openssl s_client -connect 127.0.0.1:443 -servername hub.example.test </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256", timeout=60)[1].strip()
      if not second_leaf or second_leaf == first_leaf:
          problems.append(f"[custom] nginx still serves the replaced certificate after a restart: {first_leaf!r} -> {second_leaf!r}")
      if snapshot_record(custom) != record_before:
          problems.append("[custom] replacing the certificate files changed the record")
      # A reboot keeps the choice, byte for byte, and serves the operator's files.
      before_reboot = snapshot_record(custom)
      custom.reboot()
      custom.wait_for_unit("multi-user.target", timeout=600)
      custom.execute("cloud-init status --wait", timeout=300)
      if snapshot_record(custom) != before_reboot:
          problems.append(f"[custom] the record changed across a reboot: {before_reboot!r} -> {snapshot_record(custom)!r}")
      expect(custom, "the second boot applied the record", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -q 'from the record'")
      check_selection(custom, custom=True)
      expect(custom, "the hub is healthy after the reboot", poll_cmd("curl -fsS http://127.0.0.1:3001/api/v1/healthz"), timeout=180)
      expect(custom, "nginx serves TLS after the reboot", poll_cmd("curl -fsS --cacert /root/ca.crt --resolve hub.example.test:443:127.0.0.1 https://hub.example.test/api/v1/healthz"), timeout=180)
      check_serves_operator_chain(custom, f"{TLS_DIR}/server-chain.crt")
      check_custom_port_80(custom)
      failed = custom.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[custom] failed units after the reboot:\n{failed}")
      finish(custom)
      custom.shutdown()

      # ------------------------------------------------------------------- pgsql
      # Spec scenario 4 (postgresql, internal CA): the document asks for
      # PostgreSQL; the cluster lives on the volume and the hub runs on it.
      boot(pgsql, allow_reboot=True)
      check_cloud_init(pgsql)
      check_host_keys(pgsql)
      check_volume(pgsql)
      check_bootstrap_consumed(pgsql)
      check_polish(pgsql)
      check_admin(pgsql)
      expect(pgsql, "the document asks for PostgreSQL", "grep -qx 'AH_DATABASE_BACKEND=postgresql' /etc/ah/hub-launcher.env")
      check_services(pgsql)
      check_selection(pgsql, database="postgresql")
      # The PostgreSQL probe connects as the hub's role over the local socket
      # (peer authentication), from `sudo`'s root, so it must drop to the account.
      check_status(
          pgsql,
          [
              r"running",
              r"tls: internal-ca",
              r"database: postgresql",
              r"database connectivity: ok \(connected as ah over the local socket, PostgreSQL 16\..*\)",
              r"selection drift: none",
          ],
          forbidden=[r"database connectivity: FAILED.*", r"database: sqlite"],
          admin=True,
          exit_code=0,
      )
      check_token(pgsql, root=f"{VOL}/identity/tls-internal/root-ca.crt")
      check_tls_chain(pgsql)
      draft_id = check_postgres_hub(pgsql)
      check_pgbackrest(pgsql)
      system_id = pg_system_id(pgsql)
      pg_version = pgsql.execute(f"sha256sum {VOL}/postgresql/16/PG_VERSION")[1]
      root = pgsql.execute(f"sha256sum {VOL}/identity/tls-internal/root-ca.crt")[1]
      before_reboot = snapshot_record(pgsql)
      failed = pgsql.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[pgsql] failed units:\n{failed}")
      # A reboot keeps the record byte for byte and the same database (spec section 5).
      pgsql.reboot()
      pgsql.wait_for_unit("multi-user.target", timeout=600)
      pgsql.execute("cloud-init status --wait", timeout=300)
      if snapshot_record(pgsql) != before_reboot:
          problems.append(f"[pgsql] the record changed across a reboot: {before_reboot!r} -> {snapshot_record(pgsql)!r}")
      expect(pgsql, "the second boot applied the record", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -q 'from the record'")
      expect(pgsql, "the hub is healthy after the reboot", poll_cmd("curl -fsS http://127.0.0.1:3001/api/v1/healthz"), timeout=300)
      check_selection(pgsql, database="postgresql", claimed=True)
      if pg_system_id(pgsql) != system_id:
          problems.append("[pgsql] the PostgreSQL cluster changed across a reboot (system identifier)")
      if pgsql.execute(f"sha256sum {VOL}/postgresql/16/PG_VERSION")[1] != pg_version:
          problems.append("[pgsql] PG_VERSION changed across a reboot")
      if psql(pgsql, f"SELECT count(*) FROM drafts WHERE id = '{draft_id}'") != "1":
          problems.append("[pgsql] the hub's data did not survive a reboot")
      if pgsql.execute(f"sha256sum {VOL}/identity/tls-internal/root-ca.crt")[1] != root:
          problems.append("[pgsql] the internal CA's root changed across a reboot")
      expect(pgsql, "nginx serves TLS after the reboot", poll_cmd("curl -fsSk https://127.0.0.1/api/v1/healthz"), timeout=180)
      failed = pgsql.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[pgsql] failed units after the reboot:\n{failed}")
      finish(pgsql)
      pgsql.shutdown()

      # ----------------------------------------------------------------- pgcustom
      # custom + postgresql: the combination of the operator's certificate and the
      # PostgreSQL cluster.
      boot(pgcustom)
      check_cloud_init(pgcustom)
      check_host_keys(pgcustom)
      check_volume(pgcustom)
      check_bootstrap_consumed(pgcustom)
      trust_instance_ca(pgcustom)
      check_admin(pgcustom)
      check_services(pgcustom)
      check_selection(pgcustom, custom=True, database="postgresql")
      check_token(pgcustom)
      check_serves_operator_chain(pgcustom, f"{TLS_DIR}/server-chain.crt")
      check_custom_port_80(pgcustom)
      check_postgres_hub(pgcustom)
      failed = pgcustom.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[pgcustom] failed units:\n{failed}")
      finish(pgcustom)
      pgcustom.shutdown()

      # --------------------------------------------------- the other database's data
      # Spec sections 2 and 6: a retained volume that holds the other database's
      # data and no record. The selection is refused, naming the database key;
      # nothing starts; the data is neither migrated nor deleted nor touched.
      boot(pgvolsqlite)
      check_volume(pgvolsqlite)
      pg_version_before = pgvolsqlite.execute(f"sha256sum {VOL}/postgresql/16/PG_VERSION")[1]
      expect(pgvolsqlite, "the document asks for the parameter's default (sqlite)", "grep -qx 'AH_DATABASE_BACKEND=sqlite' /etc/ah/hub-launcher.env")
      check_refused(pgvolsqlite, "AH_DATABASE_BACKEND", "holds a PostgreSQL cluster (postgresql/16/PG_VERSION), but SQLite is requested", ssh=False, retained=("postgresql/16/PG_VERSION",))
      if pgvolsqlite.execute(f"sha256sum {VOL}/postgresql/16/PG_VERSION")[1] != pg_version_before:
          problems.append("[pgvolsqlite] the refused boot touched the PostgreSQL cluster")
      expect(pgvolsqlite, "no SQLite database was created next to the PostgreSQL data", f"test ! -e {VOL}/db")
      finish(pgvolsqlite)
      pgvolsqlite.shutdown()

      # ------------------------------------------------------------------ pgsmall
      boot(pgsmall)
      check_volume(pgsmall)
      expect(pgsmall, "the document asks for PostgreSQL", "grep -qx 'AH_DATABASE_BACKEND=postgresql' /etc/ah/hub-launcher.env")
      check_refused(pgsmall, "AH_DATABASE_BACKEND", "PostgreSQL needs an instance with at least 8 GiB of memory")
      expect(pgsmall, "the refusal names the memory the instance has", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -Eq 'this instance has [0-9]+ MiB'")
      expect(pgsmall, "the refusal says what to do", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -q 'use AH_DATABASE_BACKEND=sqlite, or launch a larger instance'")
      expect(pgsmall, "no PostgreSQL cluster was initialised on the refusal", f"test ! -e {VOL}/postgresql && test ! -e {VOL}/db")
      # The remedy the guide gives works: SQLite on the same instance.
      pgsmall.succeed("printf 'AH_DATABASE_BACKEND=sqlite\\n' > /etc/ah/hub-launcher.env")
      pgsmall.execute("systemctl reset-failed ah-hub-selection.service; systemctl restart ah-hub-selection.service", timeout=200)
      expect(pgsmall, "the selection succeeds with SQLite on the same instance", "systemctl is-active --quiet ah-hub-selection.service && test -e /run/ah-hub/selection/db-sqlite")
      finish(pgsmall)
      pgsmall.shutdown()

      boot(sqlitevolpg)
      check_volume(sqlitevolpg)
      sqlite_before = sqlitevolpg.execute(f"sha256sum {VOL}/db/daemon.sqlite")[1]
      expect(sqlitevolpg, "the document asks for PostgreSQL", "grep -qx 'AH_DATABASE_BACKEND=postgresql' /etc/ah/hub-launcher.env")
      check_refused(sqlitevolpg, "AH_DATABASE_BACKEND", "holds hub state in db/daemon.sqlite, but PostgreSQL is requested", ssh=False, retained=("db/daemon.sqlite",))
      # Spec section 6, "exactly what it held": the root's owner and mode too.
      # A boot-time `d` rule for the state directory would re-own and re-mode
      # it whenever tmpfiles runs after the `nofail` mount, so none may exist.
      expect(sqlitevolpg, "the fixture's root owner is not this image's ah", "test \"$(id -u ah)\" != ${lib.head (lib.splitString ":" retainedRootOwner)}")
      expect(sqlitevolpg, "the refused boot left the volume root's owner and mode as the volume had them", f"test \"$(stat -c '%u:%g %a' {VOL})\" = '${retainedRootOwner} ${
        lib.substring 2 3 retainedRootMode
      }'")
      expect(sqlitevolpg, "no boot-time tmpfiles rule names the data volume", f"! systemd-tmpfiles --cat-config | grep -E '^[^#]*[[:space:]]{VOL}(/|[[:space:]]|$)'")
      if sqlitevolpg.execute(f"sha256sum {VOL}/db/daemon.sqlite")[1] != sqlite_before:
          problems.append("[sqlitevolpg] the refused boot touched the SQLite database")
      expect(sqlitevolpg, "the SQLite data is intact", f"test \"$(sqlite3 {VOL}/db/daemon.sqlite 'SELECT id FROM sessions')\" = earlier-instance")
      expect(sqlitevolpg, "no PostgreSQL cluster was initialised", f"test ! -e {VOL}/postgresql")
      finish(sqlitevolpg)
      sqlitevolpg.shutdown()

      # ------------------------------------------------------------- customrefused
      # Spec section 6, custom mode: each case rewrites hub-launcher.env in place
      # and restarts the selection (a refusal writes no record, so each case
      # selects again). The first case is the document's own (a wrong key).
      def write_launcher_env(machine, mode="auto", domain="", email="", cert="", key=""):
          machine.succeed(
              f"printf 'AH_TLS_MODE=%s\\nAH_PUBLIC_DOMAIN=%s\\nAH_ACME_EMAIL=%s\\nAH_TLS_CUSTOM_CERT_FILE=%s\\nAH_TLS_CUSTOM_KEY_FILE=%s\\n' '{mode}' '{domain}' '{email}' '{cert}' '{key}' > /etc/ah/hub-launcher.env"
          )

      boot(customrefused)
      check_volume(customrefused)
      T = TLS_DIR
      good_c, good_k = f"{T}/server-chain.crt", f"{T}/server.key"
      customrefused.succeed(f": > {T}/empty.crt")
      check_refused(customrefused, "AH_TLS_CUSTOM_KEY_FILE", "does not belong to the first certificate")
      cases = [
          ("a certificate without its key", dict(cert=good_c), "AH_TLS_CUSTOM_KEY_FILE", "is given without"),
          ("a key without its certificate", dict(key=good_k), "AH_TLS_CUSTOM_CERT_FILE", "is given without"),
          ("a missing certificate file", dict(cert=f"{T}/absent.crt", key=good_k), "AH_TLS_CUSTOM_CERT_FILE", f"cannot read {T}/absent.crt"),
          ("a missing key file", dict(cert=good_c, key=f"{T}/absent.key"), "AH_TLS_CUSTOM_KEY_FILE", f"cannot read {T}/absent.key"),
          ("an empty certificate file", dict(cert=f"{T}/empty.crt", key=good_k), "AH_TLS_CUSTOM_CERT_FILE", f"{T}/empty.crt is empty"),
          ("an unreadable certificate (a directory)", dict(cert=T, key=good_k), "AH_TLS_CUSTOM_CERT_FILE", f"cannot read {T}"),
          ("a certificate file holding no certificate", dict(cert=good_k, key=good_k), "AH_TLS_CUSTOM_CERT_FILE", "holds no PEM certificate"),
          ("a key file holding no key", dict(cert=good_c, key=good_c), "AH_TLS_CUSTOM_KEY_FILE", "holds no PEM private key"),
          ("a PKCS#1 key", dict(cert=good_c, key=f"{T}/pkcs1.key"), "AH_TLS_CUSTOM_KEY_FILE", "openssl pkcs8 -topk8 -nocrypt"),
          ("a SEC1 key", dict(cert=good_c, key=f"{T}/sec1.key"), "AH_TLS_CUSTOM_KEY_FILE", "openssl pkcs8 -topk8 -nocrypt"),
          ("a chain whose first certificate is not the key's", dict(cert=f"{T}/wrong-order-chain.crt", key=good_k), "AH_TLS_CUSTOM_KEY_FILE", "does not belong to the first certificate"),
          # Spec section 6 for ACME (the selector refuses before any unit runs).
          ("ACME without an email", dict(mode="acme", domain="hub.example.test"), "AH_ACME_EMAIL", "acme mode needs AH_PUBLIC_DOMAIN and AH_ACME_EMAIL, and AH_ACME_EMAIL is empty"),
          ("ACME without a domain", dict(mode="acme", email="ops@example.test"), "AH_PUBLIC_DOMAIN", "acme mode needs AH_PUBLIC_DOMAIN and AH_ACME_EMAIL, and AH_PUBLIC_DOMAIN is empty"),
      ]
      for what, env, key, problem in cases:
          write_launcher_env(customrefused, **env)
          stamp = customrefused.succeed("date +%s").strip()
          # systemd refuses a sixth start within ten seconds (StartLimitBurst): the
          # operator in the field waits longer than that between a correction and a
          # restart, the series of cases does not.
          customrefused.execute("systemctl reset-failed ah-hub-selection.service; systemctl restart ah-hub-selection.service", timeout=120)
          n_before = len(problems)
          check_refused(customrefused, key, problem, ssh=False, since=stamp)
          for i in range(n_before, len(problems)):
              problems[i] = f"(case: {what}) " + problems[i]
      finish(customrefused)
      customrefused.shutdown()

      # ---------------------------------------------- recovery onto a retained volume
      # Milestone M8, test retained_volume_recovery_boots_the_same_hub
      # (specs/One-Click-Cloud-Launchers.md § Recovering a hub onto a retained
      # data volume, § Runtime Selection § 5, § Initial Admin Bootstrap Token):
      # a hub claimed on its data volume is powered off; a new instance with
      # another launcher document attaches the same volume (what the launchers'
      # existing_data_volume_id input does) and comes up as the same hub: the
      # recorded TLS mode and database, the same owner and API key, the same
      # internal CA, no new bootstrap token, the new launch's creator key. The
      # launchers' refusal of a volume still attached to another instance is
      # not a property of the image: it is planned by the Terraform modules and
      # tested in packaging/cloud-launchers/terraform-tests/.
      recovery_volume = recoverold.shared_dir / "ah-data-recovery.raw"
      with open(recovery_volume, "wb") as f:
          f.truncate(256 * 1024 * 1024)  # blank and sparse, like a new volume

      boot(recoverold)
      check_cloud_init(recoverold)
      check_volume(recoverold)
      check_bootstrap_consumed(recoverold)
      check_admin(recoverold)
      check_services(recoverold)
      check_selection(recoverold)
      rest = "http://127.0.0.1:3001"
      # The owner claims the hub: the bootstrap token is redeemed for an API key,
      # which then writes hub state (a draft) to the volume's SQLite database.
      token = read_token(recoverold)
      body = json.dumps({"bootstrap_token": token, "device_name": "vm-test"})
      code = recoverold.execute(f"curl -sS -o /tmp/redeem.json -w '%{{http_code}}' -X POST -H 'Content-Type: application/json' -d '{body}' {rest}/api/v1/auth/bootstrap-token/redeem")[1].strip()
      owner_key = ""
      draft_id = ""
      if code != "200":
          problems.append(f"[recoverold] the bootstrap token did not redeem: {code} {recoverold.execute('cat /tmp/redeem.json')[1][-200:]}")
      else:
          owner_key = json.loads(recoverold.succeed("cat /tmp/redeem.json"))["api_key"]
          draft = json.dumps({"prompt": "state on the retained volume", "repo": {"mode": "none"}, "agents": [], "runtime": {"type": "local"}, "delivery": {"mode": "patch"}})
          reply = recoverold.succeed(f"curl -sS -X POST -H 'Content-Type: application/json' -H 'Authorization: ApiKey {owner_key}' -d '{draft}' {rest}/api/v1/drafts")
          draft_id = json.loads(reply)["id"]
      claimed_state = [
          RECORD,
          VOL + "/bootstrap/redeemed.marker",
          VOL + "/api-keys/owner.hash",
          VOL + "/identity/tls-internal/root-ca.crt",
          VOL + "/enrollment-daemon/bootstrap.json",
          VOL + "/enrollment-daemon/enrollments.toml",
      ]
      claimed_before = expect(recoverold, "the claimed hub's state is on the volume", "sha256sum " + " ".join(claimed_state))
      uuid_before = recoverold.execute(f"blkid -s UUID -o value $(findmnt -no SOURCE {VOL} | head -1)")[1].strip()
      finish(recoverold)
      # The volume also carries an unconsumed handoff of the former launch, as a
      # launch whose boot was refused leaves it: the former vm_id and creator
      # key (the staged copy is that launch's payload). On this retained volume
      # systemd mounts the label before cloud-init writes, so cloud-init writes
      # the new launch's handoff straight over it; the other order (cloud-init
      # first, the handoff on the root file system under the mount) is
      # `move_payload`'s, probed after the checks of the new instance below.
      recoverold.succeed(f"install -m 0600 -o root -g root {VOL}/enrollment-daemon/bootstrap.json {VOL}/bootstrap.json && grep -q ah-hub-recoverold {VOL}/bootstrap.json && sync")
      # Powered off: the volume is detached from a stopped instance.
      recoverold.shutdown()

      boot(recovernew)
      check_cloud_init(recovernew)
      check_volume(recovernew)
      expect(recovernew, "the new instance has the old instance's volume (same file system UUID)", f"test -n '{uuid_before}' && test \"$(blkid -s UUID -o value $(findmnt -no SOURCE {VOL} | head -1))\" = '{uuid_before}'")
      # fs_setup must leave the existing file system alone (spec § First-boot
      # UserData). cloud-init's own log says whether it tried: a `mkfs.ext4 -F`
      # that the image's earlier mount of the volume happened to refuse is a
      # failure too, so the check reads the attempt, not only the result.
      expect(recovernew, "cloud-init did not try to format the retained volume", "! journalctl -b -u cloud-config --no-pager | grep -qi 'creating file system ah-data'")
      expect(recovernew, "cloud-init found the retained file system and skipped formatting", "journalctl -b -u cloud-config --no-pager | grep -q 'Found filesystem match, skipping formatting'")
      expect(recovernew, "the new document asks for PostgreSQL", "grep -qx 'AH_DATABASE_BACKEND=postgresql' /etc/ah/hub-launcher.env")
      expect(recovernew, "the selection applied the record of the volume", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -q 'from the record'")
      expect(recovernew, "the selection logged the new document's drift", "journalctl -b --no-pager -o cat -u ah-hub-selection.service | grep -q 'AH_DATABASE_BACKEND'")
      claimed_after = expect(recovernew, "the claimed hub's state on the new instance", "sha256sum " + " ".join(claimed_state))
      if claimed_after != claimed_before:
          problems.append(f"[recovernew] the claimed hub's state changed on the new instance:\n{claimed_before}\n{claimed_after}")
      # The new launch's creator key is installed (§ 5, a retained volume with a
      # different payload), and the handoff is consumed.
      recovernew.copy_from_host(RECOVERY_KEY, "/root/operator-key")
      recovernew.succeed("chmod 600 /root/operator-key")
      expect(recovernew, "ssh as admin with the NEW launch's creator key", ADMIN_SSH + "id -un | grep -qx admin", timeout=120)
      # The former launch's key is not installed, although its unconsumed
      # handoff was on the volume: the key comes only from this launch's
      # handoff (spec § 5, "A retained volume with a different payload").
      recovernew.copy_from_host(KEY, "/root/former-key")
      recovernew.succeed("chmod 600 /root/former-key")
      expect(recovernew, "ssh as admin with the FORMER launch's creator key is refused", "! " + ADMIN_SSH.replace("/root/operator-key", "/root/former-key") + "true")
      expect(recovernew, "the former launch's handoff left no trace in admin's keys", "! grep -qF \"$(ssh-keygen -y -f /root/former-key | cut -d' ' -f2)\" ~admin/.ssh/authorized_keys")
      expect(recovernew, "the new launch's handoff is consumed", f"test ! -e {VOL}/bootstrap.json")
      expect(recovernew, "the payload consumer did not fail", "! systemctl is-failed --quiet ah-bootstrap-from-carrier.service")
      check_services(recovernew)
      # The recorded TLS mode and database, not the new document's PostgreSQL.
      check_selection(recovernew, claimed=True)
      check_status(
          recovernew,
          [
              r"running",
              r"tls: internal-ca",
              r"database: sqlite",
              r"database connectivity: ok \(.*\)",
              r"selection: recorded \S+, from the launcher document",
              r"selection drift: changed .*AH_DATABASE_BACKEND.*; the recorded choice stays in force",
          ],
          forbidden=[r"selection drift: none", r"database: postgresql", r"selection: refused"],
          admin=True,
          exit_code=0,
      )
      check_tls_chain(recovernew)
      # A claimed hub is not bootstrapped again: no token is minted, and the
      # first-boot unit is skipped by its condition.
      expect(recovernew, "no bootstrap token exists on the new instance", "test ! -e /run/ah-bootstrap/initial-token")
      tokens = re.findall(r"bootstrap_v1_[A-Za-z0-9_]+", recovernew.execute("ah server bootstrap-token 2>&1", timeout=120)[1])
      if tokens:
          problems.append(f"[recovernew] a claimed hub printed a bootstrap token on the new instance: {tokens[0][:24]}...")
      expect(recovernew, "the first-boot unit was skipped (the hub is claimed)", "test \"$(systemctl show -p ConditionResult --value ah-hub-first-boot.service)\" = no")
      # The owner's API key still works, and the hub's data is there.
      if owner_key and draft_id:
          got = recovernew.execute(f"curl -sS -o /dev/null -w '%{{http_code}}' -H 'Authorization: ApiKey {owner_key}' {rest}/api/v1/drafts/{draft_id}")[1].strip()
          if got != "200":
              problems.append(f"[recovernew] the owner's API key or the draft did not survive the recovery: GET answered {got}")
      failed = recovernew.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[recovernew] failed units:\n{failed}")
      # `move_payload` (ah-hub-volume-mount.sh): a handoff that cloud-init wrote
      # onto the root file system before the mount replaces an older one on the
      # volume, which a launch whose boot was refused leaves unconsumed. The
      # root file system's copy is reached through a bind mount of / (the volume
      # hides it), and the unit is run again: its already-mounted branch moves
      # the payload. The probe's files are removed afterwards.
      recovernew.succeed(f"install -m 0600 -o root -g root {VOL}/enrollment-daemon/bootstrap.json {VOL}/bootstrap.json && grep -q ah-hub-recoverold {VOL}/bootstrap.json")
      recovernew.succeed(
          "mkdir -p /root/rootview && mount --bind / /root/rootview && "
          "install -d -m 0700 /root/rootview/var/lib/ah && "
          "printf '%s' '{\"probe\":\"this-launch-handoff\"}' > /root/probe-handoff.json && "
          "install -m 0600 -o root -g root /root/probe-handoff.json /root/rootview/var/lib/ah/bootstrap.json && "
          "umount /root/rootview"
      )
      expect(recovernew, "the mount unit runs again on the mounted volume", "systemctl restart ah-hub-volume-mount.service", timeout=120)
      expect(recovernew, "this launch's handoff replaced the volume's older one", f"cmp -s /root/probe-handoff.json {VOL}/bootstrap.json")
      expect(recovernew, "the moved handoff is root's and 0600", f"test \"$(stat -c '%u:%g %a' {VOL}/bootstrap.json)\" = '0:0 600'")
      expect(recovernew, "no temporary handoff is left on the volume", f"test ! -e {VOL}/.bootstrap.json.new")
      expect(recovernew, "the handoff is gone from the root file system", "mount --bind / /root/rootview && test ! -e /root/rootview/var/lib/ah/bootstrap.json; rc=$?; umount /root/rootview; exit $rc")
      recovernew.succeed(f"rm -f {VOL}/bootstrap.json /root/probe-handoff.json")
      finish(recovernew)
      recovernew.shutdown()

      # ==== ACME-BEGIN
      # ------------------------------------------------------------------- acme
      # Spec scenario 1 (acme), against pebble: see the header.
      ACME_DOMAIN = "${acmeDomain}"
      ACME_CA = "${nodes.acme.test-support.acme.caCert}"
      ACME_DIR = VOL + "/acme"
      LEGO_CRT = f"{ACME_DIR}/certificates/{ACME_DOMAIN}.crt"
      LEGO_KEY = f"{ACME_DIR}/certificates/{ACME_DOMAIN}.key"
      SLOT = "/run/ah-hub/tls"

      def served_sha(machine):
          """SHA-256 of the leaf certificate nginx presents for the domain."""
          out = machine.execute(f"openssl s_client -connect 127.0.0.1:443 -servername {ACME_DOMAIN} </dev/null 2>/dev/null | openssl x509 -outform der | sha256sum", timeout=60)[1]
          return out.split()[0] if out.split() else ""

      def file_sha(machine, path):
          """SHA-256 of the first certificate of a PEM file."""
          out = machine.execute(f"openssl x509 -in {path} -outform der | sha256sum")[1]
          return out.split()[0] if out.split() else ""

      def served_text(machine):
          return machine.execute(f"openssl s_client -connect 127.0.0.1:443 -servername {ACME_DOMAIN} </dev/null 2>/dev/null | openssl x509 -noout -subject -issuer -serial", timeout=60)[1]

      def check_acme_selection(machine):
          """The record and markers of an ACME choice, and that no other mode's
          files were made (spec section 2: `acme` populates acme/ only)."""
          expect(machine, "the selection unit succeeded", "systemctl is-active ah-hub-selection.service")
          for line in ('tls_mode = "acme"', 'database = "sqlite"', f'domain = "{ACME_DOMAIN}"', 'email = "ops@example.test"', 'source = "launcher-document"'):
              expect(machine, f"the record holds {line}", f"grep -qx '{line}' {RECORD}")
          for marker in ("tls-acme", "db-sqlite", "selection.env", "hub.env"):
              expect(machine, f"the marker {marker} exists", f"test -e {RUN}/{marker}")
          for marker in ("tls-internal-ca", "tls-custom", "db-postgresql", "refusal"):
              expect(machine, f"the marker {marker} does not exist", f"test ! -e {RUN}/{marker}")
          expect(machine, "no identity/tls-internal directory exists", f"test ! -e {VOL}/identity/tls-internal")
          expect(machine, "no CA file exists anywhere on the volume", f"test -z \"$(find {VOL} -name 'root-ca*' -o -name 'server-chain.crt' -o -name 'tls-internal' | head -1)\"")
          for unit in ("ah-hub-tls-internal.service", "ah-hub-tls-internal-renew.service", "ah-hub-tls-internal-renew.timer"):
              state = unit_prop(machine, unit, "ActiveState")
              entered = unit_prop(machine, unit, "ActiveEnterTimestampMonotonic")
              if state in ("active", "activating") or entered not in ("", "0"):
                  problems.append(f"[{machine.name}] {unit} started in acme mode (state {state}, entered {entered})")
          expect(machine, "the ACME timer is the selected mode's and is active", "systemctl is-active ah-hub-acme.timer")
          expect(machine, "the ACME directory is the module option, not the document", "! grep -q acme.test /etc/ah/hub-launcher.env && systemctl show -p Environment --value ah-hub-acme.service | grep -q 'AH_ACME_DIRECTORY_URL=https://acme.test/dir'")

      def check_placeholder(machine):
          """While no certificate is issued: nginx serves the placeholder, never
          the internal CA's, and a client cannot verify it."""
          text = served_text(machine)
          if "ACME placeholder" not in text:
              problems.append(f"[{machine.name}] port 443 does not serve the placeholder certificate: {text.strip()}")
          subject = re.search(r"subject=(.*)", text)
          issuer = re.search(r"issuer=(.*)", text)
          if not subject or not issuer or subject.group(1).strip() != issuer.group(1).strip():
              problems.append(f"[{machine.name}] the placeholder is not self-signed: {text.strip()}")
          expect(machine, "the slot links the placeholder", f"test \"$(readlink {SLOT}/fullchain.pem)\" = {SLOT}/acme-placeholder.crt && test \"$(readlink {SLOT}/key.pem)\" = {SLOT}/acme-placeholder.key")
          expect(machine, "the placeholder key is root-only", f"test \"$(stat -c '%a %U' {SLOT}/acme-placeholder.key)\" = '600 root'")
          expect(machine, "a client that trusts the system roots cannot verify the placeholder", f"! openssl s_client -connect 127.0.0.1:443 -servername {ACME_DOMAIN} -verify_hostname {ACME_DOMAIN} </dev/null 2>&1 | grep -q 'Verify return code: 0 (ok)'")
          expect(machine, "no internal CA exists to be presented", f"test ! -e {VOL}/identity/tls-internal")

      def check_port_80(machine):
          """Port 80 (spec section 3): the challenge path is answered from the
          webroot, an unknown token is a 404 and not a redirect, everything else is 308."""
          challenge = "/run/ah-hub/acme-challenge/.well-known/acme-challenge"
          machine.succeed(f"mkdir -p {challenge} && printf 'token-body' > {challenge}/planted-token && chmod 644 {challenge}/planted-token")
          got = machine.execute(f"curl -s -w ' %{{http_code}}' -H 'Host: {ACME_DOMAIN}' http://127.0.0.1/.well-known/acme-challenge/planted-token")[1].strip()
          if got != "token-body 200":
              problems.append(f"[{machine.name}] port 80 does not serve a planted challenge file: {got!r}")
          machine.succeed(f"rm -f {challenge}/planted-token")
          code = machine.execute(f"curl -s -o /dev/null -w '%{{http_code}}' -H 'Host: {ACME_DOMAIN}' http://127.0.0.1/.well-known/acme-challenge/no-such-token")[1].strip()
          if code != "404":
              problems.append(f"[{machine.name}] an unknown challenge token did not answer 404: {code!r}")
          for host in (ACME_DOMAIN, "other.example.test", "127.0.0.1"):
              got = machine.execute("curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -H 'Host: " + host + "' 'http://127.0.0.1/x?y=1'")[1].strip()
              if got != f"308 https://{ACME_DOMAIN}/x?y=1":
                  problems.append(f"[{machine.name}] port 80 (Host: {host}) did not answer 308 to https://{ACME_DOMAIN}/x?y=1: {got!r}")
          # Also outside the challenge prefix a path that merely looks like it.
          got = machine.execute("curl -s -o /dev/null -w '%{http_code}' -H 'Host: " + ACME_DOMAIN + "' 'http://127.0.0.1/.well-known/other'")[1].strip()
          if got != "308":
              problems.append(f"[{machine.name}] /.well-known/other did not answer 308: {got!r}")

      def acme_run(machine, what):
          """One run of the ACME unit, by hand (the timer's hourly retry is configured and checked, not waited for)."""
          status, output = machine.execute("systemctl start ah-hub-acme.service", timeout=420)
          if status != 0:
              problems.append(f"[{machine.name}] {what}: `systemctl start ah-hub-acme.service` exited {status}: {output.strip()[-300:]}")
              print(machine.execute("journalctl -b --no-pager -o cat -u ah-hub-acme.service | tail -40")[1])
          return machine.execute("journalctl -b --no-pager -o cat -u ah-hub-acme.service")[1]

      acme.start()
      acme.wait_for_unit("pebble.service")
      acme.wait_for_open_port(443)
      # The first order must fail: pebble is down while the hub boots.
      acme.succeed("systemctl stop pebble.service")
      boot(acmehub, allow_reboot=True)
      check_cloud_init(acmehub)
      check_host_keys(acmehub)
      check_volume(acmehub)
      check_bootstrap_consumed(acmehub)
      expect(acmehub, "the document gives the domain and the email and leaves the mode at auto", f"grep -qx 'AH_TLS_MODE=auto' /etc/ah/hub-launcher.env && grep -qx 'AH_PUBLIC_DOMAIN={ACME_DOMAIN}' /etc/ah/hub-launcher.env && grep -qx 'AH_ACME_EMAIL=ops@example.test' /etc/ah/hub-launcher.env")
      check_acme_selection(acmehub)
      # -- issuance pending: the first order is the timer's, and it fails
      expect(acmehub, "the timer's first order failed", poll_cmd("systemctl is-failed --quiet ah-hub-acme.service", tries=150), timeout=420)
      if unit_prop(acmehub, "ah-hub-acme.service", "TriggeredBy") != "ah-hub-acme.timer":
          problems.append(f"[acmehub] the first order was not started by the timer: TriggeredBy={unit_prop(acmehub, 'ah-hub-acme.service', 'TriggeredBy')!r}")
      first_log = acmehub.execute("journalctl -b --no-pager -o cat -u ah-hub-acme.service")[1]
      if f"issuing the certificate for {ACME_DOMAIN} at https://acme.test/dir failed" not in first_log:
          problems.append(f"[acmehub] the failed order is not logged with its reason: {first_log.strip()[-500:]}")
      expect(acmehub, "the failure is what `systemctl status` shows", "(systemctl status ah-hub-acme.service --no-pager || true) | grep -q 'Active: failed'")
      expect(acmehub, "nothing was issued: no certificate file", f"test ! -e {LEGO_CRT}")
      expect(acmehub, "acme/ is the hub account's and 0700 (made by the first order)", f"test \"$(stat -c '%a %U' {ACME_DIR})\" = '700 ah'")
      expect(acmehub, "the retry is on the timer (an order an hour after each run)", "systemctl is-active ah-hub-acme.timer && systemctl cat ah-hub-acme.timer | grep -qx 'OnUnitInactiveSec=1h'")
      expect(acmehub, "nginx is up on the placeholder", poll_cmd("systemctl is-active nginx.service"), timeout=180)
      check_placeholder(acmehub)
      check_port_80(acmehub)
      # The failed order is a state `status` reports, not a selection failure.
      check_status(
          acmehub,
          [
              r"tls: acme",
              f"tls domain: {re.escape(ACME_DOMAIN)}",
              r"tls certificate: none issued yet \(port 443 serves a placeholder\)",
              f"acme: last run failed at \\S+: issuing the certificate for {re.escape(ACME_DOMAIN)} at https://acme\\.test/dir failed; .*",
              r"database: sqlite",
              r"selection: recorded \S+, from the launcher document",
          ],
          forbidden=[r"selection: refused", r"tls root fingerprint: .*"],
      )
      nginx_before = unit_prop(acmehub, "nginx.service", "ExecMainStartTimestampMonotonic")
      # -- pebble is back: the next run issues
      acme.succeed("systemctl start pebble.service")
      acme.wait_for_open_port(443)
      log = acme_run(acmehub, "issuance")
      if "ordering a certificate" not in log:
          problems.append(f"[acmehub] the run did not order a certificate: {log.strip()[-400:]}")
      expect(acmehub, "lego left its certificate", f"test -s {LEGO_CRT} && test -s {LEGO_KEY}")
      expect(acmehub, "the certificate is for the domain", f"openssl x509 -in {LEGO_CRT} -noout -ext subjectAltName | grep -q 'DNS:{ACME_DOMAIN}'")
      expect(acmehub, "the certificate comes with its issuer (a full chain)", f"test \"$(grep -c 'BEGIN CERTIFICATE' {LEGO_CRT})\" -ge 2")
      expect(acmehub, "the slot links lego's certificate and key", f"test \"$(readlink {SLOT}/fullchain.pem)\" = {LEGO_CRT} && test \"$(readlink {SLOT}/key.pem)\" = {LEGO_KEY}")
      if unit_prop(acmehub, "nginx.service", "ExecMainStartTimestampMonotonic") == nginx_before:
          problems.append("[acmehub] nginx was not restarted onto the issued certificate")
      issued_sha = file_sha(acmehub, LEGO_CRT)
      if not issued_sha or served_sha(acmehub) != issued_sha:
          problems.append(f"[acmehub] the certificate on 443 is not the one pebble issued: served {served_sha(acmehub)!r}, issued {issued_sha!r}")
      text = served_text(acmehub)
      if "Pebble" not in text:
          problems.append(f"[acmehub] the served certificate was not issued by pebble: {text.strip()}")
      if "placeholder" in text:
          problems.append(f"[acmehub] the placeholder is still served after issuance: {text.strip()}")
      expect(acmehub, "lego's key is root-only", f"test \"$(stat -c '%a' {LEGO_KEY})\" = 600")
      check_port_80(acmehub)
      check_admin(acmehub)
      check_services(acmehub)
      check_token(acmehub)
      check_acme_selection(acmehub)
      check_status(
          acmehub,
          [
              r"tls: acme",
              f"tls domain: {re.escape(ACME_DOMAIN)}",
              r"tls certificate expires: \d{4}-\d\d-\d\dT\S+ \(in \d+ days\)",
              f"acme: last run ok at \\S+: the certificate for {re.escape(ACME_DOMAIN)} is current",
          ],
          forbidden=[r"tls certificate: none issued yet.*", r"acme: last run failed.*"],
          exit_code=0,
      )
      # A client that trusts pebble's root (fetched from its management API, over
      # the test CA) verifies the certificate for the domain; the root is per run.
      acme.succeed(f"curl -fsS --cacert {ACME_CA} https://acme.test:15000/roots/0 -o /root/pebble-root.pem")
      expect(acme, "a client that trusts pebble's root verifies the hub over TLS for the domain", f"curl -fsS --cacert /root/pebble-root.pem https://{ACME_DOMAIN}/api/v1/healthz", timeout=120)
      expect(acmehub, "the ACME timer is active and scheduled", "systemctl is-active ah-hub-acme.timer && systemctl list-timers ah-hub-acme.timer --no-legend | grep -q ah-hub-acme")
      # -- renewal: a fresh certificate is left alone ...
      nginx_start = unit_prop(acmehub, "nginx.service", "ExecMainStartTimestampMonotonic")
      log = acme_run(acmehub, "check of a fresh certificate")
      if "checking the certificate" not in log.split("ordering a certificate")[-1]:
          problems.append(f"[acmehub] the second run did not check the existing certificate: {log.strip()[-400:]}")
      if file_sha(acmehub, LEGO_CRT) != issued_sha:
          problems.append("[acmehub] a run on a fresh certificate renewed it")
      if unit_prop(acmehub, "nginx.service", "ExecMainStartTimestampMonotonic") != nginx_start:
          problems.append("[acmehub] a run that changed nothing restarted nginx")
      # ... and one forced past its life renews it and restarts nginx onto it.
      serial_before = acmehub.execute(f"openssl x509 -in {LEGO_CRT} -noout -serial")[1].strip()
      acmehub.succeed("mkdir -p /run/systemd/system/ah-hub-acme.service.d && printf '[Service]\\nEnvironment=AH_ACME_RENEW_DAYS=100000\\n' > /run/systemd/system/ah-hub-acme.service.d/force.conf && systemctl daemon-reload")
      log = acme_run(acmehub, "forced renewal")
      acmehub.succeed("rm -rf /run/systemd/system/ah-hub-acme.service.d && systemctl daemon-reload")
      serial_after = acmehub.execute(f"openssl x509 -in {LEGO_CRT} -noout -serial")[1].strip()
      if not serial_before or serial_after == serial_before:
          problems.append(f"[acmehub] the forced renewal did not issue a new certificate: {serial_before!r} -> {serial_after!r}")
      if unit_prop(acmehub, "nginx.service", "ExecMainStartTimestampMonotonic") == nginx_start:
          problems.append("[acmehub] nginx was not restarted onto the renewed certificate")
      renewed_sha = file_sha(acmehub, LEGO_CRT)
      if renewed_sha == issued_sha or served_sha(acmehub) != renewed_sha:
          problems.append(f"[acmehub] the certificate on 443 is not the renewed one: served {served_sha(acmehub)!r}, renewed {renewed_sha!r}")
      expect(acme, "a client verifies the renewed certificate", f"curl -fsS --cacert /root/pebble-root.pem https://{ACME_DOMAIN}/api/v1/healthz", timeout=120)
      failed = acmehub.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[acmehub] failed units after the renewal:\n{failed}")
      # -- a reboot keeps the choice and serves the issued certificate at once
      before_reboot = snapshot_record(acmehub)
      acmehub.reboot()
      acmehub.wait_for_unit("multi-user.target", timeout=600)
      acmehub.execute("cloud-init status --wait", timeout=300)
      if snapshot_record(acmehub) != before_reboot:
          problems.append(f"[acmehub] the record changed across a reboot: {before_reboot!r} -> {snapshot_record(acmehub)!r}")
      expect(acmehub, "nginx is active", poll_cmd("systemctl is-active nginx.service"), timeout=180)
      if served_sha(acmehub) != renewed_sha:
          problems.append(f"[acmehub] after the reboot port 443 does not serve the issued certificate at once (placeholder or other): {served_text(acmehub).strip()}")
      expect(acmehub, "the slot links lego's certificate after the reboot", f"test \"$(readlink {SLOT}/fullchain.pem)\" = {LEGO_CRT}")
      check_acme_selection(acmehub)
      # The timer's own run after the boot finds the certificate fresh.
      expect(acmehub, "the timer's run after the reboot succeeded", poll_cmd("journalctl -b --no-pager -o cat -u ah-hub-acme.service | grep -q 'checking the certificate for' && ! systemctl is-failed --quiet ah-hub-acme.service", tries=150), timeout=420)
      if served_sha(acmehub) != renewed_sha:
          problems.append("[acmehub] the timer's run after the reboot changed the served certificate")
      failed = acmehub.execute("systemctl --failed --no-legend --plain")[1].strip()
      if failed:
          problems.append(f"[acmehub] failed units after the reboot:\n{failed}")
      finish(acmehub)
      acmehub.shutdown()
      acme.shutdown()
      # ==== ACME-END

      assert not problems, "the appliance boot found %d problem(s):\n" % len(problems) + "\n".join(problems)
    '';
}
