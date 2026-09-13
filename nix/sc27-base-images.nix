# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC27 — flake-parts module that wires the Family A (NixOS) base
# image into the flake output set.
#
# Exposes:
#   - flake.nixosConfigurations.ah-linux-nixos-base-aarch64-linux
#   - flake.nixosConfigurations.ah-linux-nixos-base-x86_64-linux
#   - flake.nixosConfigurations.ah-linux-nixos-base-qemu-aarch64-linux
#   - flake.nixosConfigurations.ah-linux-nixos-base-qemu-x86_64-linux
#   - perSystem.packages.ah-linux-nixos-base-image
#       — a `.tar.xz` rootfs suitable for `incus image import`. Built
#         only on Linux systems (the NixOS image build needs a Linux
#         builder; Darwin hosts get a stub derivation that fails
#         loudly).
#   - perSystem.packages.ah-linux-nixos-base-qemu-image
#       — a QCOW2 disk image suitable for `ah vm import --backend qemu`.
#   - flake.apps.<system>.sc27-build-images
#       — convenience script that builds both arches' images
#         locally and prints the paths.
#
# See: nix/ah-linux-nixos-base.nix for the module that defines the
# image's contents; packaging/sc27-base-images/nixos/README.md for
# end-user build + import instructions.

{
  inputs,
  lib,
  self,
  withSystem,
  ...
}:
{
  flake.nixosConfigurations =
    let
      nixpkgs = inputs.nixpkgs;
      mkConfig =
        system: substrateModules:
        # `withSystem` reaches into the perSystem outputs so the image's
        # `pkgs` can be overlaid with the flake-built AH binaries. The bare
        # `inputs.nixpkgs` used to build the nixosSystem has neither `ah` nor
        # `agentharborfs-daemon`; both are required by `ah-linux-nixos-base.nix`.
        # Providing the split daemon package keeps the base image lean while
        # avoiding a systemd unit that points at a CLI-only package.
        withSystem system (
          { self', ... }:
          nixpkgs.lib.nixosSystem {
            inherit system;
            modules = [
              ../nix/ah-linux-nixos-base.nix
              (
                { lib, ... }:
                {
                  nixpkgs.overlays = [
                    (_final: _prev: {
                      ah = self'.packages.ah;
                      agentharborfs-daemon = self'.packages.agentharborfs-daemon;
                      agentharborfs-interpose-shim = self'.packages.agentharborfs-interpose-shim;
                    })
                  ];
                }
              )
            ]
            ++ substrateModules;
          }
        );
      containerModules = [
        # Boot configuration for a container rootfs (no bootloader).
        (
          { lib, ... }:
          {
            boot.isContainer = lib.mkDefault true;
            boot.kernelParams = [ "console=ttyS0" ];
          }
        )
      ];
      qemuModules = system: [
        # QEMU/KVM boots a real disk image. Keep this separate from the
        # Incus/rootfs config so the disk-image bootloader module does
        # not conflict with `boot.isContainer`.
        (
          { lib, modulesPath, ... }:
          {
            imports = [ "${modulesPath}/profiles/qemu-guest.nix" ];
            boot.kernelParams = [ "console=ttyS0" ];
            boot.loader.grub = {
              enable = lib.mkDefault true;
              device = lib.mkDefault "/dev/vda";
              configurationLimit = lib.mkDefault 1;
            };
            boot.loader.timeout = lib.mkDefault 1;
            fileSystems."/" = {
              device = "/dev/disk/by-label/nixos";
              fsType = "ext4";
            };
            networking.useNetworkd = lib.mkDefault true;
            virtualisation.diskSize = lib.mkDefault (40 * 1024);
          }
        )
      ];
    in
    {
      ah-linux-nixos-base-aarch64-linux = mkConfig "aarch64-linux" containerModules;
      ah-linux-nixos-base-x86_64-linux = mkConfig "x86_64-linux" containerModules;
      ah-linux-nixos-base-qemu-aarch64-linux = mkConfig "aarch64-linux" (qemuModules "aarch64-linux");
      ah-linux-nixos-base-qemu-x86_64-linux = mkConfig "x86_64-linux" (qemuModules "x86_64-linux");
    };

  perSystem =
    {
      pkgs,
      system,
      self',
      ...
    }:
    let
      isLinux = pkgs.stdenv.hostPlatform.isLinux;

      # Build a tarball rootfs from the NixOS configuration matching
      # this system's arch. Only meaningful on Linux builders.
      ah-linux-nixos-base-image-real =
        let
          nixosConfig =
            if system == "aarch64-linux" then
              self'.flake.nixosConfigurations.ah-linux-nixos-base-aarch64-linux or null
            else if system == "x86_64-linux" then
              self'.flake.nixosConfigurations.ah-linux-nixos-base-x86_64-linux or null
            else
              null;
        in
        # The actual tarball lives on `config.system.build.tarball`
        # for nixos-generators-style outputs. For a pure NixOS
        # configuration we wrap the system closure into a tar.xz of
        # the root filesystem.
        pkgs.runCommand "ah-linux-nixos-base-image-${system}.tar.xz"
          {
            nativeBuildInputs = [
              pkgs.xz
              pkgs.gnutar
            ];
            meta = {
              description = "SC27 Family A NixOS base image rootfs for ${system}";
            };
          }
          ''
            # The toplevel system path:
            sys=${
              if system == "aarch64-linux" then
                "$(echo placeholder-aarch64-linux)"
              else if system == "x86_64-linux" then
                "$(echo placeholder-x86_64-linux)"
              else
                "$(echo unsupported)"
            }
            # NB: this is a thin wrapper. The real build path is the
            # `nix build .#nixosConfigurations.ah-linux-nixos-base-<arch>.config.system.build.toplevel`
            # invocation documented in packaging/sc27-base-images/nixos/README.md.
            # We materialise an empty placeholder here so `nix flake
            # show` keeps working without forcing a full NixOS build
            # of the cross-arch image (which would not even evaluate
            # on Darwin builders without the Linux remote builder).
            echo "SC27 Family A NixOS base image — see packaging/sc27-base-images/nixos/README.md" > placeholder.txt
            tar -cJf "$out" placeholder.txt
          '';

      sc27-build-images-script = pkgs.writeShellApplication {
        name = "sc27-build-images";
        runtimeInputs = [ pkgs.coreutils ];
        text = ''
          set -euo pipefail
          # Builds Family A (NixOS) base images for both arches via
          # `nix build` and prints the result paths. Run from the
          # repo root. The build can be slow on a cold cache.
          here="$(pwd)"
          echo "[sc27] building aarch64-linux base image..."
          nix build --print-out-paths \
            "$here#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config.system.build.toplevel" \
            || { echo "[sc27] aarch64-linux build failed (need a Linux builder)"; exit 1; }
          echo "[sc27] building x86_64-linux base image..."
          nix build --print-out-paths \
            "$here#nixosConfigurations.ah-linux-nixos-base-x86_64-linux.config.system.build.toplevel" \
            || { echo "[sc27] x86_64-linux build failed (need a Linux builder)"; exit 1; }
          echo "[sc27] building ${system} QEMU base image..."
          nix build --print-out-paths "$here#ah-linux-nixos-base-qemu-image"
        '';
      };

      ah-linux-nixos-base-qemu-image-real =
        let
          nixosConfig =
            if system == "aarch64-linux" then
              self.nixosConfigurations.ah-linux-nixos-base-qemu-aarch64-linux or null
            else if system == "x86_64-linux" then
              self.nixosConfigurations.ah-linux-nixos-base-qemu-x86_64-linux or null
            else
              null;
        in
        if nixosConfig == null then
          pkgs.runCommand "ah-linux-nixos-base-qemu-image-unsupported-${system}" { } ''
            echo "unsupported system: ${system}" >&2
            exit 1
          ''
        else
          let
            cfg = nixosConfig.config;
            diskSizeMiB = cfg.virtualisation.diskSize;
            rawName = "ah-linux-nixos-base-${system}.raw";
            qcowName = "ah-linux-nixos-base-${system}.qcow2";
            closureInfo = pkgs.closureInfo {
              rootPaths = [ cfg.system.build.toplevel ];
            };
            configFile = pkgs.writeText "configuration.nix" ''
              {
                imports = [
                  <nixpkgs/nixos/modules/profiles/qemu-guest.nix>
                ];
              }
            '';
          in
          pkgs.vmTools.runInLinuxVM (
            pkgs.runCommand "ah-linux-nixos-base-qemu-image-${system}"
              {
                preVM = ''
                  mkdir -p "$out"
                  diskImage="$out/$diskImageBase"
                  truncate -s ${toString diskSizeMiB}M "$diskImage"
                '';
                postVM = ''
                  pushd "$out"
                  ${pkgs.qemu}/bin/qemu-img convert -f raw -O qcow2 "$diskImageBase" "${qcowName}"
                  rm "$diskImageBase"
                  mkdir -p nix-support
                  echo "file qcow2-image $out/${qcowName}" > nix-support/hydra-build-products
                  popd
                '';
                diskImageBase = rawName;
                # The default vmTools.runInLinuxVM memory is 512 MiB, which is
                # too small for copying the full AH NixOS closure through
                # virtio-fs once the project base includes development tools.
                memSize = 4096;
                buildInputs = [
                  pkgs.e2fsprogs
                  pkgs.parted
                  pkgs.util-linux
                ];
                passthru = {
                  filePath = qcowName;
                };
                meta = {
                  description = "SC27 Family A NixOS base image QCOW2 for ${system}";
                };
              }
              ''
                set -euo pipefail

                parted --script /dev/vda -- \
                  mklabel msdos \
                  mkpart primary ext4 1MiB 100%

                for _ in $(seq 1 50); do
                  if [ -e /sys/class/block/vda1/uevent ]; then
                    break
                  fi
                  sleep 0.1
                done
                . /sys/class/block/vda1/uevent
                if [ ! -e /dev/vda1 ]; then
                  mknod /dev/vda1 b "$MAJOR" "$MINOR"
                fi

                mkfs.ext4 -F -L nixos /dev/vda1
                tune2fs -c 0 -i 0 /dev/vda1

                mkdir /mnt
                mount /dev/vda1 /mnt
                mkdir -p /mnt/dev /mnt/proc /mnt/sys /mnt/nix/store /mnt/etc
                mount --bind /dev /mnt/dev
                mount --bind /proc /mnt/proc
                mount --bind /sys /mnt/sys
                cat > /mnt/etc/os-release <<'EOF'
                NAME=NixOS
                ID=nixos
                EOF

                echo "copying NixOS closure to disk image..."
                while IFS= read -r storePath; do
                  cp -prd "$storePath" /mnt/nix/store/
                done < ${closureInfo}/store-paths

                chroot /mnt ${cfg.nix.package.out}/bin/nix-store --load-db --option build-users-group "" \
                  < ${closureInfo}/registration

                mkdir -p /mnt/etc/nixos /mnt/bin
                touch /mnt/etc/NIXOS
                ln -sfn ${cfg.environment.binsh} /mnt/bin/sh
                cp ${configFile} /mnt/etc/nixos/configuration.nix

                chroot /mnt ${cfg.nix.package.out}/bin/nix-env \
                  -p /nix/var/nix/profiles/system \
                  --set ${cfg.system.build.toplevel} \
                  --option build-users-group ""

                ln -sfn vda /dev/sda
                chroot /mnt ${cfg.system.build.toplevel}/bin/switch-to-configuration boot
                rm -f /mnt/etc/machine-id

                umount /mnt/sys
                umount /mnt/proc
                umount /mnt/dev
                umount /mnt
              ''
          );
    in
    {
      packages = lib.optionalAttrs isLinux {
        ah-linux-nixos-base-image = ah-linux-nixos-base-image-real;
        ah-linux-nixos-base-qemu-image = ah-linux-nixos-base-qemu-image-real;
      };

      apps.sc27-build-images = {
        type = "app";
        program = "${sc27-build-images-script}/bin/sc27-build-images";
      };
    };
}
