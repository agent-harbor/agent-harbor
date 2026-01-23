# macOS VM Builder for Automated Testing
#
# This module provides functions to build macOS VM images for multi-OS testing.
# It uses OpenCore bootloader, QEMU/KVM, and our YAML automation engine to create
# pre-configured macOS VMs with SSH enabled.
#
# The build process follows the NixThePlanet two-stage approach:
# 1. Stage 1: Boot from BaseSystem + InstallAssistant, run OOBE automation
# 2. Stage 2: Continue installation without installer media, finish setup
#
# References:
# - NixThePlanet: https://github.com/MatthewCroughan/NixThePlanet
# - OSX-KVM: https://github.com/kholia/OSX-KVM
# - OpenCore: https://github.com/acidanthera/OpenCorePkg
{
  pkgs,
  lib,
  osx-kvm,
  yaml-automation-runner,
}:

let
  # Apple SMC key - required for macOS to boot in QEMU
  # This is a well-known string used by all macOS virtualization projects
  appleSMCKey = "ourhardworkbythesewordsguardedpleasedontsteal(c)AppleComputerInc";

  # CPU options for macOS compatibility
  # Penryn is a safe baseline that works across macOS versions
  cpuOptions = "+ssse3,+sse4.2,+popcnt,+avx,+aes,+xsave,+xsaveopt,check";

