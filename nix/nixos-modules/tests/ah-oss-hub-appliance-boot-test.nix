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

  awsDocument =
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
        "ah-hub-aws"
        operatorKey
        "127.0.0.0/8"
        publicAddress
        "auto"
        ""
        ""
        ""
        ""
      ]
      (builtins.readFile (launcherDir + "/terraform/aws/user-data.yaml.tftpl"));

  # A NoCloud seed (https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html):
  # a file system labelled `cidata` holding user-data and meta-data.
  mkSeed =
    name: userData:
    pkgs.runCommand "ah-hub-seed-${name}.iso" { nativeBuildInputs = [ pkgs.xorriso ]; } ''
      mkdir seed
      cp ${pkgs.writeText "user-data" userData} seed/user-data
      printf 'instance-id: iid-ah-hub-%s\nlocal-hostname: ah-hub\n' ${name} > seed/meta-data
      xorriso -as genisoimage -output "$out" -volid cidata -joliet -rock seed
    '';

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
      seed = mkSeed "hetzner" hetznerDocument;
      volume = blankVolume;
    };
    aws = mkNode {
      name = "aws";
      seed = mkSeed "aws" awsDocument;
      volume = blankVolume;
      vendor = "AWS";
      sdfLink = true;
    };
    retained = mkNode {
      name = "retained";
      seed = mkSeed "retained" awsDocument;
      volume = retainedVolume;
      vendor = "AWS";
      sdfLink = true;
    };
  };

  testScript = ''
    import json

    VOL = "/var/lib/ah"
    KEY = "${keys.snakeOilEd25519PrivateKey}"
    PUBLIC_ADDRESS = "${publicAddress}"
    RETAINED_UUID = "${retainedUuid}"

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

    def boot(machine):
        machine.start()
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

    def finish(machine):
        # Journal and cloud-init logs belong to the evidence of a failing run.
        if problems:
            for cmd in (
                "cloud-init status --long",
                "journalctl -b --no-pager -u cloud-init -u cloud-config -u cloud-final -u ah-hub-volume-mount -u ah-fleet-hub -u ah-hub-first-boot -u ah-bootstrap-from-carrier -u sshd | grep -v 'cloud-init\\[' | tail -150",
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
    finish(hetzner)
    hetzner.shutdown()

    # ---------------------------------------------------------------------- aws
    boot(aws)
    check_cloud_init(aws)
    check_host_keys(aws)
    check_volume(aws)
    expect(aws, "cloud-init formatted the blank /dev/sdf", "journalctl -b -u cloud-config --no-pager | grep -qi 'creating file system ah-data'")
    check_bootstrap_consumed(aws)
    check_polish(aws)
    check_admin(aws)
    check_services(aws)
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
    finish(retained)
    retained.shutdown()

    assert not problems, "the appliance boot found %d problem(s):\n" % len(problems) + "\n".join(problems)
  '';
}
