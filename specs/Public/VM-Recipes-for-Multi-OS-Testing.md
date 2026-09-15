# VM Recipes for Multi-OS Testing — Detailed Implementation Plan

## Executive Summary

This document outlines a comprehensive plan for creating Nix-based VM recipes to enable local and CI testing of the agent-harbor multi-OS fleet functionality. The plan synthesizes insights from three prior art projects:

1. **User's `~/dotfiles/windows-vm.nix`**: NixVirt-based declarative libvirt/QEMU configuration
2. **NixThePlanet**: Fully automated macOS VM installation using expect/tesseract OCR
3. **quickemu**: Bash-based wrapper for easy multi-OS VM creation with optimal QEMU flags

## 2026-05-31 Update — Scope split: three audiences and a Tart-based macOS-on-macOS path

This document was written assuming a single Nix-centric VM-recipes pipeline. Subsequent work (see [Tart-Based-macOS-VM-Provisioning.md](../Research/Tart-Based-macOS-VM-Provisioning.md)) identified that VM provisioning in this project serves three distinct audiences, and the macOS-on-macOS-host case is better served by [Tart](https://tart.run) than by extending the OCR/NixThePlanet pipeline.

**Three audiences:**

- **Audience 1 — reprobuild driver validation** (the user's personal need). Disposable macOS guests on a Mac host. Tool: Tart.
- **Audience 2 — Agent Harbor production users**. End users install AH via `curl | sh` and expect VM spawning to work without Nix. Tools: Tart on Mac hosts, libvirt/QEMU on Linux hosts, Hyper-V on Windows hosts — all installable via the host's native package manager, no Nix.
- **Audience 3 — Nix-managed desktop users**. Long-lived performance-tuned guests with CPU pinning, hugepages, GPU passthrough. Tool: `metacraft-labs/devops-modules/modules/virtualisation/desktop-vms.nix` libvirt module.

**Scope of the recipes documented in _this_ file** (post-2026-05-31): primarily Audience 3, plus the macOS-on-Linux-host CI case (which still needs the OCR/OpenCore path because Apple Virtualization.framework requires an Apple Silicon host). The macOS-on-macOS-host pipeline is _not_ in this document — it is tracked in [Multi-OS-VM-Automation-Campaign.milestones.org](./Multi-OS-VM-Automation-Campaign.milestones.org) (M8–M9), which uses Tart's CLI + a fork of [cirruslabs/macos-image-templates](https://github.com/cirruslabs/macos-image-templates) and has _no_ Nix surface for the end user.

**What stays valid in this file:** the Ubuntu/Linux recipes (Audience 2 + 3), the Windows recipes (Audience 2 + 3 — libvirt-backed in NixOS, also consumable without Nix on other hosts via Hyper-V/QEMU directly), and the macOS-on-Linux-host recipes (NixThePlanet/Apple-Vision-OCR — Audience 2 CI runners with Linux executors).

**What is reframed:** the macOS-on-macOS-host sections below describe a _Linux-host_ pipeline that does not run on Apple Silicon. They are not the recommended path for Audience 1 or for Audience 2 users on Mac hosts. See the Tart research doc for the recommended path.

## Requirements Analysis

### Prepared Guest Artifacts and Test Pools

Container-backed and VM-backed tests use prepared guest artifacts, not one-off
operating-system provisioning inside the test body. Docker tests start from
maintained base images. Incus tests start from maintained images or snapshots.
VM tests lease prepared VMs with maintained base snapshots. Each base artifact
contains the operating system, remote access where needed, package-manager
tooling, compiler and runtime dependencies, guest tools, and the Agent Harbor
development prerequisites required by the tests that target that platform.

The test harness acquires a slot or exclusive lease for a guest whose labels
match the requested operating system, architecture, package family, and
capabilities. If all matching mutable guests are busy, the test waits instead
of starting a concurrent run on an in-use Incus container or VM. A host may
expose multiple guests with the same labels to increase parallelism. Docker
base images can usually support multiple fresh containers concurrently, but the
same pool abstraction still records resource limits and run ownership.

The required lifecycle is:

1. Acquire a slot or lease and record the owner, run id, guest id, base artifact
   id, lease start time, and heartbeat.
2. Start from the base artifact: launch a fresh Docker container, clone or
   restore an Incus guest, or restore a VM to its base snapshot.
3. Boot or start the guest and wait for the remote execution health check.
4. Run the test workload.
5. Collect logs and evidence.
6. Destroy the disposable container or stop and restore the mutable Incus/VM
   guest to the base artifact.
7. Release the slot only after cleanup succeeds. Failed cleanup marks the guest
   quarantined for manual repair.

Base image and snapshot construction is a separate recipe with its own
validation. It is maintained over time as system packages, language runtimes,
package managers, installer tooling, and the Agent Harbor development
environment evolve.

### From Multi-OS Testing Specs

**M5 Milestone Requirements** (`Multi-OS-Testing.status.md:139-147`):

- Crate `ah-harness-vm` with profiles for macOS/Windows/Lima followers
- Host-key and path mapping configurations
- Cross-OS scenario testing: macOS + Windows + Linux followers
- SSH over HTTP CONNECT relay verification
- Host-key mismatch and token expiry testing

**M8 Requirements** (`Multi-OS-Testing.status.md:169-178`):

- Real SSH + Mutagen sync integration
- Path mapping across OSes (Linux: `/workspaces/proj`, macOS: `/Volumes/ah-overlays/proj`, Windows: `S:\`)
- FsSnapshot fence integration

### VM Orchestration Requirements (`VM-Orchestration/VM-Orchestration-Overview.md`)

- Standard Agent Harbor installation on any Linux distro
- ZFS/Btrfs support for filesystem snapshots inside VMs
- SSH access via HTTP CONNECT
- Remote provisioning via `ah executor provision`
- Optional pre-built ZFS-enabled images (Alpine, Ubuntu)

## Architecture Overview

```
┌─────────────────────────────────────────────────────────────┐
│                  Nix Flake for VM Recipes                   │
│                 (fleets/nix/vm-recipes/)                    │
├─────────────────────────────────────────────────────────────┤
│                                                               │
│  ┌───────────────┐  ┌───────────────┐  ┌───────────────┐   │
│  │ makeDarwinVM  │  │ makeWindowsVM │  │ makeLinuxVM   │   │
│  │  (macOS)      │  │  (Win 10/11)  │  │ (Ubuntu/Alpine)│  │
│  └───────┬───────┘  └───────┬───────┘  └───────┬───────┘   │
│          │                  │                  │            │
│          └──────────────────┴──────────────────┘            │
│                            │                                │
│                 ┌──────────▼──────────┐                     │
│                 │  Common VM Builder  │                     │
│                 │   Infrastructure    │                     │
│                 └─────────────────────┘                     │
│                   • Base image fetch/build                  │
│                   • QEMU configuration                      │
│                   • SSH setup & keys                        │
│                   • Mutagen pre-config                      │
│                   • ah-followerd install                    │
│                   • Cloud-init/kickstart                    │
└─────────────────────────────────────────────────────────────┘
                            │
            ┌───────────────┴───────────────┐
            │                               │
┌───────────▼────────┐         ┌───────────▼────────┐
│  Local Dev Usage   │         │    CI/CD Usage     │
│                    │         │                    │
│ • nix run          │         │ • Cached images    │
│ • Interactive dev  │         │ • Parallel tests   │
│ • Quick iteration  │         │ • Headless mode    │
└────────────────────┘         └────────────────────┘
```

## Prior Art Analysis

### 1. ~/dotfiles/windows-vm.nix ✅ (NixVirt + libvirt)

**Strengths**:

- ✅ Declarative domain configuration via NixVirt
- ✅ Integration with systemd service management
- ✅ Advanced features: VirtIO-FS, TPM 2.0, SPICE, hugepages
- ✅ Active/inactive domain control
- ✅ NixOS-native integration

**Weaknesses**:

- ❌ Manual Windows ISO download required (`windowsIsoPath = "/home/zahary/.quickemu/windows-11.iso"`)
- ❌ No automated installation (user must click through installer)
- ❌ Not suitable for CI without VNC automation
- ❌ Linux-host only (libvirt daemon requirement)

**Applicability**:

- 🎯 **Best for**: Production Windows follower VMs on Linux hosts
- 🎯 **Use case**: Long-lived Windows development environments
- ⚠️ **Not suitable**: CI automated testing (requires manual setup)

### 2. NixThePlanet (Automated macOS/DOS/Windows Installation)

**Strengths**:

- ✅ **Fully automated** macOS Ventura installation (40-50 min build time)
- ✅ Uses expect + tesseract OCR for UI automation
- ✅ Deterministic builds (runs 10x in CI for validation)
- ✅ Pure Nix derivations (no manual steps)
- ✅ NixOS module for service management
- ✅ Configurable disk size via `diskSizeBytes` parameter
- ✅ SSH auto-configured with known credentials (admin:admin)

**Weaknesses**:

- ❌ macOS only supports x86_64 (no ARM support: `packages.aarch64-linux.macos-ventura-image = throw`)
- ❌ Heavy build dependencies (tesseract, vncdo, expect, OCR processing)
- ❌ Long build times (40-50 min for macOS)
- ❌ Brittle to macOS UI changes (OCR text matching)
- ❌ Needs Board ID tracking for macOS BaseSystem fetches (Apple changes compatibility)
- ❌ Relies on external OSX-KVM qcow2 images not yet reproducible

**Applicability**:

- 🎯 **Best for**: CI/CD macOS follower image creation
- 🎯 **Use case**: Reproducible macOS VMs for automated testing
- ⚠️ **Challenge**: Maintenance burden when macOS UI changes

**Key Techniques to Adopt**:

```nix
# 1. Automated UI interaction via expect
expectScript = writeScript "expect.sh" ''
  #!${expect}/bin/expect -f
  spawn ${tesseractScript}
  expect "Continue"
  exec ${qemuSendKeys} "\\<shift-meta_l-t>"
  expect "Terminal"
  exec ${qemuSendKeys} "sh /Volumes/run_offline/run_offline.sh<kp_enter>"
  # ... more automation
'';

# 2. Tesseract OCR for screen state detection
tesseractScript = writeShellScript "tesseractScript" ''
  while true; do
    ${vncdo}/bin/vncdo -s 127.0.0.1::5901 rcapture cap.png 0 0 1920 1080
    NEW_TEXT="$(${tesseract}/bin/tesseract cap.png stdout 2>/dev/null)"
    if [ "$TEXT" != "$NEW_TEXT" ]; then
      echo "$NEW_TEXT"
      TEXT="$NEW_TEXT"
    fi
  done
'';

# 3. Two-stage installation pattern
# Stage 1: Install from InstallAssistant to hard drive
sh ./OpenCore-Boot.sh &
${expectScript} &
wait $openCoreBootPID

# Stage 2: Boot from installed disk for final setup
sh ./OpenCore-Boot2.sh &
${powerOffWrapper}
```

### 3. quickemu (Bash Wrapper for QEMU)

**Strengths**:

- ✅ Supports 1000+ OS editions (Linux, macOS, Windows, BSD, etc.)
- ✅ `quickget` auto-downloads upstream ISOs with checksums
- ✅ Optimal QEMU flags per OS (VirtIO, SPICE, SecureBoot, TPM 2.0)
- ✅ Simple bash scripts (no complex build system)
- ✅ Works on Linux and macOS hosts
- ✅ Great for manual/interactive testing
- ✅ Good documentation and community support

**Weaknesses**:

- ❌ **Not declarative** (stateful bash scripts with `.conf` files)
- ❌ Requires manual `quickget nixos unstable minimal` + `quickemu --vm nixos-unstable-minimal.conf`
- ❌ Hard to integrate into Nix builds (impure, relies on $HOME state)
- ❌ No automated post-install configuration
- ❌ Not suitable for CI reproducibility

**Applicability**:

- 🎯 **Best for**: Local developer quick testing
- 🎯 **Use case**: "I need a Windows 11 VM right now"
- ⚠️ **Not suitable**: CI pipelines, reproducible builds

**Key Features to Adopt**:

```bash
# Auto-download with checksum validation
quickget ubuntu 22.04  # Downloads ISO, creates .conf

# Optimized QEMU flags per OS
# - VirtIO-webdavd file sharing (Linux/Windows)
# - VirtIO-9p (Linux/macOS)
# - SPICE with clipboard sharing
# - TPM 2.0 for Windows 11
# - Automatic SSH port forwarding
```

## Recommended Hybrid Approach

Synthesize the best of all three:

| Component              | Inspiration          | Reason                                         |
| ---------------------- | -------------------- | ---------------------------------------------- |
| **Image building**     | NixThePlanet         | Automated, deterministic, CI-friendly          |
| **Runtime management** | NixVirt (~/dotfiles) | Declarative, systemd integration, NixOS-native |
| **ISO fetching**       | quickemu             | Auto-download with checksums, wide OS support  |
| **QEMU configuration** | quickemu + NixVirt   | Optimized flags + declarative structure        |

---

## Detailed Implementation Plan

### Phase 1: Infrastructure Setup (1-2 weeks)

#### 1.1 Create Nix Flake Module Structure

```
fleets/nix/vm-recipes/
├── flake.nix                    # Main flake exposing builders
├── default.nix                  # Overlay for nixpkgs
├── lib/
│   ├── common.nix               # Shared VM utilities
│   ├── iso-fetchers.nix         # Auto-download ISOs (quickemu-inspired)
│   ├── qemu-config.nix          # Optimal QEMU flags per OS
│   └── ssh-setup.nix            # SSH key injection, port forwarding
├── builders/
│   ├── darwin/
│   │   ├── default.nix          # makeDarwinVM function
│   │   ├── ventura.nix          # macOS 13 Ventura
│   │   ├── sonoma.nix           # macOS 14 Sonoma
│   │   ├── expect-automation.nix # OCR + expect scripts
│   │   └── opencore-boot.nix    # OpenCore bootstrap (OSX-KVM)
│   ├── windows/
│   │   ├── default.nix          # makeWindowsVM function
│   │   ├── win11.nix            # Windows 11 with TPM 2.0
│   │   ├── win10.nix            # Windows 10
│   │   ├── server2022.nix       # Windows Server 2022
│   │   ├── unattended.nix       # Automated install via autounattend.xml
│   │   └── virtio-drivers.nix   # VirtIO driver injection
│   └── linux/
│       ├── default.nix          # makeLinuxVM function
│       ├── ubuntu.nix           # Ubuntu LTS (Lima-compatible)
│       ├── alpine.nix           # Alpine + Nix
│       ├── nixos.nix            # NixOS (for reference/testing)
│       └── cloud-init.nix       # Cloud-init automation
└── profiles/
    ├── follower-base.nix        # Common follower setup
    ├── ssh-connect.nix          # HTTP CONNECT SSH config
    ├── mutagen-ready.nix        # Mutagen sync prerequisites
    └── ah-tools.nix             # ah-followerd + dependencies
```

**Deliverable**: `fleets/nix/vm-recipes/flake.nix` with structure:

```nix
{
  outputs = { self, nixpkgs, ... }: {
    lib = {
      makeDarwinVM = { ... };
      makeWindowsVM = { ... };
      makeLinuxVM = { ... };
    };

    packages.x86_64-linux = {
      macos-ventura-follower = self.lib.makeDarwinVM { release = "ventura"; };
      windows-11-follower = self.lib.makeWindowsVM { edition = "11"; };
      ubuntu-lts-follower = self.lib.makeLinuxVM { distro = "ubuntu"; release = "24.04"; };
      alpine-nix-follower = self.lib.makeLinuxVM { distro = "alpine"; withNix = true; };
    };

    nixosModules = {
      vm-fleet-manager = ./modules/fleet-manager.nix;  # Manages multiple VMs
    };

    checks.x86_64-linux = {
      macos-boots = ...;  # Boot test
      windows-ssh = ...;  # SSH connectivity test
      cross-os-fleet = ...;  # M5 verification
    };
  };
}
```

#### 1.2 Implement ISO Fetcher Library (quickemu-inspired)

File: `lib/iso-fetchers.nix`

```nix
{ lib, fetchurl }:

{
  # Fetches macOS BaseSystem using technique from NixThePlanet
  fetchMacOSBaseSystem = { release ? "ventura" }:
    let
      releases = {
        ventura = {
          url = "https://swcdn.apple.com/content/downloads/08/22/072-83845-A_XJNKWES8K3/95bsibbbgdt0eyfr278z60061tw15x7g40/InstallAssistant.pkg";
          sha256 = "sha256-iw7unRm3iKcwVbpJbQ740Fsg6rVAR88fDGXuB01zS9g=";
        };
        sonoma = {
          # ... add Sonoma details
        };
      };
    in fetchurl releases.${release};

  # Fetches Windows ISOs (requires manual download for licensing)
  # Provides instructions if not cached
  fetchWindowsISO = { edition ? "11" }:
    let
      isoPath = builtins.getEnv "AGENT_HARBOR_WIN11_ISO";
    in
      if isoPath != "" then isoPath
      else throw ''
        Windows ISO not found. Please:
        1. Download from https://www.microsoft.com/software-download/windows11
        2. Set: export AGENT_HARBOR_WIN11_ISO=/path/to/Win11.iso
        3. Or add to flakes/nix/vm-recipes/iso-cache/windows-11.iso
      '';

  # Fetches Ubuntu cloud images (official cloud-init ready images)
  fetchUbuntuCloudImage = { release ? "24.04" }:
    fetchurl {
      url = "https://cloud-images.ubuntu.com/releases/${release}/release/ubuntu-${release}-server-cloudimg-amd64.img";
      # Checksums updated per release
      sha256 = lib.fakeSha256;  # Replace with actual
    };

  # Fetches Alpine virt images
  fetchAlpineImage = { version ? "3.19" }:
    fetchurl {
      url = "https://dl-cdn.alpinelinux.org/alpine/v${lib.versions.majorMinor version}/releases/x86_64/alpine-virt-${version}.0-x86_64.iso";
      sha256 = lib.fakeSha256;  # Replace with actual
    };
}
```

**Key Decision**: Cache ISOs in binary cache (Cachix) to avoid re-downloads in CI.

#### 1.3 QEMU Configuration Library

File: `lib/qemu-config.nix`

```nix
{ lib, qemu_kvm }:

{
  # Generates optimal QEMU flags per OS
  generateQemuArgs = { os, memory ? "8G", cpus ? 4, extraArgs ? [] }:
    let
      common = [
        "-enable-kvm"
        "-cpu" "host"
        "-smp" "${toString cpus}"
        "-m" "${memory}"
      ];

      osSpecific = {
        darwin = [
          # macOS requires specific CPU flags
          "-cpu" "Penryn,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,+ssse3,+sse4.2,+popcnt,+avx,+aes,+xsave,+xsaveopt,check"
          "-machine" "q35"
          "-device" "isa-applesmc,osk=..." # OSK key
          "-smbios" "type=2"
          "-device" "ich9-intel-hda" "-device" "hda-duplex"
        ];

        windows = [
          "-machine" "q35"
          "-cpu" "host,hv_relaxed,hv_spinlocks=0x1fff,hv_vapic,hv_time"
          "-device" "qemu-xhci,id=xhci"
          # TPM 2.0 for Windows 11
          "-chardev" "socket,id=chrtpm,path=/tmp/tpm-sock"
          "-tpmdev" "emulator,id=tpm0,chardev=chrtpm"
          "-device" "tpm-tis,tpmdev=tpm0"
        ];

        linux = [
          "-machine" "type=q35,accel=kvm"
          # VirtIO for maximum performance
          "-device" "virtio-net-pci,netdev=net0"
          "-device" "virtio-scsi-pci,id=scsi0"
        ];
      };
    in common ++ (osSpecific.${os} or []) ++ extraArgs;

  # Network configuration with user-mode networking + SSH forwarding
  mkNetworkConfig = { sshPort ? 2222 }: [
    "-netdev" "user,id=net0,hostfwd=tcp::${toString sshPort}-:22"
    "-device" "virtio-net-pci,netdev=net0"
  ];

  # Shared folder configuration (VirtIO-FS)
  mkSharedFolder = { hostPath, guestTag }: [
    "-object" "memory-backend-memfd,id=mem,size=8G,share=on"
    "-numa" "node,memdev=mem"
    "-chardev" "socket,id=char0,path=/tmp/vhostqemu"
    "-device" "vhost-user-fs-pci,queue-size=1024,chardev=char0,tag=${guestTag}"
  ];
}
```

---

### Phase 2: macOS VM Builder (2-3 weeks)

**Goal**: Automated macOS Ventura VM creation for M5 testing.

#### 2.1 Base macOS Builder (NixThePlanet-inspired)

File: `builders/darwin/default.nix`

```nix
{ lib, stdenv, fetchurl, qemu_kvm, expect, tesseract, vncdo, python311, dmg2img, cdrkit, socat, openssh, sshpass, osx-kvm }:

{ release ? "ventura"
, diskSizeBytes ? 60000000000  # 60 GB
, sshPort ? 2222
, enableVNC ? true
, vncPort ? 5901
, postInstall ? ""  # Additional setup commands
}:

let
  isoFetchers = import ../../lib/iso-fetchers.nix { inherit lib fetchurl; };
  qemuConfig = import ../../lib/qemu-config.nix { inherit lib qemu_kvm; };

  installAssistant = isoFetchers.fetchMacOSBaseSystem { inherit release; };

  # Expect automation scripts (adapted from NixThePlanet)
  expectScript = import ./expect-automation.nix {
    inherit expect tesseract vncdo socat;
    inherit release sshPort;
  };

  # Build the VM image
  vmImage = stdenv.mkDerivation {
    name = "macos-${release}-follower";

    buildInputs = [ qemu_kvm expect tesseract vncdo ];

    # Impure for now (downloads macOS)
    # TODO: Move to FOD (fixed-output derivation) with known hash
    __impure = false;

    buildPhase = ''
      # Stage 1: Install macOS to virtual disk
      qemu-img create -f qcow2 mac_hdd.qcow2 ${toString diskSizeBytes}

      ${qemu_kvm}/bin/qemu-system-x86_64 \
        ${lib.concatStringsSep " " (qemuConfig.generateQemuArgs { os = "darwin"; })} \
        -drive file=mac_hdd.qcow2,if=virtio \
        -cdrom ${installAssistant} \
        -vnc :1 \
        -monitor unix:qemu-monitor-socket,server,nowait &

      # Run expect automation
      ${expectScript}/bin/install-macos &

      wait

      # Stage 2: Post-install configuration
      ${postInstallScript}
    '';

    installPhase = ''
      mkdir -p $out
      mv mac_hdd.qcow2 $out/disk.qcow2

      # Generate run script for local testing
      cat > $out/bin/run-vm <<EOF
      #!${stdenv.shell}
      ${qemu_kvm}/bin/qemu-system-x86_64 \\
        ${lib.concatStringsSep " \\\n  " (qemuConfig.generateQemuArgs { os = "darwin"; })} \\
        -drive file=$out/disk.qcow2,if=virtio \\
        -netdev user,id=net0,hostfwd=tcp::${toString sshPort}-:22 \\
        "\$@"
      EOF
      chmod +x $out/bin/run-vm
    '';

    passthru = {
      inherit release sshPort;
      osType = "darwin";
    };
  };
in
  vmImage
```

#### 2.2 Follower-Specific Profile

File: `profiles/follower-base.nix`

```nix
{ vmImage, release, ... }:

# Post-install script that runs via SSH after macOS boots
let
  followerSetup = writeScript "setup-follower.sh" ''
    #!/bin/bash
    set -e

    # Install Homebrew (for package management)
    /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"

    # Install Nix
    sh <(curl -L https://nixos.org/nix/install) --daemon

    # Install ah-followerd via Nix
    nix profile install github:blocksense/agent-harbor#ah-followerd

    # Configure SSH key for fleet
    mkdir -p ~/.ssh
    cat >> ~/.ssh/authorized_keys <<EOF
    ssh-ed25519 AAAAC3Nza...FLEET_KEY_HERE... fleet-coordinator@agent-harbor
    EOF

    # Disable password auth, enable key-only
    sudo sed -i '' 's/#PasswordAuthentication yes/PasswordAuthentication no/' /etc/ssh/sshd_config
    sudo launchctl unload /System/Library/LaunchDaemons/ssh.plist
    sudo launchctl load -w /System/Library/LaunchDaemons/ssh.plist

    # Set up path mapping for Mutagen
    # macOS followers will use /Volumes/ah-workspace
    sudo mkdir -p /Volumes/ah-workspace
    sudo chown admin:staff /Volumes/ah-workspace

    # Pre-install Mutagen agent
    brew install mutagen-io/mutagen/mutagen
  '';
in
{
  postInstall = ''
    # Wait for SSH to be available
    while ! ssh -o StrictHostKeyChecking=no -p ${toString sshPort} admin@127.0.0.1 echo ready; do
      sleep 5
    done

    # Upload and run setup script
    scp -P ${toString sshPort} ${followerSetup} admin@127.0.0.1:/tmp/setup.sh
    ssh -p ${toString sshPort} admin@127.0.0.1 'bash /tmp/setup.sh'
  '';
}
```

#### 2.3 Verification Tests

File: `builders/darwin/tests.nix`

```nix
{ nixosTest, makeDarwinVM }:

nixosTest {
  name = "macos-ventura-follower-boot";

  nodes.host = { pkgs, ... }: {
    virtualisation.libvirtd.enable = true;
  };

  testScript = ''
    start_all()

    # Boot the macOS VM
    host.succeed("${makeDarwinVM { release = "ventura"; }}/bin/run-vm -daemonize")

    # Wait for SSH
    host.wait_for_open_port(2222)

    # Verify SSH connectivity
    host.succeed("ssh -o StrictHostKeyChecking=no -p 2222 admin@localhost uname -a | grep Darwin")

    # Verify ah-followerd is installed
    host.succeed("ssh -p 2222 admin@localhost 'which ah-followerd'")

    # Verify Mutagen is installed
    host.succeed("ssh -p 2222 admin@localhost 'which mutagen'")
  '';
}
```

---

### Phase 3: Windows VM Builder (2-3 weeks)

**Goal**: Automated Windows 11 VM with unattended installation.

#### 3.1 Unattended Installation (autounattend.xml)

File: `builders/windows/unattended.nix`

```nix
{ lib, writeText }:

{ edition ? "11"
, username ? "agent"
, password ? "AgentHarbor123!"
, sshPort ? 2223
, enableRDP ? false
}:

# Generate autounattend.xml for automated Windows installation
writeText "autounattend.xml" ''
  <?xml version="1.0" encoding="utf-8"?>
  <unattend xmlns="urn:schemas-microsoft-com:unattend">
    <!-- Windows 11 requires TPM 2.0 + SecureBoot -->
    <settings pass="windowsPE">
      <component name="Microsoft-Windows-Setup">
        <DiskConfiguration>
          <Disk wcm:action="add">
            <CreatePartitions>
              <CreatePartition wcm:action="add">
                <Order>1</Order>
                <Size>100</Size>
                <Type>EFI</Type>
              </CreatePartition>
              <CreatePartition wcm:action="add">
                <Order>2</Order>
                <Extend>true</Extend>
                <Type>Primary</Type>
              </CreatePartition>
            </CreatePartitions>
          </Disk>
        </DiskConfiguration>

        <UserData>
          <AcceptEula>true</AcceptEula>
          <ProductKey>
            <Key></Key>  <!-- Use trial key or KMS -->
            <WillShowUI>Never</WillShowUI>
          </ProductKey>
        </UserData>

        <ImageInstall>
          <OSImage>
            <InstallFrom>
              <MetaData wcm:action="add">
                <Key>/IMAGE/NAME</Key>
                <Value>Windows 11 Pro</Value>
              </MetaData>
            </InstallFrom>
          </OSImage>
        </ImageInstall>
      </component>
    </settings>

    <settings pass="specialize">
      <component name="Microsoft-Windows-Shell-Setup">
        <ComputerName>win11-follower</ComputerName>
        <RegisteredOwner>Agent Harbor</RegisteredOwner>
      </component>
    </settings>

    <settings pass="oobeSystem">
      <component name="Microsoft-Windows-Shell-Setup">
        <OOBE>
          <HideEULAPage>true</HideEULAPage>
          <SkipMachineOOBE>true</SkipMachineOOBE>
          <SkipUserOOBE>true</SkipUserOOBE>
        </OOBE>

        <UserAccounts>
          <LocalAccounts>
            <LocalAccount wcm:action="add">
              <Name>${username}</Name>
              <Password>
                <Value>${password}</Value>
                <PlainText>true</PlainText>
              </Password>
              <Group>Administrators</Group>
            </LocalAccount>
          </LocalAccounts>
        </UserAccounts>

        <!-- First logon commands: Install OpenSSH, VirtIO drivers, etc. -->
        <FirstLogonCommands>
          <SynchronousCommand wcm:action="add">
            <Order>1</Order>
            <Description>Install OpenSSH Server</Description>
            <CommandLine>powershell -Command "Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0"</CommandLine>
          </SynchronousCommand>

          <SynchronousCommand wcm:action="add">
            <Order>2</Order>
            <Description>Start SSH Service</Description>
            <CommandLine>powershell -Command "Start-Service sshd; Set-Service -Name sshd -StartupType 'Automatic'"</CommandLine>
          </SynchronousCommand>

          <SynchronousCommand wcm:action="add">
            <Order>3</Order>
            <Description>Setup SSH Keys</Description>
            <CommandLine>powershell -ExecutionPolicy Bypass -File E:\setup-ssh.ps1</CommandLine>
          </SynchronousCommand>

          <SynchronousCommand wcm:action="add">
            <Order>4</Order>
            <Description>Install Nix for Windows</Description>
            <CommandLine>powershell -ExecutionPolicy Bypass -File E:\install-nix.ps1</CommandLine>
          </SynchronousCommand>

          <SynchronousCommand wcm:action="add">
            <Order>5</Order>
            <Description>Install ah-followerd</Description>
            <CommandLine>powershell -Command "nix profile install github:blocksense/agent-harbor#ah-followerd"</CommandLine>
          </SynchronousCommand>
        </FirstLogonCommands>
      </component>
    </settings>
  </unattend>
''
```

#### 3.2 Windows VM Builder

File: `builders/windows/default.nix`

```nix
{ lib, stdenv, qemu_kvm, cdrkit, writeScript, writeText }:

{ edition ? "11"
, diskSizeBytes ? 50000000000  # 50 GB
, sshPort ? 2223
, username ? "agent"
, password ? "AgentHarbor123!"
}:

let
  isoFetchers = import ../../lib/iso-fetchers.nix { inherit lib; };
  qemuConfig = import ../../lib/qemu-config.nix { inherit lib qemu_kvm; };

  windowsISO = isoFetchers.fetchWindowsISO { inherit edition; };
  virtioISO = fetchurl {
    url = "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso";
    sha256 = "0ab4cn0zsp4j289gldqv1b5jcja9mbwgwf6lzap0qjbav1m1drmv";
  };

  unattendXML = import ./unattended.nix {
    inherit lib writeText;
    inherit edition username password sshPort;
  };

  # PowerShell scripts for first-boot setup
  setupSSHScript = writeText "setup-ssh.ps1" ''
    # Create .ssh directory
    New-Item -ItemType Directory -Force -Path "$env:USERPROFILE\.ssh"

    # Add fleet SSH key
    $authorizedKeys = @"
    ssh-ed25519 AAAAC3Nza...FLEET_KEY_HERE... fleet-coordinator@agent-harbor
    "@

    Set-Content -Path "$env:USERPROFILE\.ssh\authorized_keys" -Value $authorizedKeys

    # Configure SSH to use key-only auth
    $sshdConfig = "C:\ProgramData\ssh\sshd_config"
    Add-Content -Path $sshdConfig -Value "`nPasswordAuthentication no"
    Add-Content -Path $sshdConfig -Value "PubkeyAuthentication yes"

    Restart-Service sshd
  '';

  installNixScript = writeText "install-nix.ps1" ''
    # Install Nix for Windows (via WSL or native, depending on strategy)
    # Option 1: Native Nix (if available for Windows)
    # Option 2: WSL2 + Nix (fallback)

    # For now, use WSL2 approach
    wsl --install -d Ubuntu
    wsl -d Ubuntu -e sh -c "curl -L https://nixos.org/nix/install | sh"
  '';

  # Create setup ISO with autounattend.xml and scripts
  setupISO = stdenv.mkDerivation {
    name = "windows-setup.iso";
    buildInputs = [ cdrkit ];

    buildCommand = ''
      mkdir -p iso
      cp ${unattendXML} iso/autounattend.xml
      cp ${setupSSHScript} iso/setup-ssh.ps1
      cp ${installNixScript} iso/install-nix.ps1

      mkisofs -o $out \
        -iso-level 3 \
        -J -l -D -N \
        -joliet-long \
        -relaxed-filenames \
        iso/
    '';
  };

  vmImage = stdenv.mkDerivation {
    name = "windows-${edition}-follower";

    buildInputs = [ qemu_kvm ];

    buildPhase = ''
      # Create virtual disk
      qemu-img create -f qcow2 win${edition}.qcow2 ${toString diskSizeBytes}

      # Run installer with autounattend.xml
      ${qemu_kvm}/bin/qemu-system-x86_64 \
        ${lib.concatStringsSep " " (qemuConfig.generateQemuArgs { os = "windows"; memory = "8G"; })} \
        -drive file=win${edition}.qcow2,if=virtio \
        -drive file=${windowsISO},media=cdrom,index=0 \
        -drive file=${virtioISO},media=cdrom,index=1 \
        -drive file=${setupISO},media=cdrom,index=2 \
        -boot order=d \
        -vnc :2 \
        &

      # Wait for installation to complete (check for SSH availability)
      while ! nc -z localhost ${toString sshPort}; do
        echo "Waiting for Windows installation..."
        sleep 30
      done

      # Graceful shutdown
      echo "system_powerdown" | nc -U qemu-monitor-socket
      sleep 10
    '';

    installPhase = ''
      mkdir -p $out
      mv win${edition}.qcow2 $out/disk.qcow2

      # Generate run script
      cat > $out/bin/run-vm <<EOF
      #!${stdenv.shell}
      ${qemu_kvm}/bin/qemu-system-x86_64 \\
        ${lib.concatStringsSep " \\\n  " (qemuConfig.generateQemuArgs { os = "windows"; })} \\
        -drive file=$out/disk.qcow2,if=virtio \\
        -netdev user,id=net0,hostfwd=tcp::${toString sshPort}-:22 \\
        "\$@"
      EOF
      chmod +x $out/bin/run-vm
    '';
  };
in
  vmImage
```

---

### Phase 4: Linux VM Builder (1-2 weeks)

**Goal**: Fast Ubuntu/Alpine VMs using cloud-init.

#### 4.1 Cloud-Init Configuration

File: `builders/linux/cloud-init.nix`

```nix
{ lib, writeText }:

{ hostname ? "ubuntu-follower"
, username ? "agent"
, sshPort ? 2224
, withNix ? true
, filesystem ? "ext4"  # or "btrfs" for snapshots
}:

let
  cloudInitConfig = writeText "cloud-init-config.yaml" ''
    #cloud-config

    hostname: ${hostname}
    fqdn: ${hostname}.local

    users:
      - name: ${username}
        sudo: ALL=(ALL) NOPASSWD:ALL
        shell: /bin/bash
        ssh_authorized_keys:
          - ssh-ed25519 AAAAC3Nza...FLEET_KEY_HERE... fleet-coordinator@agent-harbor

    ssh_pwauth: false
    disable_root: true

    package_update: true
    package_upgrade: true

    packages:
      - openssh-server
      - curl
      - git
      - build-essential
      ${lib.optionalString (filesystem == "btrfs") "- btrfs-progs"}

    runcmd:
      # Install Nix
      ${lib.optionalString withNix ''
      - sh -c "curl -L https://nixos.org/nix/install | sh -s -- --daemon"
      - source /etc/profile.d/nix.sh
      ''}

      # Install ah-followerd
      ${lib.optionalString withNix ''
      - nix profile install github:blocksense/agent-harbor#ah-followerd
      ''}

      # Setup Mutagen prerequisites
      - mkdir -p /workspace
      - chown ${username}:${username} /workspace

      # Install Mutagen
      - |
        MUTAGEN_VERSION=0.17.0
        wget https://github.com/mutagen-io/mutagen/releases/download/v$MUTAGEN_VERSION/mutagen_linux_amd64_v$MUTAGEN_VERSION.tar.gz
        tar -xzf mutagen_linux_amd64_v$MUTAGEN_VERSION.tar.gz -C /usr/local/bin
        rm mutagen_linux_amd64_v$MUTAGEN_VERSION.tar.gz

      # Configure SSH
      - sed -i 's/#PasswordAuthentication yes/PasswordAuthentication no/' /etc/ssh/sshd_config
      - systemctl restart sshd

      # Signal completion
      - touch /var/lib/cloud/instance/boot-finished
  '';
in
  cloudInitConfig
```

#### 4.2 Linux VM Builder (Fast Path)

File: `builders/linux/default.nix`

```nix
{ lib, stdenv, qemu_kvm, cloud-utils, e2fsprogs }:

{ distro ? "ubuntu"
, release ? "24.04"
, diskSizeBytes ? 20000000000  # 20 GB
, sshPort ? 2224
, withNix ? true
, filesystem ? "btrfs"
}:

let
  isoFetchers = import ../../lib/iso-fetchers.nix { inherit lib; };
  qemuConfig = import ../../lib/qemu-config.nix { inherit lib qemu_kvm; };

  baseImage =
    if distro == "ubuntu" then isoFetchers.fetchUbuntuCloudImage { inherit release; }
    else if distro == "alpine" then isoFetchers.fetchAlpineImage { version = release; }
    else throw "Unsupported distro: ${distro}";

  cloudInitISO = import ./cloud-init.nix {
    inherit lib;
    inherit withNix filesystem;
    sshPort = sshPort;
  };

  vmImage = stdenv.mkDerivation {
    name = "${distro}-${release}-follower";

    buildInputs = [ qemu_kvm cloud-utils e2fsprogs ];

    buildPhase = ''
      # Resize base image to target size
      qemu-img create -f qcow2 -F qcow2 -b ${baseImage} disk.qcow2 ${toString diskSizeBytes}

      # First boot with cloud-init
      cloud-localds seed.iso ${cloudInitISO}

      ${qemu_kvm}/bin/qemu-system-x86_64 \
        ${lib.concatStringsSep " " (qemuConfig.generateQemuArgs { os = "linux"; memory = "4G"; })} \
        -drive file=disk.qcow2,if=virtio \
        -drive file=seed.iso,if=virtio,format=raw \
        -netdev user,id=net0,hostfwd=tcp::${toString sshPort}-:22 \
        -daemonize \
        -vnc :3

      # Wait for cloud-init to finish
      while ! ssh -o StrictHostKeyChecking=no -p ${toString sshPort} agent@localhost "[ -f /var/lib/cloud/instance/boot-finished ]"; do
        echo "Waiting for cloud-init..."
        sleep 10
      done

      # Shutdown
      ssh -p ${toString sshPort} agent@localhost "sudo poweroff"
      sleep 10
    '';

    installPhase = ''
      mkdir -p $out
      mv disk.qcow2 $out/disk.qcow2

      # Generate run script
      cat > $out/bin/run-vm <<EOF
      #!${stdenv.shell}
      ${qemu_kvm}/bin/qemu-system-x86_64 \\
        ${lib.concatStringsSep " \\\n  " (qemuConfig.generateQemuArgs { os = "linux"; })} \\
        -drive file=$out/disk.qcow2,if=virtio \\
        -netdev user,id=net0,hostfwd=tcp::${toString sshPort}-:22 \\
        "\$@"
      EOF
      chmod +x $out/bin/run-vm
    '';
  };
in
  vmImage
```

---

### Phase 5: `ah-harness-vm` Integration (1-2 weeks)

**Goal**: Integrate VM builders into test harness for M5 verification.

#### 5.1 VM Harness Crate

File: `crates/ah-harness-vm/src/lib.rs`

```rust
//! VM-based test harness for cross-platform multi-OS fleet testing.
//!
//! Manages lifecycle of macOS, Windows, and Linux VMs for M5 milestone verification.

use std::process::{Command, Child};
use std::path::PathBuf;
use std::net::TcpStream;
use std::time::Duration;

pub struct VMConfig {
    pub os_type: OSType,
    pub disk_image: PathBuf,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub ssh_key: PathBuf,
}

pub enum OSType {
    Darwin { release: String },
    Windows { edition: String },
    Linux { distro: String, release: String },
}

pub struct VMInstance {
    config: VMConfig,
    process: Option<Child>,
}

impl VMInstance {
    pub fn new(config: VMConfig) -> Self {
        VMInstance {
            config,
            process: None,
        }
    }

    /// Start the VM using Nix-built run script
    pub fn start(&mut self) -> Result<(), VMError> {
        let run_script = self.config.disk_image.parent()
            .ok_or(VMError::InvalidPath)?
            .join("bin/run-vm");

        let child = Command::new(&run_script)
            .arg("-daemonize")
            .spawn()?;

        self.process = Some(child);

        // Wait for SSH to be available
        self.wait_for_ssh(Duration::from_secs(300))?;

        Ok(())
    }

    fn wait_for_ssh(&self, timeout: Duration) -> Result<(), VMError> {
        let start = std::time::Instant::now();

        loop {
            if start.elapsed() > timeout {
                return Err(VMError::SSHTimeout);
            }

            if TcpStream::connect(format!("127.0.0.1:{}", self.config.ssh_port)).is_ok() {
                // Try actual SSH command
                let status = Command::new("ssh")
                    .args(&[
                        "-o", "StrictHostKeyChecking=no",
                        "-p", &self.config.ssh_port.to_string(),
                        "-i", &self.config.ssh_key.to_string_lossy(),
                        &format!("{}@127.0.0.1", self.config.ssh_user),
                        "echo", "ready"
                    ])
                    .status()?;

                if status.success() {
                    return Ok(());
                }
            }

            std::thread::sleep(Duration::from_secs(5));
        }
    }

    /// Execute command on the VM via SSH
    pub fn exec(&self, command: &str) -> Result<String, VMError> {
        let output = Command::new("ssh")
            .args(&[
                "-o", "StrictHostKeyChecking=no",
                "-p", &self.config.ssh_port.to_string(),
                "-i", &self.config.ssh_key.to_string_lossy(),
                &format!("{}@127.0.0.1", self.config.ssh_user),
                command
            ])
            .output()?;

        if !output.status.success() {
            return Err(VMError::CommandFailed(
                String::from_utf8_lossy(&output.stderr).to_string()
            ));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Enroll this VM as a follower to the access point
    pub fn enroll_follower(&self, access_point_url: &str) -> Result<(), VMError> {
        self.exec(&format!("ah-followerd enroll --access-point {}", access_point_url))?;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), VMError> {
        if let Some(mut child) = self.process.take() {
            child.kill()?;
            child.wait()?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum VMError {
    InvalidPath,
    SSHTimeout,
    CommandFailed(String),
    IO(std::io::Error),
}

impl From<std::io::Error> for VMError {
    fn from(e: std::io::Error) -> Self {
        VMError::IO(e)
    }
}
```

#### 5.2 M5 Cross-OS Verification Test

File: `crates/ah-harness-vm/tests/cross_os_fleet.rs`

```rust
//! M5 Verification: Cross-OS fleet scenario
//! One macOS, one Windows, one Linux follower → all return mock exec outputs

use ah_harness_vm::{VMConfig, VMInstance, OSType};
use std::path::PathBuf;

#[test]
#[ignore] // Requires VM images built via `nix build`
fn cross_os_fleet_mock_exec() {
    let test_dir = std::env::var("VM_IMAGES_DIR")
        .unwrap_or_else(|_| "./result".to_string());

    // Initialize VMs
    let mut macos_vm = VMInstance::new(VMConfig {
        os_type: OSType::Darwin { release: "ventura".to_string() },
        disk_image: PathBuf::from(&test_dir).join("macos-ventura-follower/disk.qcow2"),
        ssh_port: 2222,
        ssh_user: "admin".to_string(),
        ssh_key: PathBuf::from("./test-keys/fleet_key"),
    });

    let mut windows_vm = VMInstance::new(VMConfig {
        os_type: OSType::Windows { edition: "11".to_string() },
        disk_image: PathBuf::from(&test_dir).join("windows-11-follower/disk.qcow2"),
        ssh_port: 2223,
        ssh_user: "agent".to_string(),
        ssh_key: PathBuf::from("./test-keys/fleet_key"),
    });

    let mut linux_vm = VMInstance::new(VMConfig {
        os_type: OSType::Linux {
            distro: "ubuntu".to_string(),
            release: "24.04".to_string(),
        },
        disk_image: PathBuf::from(&test_dir).join("ubuntu-24.04-follower/disk.qcow2"),
        ssh_port: 2224,
        ssh_user: "agent".to_string(),
        ssh_key: PathBuf::from("./test-keys/fleet_key"),
    });

    // Start all VMs
    macos_vm.start().expect("macOS VM failed to start");
    windows_vm.start().expect("Windows VM failed to start");
    linux_vm.start().expect("Linux VM failed to start");

    // Start access point
    let _ap = start_access_point();

    // Enroll followers
    macos_vm.enroll_follower("http://localhost:8080").unwrap();
    windows_vm.enroll_follower("http://localhost:8080").unwrap();
    linux_vm.enroll_follower("http://localhost:8080").unwrap();

    // Run fleet command
    let output = run_fleetctl_exec(&["--all", "--", "echo", "ok"]);

    // Verify all three hosts returned results
    assert!(output.contains("macos-ventura-follower: ok"));
    assert!(output.contains("windows-11-follower: ok"));
    assert!(output.contains("ubuntu-24.04-follower: ok"));

    // Verify aggregate exit code is 0
    assert_eq!(output.exit_code, 0);

    // Cleanup
    macos_vm.stop().unwrap();
    windows_vm.stop().unwrap();
    linux_vm.stop().unwrap();
}

fn start_access_point() -> std::process::Child {
    // Start ah-access-pointd in background
    std::process::Command::new("ah-access-pointd")
        .arg("--port").arg("8080")
        .spawn()
        .expect("Failed to start access point")
}

fn run_fleetctl_exec(args: &[&str]) -> FleetctlOutput {
    // Run ah-fleetctl exec command
    let output = std::process::Command::new("ah-fleetctl")
        .arg("exec")
        .args(args)
        .output()
        .expect("Failed to run fleetctl");

    FleetctlOutput {
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        exit_code: output.status.code().unwrap_or(-1),
    }
}

struct FleetctlOutput {
    stdout: String,
    exit_code: i32,
}

impl FleetctlOutput {
    fn contains(&self, needle: &str) -> bool {
        self.stdout.contains(needle)
    }
}
```

---

### Phase 6: CI/CD Integration (1-2 weeks)

**Goal**: Cached VM images for fast CI testing.

#### 6.1 GitHub Actions Workflow

File: `.github/workflows/multi-os-vm-tests.yml`

```yaml
name: Multi-OS VM Tests (M5)

on:
  push:
    branches: [main, multi-os-fleets-*]
  pull_request:

jobs:
  build-vm-images:
    runs-on: ubuntu-latest
    strategy:
      matrix:
        os_variant:
          - macos-ventura-follower
          - windows-11-follower
          - ubuntu-lts-follower

    steps:
      - uses: actions/checkout@v4

      - uses: cachix/install-nix-action@v24
        with:
          nix_path: nixpkgs=channel:nixos-unstable

      - uses: cachix/cachix-action@v13
        with:
          name: agent-harbor
          authToken: '${{ secrets.CACHIX_AUTH_TOKEN }}'

      # Build VM image (or fetch from cache)
      - name: Build ${{ matrix.os_variant }}
        run: |
          nix build .#${{ matrix.os_variant }} \
            --print-build-logs \
            --max-jobs 2

      # Upload artifact for test job
      - name: Upload VM Image
        uses: actions/upload-artifact@v4
        with:
          name: ${{ matrix.os_variant }}
          path: result/
          retention-days: 1

  test-cross-os-fleet:
    needs: build-vm-images
    runs-on: ubuntu-latest

    steps:
      - uses: actions/checkout@v4

      - uses: cachix/install-nix-action@v24

      # Download all VM images
      - uses: actions/download-artifact@v4
        with:
          path: vm-images/

      # Enable KVM in GitHub Actions
      - name: Enable KVM
        run: |
          sudo apt-get update
          sudo apt-get install -y qemu-kvm libvirt-daemon-system
          sudo usermod -aG kvm,libvirt $USER

      # Run M5 verification test
      - name: Run Cross-OS Fleet Test
        env:
          VM_IMAGES_DIR: ./vm-images
        run: |
          nix develop -c cargo test \
            --package ah-harness-vm \
            --test cross_os_fleet \
            -- --ignored --test-threads=1

      # Collect logs on failure
      - name: Upload Test Logs
        if: failure()
        uses: actions/upload-artifact@v4
        with:
          name: test-logs
          path: target/test-logs/
```

#### 6.2 Binary Cache Strategy

**Challenge**: VM images are large (20-60 GB).

**Solution**: Multi-tier caching

1. **Base images** (Ubuntu cloud, macOS BaseSystem): Cached indefinitely
2. **Built VM images**: Cached for 30 days, rebuilt monthly
3. **Test snapshots**: Ephemeral, CI-only

> **Note**: The original public Cachix cache (`agent-harbor.cachix.org`) was
> migrated to Attic and the public buckets were subsequently decommissioned.
> There is no public Agent Harbor binary cache today; large-image caching, when
> used, relies on a private/self-hosted substituter. The `cachix.dhall` example
> below is retained only to illustrate the multi-tier priority scheme.

File: `cachix.dhall` (illustrative)

```dhall
{ name = "agent-harbor"
, publicKey = "<cache-public-key>"
, compressionLevel = 3  -- Balance size vs. speed
, priorityRegex =
    [ (".*-follower$", 90)        -- VM images: high priority
    , (".*BaseSystem.*", 100)     -- macOS base: highest priority
    , (".*windows.*iso", 100)     -- Windows ISOs: highest priority
    ]
}
```

---

## Local Development Workflow

### Developer Quick Start

```bash
# Clone agent-harbor
cd fleets

# Build a single VM for testing
nix build .#ubuntu-lts-follower
./result/bin/run-vm  # Launches Ubuntu VM

# Or use nix run for direct execution
nix run .#ubuntu-lts-follower

# Build all VMs
nix build .#macos-ventura-follower
nix build .#windows-11-follower

# Run M5 cross-OS test locally
export VM_IMAGES_DIR=./result
cargo test --package ah-harness-vm --test cross_os_fleet -- --ignored
```

### Incremental Development

```bash
# Rebuild macOS VM with custom post-install
nix build .#macos-ventura-follower \
  --override-input postInstall ./my-custom-setup.sh

# Test Windows VM with different SSH port
nix build .#windows-11-follower \
  --arg sshPort 3333
```

---

## Timeline and Resource Estimates

| Phase                   | Duration       | Complexity | Dependencies                 |
| ----------------------- | -------------- | ---------- | ---------------------------- |
| 1. Infrastructure Setup | 1-2 weeks      | Medium     | Nix, QEMU knowledge          |
| 2. macOS VM Builder     | 2-3 weeks      | **High**   | Expect, OCR, macOS internals |
| 3. Windows VM Builder   | 2-3 weeks      | **High**   | autounattend.xml, PowerShell |
| 4. Linux VM Builder     | 1-2 weeks      | Low        | Cloud-init (standard)        |
| 5. Harness Integration  | 1-2 weeks      | Medium     | Rust, SSH, fleet protocol    |
| 6. CI/CD Setup          | 1-2 weeks      | Medium     | GitHub Actions, Cachix       |
| **Total**               | **8-14 weeks** |            |                              |

**Critical Path**: macOS and Windows builders (phases 2-3) due to UI automation complexity.

---

## Risk Mitigation

### Risk 1: macOS UI Instability (High)

**Problem**: macOS installer UI changes break OCR-based automation.

**Mitigation**:

- Pin to specific macOS version (Ventura 13.7.4 initially)
- Implement retry logic with screenshots on failure
- Fall back to manual VNC setup with clear instructions
- Track Apple's macOS release cycle, update automation proactively

### Risk 2: Windows License Compliance (Medium)

**Problem**: Distributing Windows ISOs may violate licensing.

**Mitigation**:

- **Do not** distribute Windows ISOs in binary cache
- Require users to download from Microsoft directly
- Document `AGENT_HARBOR_WIN11_ISO` env var clearly
- Consider Azure Dev/Test subscriptions for CI (legal Windows use)

### Risk 3: CI Build Times (Medium)

**Problem**: macOS VM builds take 40-50 minutes, exceeding GitHub Actions limits.

**Mitigation**:

- Use self-hosted runners with KVM acceleration
- Pre-build images nightly, cache for 30 days
- Only rebuild on changes to `nix/vm-recipes/**`
- Use matrix builds to parallelize

### Risk 4: Storage Costs (Low-Medium)

**Problem**: 3 VMs × 50 GB = 150 GB per test run.

**Mitigation**:

- Use QCOW2 sparse images (50 GB logical, ~15 GB actual)
- Compress images in Cachix (3:1 ratio → ~5 GB per image)
- Garbage-collect old VM images after 30 days
- Estimate cost: 15 GB × 3 VMs × $0.02/GB/month = $0.90/month

---

## Success Criteria (M5 Verification)

### Functional Requirements

- ✅ Cross-OS scenario: macOS + Windows + Linux followers boot and enroll
- ✅ SSH connectivity via HTTP CONNECT verified
- ✅ `ah-fleetctl exec --all echo ok` returns results from all 3 VMs
- ✅ Host-key mismatch produces explicit error
- ✅ Token expiry blocks CONNECT with clear message

### Non-Functional Requirements

- ✅ VM images build reproducibly (same hash on repeated builds)
- ✅ CI builds complete in <30 minutes (with caching)
- ✅ Local `nix build` works on NixOS and macOS hosts
- ✅ Documentation covers setup, troubleshooting, and FAQs

---

## Future Enhancements (Post-M5)

### M8 Integration (Real SSH + Mutagen)

- Wire Mutagen sync into VM startup
- Test path mapping: `/workspaces/proj` (Linux) → `/Volumes/ah-overlays/proj` (macOS) → `S:\` (Windows)
- Implement FsSnapshot fence integration

### Additional OS Support

- FreeBSD follower (for BSD testing)
- NixOS follower (dogfooding)
- Windows Server 2022 (enterprise scenarios)

### Advanced Features

- GPU passthrough for macOS Metal testing
- Nested virtualization for Docker-in-VM testing
- Snapshot/restore for faster test iteration
- Multi-host networking (bridge mode for peer-to-peer)

---

## References and Prior Art

1. **NixThePlanet**: <https://github.com/MatthewCroughan/NixThePlanet>
   - Automated macOS installation with expect + tesseract
   - NixOS module pattern for VM services

2. **quickemu**: <https://github.com/quickemu-project/quickemu>
   - Optimal QEMU flags per OS (1000+ variants)
   - Simple `.conf` file format

3. **User's ~/dotfiles/windows-vm.nix**
   - NixVirt declarative libvirt configuration
   - VirtIO-FS, TPM 2.0, SPICE integration

4. **OSX-KVM**: <https://github.com/kholia/OSX-KVM>
   - OpenCore bootloader for macOS virtualization
   - Board ID management for BaseSystem fetching

5. **WFVM**: <https://git.m-labs.hk/M-Labs/wfvm>
   - Astro's original Windows-from-VM automation (predecessor to NixThePlanet)

6. **Cirrus Labs macOS Templates**: <https://github.com/cirruslabs/macos-image-templates>
   - Packer-based macOS automation (VNC + sleeps approach)

---

## Appendix: Alternative Approaches Considered

### Approach A: Lima-Only (macOS VMs via Lima)

**Pros**: Native macOS virtualization framework, faster on M-series Macs.
**Cons**: Linux-host support missing, not suitable for CI runners.
**Verdict**: Use Lima for local macOS development, QEMU for CI.

### Approach B: Vagrant + VirtualBox

**Pros**: Mature ecosystem, wide OS support.
**Cons**: Not declarative (Vagrantfile is imperative), poor Nix integration.
**Verdict**: Rejected in favor of pure Nix approach.

### Approach C: Docker-in-Docker for Windows

**Pros**: Lighter weight than full VM.
**Cons**: Windows containers require Windows host (not feasible for CI).
**Verdict**: Rejected; use full Windows VMs.

### Approach D: Cloud VMs (AWS EC2, Azure VMs)

**Pros**: No local build overhead, true multi-OS parallelism.
**Cons**: Cost, network latency, requires cloud credentials.
**Verdict**: Future enhancement; local VMs for M5.

---

## Contact and Support

**Questions?** Open an issue at <https://github.com/agent-harbor/agent-harbor/issues>

**Maintainers**:

- VM recipes: TBD (assign after Phase 1 completion)
- CI/CD: TBD

**Documentation**:

- User guide: `fleets/docs/VM-Testing-Guide.md` (to be created)
- Developer guide: `fleets/docs/VM-Development.md` (to be created)