in
{
  # Build a macOS VM image with automated OOBE setup
  #
  # Parameters:
  #   name: Name for the resulting VM package
  #   baseSystemImg: Path to BaseSystem.img (from fetchMacOSBaseSystem)
  #   installAssistantIso: Path to InstallAssistant.iso (from fetchMacOSInstallAssistant)
  #   automationConfig: Path to YAML automation config file
  #   diskSizeBytes: Target disk size in bytes (default: 50GB)
  #   memoryMB: RAM allocation in MB (default: 4096)
  #   cpuCores: Number of CPU cores (default: 1 for deterministic installation)
  #   sshPort: SSH port forwarding (default: 2222)
  #   vncDisplay: VNC display number (default: 1, meaning port 5901)
  #   username: Account username (default: "admin")
  #   password: Account password (default: "admin")
  #
  # Returns: A derivation containing the macOS QCOW2 image and run script
  #
  # Example usage:
  #   makeDarwinVM {
  #     name = "macos-ventura-vm";
  #     baseSystemImg = macos-ventura-basesystem;
  #     installAssistantIso = macos-ventura-installassistant;
  #     automationConfig = ./configs/macos/unattended-ventura.yml;
  #   }
  makeDarwinVM =
    {
      name,
      baseSystemImg,
      installAssistantIso,
      automationConfig,
      diskSizeBytes ? 50000000000, # 50 GB
      memoryMB ? 4096,
      cpuCores ? 1, # Single core for deterministic installation
      sshPort ? 2222,
      vncDisplay ? 1,
      username ? "admin",
      password ? "admin",
    }:
    let
      # Minimum disk size check (40 GB required for macOS)
      diskSize =
        if diskSizeBytes < 40000000000 then
          throw "diskSizeBytes ${toString diskSizeBytes} too small for macOS (minimum 40GB)"
        else
          diskSizeBytes;

      # VNC port is 5900 + display number
      vncPort = 5900 + vncDisplay;

      # Create the run_offline.sh script for disk partitioning
      # This script runs inside the macOS Recovery environment to:
      # 1. Find and erase the target disk
      # 2. Format it as APFS
      # 3. Copy the installer and start the installation
      runOfflineScript = pkgs.writeText "run_offline.sh" ''
        #!/usr/bin/env bash
        # Find the disk matching our target size
        diskToErase=$(diskutil list -plist | plutil -convert json -o - - -r | grep -B2 ${toString diskSize} | awk -F '"' '{print $4}' | tr -d '\n')

        # Erase and format as APFS
        diskutil eraseDisk APFS "macOS" "/dev/$diskToErase"

        # Set up the installer
        cd /Volumes/macOS
        mkdir -p private/tmp
        cp -R "/Install macOS Ventura.app" private/tmp
        cd "private/tmp/Install macOS Ventura.app"
        mkdir Contents/SharedSupport
        cp -R /Volumes/InstallAssistant/InstallAssistant.pkg Contents/SharedSupport/SharedSupport.dmg

        # Start the installation
        ./Contents/Resources/startosinstall --agreetolicense --nointeraction --volume /Volumes/macOS
      '';

      # Create ISO containing the run_offline script
      runOfflineIso = pkgs.runCommand "run_offline.iso" { nativeBuildInputs = [ pkgs.xorriso ]; } ''
        mkdir -p iso_contents
        cp ${runOfflineScript} iso_contents/run_offline.sh
        chmod +x iso_contents/run_offline.sh
        xorriso -volid run_offline -as mkisofs -o $out iso_contents/
      '';

      # QEMU arguments for Stage 1 (with installation media)
      qemuArgsStage1 = ''
        args=(
          -enable-kvm
          -m ${toString memoryMB}
          -cpu Penryn,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,${cpuOptions}
          -machine q35
          -smp 1,cores=${toString cpuCores},sockets=1
          -usb -device usb-kbd -device usb-tablet
          -device usb-ehci,id=ehci
          -device nec-usb-xhci,id=xhci
          -global nec-usb-xhci.msi=off
          -device isa-applesmc,osk="${appleSMCKey}"
          -drive if=pflash,format=raw,readonly=on,file="$REPO_PATH/OVMF_CODE.fd"
          -drive if=pflash,format=raw,file="$REPO_PATH/OVMF_VARS-1920x1080.fd"
          -smbios type=2
          -device ich9-intel-hda -device hda-duplex
          -drive id=run_offline,snapshot=on,file="$REPO_PATH/run_offline.iso",format=raw
          -drive id=InstallMedia,snapshot=on,file="$REPO_PATH/BaseSystem.qcow2",format=qcow2
          -drive id=OpenCoreBoot,if=virtio,snapshot=on,format=qcow2,file="$REPO_PATH/OpenCore/OpenCore.qcow2"
          -drive id=MacHDD,if=virtio,file="$REPO_PATH/mac_hdd_ng.qcow2",format=qcow2
          -drive id=MacDVD,if=virtio,snapshot=on,file="$REPO_PATH/InstallAssistant.qcow2",format=qcow2
          -netdev user,id=net0,hostfwd=tcp::${toString sshPort}-:22,restrict=yes
          -device virtio-net-pci,netdev=net0,id=net0,mac=52:54:00:c9:18:27
          -nic none
          -device virtio-vga
          -monitor unix:qemu-monitor-socket,server,nowait
          -vnc 0.0.0.0:${toString vncDisplay}
          -rtc base=2023-10-10T12:12:12
          -no-reboot
        )
      '';

      # QEMU arguments for Stage 2 (without installation media)
      qemuArgsStage2 = ''
        args=(
          -enable-kvm
          -m ${toString memoryMB}
          -cpu Penryn,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,${cpuOptions}
          -machine q35
          -smp 1,cores=${toString cpuCores},sockets=1
          -usb -device usb-kbd -device usb-tablet
          -device usb-ehci,id=ehci
          -device nec-usb-xhci,id=xhci
          -global nec-usb-xhci.msi=off
          -device isa-applesmc,osk="${appleSMCKey}"
          -drive if=pflash,format=raw,readonly=on,file="$REPO_PATH/OVMF_CODE.fd"
          -drive if=pflash,format=raw,file="$REPO_PATH/OVMF_VARS-1920x1080.fd"
          -smbios type=2
          -device ich9-intel-hda -device hda-duplex
          -drive id=OpenCoreBoot,if=virtio,snapshot=on,format=qcow2,file="$REPO_PATH/OpenCore/OpenCore.qcow2"
          -drive id=MacHDD,if=virtio,file="$REPO_PATH/mac_hdd_ng.qcow2",format=qcow2
          -netdev user,id=net0,hostfwd=tcp::${toString sshPort}-:22,restrict=yes
          -device virtio-net-pci,netdev=net0,id=net0,mac=52:54:00:c9:18:27
          -nic none
          -device virtio-vga
          -monitor unix:qemu-monitor-socket,server,nowait
          -vnc 0.0.0.0:${toString vncDisplay}
          -rtc base=2023-10-10T12:12:12
        )
      '';

      # Mouse jiggler script to prevent screensaver during automation
      mouseJigglerScript = pkgs.writeShellScript "mouse-jiggler" ''
        while true; do
          sleep $((RANDOM % (240 - 120 + 1) + 120))
          randomX=$((RANDOM % (1920 - 1910 + 1) + 1910))
          randomY=$((RANDOM % (1080 - 1070 + 1) + 1070))
          echo "mouse_move $randomX $randomY" | ${pkgs.socat}/bin/socat - unix-connect:qemu-monitor-socket
        done
      '';

      # SSH power-off script for graceful shutdown
      powerOffScript = pkgs.writeShellScript "poweroff-macos" ''
        # Wait for SSH to become available
        while ! ${pkgs.openssh}/bin/ssh-keyscan -p ${toString sshPort} 127.0.0.1 2>/dev/null; do
          sleep 3
          echo "SSH Not Ready"
        done

        # Graceful shutdown via SSH
        ${pkgs.sshpass}/bin/sshpass -p '${password}' ${pkgs.openssh}/bin/ssh \
          -o StrictHostKeyChecking=no \
          -o UserKnownHostsFile=/dev/null \
          -p ${toString sshPort} \
          ${username}@127.0.0.1 \
          'set -e; killall -9 Terminal KeyboardSetupAssistant 2>/dev/null || true; sleep 5; echo "${password}" | sudo -S shutdown -h now' || true

        # macOS terminates SSH uncleanly during shutdown (exit 255 is expected)
        echo "Waiting for VM to shut down..."
        sleep 10
      '';

      # Build script that orchestrates the entire VM creation
      buildScript = pkgs.writeShellScript "build-macos-vm" ''
        set -ex

        REPO_PATH="$(pwd)"
        export REPO_PATH

        # Copy osx-kvm files (OpenCore, OVMF firmware)
        cp -r --no-preserve=mode ${osx-kvm}/* .

        # Copy our custom scripts
        cp ${runOfflineIso} run_offline.iso

        # Create QCOW2 overlays (base images remain read-only)
        ${pkgs.qemu_kvm}/bin/qemu-img create -f qcow2 -b ${baseSystemImg} -F raw ./BaseSystem.qcow2
        ${pkgs.qemu_kvm}/bin/qemu-img create -f qcow2 -b ${installAssistantIso} -F raw ./InstallAssistant.qcow2

        # Create target disk
        ${pkgs.qemu_kvm}/bin/qemu-img create -f qcow2 ./mac_hdd_ng.qcow2 ${toString diskSize}

        # Copy writable OVMF_VARS
        cp --no-preserve=mode OVMF_VARS-1920x1080.fd OVMF_VARS-1920x1080.fd.tmp
        mv OVMF_VARS-1920x1080.fd.tmp OVMF_VARS-1920x1080.fd

        echo "============================================"
        echo "Stage 1: Installing macOS from BaseSystem"
        echo "VNC available at: localhost:${toString vncPort}"
        echo "============================================"

        # Stage 1: Boot with installation media
        ${qemuArgsStage1}
        ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 "''${args[@]}" &
        QEMU_PID=$!

        # Start mouse jiggler to prevent screensaver
        ${mouseJigglerScript} &
        JIGGLER_PID=$!

        # Wait a bit for QEMU to start
        sleep 10

        # Run YAML automation for OOBE
        echo "Running YAML automation..."
        ${yaml-automation-runner}/bin/yaml-automation-runner \
          --config ${automationConfig} \
          --vnc localhost:${toString vncPort} \
          --debug \
          || echo "Automation completed or VM rebooted"

        # Wait for Stage 1 QEMU to exit (after first reboot)
        wait $QEMU_PID || true
        kill $JIGGLER_PID 2>/dev/null || true

        echo "============================================"
        echo "Stage 2: Continuing installation"
        echo "============================================"

        # Stage 2: Boot without installation media
        ${qemuArgsStage2}
        ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 "''${args[@]}" &
        QEMU_PID=$!

        # Start mouse jiggler again
        ${mouseJigglerScript} &
        JIGGLER_PID=$!

        # Wait for installation to complete and perform graceful shutdown
        sleep 60  # Give macOS time to boot
        ${powerOffScript}

        # Wait for QEMU to exit
        wait $QEMU_PID || true
        kill $JIGGLER_PID 2>/dev/null || true

        echo "============================================"
        echo "macOS VM build complete!"
        echo "============================================"
      '';

      # Create the run script for the resulting VM
      runScript = pkgs.writeShellScriptBin "run-vm" ''
        #!/usr/bin/env bash
        set -e

        MY_OPTIONS="${cpuOptions}"
        SCRIPT_DIR="$(cd "$(dirname "''${BASH_SOURCE[0]}")" && pwd)"
        VM_DIR="''${SCRIPT_DIR}/.."

        # Check for KVM support
        if [ ! -r /dev/kvm ]; then
          echo "Error: KVM not available. Please ensure:"
          echo "  1. KVM kernel module is loaded (modprobe kvm_intel or kvm_amd)"
          echo "  2. You have permission to access /dev/kvm"
          exit 1
        fi

        args=(
          -enable-kvm
          -m ${toString memoryMB}
          -cpu Penryn,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,"$MY_OPTIONS"
          -machine q35
          -smp 4,cores=2,sockets=1
          -usb -device usb-kbd -device usb-tablet
          -device usb-ehci,id=ehci
          -device nec-usb-xhci,id=xhci
          -global nec-usb-xhci.msi=off
          -device isa-applesmc,osk="${appleSMCKey}"
          -drive if=pflash,format=raw,readonly=on,file="$VM_DIR/OVMF_CODE.fd"
          -drive if=pflash,format=raw,readonly=on,file="$VM_DIR/OVMF_VARS-1920x1080.fd"
          -smbios type=2
          -device ich9-intel-hda -device hda-duplex
          -drive id=OpenCoreBoot,if=virtio,snapshot=on,format=qcow2,file="$VM_DIR/OpenCore/OpenCore.qcow2"
          -drive id=MacHDD,if=virtio,file="$VM_DIR/mac_hdd_ng.qcow2",format=qcow2
          -netdev user,id=net0,hostfwd=tcp:127.0.0.1:${toString sshPort}-:22
          -device virtio-net-pci,netdev=net0,id=net0,mac=52:54:00:c9:18:27
          -device virtio-vga
          "$@"
        )

        echo "Starting macOS VM..."
        echo "SSH will be available at: localhost:${toString sshPort}"
        echo "Username: ${username}"
        echo ""

        exec ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 "''${args[@]}"
      '';

    in
    pkgs.runCommand name
      {
        nativeBuildInputs = [
          pkgs.qemu_kvm
          pkgs.xorriso
          pkgs.socat
          pkgs.openssh
          pkgs.sshpass
        ];

        # Mark as impure for initial manual verification
        # After verifying the build works, this can be converted to a
        # fixed-output derivation with outputHash
        __impure = true;

        passthru = {
          inherit
            runScript
            sshPort
            username
            password
            ;
        };
      }
      ''
        # Create output directory structure
        mkdir -p $out/bin

        # Run the build
        ${buildScript}

        # Copy results to output
        cp mac_hdd_ng.qcow2 $out/
        cp -r ${osx-kvm}/OpenCore $out/
        cp ${osx-kvm}/OVMF_CODE.fd $out/
        cp ${osx-kvm}/OVMF_VARS-1920x1080.fd $out/
        cp ${runScript}/bin/run-vm $out/bin/
      '';

  # Create a run script for an existing macOS VM image
  # This is useful for running VMs that were built elsewhere
  makeRunScript =
    {
      diskImage,
      sshPort ? 2222,
      memoryMB ? 6144,
      cpuCores ? 2,
      username ? "admin",
      password ? "admin",
    }:
    pkgs.writeShellScriptBin "run-macos-vm" ''
      #!/usr/bin/env bash
      set -e

      MY_OPTIONS="${cpuOptions}"

      if [ ! -f "${diskImage}" ]; then
        echo "Error: Disk image not found: ${diskImage}"
        exit 1
      fi

      # Check for KVM support
      if [ ! -r /dev/kvm ]; then
        echo "Error: KVM not available."
        exit 1
      fi

      args=(
        -enable-kvm
        -m ${toString memoryMB}
        -cpu Penryn,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,"$MY_OPTIONS"
        -machine q35
        -smp ${toString (cpuCores * 2)},cores=${toString cpuCores},sockets=1
        -usb -device usb-kbd -device usb-tablet
        -device usb-ehci,id=ehci
        -device nec-usb-xhci,id=xhci
        -global nec-usb-xhci.msi=off
        -device isa-applesmc,osk="${appleSMCKey}"
        -drive if=pflash,format=raw,readonly=on,file="${osx-kvm}/OVMF_CODE.fd"
        -drive if=pflash,format=raw,readonly=on,file="${osx-kvm}/OVMF_VARS-1920x1080.fd"
        -smbios type=2
        -device ich9-intel-hda -device hda-duplex
        -drive id=OpenCoreBoot,if=virtio,snapshot=on,format=qcow2,file="${osx-kvm}/OpenCore/OpenCore.qcow2"
        -drive id=MacHDD,if=virtio,file="${diskImage}",format=qcow2
        -netdev user,id=net0,hostfwd=tcp:127.0.0.1:${toString sshPort}-:22
        -device virtio-net-pci,netdev=net0,id=net0,mac=52:54:00:c9:18:27
        -device virtio-vga
        "$@"
      )

      echo "Starting macOS VM..."
      echo "SSH: ssh -p ${toString sshPort} ${username}@localhost"
      echo ""

      exec ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 "''${args[@]}"
    '';
}
