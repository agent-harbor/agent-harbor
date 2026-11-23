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
#   instance does. It must be mounted as it is: same UUID, sentinel intact (the
#   volume is formatted only when blank).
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
# or PostgreSQL directory exists, and that sshd and cloud-init are up. The spec
# also says the operator can then log in as `admin`; on a first boot the only
# writer of `admin`'s key is the payload consumer, which § 4 forbids to start
# in a refused boot, so the test asserts what holds (sshd answers and refuses
# the key) and the milestone records the clash.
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
#   case selects ACME, which this image does not realise yet (stage 5) and the
#   unit refuses after the selector.
#
# No mocks of the system under test: the real appliance configuration, systemd,
# cloud-init, udev, ext4, nginx, sshd and the real `ah` binary. The test-only
# facts are the machine layout, the snakeoil SSH key pair, the documentation
# address 203.0.113.7 standing for the instance's public address, and the
# udev rule above. The `ah` binary is the packaged one (flake check) or a
# locally built one (tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh appliance);
# the database profile is sqlite (the PostgreSQL profile is covered by
# ah-fleet-hub-volume-test.nix; the appliance only adds its mount).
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
      ]
      [
        vmId
        operatorKey
        "127.0.0.0/8"
        publicAddress
        mode
        domain
        email
        certificateFile
        keyFile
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
      volume,
      vendor ? "HC",
      sdfLink ? false,
    }:
    { lib, ... }:
    {
      imports = [ applianceModule ];
      services.agent-harbor.fleet-hub.package = ahPkg;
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

      virtualisation = {
        memorySize = 2048;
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
          "-drive file=${volume},format=raw,if=none,id=ahvol,snapshot=on"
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
      ];
    };
