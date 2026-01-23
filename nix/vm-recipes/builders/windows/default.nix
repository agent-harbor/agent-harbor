# Windows VM Builder for Automated Testing
#
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# This module provides Nix functions to build Windows VM images for multi-OS testing.
# It generates customized autounattend.xml files for unattended Windows installation
# with VirtIO drivers, SSH, and RDP enabled.
#
# Key features:
# - Generates autounattend.xml with configurable username, password, computer name
# - Injects VirtIO driver paths for QEMU/KVM compatibility
# - Enables SSH (OpenSSH) and RDP for remote access
# - Bypasses Windows 11 TPM/SecureBoot requirements for VM installation
# - Creates UEFI/GPT partition layout
#
# Usage:
#   let
#     windowsBuilders = import ./nix/vm-recipes/builders/windows { inherit pkgs lib; };
#   in
#   windowsBuilders.generateAutounattendXml {
#     username = "admin";
#     password = "admin";
#     computerName = "WIN11-AGENT";
#     timezone = "UTC";
#   }
#
# References:
# - Microsoft Answer File Reference: https://learn.microsoft.com/en-us/windows-hardware/customize/desktop/unattend/
# - Fedora VirtIO Drivers: https://fedorapeople.org/groups/virt/virtio-win/
# - Windows Setup Automation: https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/automate-windows-setup
{
  pkgs,
  lib,
  virtio-win-drivers ? null,
}:

let
  # Path to the autounattend.xml template
  autounattendTemplate = ../configs/windows/autounattend.xml;

  # Default VirtIO driver path when the ISO is mounted as a secondary drive
  # In QEMU, we typically mount the VirtIO ISO as a second CD-ROM drive,
  # which Windows sees as E: (D: is usually the Windows installation media)
  defaultVirtioDriverPath = "E:\\";

  # Windows timezone mapping
  # Maps common timezone identifiers to Windows timezone names
  # Reference: https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/default-time-zones
  timezoneMapping = {
    "UTC" = "UTC";
    "America/New_York" = "Eastern Standard Time";
    "America/Chicago" = "Central Standard Time";
    "America/Denver" = "Mountain Standard Time";
    "America/Los_Angeles" = "Pacific Standard Time";
    "America/Phoenix" = "US Mountain Standard Time";
    "America/Anchorage" = "Alaskan Standard Time";
    "Pacific/Honolulu" = "Hawaiian Standard Time";
    "Europe/London" = "GMT Standard Time";
    "Europe/Paris" = "Romance Standard Time";
    "Europe/Berlin" = "W. Europe Standard Time";
    "Europe/Moscow" = "Russian Standard Time";
    "Asia/Tokyo" = "Tokyo Standard Time";
    "Asia/Shanghai" = "China Standard Time";
    "Asia/Singapore" = "Singapore Standard Time";
    "Asia/Kolkata" = "India Standard Time";
    "Australia/Sydney" = "AUS Eastern Standard Time";
    "Australia/Perth" = "W. Australia Standard Time";
  };

  # Convert a timezone identifier to Windows timezone name
  # Falls back to the input if not found in mapping (assumes it's already a Windows name)
  toWindowsTimezone = tz: if builtins.hasAttr tz timezoneMapping then timezoneMapping.${tz} else tz;

