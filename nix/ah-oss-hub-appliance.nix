# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The OSS Hub appliance (specs/One-Click-Cloud-Launchers.md § Appliance
# Architecture & Persistent Volume Layout, § Release Pipeline & Documentation;
# milestone M6): the NixOS configuration the cloud launchers boot.
#
# Root volume (`/`, 20 GiB): the closure of `ah-fleet-hub.nix` (which composes
# `ah-load-balancer.nix` and `ah-postgresql.nix`), cloud-init and sshd.
# Data volume (`/var/lib/ah`): ext4 labelled `ah-data`, mounted `nosuid,nodev`
# before any Agent Harbor unit starts (`RequiresMountsFor=/var/lib/ah`, set by
# the hub module on every unit that touches the volume).
#
# What cloud-init does here, matching `render_launcher_cloud_config`
# (crates/ah-cloud-bootstrap/src/launcher.rs):
#
#   - `fs_setup` labels a blank attached device `ah-data` (AWS, GCP, Azure,
#     OCI), which this configuration mounts by label;
#   - on Hetzner the volume has no label until it is formatted, so
#     `ah-hub-volume-mount.service` (packaging/cloud-launchers/common, the same
#     script the Hetzner document writes) finds it by its by-id name, formats it
#     only when blank and mounts it;
#   - `/etc/ah/hub-tls.env` is read by the hub's certificate unit; its first
#     address also becomes the fleet URL executors are given (see
#     `ah-hub-gateway-env` below).
#
# `/var/lib/ah/bootstrap.json`, the hub's own first-boot payload, is consumed by
# `ah-bootstrap-from-carrier.service` (`ah server bootstrap-from-carrier`,
# Cloud-VM-Bootstrap-Wire.md sections 4 and 9), which also writes the operator's
# key for the break-glass user `admin`.
#
# Runtime selection (specs/One-Click-Cloud-Launchers.md § Runtime Selection of
# TLS Mode and Database; milestone M6, stages 2 to 4a of the selector): the hub
# module's `runtimeSelection.enable` is on, so `ah-hub-selection.service` reads
# `/etc/ah/hub-launcher.env` at every boot (or the record of the first choice on
# the volume) and everything that depends on the choice requires it and runs
# only for the choice made. The image realises the internal CA, the operator's
# certificate (`custom`), SQLite and PostgreSQL (`AH_DATABASE_BACKEND`; the
# PostgreSQL units are part of this one configuration, gated on the selection's
# `db-postgresql` marker); a document that selects ACME makes the selection
# fail and nothing listens (a later stage, see the milestone). The load balancer is nginx in its
# `runtime` mode: it knows neither the domain nor the certificate, and reads
# the certificate from the TLS slot `ah-hub-tls-slot.service` fills for the
# selected mode. The appliance is the only image (the separate PostgreSQL
# image variant was retired by the selection spec); the hub module's
# build-time path (`runtimeSelection.enable = false`) remains for hosts that
# are not this appliance.

