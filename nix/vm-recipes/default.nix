# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for VM recipes used in multi-OS testing.
#
# This module defines packages for multi-OS fleet testing infrastructure,
# including cloud images, VM builders, and related utilities.
#
# Structure:
#   ./lib/           - Helper functions (iso-fetchers, etc.)
#   ./builders/      - OS-specific VM builders (linux/, darwin/, windows/)
#   ./profiles/      - Reusable VM configuration profiles (future)
#
# See specs/Public/VM-Recipes-for-Multi-OS-Testing.md for architecture details.

{ lib, inputs, ... }:
{
  perSystem =
    {
      pkgs,
      config,
      inputs',
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isLinux;

      # YAML automation engine from nixos-modules (Linux-only)
      nixosModulesPackages = inputs'.nixos-modules.packages or { };
      yaml-automation-runner =
        if isLinux && nixosModulesPackages ? yaml-automation-runner then
          nixosModulesPackages.yaml-automation-runner
        else
          null;

      # VM image fetchers for multi-OS testing
      isoFetchers = import ./lib/iso-fetchers.nix {
        inherit pkgs;
        inherit (inputs) osx-kvm;
        fetchInstallAssistantScript = ./lib/fetch-installassistant.py;
      };

      # Ubuntu 24.04 (Noble Numbat) cloud image
      # URL: https://cloud-images.ubuntu.com/releases/noble/release/
      # SHA256 verified on 2025-01-21
      ubuntu-cloud-image-2404 = isoFetchers.fetchUbuntuCloudImage {
        version = "24.04";
        codename = "noble";
        sha256 = "2b5f90ffe8180def601c021c874e55d8303e8bcbfc66fee2b94414f43ac5eb1f";
      };

      # Ubuntu 22.04 (Jammy Jellyfish) cloud image
      # URL: https://cloud-images.ubuntu.com/releases/jammy/release/
      # SHA256 verified on 2025-01-21
      ubuntu-cloud-image-2204 = isoFetchers.fetchUbuntuCloudImage {
        version = "22.04";
        codename = "jammy";
        sha256 = "2cbbe814d84c9dc7d749ea0afda924d9e26f771a3f824b48f33cf3a438a21f4b";
      };

      # VirtIO drivers ISO for Windows VMs (Linux only - required for QEMU)
      # These drivers enable high-performance VirtIO block and network devices
      # in Windows guests. Without them, Windows would need to use slower
      # emulated IDE/e1000 devices.
      # URL: https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/
      # Version: 0.1.285 (as of 2025-09-12)
      # NOTE: The Fedora project doesn't provide SHA256 hashes for the ISO directly.
      # This hash was obtained by downloading the ISO and computing the hash.
      # If the hash fails, run `nix-prefetch-url --type sha256 <url>` to get the correct hash.
      virtio-win-drivers =
        if isLinux then
          isoFetchers.fetchVirtIODrivers {
            version = "0.1.285";
            # SHA256 hash for virtio-win.iso version 0.1.285
            # To update: nix-prefetch-url --type sha256 https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso
            sha256 = "sha256-7FgG8aGO2agOqsG1GXBx3U1RU/f0wF8Zp5qXvF0crtM=";
          }
        else
          null;

      # macOS Sonoma BaseSystem image
      # Downloaded dynamically from Apple CDN via fetch-macOS-v2.py from OSX-KVM
      # Version: macOS Sonoma 14.x (latest)
      macos-sonoma-basesystem =
        if isLinux then
          isoFetchers.fetchMacOSBaseSystem {
            release = "sonoma";
            # Hash of BaseSystem.img (output), not BaseSystem.dmg (input)
            # Sonoma 14.x BaseSystem from Apple CDN (as of 2026-01-27)
            sha256 = "sha256-phlpwNTYhugqX2KGljqxpbfGtCFDgggQPzB7U29XSmM=";
          }
        else
          null;

      # macOS Sonoma InstallAssistant ISO
      # Contains the full macOS installer for automated VM setup
      # Dynamically fetched from Apple's Software Update Catalog
      # Version: 14.x (latest available - currently 14.8.3 as of 2026-01-08)
      macos-sonoma-installassistant =
        if isLinux then
          isoFetchers.fetchMacOSInstallAssistant {
            majorVersion = 14;  # Sonoma
            # Hash of InstallAssistant ISO (output) - includes extracted .app bundle + SharedSupport.dmg
            # Sonoma 14.8.3 (released 2026-01-08, fixed 2026-01-27)
            sha256 = "sha256-fRj5MIELqSvux1EjT91zVWOi8pA4tmyx81lNJvayozE=";
          }
        else
          null;

      # macOS VM builders for multi-OS testing (Linux only - requires KVM)
      # Uses OpenCore bootloader and YAML automation for OOBE
      darwinVMBuilder =
        if isLinux && yaml-automation-runner != null then
          import ./builders/darwin {
            inherit pkgs;
            lib = pkgs.lib;
            inherit (inputs) osx-kvm;
            inherit yaml-automation-runner;
          }
        else
          null;

      # Windows VM builders for multi-OS testing (Linux only - requires KVM)
      # Uses autounattend.xml for unattended Windows installation with VirtIO drivers
      windowsVMBuilder =
        if isLinux then
          import ./builders/windows {
            inherit pkgs;
            lib = pkgs.lib;
            virtio-win-drivers = virtio-win-drivers;
          }
        else
          null;

      # Linux VM builders for multi-OS testing (Linux only)
      # Import from nixos-modules for reusability across projects.
      linuxVMBuilder =
        if isLinux then
          import (inputs.nixos-modules + /vm-images/ubuntu) {
            pkgs = pkgs;
            lib = pkgs.lib;
          }
        else
          null;

      # Ubuntu 24.04 VM with cloud-init for testing
      # This VM boots Ubuntu 24.04 with SSH access on port 2224
      # User: agent (key-based auth only)
      # Boot time: <60 seconds
      ubuntu-2404-vm = linuxVMBuilder.makeLinuxVM {
        name = "ubuntu-2404-vm";
        cloudImage = ubuntu-cloud-image-2404;
        hostname = "ubuntu-follower";
        username = "agent";
        sshPort = 2224;
        memory = 2048;
        cpus = 2;
        diskSize = "20G";
      };

      # Ubuntu 24.04 VM with Nix pre-installed via cloud-init
      # This VM extends ubuntu-2404-vm with automatic Nix installation
      # during first boot via cloud-init. Nix is installed in multi-user
      # mode with nix-daemon service running.
      # User: agent (key-based auth only)
      # Boot time: <90 seconds (includes Nix installation)
      ubuntu-2404-vm-with-nix = linuxVMBuilder.makeLinuxVM {
        name = "ubuntu-2404-vm-with-nix";
        cloudImage = ubuntu-cloud-image-2404;
        hostname = "ubuntu-follower";
        username = "agent";
        sshPort = 2224;
        memory = 2048;
        cpus = 2;
        diskSize = "20G";
        installNix = true;
      };

      # Ubuntu 24.04 VM with Nix and ah-followerd pre-installed
      # This VM extends ubuntu-2404-vm-with-nix with the ah-followerd binary
      # deployed to /usr/local/bin/ah-followerd during cloud-init.
      # The binary is installed with correct permissions (755) and ownership (root:root).
      # User: agent (key-based auth only)
      # Boot time: <90 seconds (includes Nix installation + binary deployment)
      ubuntu-2404-vm-with-followerd = linuxVMBuilder.makeLinuxVM {
        name = "ubuntu-2404-vm-with-followerd";
        cloudImage = ubuntu-cloud-image-2404;
        hostname = "ubuntu-follower";
        username = "agent";
        sshPort = 2224;
        memory = 2048;
        cpus = 2;
        diskSize = "20G";
        installNix = true;
        ahFollowerdPath = "${config.legacyPackages.ah-followerd}/bin/ah-followerd";
      };

      # macOS Sonoma VM with automated OOBE setup (M14)
      # This VM boots macOS Sonoma with SSH enabled on port 2225
      # User: admin / admin
      # Build time: ~30-60 minutes (includes macOS installation)
      # Note: Set allowImpure = true in the builder if you need
      # impure-derivations for manual verification runs.
      macos-sonoma-vm =
        if isLinux && darwinVMBuilder != null then
          darwinVMBuilder.makeDarwinVM {
            name = "macos-sonoma-vm";
            baseSystemImg = macos-sonoma-basesystem;
            installAssistantIso = macos-sonoma-installassistant;
            automationConfig = ./configs/macos/unattended-sonoma.yml;
            diskSizeBytes = 50000000000; # 50 GB
            memoryMB = 4096;
            sshPort = 2225;
            username = "admin";
            password = "admin";
          }
        else
          null;

      # macOS Sonoma VM Cached Boot Test (M15)
      # This test verifies a pre-built macOS VM can boot from its cached
      # QCOW2 image and respond to SSH health checks.
      # Requires: macos-sonoma-vm to be built first
      macos-sonoma-vm-test =
        if isLinux && darwinVMBuilder != null && macos-sonoma-vm != null then
          darwinVMBuilder.makeDarwinCachedBootTest {
            vmDir = macos-sonoma-vm;
            sshPort = 2225;
            memoryMB = 6144;
            cpuCores = 2;
            vncDisplay = 1;
            username = "admin";
            password = "admin";
            bootTimeoutSeconds = 180;
            sshRetries = 30;
            sshRetryDelay = 6;
          }
        else
          null;

      # macOS VM run script (for manually running a pre-built VM)
      # Usage: VM_DIR=/path/to/vm nix run .#run-darwin-vm
      run-darwin-vm =
        if isLinux && darwinVMBuilder != null then
          darwinVMBuilder.makeDarwinRunScript {
            sshPort = 2225;
            memoryMB = 6144;
            cpuCores = 2;
            vncDisplay = 1;
            username = "admin";
            password = "admin";
          }
        else
          null;

      # Windows VM run script (for manually running a pre-built VM)
      # Usage: VM_DIR=/path/to/vm nix run .#run-windows-vm
      run-windows-vm =
        if isLinux && windowsVMBuilder != null then
          windowsVMBuilder.makeWindowsRunScript {
            sshPort = 2223;
            rdpPort = 3389;
            memoryMB = 4096;
            cpuCores = 2;
            vncDisplay = 2;
            username = "admin";
            password = "admin";
          }
        else
          null;

    in
    {
      packages = {
        inherit ubuntu-cloud-image-2404 ubuntu-cloud-image-2204;
      }
      // lib.optionalAttrs isLinux {
        inherit
          macos-sonoma-basesystem
          macos-sonoma-installassistant
          macos-sonoma-vm
          macos-sonoma-vm-test
          run-darwin-vm
          run-windows-vm
          ubuntu-2404-vm
          ubuntu-2404-vm-with-nix
          ubuntu-2404-vm-with-followerd
          virtio-win-drivers
          ;
      };
    };
}
