# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for VM recipes used in multi-OS testing.
#
# This module wraps the VM image building functionality from nixos-modules
# and adds fleets-specific packages like VMs with ah-followerd installed.
#
# The core VM building infrastructure (builders, fetchers, automation, and
# automation configs) is provided by nixos-modules. This module only adds:
# - Fleets-specific VM configurations with ah-followerd
# - Image hashes and version pins for reproducible builds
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
      isAarch64Linux = pkgs.stdenv.hostPlatform.system == "aarch64-linux";

      # Import the unified VM images module from nixos-modules
      # This provides all VM building functionality: fetchers, linux/darwin/windows builders
      vmImages = import (inputs.nixos-modules + /vm-images) {
        inherit pkgs;
        lib = pkgs.lib;
        inherit (inputs) osx-kvm;
        # yaml-automation-runner is auto-created by vmImages if not provided
      };

      # ==========================================================================
      # Cloud Images (fetched from upstream sources)
      # ==========================================================================

      # Ubuntu 24.04 (Noble Numbat) cloud image
      # URL: https://cloud-images.ubuntu.com/releases/noble/release/
      # SHA256 last verified 2026-06-04. The release/ URL is republished
      # in place by Ubuntu on every point release / security respin, so
      # this hash needs to be bumped (`nix-prefetch-url <url>`) whenever
      # CI fails with a fixed-output mismatch. Same hash is duplicated
      # in nixos-modules/checks/linux-vm-cloud-init/default.nix — keep
      # them in lockstep.
      ubuntu-cloud-image-2404 = vmImages.fetchUbuntuCloudImage {
        version = "24.04";
        codename = "noble";
        sha256 = "53fdde898feed8b027d94baa9cfe8229867f330a1d9c49dc7d84465ee7f229f7";
      };

      # Ubuntu 22.04 (Jammy Jellyfish) cloud image
      # URL: https://cloud-images.ubuntu.com/releases/jammy/release/
      # SHA256 last verified 2026-06-04 (same respin-in-place caveat as 24.04 above)
      ubuntu-cloud-image-2204 = vmImages.fetchUbuntuCloudImage {
        version = "22.04";
        codename = "jammy";
        sha256 = "f6729b53d930d7f0c6691eb553cfa6be7109de9412125bf1bf2dc6747de8a44d";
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
          vmImages.fetchVirtIODrivers {
            version = "0.1.285";
            # SHA256 hash for virtio-win.iso version 0.1.285
            # To update: nix-prefetch-url --type sha256 https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso
            sha256 = "sha256-7FgG8aGO2agOqsG1GXBx3U1RU/f0wF8Zp5qXvF0crtM=";
          }
        else
          null;

      # ==========================================================================
      # macOS Images and VMs
      # ==========================================================================

      # macOS Sonoma BaseSystem image
      # Downloaded dynamically from Apple CDN via fetch-macOS-v2.py from OSX-KVM
      # Version: macOS Sonoma 14.x (latest)
      macos-sonoma-basesystem =
        if isLinux then
          vmImages.fetchMacOSBaseSystem {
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
          vmImages.fetchMacOSInstallAssistant {
            majorVersion = 14; # Sonoma
            # Hash of InstallAssistant ISO (output) - includes extracted .app bundle + SharedSupport.dmg
            # Sonoma 14.8.3 (released 2026-01-08, fixed 2026-01-27)
            sha256 = "sha256-fRj5MIELqSvux1EjT91zVWOi8pA4tmyx81lNJvayozE=";
          }
        else
          null;

      # macOS Sequoia BaseSystem image
      # Downloaded dynamically from Apple CDN via fetch-macOS-v2.py from OSX-KVM
      # Version: macOS Sequoia 15.x (latest)
      macos-sequoia-basesystem =
        if isLinux then
          vmImages.fetchMacOSBaseSystem {
            release = "sequoia";
            # Hash of BaseSystem.img (output), not BaseSystem.dmg (input)
            # Sequoia 15.x BaseSystem from Apple CDN (as of 2026-01-28)
            sha256 = "sha256-l3PIhInQJeSmYIaxObgFDvZN40u2GgkPrqYaginTCvs=";
          }
        else
          null;

      # macOS Sequoia InstallAssistant ISO
      # Contains the full macOS installer for automated VM setup
      # Dynamically fetched from Apple's Software Update Catalog
      # Version: 15.x (latest available)
      macos-sequoia-installassistant =
        if isLinux then
          vmImages.fetchMacOSInstallAssistant {
            majorVersion = 15; # Sequoia
            # Hash of InstallAssistant ISO (output) - includes extracted .app bundle + SharedSupport.dmg
            # Sequoia 15.x from Apple Software Update Catalog (as of 2026-01-28)
            sha256 = "sha256-6WVIGyDlk2g10IoI1M+istI9mdmLx1jYJePRT364UCE=";
          }
        else
          null;

      # macOS Tahoe BaseSystem image
      # Downloaded dynamically from Apple CDN via fetch-macOS-v2.py from OSX-KVM
      # Version: macOS Tahoe 16.x (latest)
      macos-tahoe-basesystem =
        if isLinux then
          vmImages.fetchMacOSBaseSystem {
            release = "tahoe";
            # Hash of BaseSystem.img (output), not BaseSystem.dmg (input)
            # Tahoe 16.x BaseSystem from Apple CDN (as of 2026-01-29)
            sha256 = "sha256-3fcdzWdgsEy8njPwE+rNkEKHi2QpI+C1+4WfMlThYU4=";
          }
        else
          null;

      # macOS Tahoe InstallAssistant ISO
      # Contains the full macOS installer for automated VM setup
      # Dynamically fetched from Apple's Software Update Catalog
      # Version: 16.x (latest available)
      macos-tahoe-installassistant =
        if isLinux then
          vmImages.fetchMacOSInstallAssistant {
            majorVersion = 16; # Tahoe
            # Hash of InstallAssistant ISO (output) - includes extracted .app bundle + SharedSupport.dmg
            # Will be updated after first build
            sha256 = lib.fakeSha256;
          }
        else
          null;

      # macOS Sonoma VM with automated OOBE setup (M14)
      # This VM boots macOS Sonoma with SSH enabled on port 2225
      # User: admin / admin
      # Build time: ~30-60 minutes (includes macOS installation)
      # Note: Set allowImpure = true in the builder if you need
      # impure-derivations for manual verification runs.
      macos-sonoma-vm =
        if isLinux then
          vmImages.darwin.makeDarwinVM {
            name = "macos-sonoma-vm";
            baseSystemImg = macos-sonoma-basesystem;
            installAssistantIso = macos-sonoma-installassistant;
            automationConfig = vmImages.automationConfigs.macos-sonoma;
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
        if isLinux && macos-sonoma-vm != null then
          vmImages.darwin.makeDarwinCachedBootTest {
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

      # macOS Sequoia VM with automated OOBE setup (M17-M19)
      # This VM boots macOS Sequoia with SSH enabled on port 2226
      # User: admin / admin
      # Build time: ~30-60 minutes (includes macOS installation)
      # Key differences from Sonoma:
      #   - Boot wait reduced from 45s to 30s (faster boot)
      #   - Apple Account sign-in confirmation popup (NEW)
      #   - Siri setup 2-screen flow (NEW)
      #   - Update Mac Automatically screen (NEW)
      macos-sequoia-vm =
        if isLinux then
          vmImages.darwin.makeDarwinVM {
            name = "macos-sequoia-vm";
            baseSystemImg = macos-sequoia-basesystem;
            installAssistantIso = macos-sequoia-installassistant;
            automationConfig = vmImages.automationConfigs.macos-sequoia;
            diskSizeBytes = 50000000000; # 50 GB
            memoryMB = 4096;
            sshPort = 2226;
            username = "admin";
            password = "admin";
          }
        else
          null;

      # macOS Sequoia VM Cached Boot Test (M19)
      # This test verifies a pre-built macOS Sequoia VM can boot from its
      # cached QCOW2 image and respond to SSH health checks.
      # Requires: macos-sequoia-vm to be built first
      macos-sequoia-vm-test =
        if isLinux && macos-sequoia-vm != null then
          vmImages.darwin.makeDarwinCachedBootTest {
            vmDir = macos-sequoia-vm;
            sshPort = 2226;
            memoryMB = 6144;
            cpuCores = 2;
            vncDisplay = 2;
            username = "admin";
            password = "admin";
            bootTimeoutSeconds = 180;
            sshRetries = 30;
            sshRetryDelay = 6;
          }
        else
          null;

      # macOS Tahoe VM with automated OOBE setup (M20-M22)
      # This VM boots macOS Tahoe with SSH enabled on port 2227
      # User: admin / admin
      # Build time: ~30-60 minutes (includes macOS installation)
      # Key differences from Sequoia:
      #   - Migration Assistant: Tab navigation (3 tabs to "Set up as new")
      #   - Account Creation: Avatar picker (6 tabs before Full Name field)
      #   - FileVault encryption screen (NEW)
      #   - Welcome screen: "Get Started" button
      macos-tahoe-vm =
        if isLinux then
          vmImages.darwin.makeDarwinVM {
            name = "macos-tahoe-vm";
            baseSystemImg = macos-tahoe-basesystem;
            installAssistantIso = macos-tahoe-installassistant;
            automationConfig = vmImages.automationConfigs.macos-tahoe;
            diskSizeBytes = 50000000000; # 50 GB
            memoryMB = 4096;
            sshPort = 2227;
            username = "admin";
            password = "admin";
          }
        else
          null;

      # macOS Tahoe VM Cached Boot Test (M22)
      # This test verifies a pre-built macOS Tahoe VM can boot from its
      # cached QCOW2 image and respond to SSH health checks.
      # Requires: macos-tahoe-vm to be built first
      macos-tahoe-vm-test =
        if isLinux && macos-tahoe-vm != null then
          vmImages.darwin.makeDarwinCachedBootTest {
            vmDir = macos-tahoe-vm;
            sshPort = 2227;
            memoryMB = 6144;
            cpuCores = 2;
            vncDisplay = 3;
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
        if isLinux then
          vmImages.darwin.makeDarwinRunScript {
            sshPort = 2225;
            memoryMB = 6144;
            cpuCores = 2;
            vncDisplay = 1;
            username = "admin";
            password = "admin";
          }
        else
          null;

      # ==========================================================================
      # Windows VM Support
      # ==========================================================================

      # Windows VM run script (for manually running a pre-built VM)
      # Usage: VM_DIR=/path/to/vm nix run .#run-windows-vm
      run-windows-vm =
        if isLinux then
          vmImages.windows.makeWindowsRunScript {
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

      # ==========================================================================
      # Linux VMs
      # ==========================================================================

      # Ubuntu 24.04 VM with cloud-init for testing
      # This VM boots Ubuntu 24.04 with SSH access on port 2224
      # User: agent (key-based auth only)
      # Boot time: <60 seconds
      ubuntu-2404-vm = vmImages.linux.makeLinuxVM {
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
      ubuntu-2404-vm-with-nix = vmImages.linux.makeLinuxVM {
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
      # This VM extends ubuntu-2404-vm-with-nix with a regenerated cloud-init
      # seed that deploys the ah-followerd binary to /usr/local/bin/ah-followerd.
      # Keep the binary embedding in the build script rather than Nix evaluation:
      # the upstream helper's ahFollowerdPath option currently uses builtins.readFile
      # on a derivation output, which breaks `nix flake check --no-build` unless the
      # generated base64 file happens to already exist in the local store.
      # The binary is installed with correct permissions (755) and ownership (root:root).
      # User: agent (key-based auth only)
      # Boot time: <90 seconds (includes Nix installation + binary deployment)
      ubuntu-2404-vm-with-followerd-base = vmImages.linux.makeLinuxVM {
        name = "ubuntu-2404-vm-with-followerd-base";
        cloudImage = ubuntu-cloud-image-2404;
        hostname = "ubuntu-follower";
        username = "agent";
        sshPort = 2224;
        memory = 2048;
        cpus = 2;
        diskSize = "20G";
        installNix = true;
      };

      ubuntu-2404-vm-with-followerd =
        pkgs.runCommand "ubuntu-2404-vm-with-followerd"
          {
            nativeBuildInputs = [
              pkgs.cloud-utils
              pkgs.coreutils
            ];
            meta = {
              description = "ubuntu-2404-vm-with-followerd - Linux VM for multi-OS testing";
              platforms = [
                "x86_64-linux"
                "aarch64-linux"
              ];
            };
          }
          ''
            mkdir -p "$out/bin" "$out/ssh-key" "$TMPDIR/cloud-init"

            cp ${ubuntu-2404-vm-with-followerd-base}/disk.qcow2 "$out/disk.qcow2"
            chmod 644 "$out/disk.qcow2"

            cp ${ubuntu-2404-vm-with-followerd-base}/ssh-key/id_ed25519 "$out/ssh-key/id_ed25519"
            cp ${ubuntu-2404-vm-with-followerd-base}/ssh-key/id_ed25519.pub "$out/ssh-key/id_ed25519.pub"
            chmod 600 "$out/ssh-key/id_ed25519"
            chmod 644 "$out/ssh-key/id_ed25519.pub"

            cp ${ubuntu-2404-vm-with-followerd-base}/bin/run-vm "$out/bin/run-vm"
            chmod +x "$out/bin/run-vm"

            ssh_public_key="$(cat "$out/ssh-key/id_ed25519.pub")"
            user_data="$TMPDIR/cloud-init/user-data"
            meta_data="$TMPDIR/cloud-init/meta-data"

            cat > "$user_data" <<EOF
            #cloud-config

            hostname: ubuntu-follower

            users:
              - name: agent
                sudo: ALL=(ALL) NOPASSWD:ALL
                groups: [sudo, docker, users]
                lock_passwd: true
                ssh_authorized_keys:
                  - $ssh_public_key
                shell: /bin/bash

            ssh_pwauth: false
            disable_root: true

            package_update: true
            package_upgrade: false

            write_files:
              - path: /usr/local/bin/ah-followerd
                permissions: '0755'
                owner: root:root
                encoding: b64
            EOF
            printf '                content: ' >> "$user_data"
            base64 -w 0 ${config.legacyPackages.ah-followerd}/bin/ah-followerd >> "$user_data"
            cat >> "$user_data" <<'EOF'

            packages:
              - curl
              - xz-utils

            runcmd:
              - |
                echo "Installing Nix package manager..."
                export HOME=/root

                curl -L https://nixos.org/nix/install | sh -s -- --daemon --yes

                if [ ! -d /nix/store ]; then
                  echo "ERROR: Nix installation failed - /nix/store does not exist" >&2
                  exit 1
                fi

                if ! systemctl is-active --quiet nix-daemon; then
                  echo "ERROR: Nix daemon is not running" >&2
                  exit 1
                fi

                if [ ! -f /etc/profile.d/nix.sh ]; then
                  echo "WARNING: /etc/profile.d/nix.sh not found after installation" >&2
                fi

                echo "Nix installation complete"

            final_message: "Cloud-init configuration complete. Nix and ah-followerd are ready."
            EOF

            cat > "$meta_data" <<'EOF'
            instance-id: ubuntu-follower
            local-hostname: ubuntu-follower
            EOF

            cloud-localds "$out/seed.iso" "$user_data" "$meta_data"
            chmod 644 "$out/seed.iso"

            cat > "$out/README.txt" <<'EOF'
            ubuntu-2404-vm-with-followerd - Ubuntu VM for Multi-OS Testing
            ==============================================================

            This package contains a pre-configured Ubuntu VM with cloud-init setup.
            Nix package manager is installed via cloud-init.
            ah-followerd is deployed to /usr/local/bin/ah-followerd.

            Quick Start:
            -----------
            ./bin/run-vm
            ./bin/run-vm -daemonize &

            SSH Access:
            ----------
            ssh -p 2224 -i ssh-key/id_ed25519 agent@localhost

            Verify ah-followerd:
            --------------------
            ssh -p 2224 -i ssh-key/id_ed25519 agent@localhost '/usr/local/bin/ah-followerd --version'
            EOF
          '';

      # ==========================================================================
      # AH test-suite guest (M34, Path C)
      # ==========================================================================
      #
      # AH-specific NixOS-ish guest pre-loaded with the agent-harbor test
      # toolchain: Rust + Nim + just + pixi + mutagen + cargo-nextest, plus
      # AH_TEST_GUEST_* resource-cap envvars consumed by the in-VM test runner
      # (M36 `just test-in-vm` + M37 host-starvation guard).  Used by
      # ah-harness-vm's test-isolation mode (M35) to run heavy AH test
      # workloads off the host without consuming host RAM / file-handles.
      #
      # Lives here (not in nixos-modules/vm-images) because the toolchain
      # set + cap envvars + cloud-init `install-ah-toolchain.sh` are
      # specific to AH conventions.  The generic image-building primitives
      # it depends on (`makeLinuxVM`, `fetchUbuntuCloudImage`) are still
      # imported from `nixos-modules + /vm-images` above.
      ahTestGuestRecipe = import ./ah-test-guest {
        inherit pkgs;
        lib = pkgs.lib;
      };
      ah-test-guest = ahTestGuestRecipe.makeNixosAhTestGuest { };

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
          macos-sequoia-basesystem
          macos-sequoia-installassistant
          macos-sequoia-vm
          macos-sequoia-vm-test
          macos-tahoe-basesystem
          macos-tahoe-installassistant
          macos-tahoe-vm
          macos-tahoe-vm-test
          run-darwin-vm
          run-windows-vm
          ubuntu-2404-vm
          ubuntu-2404-vm-with-nix
          ubuntu-2404-vm-with-followerd
          virtio-win-drivers
          ;
      }
      // lib.optionalAttrs isAarch64Linux {
        inherit ah-test-guest;
      };
    };
}