{
  config,
  lib,
  pkgs,
  modulesPath,
  ...
}:
let
  hub = config.services.agent-harbor.fleet-hub;
  fleetPort = lib.last (lib.splitString ":" hub.fleet.listen);
  gatewayEnvDir = "ah-hub-gateway";
  gatewayEnvFile = "/run/${gatewayEnvDir}/gateway.env";
  isAarch64 = pkgs.stdenv.hostPlatform.isAarch64;
  # Requires= and After= of the units that must not start in a boot whose
  # selection was refused (hub module, `runtimeSelection`).
  selectionUnits = lib.optional hub.runtimeSelection.enable "ah-hub-selection.service";

  # Derives AH_EXECUTOR_GATEWAY_URL from the instance's public address, which
  # the launcher puts first in AH_TLS_SANS. The address is a runtime fact that
  # no image can know. A value with characters outside those of an address
  # (the launcher restricts them too) is ignored and the build-time default
  # stays.
  gatewayEnvScript = pkgs.writeShellScript "ah-hub-gateway-env" ''
    set -euo pipefail
    umask 0022
    out=${gatewayEnvFile}
    : > "$out"
    envfile=${lib.escapeShellArg hub.tls.internalCa.environmentFile}
    [ -r "$envfile" ] || exit 0
    line=$(${pkgs.gnugrep}/bin/grep -m1 '^AH_TLS_SANS=' "$envfile" || true)
    sans=''${line#AH_TLS_SANS=}
    first=''${sans%%,*}
    case "$first" in
      ""|*[!A-Za-z0-9.:-]*) exit 0 ;;
      *:*) host="[$first]" ;;
      *) host="$first" ;;
    esac
    printf 'AH_EXECUTOR_GATEWAY_URL=https://%s:%s\n' "$host" ${lib.escapeShellArg fleetPort} > "$out"
  '';

  # Removes /var/lib/ah/bootstrap.json from the ROOT file system underneath the
  # data volume's mount (see ah-bootstrap-from-carrier below).
  dropStrayPayload = pkgs.writeShellScript "ah-hub-drop-stray-payload" ''
    set -euo pipefail
    view=$(${pkgs.coreutils}/bin/mktemp -d)
    trap '${pkgs.util-linux}/bin/umount "$view" 2>/dev/null || true; rmdir "$view"' EXIT
    ${pkgs.util-linux}/bin/mount --bind / "$view"
    rm -f -- "$view${hub.dataVolume.path}/bootstrap.json"
  '';