in
pkgs.testers.runNixOSTest {
  name = "ah-oss-hub-appliance-boot-test";

  nodes = {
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
    customrefused = mkNode {
      name = "customrefused";
      seed = mkSeed "customrefused" customRefusedDocument customRefusedFiles;
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
    };
  };

  testScript = ''
    import json
    import re

    VOL = "/var/lib/ah"
    KEY = "${keys.snakeOilEd25519PrivateKey}"
    PUBLIC_ADDRESS = "${publicAddress}"
    RETAINED_UUID = "${retainedUuid}"
    FIX = "${tlsFixtures}"
    TLS_DIR = "${tlsDir}"
    CUSTOM_DOMAIN = "hub.example.test"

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

    def check_selection(machine, custom=False):
        """Spec scenario internal-ca/sqlite, or custom/sqlite: the choice, its record and markers."""
        mode = "custom" if custom else "internal-ca"
        expect(machine, "the selection unit succeeded", "systemctl is-active ah-hub-selection.service")
        expect(machine, f"the record names {mode}", f"grep -qx 'tls_mode = \"{mode}\"' {RECORD}")
        expect(machine, "the record names SQLite", f"grep -qx 'database = \"sqlite\"' {RECORD}")
        expect(machine, "the record's source is the launcher document", f"grep -qx 'source = \"launcher-document\"' {RECORD}")
        expect(machine, "the record is 0600 and the hub account's", f"test \"$(stat -c '%a %U' {RECORD})\" = '600 ah'")
        expect(machine, "the record holds no secret", f"! grep -Eqi 'secret|token|password|PRIVATE' {RECORD}")
        if custom:
            expect(machine, "the record names the domain", f"grep -qx 'domain = \"{CUSTOM_DOMAIN}\"' {RECORD}")
            expect(machine, "the record names the certificate file", f"grep -qx 'custom_cert_file = \"{TLS_DIR}/server-chain.crt\"' {RECORD}")
            expect(machine, "the record names the key file", f"grep -Eqx 'custom_key_file = \"{TLS_DIR}/(server|other)[.]key\"' {RECORD}")
        wanted = ("tls-custom" if custom else "tls-internal-ca", "db-sqlite", "selection.env", "hub.env")
        for marker in wanted:
            expect(machine, f"the marker {marker} exists", f"test -e {RUN}/{marker}")
        for marker in ("tls-acme", "db-postgresql", "refusal") + (("tls-internal-ca",) if custom else ("tls-custom",)):
            expect(machine, f"the marker {marker} does not exist", f"test ! -e {RUN}/{marker}")
        expect(machine, "hub.env names no PostgreSQL database", f"! grep -q AH_HUB_POSTGRES_URL {RUN}/hub.env")
        expect(machine, "no PostgreSQL directory was created", f"test ! -e {VOL}/postgresql")
        expect(machine, "no PostgreSQL process runs", "! pgrep -x postgres")
        expect(machine, "the SQLite snapshot timer is the selected database's", "systemctl is-active ah-hub-sqlite-backup.timer")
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
        if not custom:
            units.insert(0, "ah-hub-tls-internal.service")
        for unit in units:
            started = int(unit_prop(machine, unit, "ExecMainStartTimestampMonotonic") or 0)
            if not (0 < selected < started):
                problems.append(f"[{machine.name}] {unit} did not start after the selection (selection active at {selected}, unit started at {started})")
        nginx_at = int(unit_prop(machine, "nginx.service", "ExecMainStartTimestampMonotonic") or 0)
        if not (0 < slot_at <= nginx_at):
            problems.append(f"[{machine.name}] nginx did not start after the TLS slot (slot active at {slot_at}, nginx at {nginx_at})")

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

    def check_refused(machine, key, problem=None, ssh=True, record_written=False, since=None):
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
        for unit in ("ah-fleet-hub.service", "nginx.service", "ah-hub-tls-slot.service", "postgresql.service", "pgbouncer.service", "ah-hub-first-boot.service", "ah-hub-tls-internal.service", "ah-hub-tls-internal-renew.timer", "ah-hub-sqlite-backup.timer", "ah-bootstrap-from-carrier.service"):
            state = unit_prop(machine, unit, "ActiveState")
            entered = unit_prop(machine, unit, "ActiveEnterTimestampMonotonic")
            if state in ("active", "activating") or entered not in ("", "0"):
                problems.append(f"[{n}] {unit} started in a refused boot (state {state}, entered {entered})")
        check_no_acme(machine)
        absent = [VOL + "/postgresql", VOL + "/identity/tls-internal", VOL + "/acme", VOL + "/identity/tls-internal/root-ca.crt", VOL + "/identity/tls-internal/server.key", "/run/ah-bootstrap/initial-token", VOL + "/bootstrap/bootstrap-token.hash", "/run/ah-hub/tls/fullchain.pem", "/run/ah-hub/tls/key.pem", "/run/ah-hub/tls/redirect.conf"]
        if not record_written:
            absent += [RECORD, "/run/ah-hub/selection/tls-internal-ca", "/run/ah-hub/selection/tls-custom", "/run/ah-hub/selection/db-sqlite", "/run/ah-hub/selection/hub.env"]
        for path in absent:
            expect(machine, f"{path} does not exist", f"test ! -e {path}")
        if record_written:
            expect(machine, "the selector's record exists", f"test -s {RECORD}")
        else:
            expect(machine, "the refusal is left for `ah server status`", f"grep -q 'ah-hub-selection refused' {RUN}/refusal")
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
        # The key of `admin` is written by the payload consumer, which a
        # refused boot must not start (spec section 4): sshd answers, and
        # refuses, which is all that can be asserted.
        machine.copy_from_host(KEY, "/root/operator-key")
        machine.succeed("chmod 600 /root/operator-key")
        out = machine.execute(ADMIN_SSH + "true 2>&1", timeout=120)
        if "Permission denied (publickey" not in out[1]:
            problems.append(f"[{n}] sshd did not answer a login as admin with a publickey refusal: {out}")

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

    def finish(machine):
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
    check_selection(aws)
    check_token(aws, root=f"{VOL}/identity/tls-internal/root-ca.crt")
    check_tls_chain(aws)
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
    check_selection(aws)
    expect(aws, "the hub is healthy after the reboot", poll_cmd("curl -fsS http://127.0.0.1:3001/api/v1/healthz"), timeout=180)
    expect(aws, "nginx serves TLS after the reboot", poll_cmd("curl -fsSk https://127.0.0.1/api/v1/healthz"), timeout=180)
    if aws.execute(f"sha256sum {VOL}/identity/tls-internal/root-ca.crt")[1] != root:
        problems.append("[aws] the internal CA's root changed across a reboot")
    check_tls_chain(aws)
    failed = aws.execute("systemctl --failed --no-legend --plain")[1].strip()
    if failed:
        problems.append(f"[aws] failed units after the reboot:\n{failed}")
    finish(aws)
    aws.shutdown()

    # ----------------------------------------------------------------- retained
    boot(retained)
    check_cloud_init(retained)
    check_host_keys(retained)
    check_volume(retained)
    expect(retained, "the retained volume keeps its UUID (not reformatted)", f"test \"$(blkid -s UUID -o value $(findmnt -no SOURCE {VOL} | head -1))\" = {RETAINED_UUID}")
    expect(retained, "the retained volume keeps its content", f"grep -qx retained-from-an-earlier-instance {VOL}/sentinel")
    check_bootstrap_consumed(retained)
    check_polish(retained)
    check_selection(retained)
    finish(retained)
    retained.shutdown()

    # ------------------------------------------------------------------ refused
    # An unknown key, then (in place, the unit fails identically on every boot
    # until the input is corrected, spec section 6) a malformed line.
    boot(refused)
    check_volume(refused)
    check_refused(refused, "AH_FUTURE_KEY")
    refused.succeed("printf 'AH_TLS_MODE internal-ca\\n' > /etc/ah/hub-launcher.env")
    refused.execute("systemctl restart ah-hub-selection.service", timeout=120)
    check_refused(refused, "line 1")
    refused.shutdown()

    # ------------------------------------------------------------------- absent
    boot(absent)
    check_volume(absent)
    expect(absent, "cloud-init wrote no hub-launcher.env", "test ! -e /etc/ah/hub-launcher.env")
    check_refused(absent, "/etc/ah/hub-launcher.env")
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
    custom.copy_from_host(FIX + "/ca.crt", "/root/ca.crt")
    custom.copy_from_host(FIX + "/server-chain.crt", "/root/fixture-chain.crt")
    expect(custom, "the operator's certificate is where the document put it, byte for byte", f"cmp {TLS_DIR}/server-chain.crt /root/fixture-chain.crt")
    expect(custom, "the operator's key is root-only", f"test \"$(stat -c '%a %U' {TLS_DIR}/server.key)\" = '600 root'")
    expect(custom, "the document asks for the defaults of the mode (auto) with the files", f"grep -qx 'AH_TLS_MODE=auto' /etc/ah/hub-launcher.env && grep -qx 'AH_TLS_CUSTOM_CERT_FILE={TLS_DIR}/server-chain.crt' /etc/ah/hub-launcher.env")
    check_admin(custom)
    check_services(custom)
    check_selection(custom, custom=True)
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
    # The files are fine but the mode is not realised by this image yet (ACME is
    # a later stage): the selector accepts and records it, the unit refuses after
    # it, and nothing the choice would start does.
    write_launcher_env(customrefused, mode="acme", domain="hub.example.test", email="ops@example.test")
    stamp = customrefused.succeed("date +%s").strip()
    customrefused.execute("systemctl reset-failed ah-hub-selection.service; systemctl restart ah-hub-selection.service", timeout=120)
    check_refused(customrefused, "AH_TLS_MODE", "does not realise tls-acme yet", ssh=False, record_written=True, since=stamp)
    finish(customrefused)
    customrefused.shutdown()

    assert not problems, "the appliance boot found %d problem(s):\n" % len(problems) + "\n".join(problems)
  '';
}