in
rec {
  # Generate a customized autounattend.xml file for Windows unattended installation
  #
  # This function takes configuration parameters and generates an autounattend.xml
  # file that can be placed on a floppy image or secondary ISO for Windows Setup
  # to automatically discover and use.
  #
  # Parameters:
  #   username: Local administrator account username (default: "admin")
  #   password: Local administrator account password (default: "admin")
  #   computerName: Windows computer name (default: "WIN-AGENT")
  #              Must be 15 characters or less, alphanumeric and hyphens only
  #   timezone: Timezone setting (default: "UTC")
  #             Accepts IANA timezone IDs or Windows timezone names
  #   virtioDriverPath: Path to VirtIO drivers (default: "E:\\")
  #                     This is where the VirtIO ISO is mounted during installation
  #   locale: Locale/language setting (default: "en-US")
  #
  # Returns: A derivation containing the customized autounattend.xml file
  #
  # Example:
  #   generateAutounattendXml {
  #     username = "testuser";
  #     password = "testpass123";
  #     computerName = "WIN11-TEST";
  #     timezone = "America/Los_Angeles";
  #   }
  generateAutounattendXml =
    {
      username ? "admin",
      password ? "admin",
      computerName ? "WIN-AGENT",
      timezone ? "UTC",
      virtioDriverPath ? defaultVirtioDriverPath,
      locale ? "en-US",
    }:
    let
      # Validate computer name (Windows restrictions)
      # - Max 15 characters
      # - Only alphanumeric and hyphens
      # - Cannot start or end with hyphen
      validatedComputerName =
        let
          len = builtins.stringLength computerName;
        in
        if len > 15 then
          throw "Computer name '${computerName}' exceeds 15 character Windows limit"
        else if len == 0 then
          throw "Computer name cannot be empty"
        else
          computerName;

      # Convert timezone to Windows format
      windowsTimezone = toWindowsTimezone timezone;

      # Ensure virtioDriverPath ends with backslash for path concatenation
      normalizedVirtioPath =
        if lib.hasSuffix "\\" virtioDriverPath then virtioDriverPath else "${virtioDriverPath}\\";

    in
    pkgs.runCommand "autounattend.xml"
      {
        inherit
          username
          password
          windowsTimezone
          normalizedVirtioPath
          validatedComputerName
          ;
        template = autounattendTemplate;
      }
      ''
        # Copy the template and perform substitutions
        # Using sed for simple placeholder replacement
        # The placeholders use @ delimiters to avoid conflicts with XML content

        # Read template and perform substitutions
        ${pkgs.gnused}/bin/sed \
          -e "s|@USERNAME@|$username|g" \
          -e "s|@PASSWORD@|$password|g" \
          -e "s|@COMPUTER_NAME@|$validatedComputerName|g" \
          -e "s|@TIMEZONE@|$windowsTimezone|g" \
          -e "s|@VIRTIO_DRIVER_PATH@|$normalizedVirtioPath|g" \
          "$template" > "$out"

        # Validate the XML structure (basic check)
        if ! ${pkgs.libxml2}/bin/xmllint --noout "$out" 2>/dev/null; then
          echo "Warning: Generated autounattend.xml may have XML syntax issues"
          echo "This might be due to special characters in the configuration values"
        fi

        echo "Generated autounattend.xml with:"
        echo "  Username: $username"
        echo "  Computer Name: $validatedComputerName"
        echo "  Timezone: $windowsTimezone"
        echo "  VirtIO Driver Path: $normalizedVirtioPath"
      '';

  # Create a floppy disk image containing the autounattend.xml
  #
  # Windows Setup automatically searches for autounattend.xml on removable drives.
  # A floppy disk image is the traditional method for providing answer files to VMs.
  #
  # Parameters:
  #   autounattendXml: Derivation containing the autounattend.xml file
  #                    (output of generateAutounattendXml)
  #   additionalFiles: Optional list of additional files to include
  #                    Format: [ { name = "filename"; source = /path/to/file; } ]
  #
  # Returns: A derivation containing the floppy disk image (autounattend.vfd)
  #
  # Example:
  #   makeAutounattendFloppy {
  #     autounattendXml = generateAutounattendXml { username = "admin"; };
  #   }
  makeAutounattendFloppy =
    {
      autounattendXml,
      additionalFiles ? [ ],
    }:
    pkgs.runCommand "autounattend-floppy.vfd"
      {
        nativeBuildInputs = [
          pkgs.dosfstools
          pkgs.mtools
        ];
        inherit autounattendXml;
      }
      ''
        # Create a 1.44 MB floppy disk image (standard size)
        # 1.44 MB = 1474560 bytes = 2880 sectors of 512 bytes
        dd if=/dev/zero of=$out bs=512 count=2880

        # Create FAT12 filesystem (standard for floppy)
        # -n sets the volume label
        ${pkgs.dosfstools}/bin/mkfs.vfat -n "AUTOUNATTEND" $out

        # Copy autounattend.xml to the floppy image root
        # The file MUST be named Autounattend.xml (case-insensitive on Windows)
        ${pkgs.mtools}/bin/mcopy -i $out ${autounattendXml} ::Autounattend.xml

        # Copy any additional files
        ${lib.concatMapStringsSep "\n" (file: ''
          ${pkgs.mtools}/bin/mcopy -i $out ${file.source} ::${file.name}
        '') additionalFiles}

        echo "Created floppy image with Autounattend.xml"
        ${pkgs.mtools}/bin/mdir -i $out ::
      '';

  # Create an ISO image containing the autounattend.xml
  #
  # An ISO image can be mounted as a secondary CD-ROM drive in QEMU.
  # This is an alternative to the floppy method, especially useful when
  # the floppy controller is not available or additional files are needed.
  #
  # Parameters:
  #   autounattendXml: Derivation containing the autounattend.xml file
  #   additionalFiles: Optional list of additional files to include
  #   volumeLabel: ISO volume label (default: "AUTOUNATTEND")
  #
  # Returns: A derivation containing the ISO image (autounattend.iso)
  #
  # Example:
  #   makeAutounattendIso {
  #     autounattendXml = generateAutounattendXml { username = "admin"; };
  #     additionalFiles = [
  #       { name = "setup.ps1"; source = ./scripts/setup.ps1; }
  #     ];
  #   }
  makeAutounattendIso =
    {
      autounattendXml,
      additionalFiles ? [ ],
      volumeLabel ? "AUTOUNATTEND",
    }:
    pkgs.runCommand "autounattend.iso"
      {
        nativeBuildInputs = [ pkgs.xorriso ];
        inherit autounattendXml volumeLabel;
      }
      ''
        # Create a temporary directory for ISO contents
        mkdir -p iso_contents

        # Copy autounattend.xml to the root
        cp ${autounattendXml} iso_contents/Autounattend.xml

        # Copy any additional files
        ${lib.concatMapStringsSep "\n" (file: ''
          cp ${file.source} iso_contents/${file.name}
        '') additionalFiles}

        # Create the ISO image
        # -J: Joliet extension (for Windows compatibility)
        # -r: Rock Ridge extension (for Unix compatibility)
        # -V: Volume label
        xorriso -as mkisofs \
          -J -r \
          -V "$volumeLabel" \
          -o $out \
          iso_contents/

        echo "Created ISO image with Autounattend.xml"
        ls -la iso_contents/
      '';

  # Build a complete Windows VM installation package
  #
  # This function creates a package containing everything needed to boot
  # and install Windows in a QEMU VM with VirtIO drivers:
  # - Autounattend.xml (either floppy or ISO)
  # - VirtIO drivers ISO (if provided)
  # - QEMU run script
  #
  # Parameters:
  #   name: Name for the package
  #   windowsIsoPath: Path to the Windows installation ISO (user-provided)
  #   username, password, computerName, timezone: Passed to generateAutounattendXml
  #   memoryMB: RAM allocation (default: 4096)
  #   cpuCores: Number of CPU cores (default: 2)
  #   diskSizeGB: Target disk size in GB (default: 64)
  #   sshPort: SSH port forwarding (default: 2223)
  #   rdpPort: RDP port forwarding (default: 3389)
  #   useIso: Use ISO instead of floppy for autounattend (default: false)
  #
  # Returns: A derivation containing the Windows VM installation package
  #
  # Note: This function creates a run script but does NOT perform the actual
  # installation (which requires user interaction or the YAML automation engine).
  #
  # Example:
  #   makeWindowsVMPackage {
  #     name = "windows11-agent-vm";
  #     windowsIsoPath = "/path/to/Win11_English_x64.iso";
  #     username = "admin";
  #     password = "admin";
  #     computerName = "WIN11-AGENT";
  #   }
  makeWindowsVMPackage =
    {
      name,
      windowsIsoPath,
      username ? "admin",
      password ? "admin",
      computerName ? "WIN-AGENT",
      timezone ? "UTC",
      memoryMB ? 4096,
      cpuCores ? 2,
      diskSizeGB ? 64,
      sshPort ? 2223,
      rdpPort ? 3389,
      vncDisplay ? 2,
      useIso ? false,
    }:
    let
      # Generate the autounattend.xml
      autounattendXml = generateAutounattendXml {
        inherit
          username
          password
          computerName
          timezone
          ;
      };

      # Create the autounattend media (floppy or ISO)
      autounattendMedia =
        if useIso then
          makeAutounattendIso { inherit autounattendXml; }
        else
          makeAutounattendFloppy { inherit autounattendXml; };

      # VNC port calculation
      vncPort = 5900 + vncDisplay;

      # QEMU run script for Windows installation
      runScript = pkgs.writeShellScriptBin "run-windows-install" ''
        #!/usr/bin/env bash
        set -e

        # Configuration
        WINDOWS_ISO="''${WINDOWS_ISO:-${windowsIsoPath}}"
        VIRTIO_ISO="''${VIRTIO_ISO:-}"
        DISK_IMAGE="''${DISK_IMAGE:-./windows.qcow2}"

        # Check for Windows ISO
        if [ ! -f "$WINDOWS_ISO" ]; then
          echo "Error: Windows ISO not found: $WINDOWS_ISO"
          echo "Please set WINDOWS_ISO environment variable to the path of your Windows ISO"
          echo ""
          echo "You can obtain a Windows ISO from:"
          echo "  - https://www.microsoft.com/software-download/windows11"
          echo "  - https://www.microsoft.com/software-download/windows10ISO"
          exit 1
        fi

        # Check for VirtIO drivers ISO
        if [ -z "$VIRTIO_ISO" ]; then
          # Try to find it in common locations
          if [ -f "${if virtio-win-drivers != null then virtio-win-drivers else "/nonexistent"}" ]; then
            VIRTIO_ISO="${virtio-win-drivers}"
          else
            echo "Warning: VirtIO drivers ISO not found"
            echo "Windows may not be able to see the VirtIO disk during installation"
            echo ""
            echo "Set VIRTIO_ISO environment variable to the path of virtio-win.iso"
            echo "You can build it with: nix build .#virtio-win-drivers"
            echo ""
            read -p "Continue without VirtIO drivers? [y/N] " -n 1 -r
            echo
            if [[ ! $REPLY =~ ^[Yy]$ ]]; then
              exit 1
            fi
          fi
        fi

        # Create disk image if it doesn't exist
        if [ ! -f "$DISK_IMAGE" ]; then
          echo "Creating ${toString diskSizeGB}GB QCOW2 disk image..."
          ${pkgs.qemu_kvm}/bin/qemu-img create -f qcow2 "$DISK_IMAGE" ${toString diskSizeGB}G
        fi

        # Check for KVM support
        if [ ! -r /dev/kvm ]; then
          echo "Warning: KVM not available. Installation will be VERY slow."
          echo "Please ensure:"
          echo "  1. KVM kernel module is loaded (modprobe kvm_intel or kvm_amd)"
          echo "  2. You have permission to access /dev/kvm"
          KVM_FLAG=""
        else
          KVM_FLAG="-enable-kvm"
        fi

        # Build QEMU command
        QEMU_ARGS=(
          $KVM_FLAG
          -m ${toString memoryMB}
          -cpu host
          -smp ${toString cpuCores}
          -machine q35,accel=kvm

          # UEFI firmware (OVMF)
          -drive if=pflash,format=raw,readonly=on,file=${pkgs.OVMF.fd}/FV/OVMF_CODE.fd
          -drive if=pflash,format=raw,file=./OVMF_VARS.fd

          # VirtIO disk for Windows installation
          -drive file="$DISK_IMAGE",if=virtio,format=qcow2,cache=writeback

          # Windows installation ISO (as first CD-ROM)
          -drive file="$WINDOWS_ISO",media=cdrom,index=0

          # VirtIO drivers ISO (as second CD-ROM, drive E:)
          ''${VIRTIO_ISO:+-drive file="$VIRTIO_ISO",media=cdrom,index=1}

          # Autounattend media
          ${
            if useIso then
              "-drive file=${autounattendMedia},media=cdrom,index=2"
            else
              "-drive file=${autounattendMedia},if=floppy,format=raw"
          }

          # VirtIO network
          -netdev user,id=net0,hostfwd=tcp:127.0.0.1:${toString sshPort}-:22,hostfwd=tcp:127.0.0.1:${toString rdpPort}-:3389
          -device virtio-net-pci,netdev=net0

          # Display and input
          -device virtio-vga
          -device usb-ehci
          -device usb-kbd
          -device usb-tablet

          # VNC for remote viewing
          -vnc 0.0.0.0:${toString vncDisplay}

          # QEMU monitor socket for automation
          -monitor unix:qemu-monitor-socket,server,nowait

          # Boot from CD-ROM first (for installation)
          -boot order=d,menu=on

          # Additional arguments from command line
          "$@"
        )

        # Copy OVMF_VARS for this VM instance (must be writable)
        if [ ! -f ./OVMF_VARS.fd ]; then
          cp ${pkgs.OVMF.fd}/FV/OVMF_VARS.fd ./OVMF_VARS.fd
          chmod +w ./OVMF_VARS.fd
        fi

        echo "============================================"
        echo "Starting Windows VM Installation"
        echo "============================================"
        echo "Windows ISO: $WINDOWS_ISO"
        echo "VirtIO ISO: ''${VIRTIO_ISO:-Not provided}"
        echo "Disk Image: $DISK_IMAGE"
        echo ""
        echo "Network:"
        echo "  SSH: localhost:${toString sshPort}"
        echo "  RDP: localhost:${toString rdpPort}"
        echo "  VNC: localhost:${toString vncPort}"
        echo ""
        echo "Credentials (after installation):"
        echo "  Username: ${username}"
        echo "  Password: ${password}"
        echo "============================================"

        exec ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 "''${QEMU_ARGS[@]}"
      '';

      # Run script for booting an already-installed Windows VM
      runInstalledScript = pkgs.writeShellScriptBin "run-windows-vm" ''
        #!/usr/bin/env bash
        set -e

        DISK_IMAGE="''${DISK_IMAGE:-./windows.qcow2}"

        if [ ! -f "$DISK_IMAGE" ]; then
          echo "Error: Disk image not found: $DISK_IMAGE"
          echo "Run the installation first, or set DISK_IMAGE to the correct path."
          exit 1
        fi

        # Copy OVMF_VARS if not present
        if [ ! -f ./OVMF_VARS.fd ]; then
          cp ${pkgs.OVMF.fd}/FV/OVMF_VARS.fd ./OVMF_VARS.fd
          chmod +w ./OVMF_VARS.fd
        fi

        # Check for KVM support
        if [ ! -r /dev/kvm ]; then
          echo "Warning: KVM not available. VM will run slowly."
          KVM_FLAG=""
        else
          KVM_FLAG="-enable-kvm"
        fi

        QEMU_ARGS=(
          $KVM_FLAG
          -m ${toString memoryMB}
          -cpu host
          -smp ${toString cpuCores}
          -machine q35,accel=kvm

          -drive if=pflash,format=raw,readonly=on,file=${pkgs.OVMF.fd}/FV/OVMF_CODE.fd
          -drive if=pflash,format=raw,file=./OVMF_VARS.fd

          -drive file="$DISK_IMAGE",if=virtio,format=qcow2,cache=writeback

          -netdev user,id=net0,hostfwd=tcp:127.0.0.1:${toString sshPort}-:22,hostfwd=tcp:127.0.0.1:${toString rdpPort}-:3389
          -device virtio-net-pci,netdev=net0

          -device virtio-vga
          -device usb-ehci
          -device usb-kbd
          -device usb-tablet

          -vnc 0.0.0.0:${toString vncDisplay}
          -monitor unix:qemu-monitor-socket,server,nowait

          "$@"
        )

        echo "Starting Windows VM..."
        echo "  SSH: localhost:${toString sshPort}"
        echo "  RDP: localhost:${toString rdpPort}"
        echo "  VNC: localhost:${toString vncPort}"
        echo "  Username: ${username}"

        exec ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 "''${QEMU_ARGS[@]}"
      '';

    in
    pkgs.symlinkJoin {
      inherit name;
      paths = [
        runScript
        runInstalledScript
      ];
      passthru = {
        inherit
          autounattendXml
          autounattendMedia
          runScript
          runInstalledScript
          sshPort
          rdpPort
          vncPort
          username
          password
          computerName
          ;
      };

      meta = {
        description = "Windows VM installation package for ${computerName}";
        homepage = "https://github.com/blocksense/agent-harbor";
        platforms = [ "x86_64-linux" ];
      };
    };

  # Create a run script for Windows VM health check
  #
  # This function creates a test script that verifies a Windows VM can boot
  # and respond to SSH health checks. It's used to verify that the unattended
  # installation completed successfully.
  #
  # Parameters:
  #   sshPort: SSH port (default: 2223)
  #   username: SSH username (default: "admin")
  #   password: SSH password (default: "admin")
  #   bootTimeoutSeconds: Maximum time to wait for SSH (default: 300)
  #   sshRetries: Number of SSH connection retries (default: 50)
  #   sshRetryDelay: Seconds between SSH retries (default: 6)
  #
  # Returns: A derivation containing the health check script
  makeWindowsHealthCheck =
    {
      sshPort ? 2223,
      username ? "admin",
      password ? "admin",
      bootTimeoutSeconds ? 300,
      sshRetries ? 50,
      sshRetryDelay ? 6,
    }:
    pkgs.writeShellScriptBin "check-windows-vm-health" ''
      #!/usr/bin/env bash
      set -e

      SSH_PORT="''${SSH_PORT:-${toString sshPort}}"
      USERNAME="''${USERNAME:-${username}}"
      PASSWORD="''${PASSWORD:-${password}}"
      BOOT_TIMEOUT="${toString bootTimeoutSeconds}"
      SSH_RETRIES="${toString sshRetries}"
      SSH_RETRY_DELAY="${toString sshRetryDelay}"

      RED='\033[0;31m'
      GREEN='\033[0;32m'
      YELLOW='\033[1;33m'
      NC='\033[0m'

      log_info() { echo -e "''${GREEN}[INFO]''${NC} $1"; }
      log_warn() { echo -e "''${YELLOW}[WARN]''${NC} $1"; }
      log_error() { echo -e "''${RED}[ERROR]''${NC} $1"; }

      log_info "============================================"
      log_info "Windows VM Health Check"
      log_info "============================================"
      log_info "SSH Port: $SSH_PORT"
      log_info "Username: $USERNAME"
      log_info "Timeout: $BOOT_TIMEOUT seconds"
      log_info "============================================"

      SSH_READY=false
      START_TIME=$(date +%s)

      for i in $(seq 1 "$SSH_RETRIES"); do
        CURRENT_TIME=$(date +%s)
        ELAPSED=$((CURRENT_TIME - START_TIME))

        if [ "$ELAPSED" -ge "$BOOT_TIMEOUT" ]; then
          log_error "Boot timeout exceeded ($BOOT_TIMEOUT seconds)"
          exit 1
        fi

        log_info "SSH probe attempt $i/$SSH_RETRIES (elapsed: ''${ELAPSED}s)..."

        # Try ssh-keyscan to check if SSH is listening
        if ${pkgs.openssh}/bin/ssh-keyscan -p "$SSH_PORT" 127.0.0.1 2>/dev/null | grep -q "ssh-"; then
          log_info "SSH is listening, attempting connection..."

          # Try actual SSH connection
          if ${pkgs.sshpass}/bin/sshpass -p "$PASSWORD" ${pkgs.openssh}/bin/ssh \
            -o StrictHostKeyChecking=no \
            -o UserKnownHostsFile=/dev/null \
            -o ConnectTimeout=10 \
            -p "$SSH_PORT" \
            "$USERNAME@127.0.0.1" \
            "echo 'SSH connection successful'" 2>/dev/null; then
            SSH_READY=true
            break
          fi
        fi

        sleep "$SSH_RETRY_DELAY"
      done

      if [ "$SSH_READY" != "true" ]; then
        log_error "Failed to establish SSH connection within timeout"
        exit 1
      fi

      log_info "============================================"
      log_info "SSH connection established!"
      log_info "============================================"

      # Run health check command (get Windows version)
      log_info "Running health check: systeminfo"

      SYSINFO_OUTPUT=$(${pkgs.sshpass}/bin/sshpass -p "$PASSWORD" ${pkgs.openssh}/bin/ssh \
        -o StrictHostKeyChecking=no \
        -o UserKnownHostsFile=/dev/null \
        -p "$SSH_PORT" \
        "$USERNAME@127.0.0.1" \
        'powershell -Command "[System.Environment]::OSVersion.VersionString"' 2>/dev/null)

      if [ -z "$SYSINFO_OUTPUT" ]; then
        log_error "Health check command returned empty output"
        exit 1
      fi

      log_info "Windows version information:"
      echo "$SYSINFO_OUTPUT"

      if echo "$SYSINFO_OUTPUT" | grep -qi "Windows"; then
        log_info "Health check passed: Windows is responding correctly"
      else
        log_error "Health check failed: unexpected output"
        exit 1
      fi

      log_info "============================================"
      log_info "HEALTH CHECK PASSED"
      log_info "============================================"
    '';
}