in
{
  imports = [
    ./nixos-modules/ah-fleet-hub.nix
    # Only for the `ah-enroll` account and groups `ah server
    # bootstrap-from-carrier` chowns the staged payload to; the daemon unit is
    # installed dormant (`enable = false`, no wantedBy).
    ./nixos-modules/ah-enrollment-daemon.nix
    # A UEFI disk image of this configuration as `system.build.image`
    # (qcow2; systemd-boot; root grown to the disk on first boot).
    "${modulesPath}/virtualisation/disk-image.nix"
    "${modulesPath}/profiles/qemu-guest.nix"
  ];

  # -- Storage ----------------------------------------------------------------

  # The root volume is 20 GiB (the spec's `Root OS Volume`).
  virtualisation.diskSize = 20 * 1024;
  image.baseName = lib.mkDefault "ah-oss-hub-${pkgs.stdenv.hostPlatform.system}";

  # The data volume. `nofail`: on a first boot the label does not exist until
  # cloud-init's fs_setup (or the discovery unit) has created it, and a missing
  # device must not drop the machine to emergency mode; the hub then refuses
  # to start without the mount instead (`dataVolume.requireSeparateMount`).
  services.agent-harbor.fleet-hub.dataVolume = {
    enable = true;
    device = "/dev/disk/by-label/ah-data";
  };
  fileSystems.${hub.dataVolume.path}.options = [
    "nofail"
    "x-systemd.device-timeout=10min"
  ];

  # -- Hub, load balancer, database ---------------------------------------------

  services.agent-harbor.fleet-hub = {
    enable = true;
    # HTTPS on 80/443 through the load balancer; the REST listener stays on
    # loopback. The internal CA is the build-time mode (see the header).
    tls.enable = true;
    fleet.listen = "0.0.0.0:9443";
    # Placeholder, replaced at boot by `ah-hub-gateway-env` when the launcher
    # supplies the public address. Executors enrolled by this loopback value
    # could not reach the hub, so it is only the fallback.
    gatewayUrl = lib.mkDefault "https://127.0.0.1:${fleetPort}";
    # The launcher's `hub-launcher.env` decides the TLS mode and the database
    # at boot. `mkDefault`: a host that imports the appliance can turn it off.
    runtimeSelection.enable = lib.mkDefault true;
  };

  systemd.services.ah-hub-gateway-env = {
    description = "Agent Harbor hub: executor gateway URL from the launcher's public address";
    after = [ "cloud-init.service" ] ++ selectionUnits;
    requires = selectionUnits;
    before = [ "ah-fleet-hub.service" ];
    requiredBy = [ "ah-fleet-hub.service" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      RuntimeDirectory = gatewayEnvDir;
      RuntimeDirectoryPreserve = "yes";
      ExecStart = gatewayEnvScript;
    };
  };
  systemd.services.ah-fleet-hub = {
    after = [ "ah-hub-gateway-env.service" ];
    # The leading `-`: a missing file is not an error. The file overrides the
    # unit's `Environment=` (systemd.exec(5), EnvironmentFile=).
    serviceConfig.EnvironmentFile = [ "-${gatewayEnvFile}" ];
  };

  # Attached-volume discovery for providers that name no device in advance
  # (Hetzner). The launcher's document enables it with
  # `systemctl enable --now ah-hub-volume-mount.service`; it runs on every boot
  # here so that a retained volume is found again.
  systemd.services.ah-hub-volume-mount = {
    description = "Agent Harbor hub data volume (attach, format when blank, mount)";
    # After the config stage: cloud-init's `disk_setup` (the fs_setup of the AWS,
    # GCP, Azure and OCI documents) runs there, and the systemd mount of the
    # `ah-data` label starts as soon as it has formatted the volume. Started any
    # earlier, this unit finds the label too and mounts the volume a second
    # time on top of systemd's own mount (observed: two stacked mounts).
    #
    # There is one mounter here: the script never mounts the device when the
    # image has a mount unit for the volume (it has, `fileSystems` above); it
    # starts that unit, which waits for systemd's fsck of the label and joins a
    # mount already under way, and it moves cloud-init's payload onto the
    # volume only once the volume is mounted, reading the hidden root copy
    # through a bind mount of `/`. Ordering this unit after the fsck or the
    # mount is not needed and not possible statically (the label, and with it
    # the fsck and mount jobs, may not exist until cloud-init or this script
    # formats the volume). Two races it used to lose are gone with it: a
    # staging mount of the device refused while the fsck held it ("Can't open
    # blockdev"), and the payload hidden by systemd's mount between the
    # script's check and its copy
    # (issues/2026-11-24-ah-hub-volume-mount-races-the-cloud-init-write-of-bootstrap-json.org).
    after = [
      "cloud-init.service"
      "cloud-config.service"
      "local-fs.target"
    ];
    before = [
      "ah-hub-first-boot.service"
      "ah-hub-tls-internal.service"
      "ah-fleet-hub.service"
      "nginx.service"
    ];
    wantedBy = [ "multi-user.target" ];
    path = [
      pkgs.coreutils
      pkgs.e2fsprogs
      pkgs.gnugrep
      pkgs.util-linux
      config.systemd.package # udevadm
    ];
    environment.AH_DATA_VOLUME_GLOB = "/dev/disk/by-id/scsi-0HC_Volume_* /dev/disk/by-id/scsi-0DO_Volume_*";
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${pkgs.bash}/bin/bash ${../packaging/cloud-launchers/common/ah-hub-volume-mount.sh}";
      TimeoutStartSec = 300;
    };
  };

  # -- First boot -----------------------------------------------------------------

  # `ah-hub-first-boot.service` (bootstrap token) comes from the hub module.
  # cloud-init reads the launcher's user data (cloud-config) from the
  # provider's metadata service.
  services.cloud-init = {
    enable = true;
    network.enable = true;
    # The host keys belong to NixOS's `sshd-keygen.service`. cloud-init's `ssh`
    # module deletes and regenerates them by default, which raced with sshd-keygen
    # (`Failed generating key type rsa`; observed once as a failed
    # sshd-keygen.service on a first boot, with sshd then without keys).
    settings = {
      ssh_deletekeys = false;
      ssh_genkeytypes = [ ];
    };
  };

  # -- The launcher's first-boot payload ------------------------------------------

  services.agent-harbor.enrollment-daemon = {
    package = hub.package;
    stateDir = "/var/lib/ah/enrollment-daemon";
    # Created by `ah-bootstrap-from-carrier` (below), after the selection: a
    # boot-time rule could run after the retained volume is mounted (its
    # `nofail` mount is not ordered before systemd-tmpfiles-setup.service) and
    # put the directory on the volume in a boot whose selection is refused.
    createStateDirAtBoot = false;
  };

  # `ah server bootstrap-from-carrier` ends by starting the enrollment daemon
  # (Cloud-VM-Bootstrap-Wire.md section 9, step 8). On the hub that daemon is not
  # wanted: the hub's own enrollment over loopback is not designed yet, and the
  # daemon cannot reach its state below the hub's private /var/lib/ah (observed:
  # started three times, none staying up). The consumer is therefore told not to
  # trigger it (`AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER`, read by
  # crates/ah-cli/src/server/bootstrap_from_carrier.rs), which also keeps systemd
  # from logging a refused start on every boot. The unit is still refused a manual
  # start, so an operator's `systemctl start` cannot bring up a daemon that is
  # known not to stay up, and the unit stays dormant as the module intends.
  systemd.services.ah-enrollment-daemon = {
    unitConfig.RefuseManualStart = true;
    after = selectionUnits;
    requires = selectionUnits;
  };

  # The break-glass account the payload names (`creator.ssh_user = "admin"`).
  # Key-only: no password, and the key is written by `ah-hub-creator-key` from
  # the payload. `sudo` without a password is what
  # `ssh admin@host sudo ah server bootstrap-token` needs
  # (specs/One-Click-Cloud-Launchers.md § Initial Admin Bootstrap Token).
  users.users.admin = {
    isNormalUser = true;
    description = "Agent Harbor hub break-glass administrator";
    extraGroups = [ "wheel" ];
    hashedPassword = "!";
  };
  security.sudo.wheelNeedsPassword = false;

  # The creator's break-glass key, independent of the selection (spec Runtime
  # Selection section 4 item 3 and section 6; decision G, approved 2026-11-26 by
  # operator, relayed by fm-mgr). A boot whose selection was refused must still
  # let the operator log in as `admin` to read the refusal and correct the
  # launcher file, so this unit does NOT order itself after, or require, the
  # selection. It installs the key only; staging the payload, seeding the
  # enrollment registry and scrubbing the carrier stay with
  # `ah-bootstrap-from-carrier`, which must not start in a refused boot.
  systemd.services.ah-hub-creator-key = {
    description = "Agent Harbor hub creator break-glass SSH key";
    wantedBy = [ "multi-user.target" ];
    after = [
      "cloud-init.service"
      "cloud-config.service"
      "ah-hub-volume-mount.service"
    ];
    unitConfig.RequiresMountsFor = [ hub.dataVolume.path ];
    environment.AH_BOOTSTRAP_JSON_PATH = "${hub.dataVolume.path}/enrollment-daemon/bootstrap.json";
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${hub.package}/bin/ah server bootstrap-from-carrier --creator-key-only";
      SyslogIdentifier = "ah-creator-key";
    };
  };

  # Consumes the hub's own `BootstrapPayload` (Cloud-VM-Bootstrap-Wire.md
  # sections 4 and 9). cloud-init writes /var/lib/ah/bootstrap.json before it
  # formats the data volume, so on a first boot the file lands on the root file
  # system and the mount hides it; the consumer then reads the same payload from
  # cloud-init's instance cache (lookup order 1 of section 4). The hidden copy is
  # removed through a bind mount of `/` so that no payload is left on the
  # replaceable root volume.
  systemd.services.ah-bootstrap-from-carrier = {
    description = "Agent Harbor hub first-boot bootstrap pickup";
    wantedBy = [ "multi-user.target" ];
    # After the selection too (spec section 4): the consumer must not start in
    # a boot whose selection was refused, and the token's `_fp_` suffix depends
    # on the mode.
    after = [
      "cloud-init.service"
      "cloud-config.service"
      "ah-hub-volume-mount.service"
      # The key step leaves the handoff for this unit to scrub.
      "ah-hub-creator-key.service"
    ]
    ++ selectionUnits;
    requires = selectionUnits;
    before = [
      "ah-fleet-hub.service"
      "ah-enrollment-daemon.service"
    ];
    unitConfig.RequiresMountsFor = [ hub.dataVolume.path ];
    path = [
      pkgs.coreutils
      pkgs.util-linux
    ];
    environment = {
      AH_BOOTSTRAP_JSON_PATH = "${hub.dataVolume.path}/enrollment-daemon/bootstrap.json";
      AH_BOOTSTRAP_ENROLLMENTS_TOML_PATH = "${hub.dataVolume.path}/enrollment-daemon/enrollments.toml";
      HOME = "${hub.dataVolume.path}/enrollment-daemon/bootstrap-runtime";
      # See the enrollment daemon's RefuseManualStart above.
      AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER = "1";
    };
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      # `+`: as root without the unit's other restrictions. The daemon's state
      # directory is created on the mounted volume here (systemd-tmpfiles runs
      # before the mount, so a rule would land on the root file system).
      ExecStartPre = [
        "+${dropStrayPayload}"
        "+${pkgs.coreutils}/bin/install -d -m 0700 -o ah-enroll -g ah-enroll ${hub.dataVolume.path}/enrollment-daemon ${hub.dataVolume.path}/enrollment-daemon/bootstrap-runtime"
      ];
      ExecStart = "${hub.package}/bin/ah server bootstrap-from-carrier";
      SyslogIdentifier = "ah-bootstrap";
    };
  };

  # -- Access ---------------------------------------------------------------------

  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      # Cloud-VM-Bootstrap-Wire.md section 6: the break-glass account is `admin`.
      PermitRootLogin = "no";
    };
  };
  networking.firewall = {
    enable = true;
    allowedTCPPorts = [
      22
      80
      443
    ];
    allowedUDPPorts = [ 9443 ];
  };

  # -- Boot and hardware ------------------------------------------------------------

  boot.initrd.availableKernelModules = [
    # AWS Nitro (NVMe), Azure (Hyper-V), GCP and OCI (virtio-scsi).
    "nvme"
    "virtio_scsi"
    "hv_storvsc"
    "hv_vmbus"
    "sd_mod"
  ];
  # The kernel makes the LAST `console=` parameter /dev/console, the device
  # systemd's `journal+console` output goes to. The serial port must therefore
  # come last (as on Ubuntu's cloud images): with it first, the selection unit's
  # refusal reached the virtual terminal only and no cloud's console log showed
  # it (real image boot, milestone M6 REAL IMAGE BOOT, DECISION A).
  boot.kernelParams = [
    "console=tty0"
    (if isAarch64 then "console=ttyAMA0,115200n8" else "console=ttyS0,115200n8")
  ];
  boot.loader.timeout = lib.mkDefault 1;
  # The ESP (`disk-image.nix` mounts it at /boot by label, vfat) is mounted
  # without access for other users: systemd-boot's `bootctl` warns that the ESP
  # and its random seed are world accessible under vfat's default umask.
  fileSystems."/boot" = lib.mkIf config.image.efiSupport {
    options = [ "umask=0077" ];
  };
  # The EC2 udev rules. On AWS Nitro an EBS volume is `/dev/nvme1n1` to the
  # kernel and the `/dev/sdf` name the AWS launcher's cloud-init `fs_setup`
  # formats exists only through these rules (they call `ebsnvme-id`). They match
  # EBS's identity and are inert on every other provider. nixpkgs wires them in
  # `virtualisation/amazon-image.nix`, which is not imported here: it brings an
  # SSM agent, `amazon-init` and EC2-specific networking into every provider's
  # image.
  services.udev.packages = [ pkgs.amazon-ec2-utils ];
  # `cloud-init status --long` and friends for operators; the module only puts
  # the package on its own units' PATH.
  environment.systemPackages = [ pkgs.cloud-init ];
  networking.hostName = lib.mkDefault "ah-hub";
  networking.useNetworkd = true;
  networking.useDHCP = false;
  systemd.network.networks."10-wired" = {
    matchConfig.Name = "en* eth*";
    networkConfig.DHCP = "yes";
  };
  documentation.enable = false;
  system.stateVersion = "26.05";
}
