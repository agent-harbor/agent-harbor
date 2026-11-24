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
# Not done here (recorded in milestone M6, "Known limits"): the TLS mode is
# fixed at build time to the internal CA, so `/etc/ah/hub-launcher.env` is not
# read; `/var/lib/ah/bootstrap.json` is not consumed.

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
in
{
  imports = [
    ./nixos-modules/ah-fleet-hub.nix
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
  };

  systemd.services.ah-hub-gateway-env = {
    description = "Agent Harbor hub: executor gateway URL from the launcher's public address";
    after = [ "cloud-init.service" ];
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
    after = [
      "cloud-init.service"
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
  };

  # -- Access ---------------------------------------------------------------------

  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "prohibit-password";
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
  boot.kernelParams = [
    (if isAarch64 then "console=ttyAMA0,115200n8" else "console=ttyS0,115200n8")
    "console=tty0"
  ];
  boot.loader.timeout = lib.mkDefault 1;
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
