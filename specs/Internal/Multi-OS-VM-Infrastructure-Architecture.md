# Multi-OS VM Infrastructure Architecture

**Status**: Design Document — partially superseded for the macOS-on-macOS-host case as of 2026-05-31; see update below.
**Created**: 2026-01-23
**Updated**: 2026-05-31 (Tart adoption for macOS-on-macOS-host)
**Author**: Claude Code (based on research of NixThePlanet, quickemu, user's NixVirt setup, and current VM recipes)

## 2026-05-31 Update — Tart for macOS-on-macOS-host; three-audience scope

This architecture was originally designed assuming a single Nix-centric pipeline could serve all VM-provisioning use cases. The [Tart research](../Research/Tart-Based-macOS-VM-Provisioning.md) (2026-05-31) identified three distinct audiences (reprobuild driver validation, AH production users with no Nix dep, Nix desktop performance tuning) and concluded that **[Tart](https://tart.run) is the right macOS-on-macOS-host backend** for the first two audiences — supplanting the Lume/Apple-Vision/YAML-keystroke-automation path _for that specific case_.

**What this changes in this document:**

- The "Patterns from Lume (cua.ai)" section below describes a YAML+VNC+Apple-Vision automation engine. That engine remains valuable for the macOS-on-Linux-host CI case (where Apple Virtualization.framework is unavailable) and for any future guest OS whose unattended-install story requires UI driving. It is _no longer the recommended path_ for macOS-on-macOS-host — that case uses Tart's CLI + fork of [cirruslabs/macos-image-templates](https://github.com/cirruslabs/macos-image-templates).
- The "Patterns from NixThePlanet" section similarly remains valid for macOS-on-Linux-host CI but is _not_ the path for macOS-on-Apple-Silicon-host.
- The "Two Runtime Modes" (Headless CI vs Desktop workstation) framing is still useful, but Desktop-workstation now means specifically _Linux desktop with libvirt_ — the macOS-on-Mac-desktop case uses Tart (Audience 1) or libvirt's macOS-on-Linux-host counterpart (Audience 3 Nix users with Linux desktops who want a macOS guest — rare).
- All Ubuntu and Windows guidance in this document remains valid across all three audiences.

The campaign tracking the Tart adoption + Nix-desktop-tuning split lives at [Multi-OS-VM-Automation-Campaign.milestones.org](../Public/Multi-OS-VM-Automation-Campaign.milestones.org).

## Executive Summary

This document proposes a comprehensive, modular architecture for multi-OS VM infrastructure that serves both **CI/testing** (headless QEMU) and **desktop workstation** (NixVirt/libvirt) use cases. The architecture is designed to be extracted to `metacraft-labs/nixos-modules` for reuse across projects.

**Key Design Goals**:

- **Orthogonal Components**: Mix and match OS images with runtime environments
- **Three Operating Systems**: Ubuntu, Windows, macOS support with consistent patterns
- **Two Runtime Modes**: Headless (CI) and Desktop (workstation)
- **Reproducible Builds**: All VM images as Nix fixed-output derivations
- **High Reusability**: Builder functions, modules, and templates that compose cleanly

_(2026-05-31 note: the macOS-on-macOS-host case has shifted to a non-Nix Tart-based pipeline; see the update above. The other two OS targets and the two-runtime-modes framing remain as designed.)_

---

## Research Synthesis

### Patterns from Lume (cua.ai)

**Strengths**:

- **YAML-based declarative automation** instead of imperative scripts
- **Apple Vision Framework for OCR** (native, no external Tesseract dependency)
- **Apple Virtualization.framework** for near-native performance on Apple Silicon
- **VNC automation** with clean command language: `<wait 'text'>`, `<click 'text'>`, `<type 'text'>`, `<hotkey cmd+space>`
- **Index-based selection** for duplicate text: `<click 'Agree', index=-1>` (last occurrence)
- **Debug mode** with annotated screenshots and OCR tree JSON logs
- **Health checks** (SSH verification) after setup completes

**Key Code Pattern** (from `resources/unattended-sequoia.yml`):

```yaml
boot_wait: 30

boot_commands:
  # Wait for text via OCR
  - "<wait 'Country or Region'>"

  # Click text found on screen
  - "<click 'Continue'>"

  # Type into focused field
  - "<type 'United States'>"

  # Press special keys
  - '<enter>'
  - '<tab>'

  # Hotkeys (modifiers + key)
  - '<cmd+space>' # Spotlight
  - '<cmd+q>' # Quit

  # Click exact coordinates
  - '<click_at 960,540>'

  # Handle duplicate text (e.g., "Agree" in license text AND button)
  - "<click 'Agree', index=-1>" # Click last occurrence

  # Delays for timing
  - '<delay 2>'

health_check:
  type: ssh
  user: lume
  password: lume
  timeout: 30
  retries: 5
```

**Technical Implementation** (from Swift sources):

- Uses `VNRecognizeTextRequest` (Apple Vision) for OCR with 0.3 confidence threshold
- Polls screen every 1 second while waiting for text
- Converts bounding boxes from Vision coordinates (bottom-left origin) to screen coordinates (top-left origin)
- Sends VNC mouse clicks and key presses via RFB protocol
- Saves debug screenshots with red crosshairs marking click points and full OCR tree as JSON

**Applicable Insights**:

- **YAML is superior to Expect scripts** for declarative automation
- **Index-based selection solves duplicate text problem** (e.g., "Agree" appearing multiple times)
- **Debug mode is critical** for developing automation configs
- **Native OCR** (Apple Vision) is faster and more reliable than Tesseract
- **Apple Virtualization.framework** is ideal for macOS-on-macOS, but **requires Apple Silicon host**

**Limitations**:

- **macOS-only**: Requires Apple Virtualization.framework (not available on Linux)
- **No QEMU support**: Can't run on x86_64 Linux CI runners
- **Sequoia/Tahoe only**: YAML configs are OS-version-specific (Setup Assistant changes)

---

### Patterns from NixThePlanet

**Strengths**:

- Automated macOS installation using Tesseract OCR + TCL Expect
- QCOW2 overlay pattern for ephemeral runs (`qemu-img create -b base.qcow2`)
- NixOS module pattern for systemd service management
- Run script generators that parameterize QEMU flags
- Fixed-output derivations for reproducible image builds
- **Works on Linux** via QEMU/KVM

**Key Code Pattern** (from `makeDarwinImage/default.nix`):

```nix
runInVm = runCommand "mac_hdd_ng.qcow2" {
  passthru = rec {
    makeRunScript = callPackage ./run.nix;
    runScript = makeRunScript {};
  };
  buildInputs = [ qemu_kvm xorriso ];
} ''
  # Stage 1: Install macOS to disk via Expect automation
  sh ./OpenCore-Boot.sh &
  ${expectScript} &
  wait

  # Stage 2: Continue installation without InstallAssistant
  sh ./OpenCore-Boot2.sh &
  ${powerOffWrapper}

  mv mac_hdd_ng.qcow2 $out
'';
```

**Applicable Insights**:

- Image output is a QCOW2 file (Nix derivation output)
- `passthru.makeRunScript` allows customization at runtime
- Automated installation is hermetic (no manual steps)

---

### Patterns from quickemu

**Strengths**:

- Comprehensive OS support matrix (1000+ OS editions)
- Per-OS release/language/edition functions (`releases_windows()`, `languages_windows()`)
- Smart CPU feature detection and QEMU flag configuration
- Snapshot management (`qemu-img snapshot -c/-a/-d`)
- USB passthrough, display configuration, network modes

**Key Code Pattern** (from `quickemu`):

```bash
function releases_windows() {
    echo 11 10
}

function languages_windows() {
    echo "Arabic" "Brazilian Portuguese" ... "English (United States)" ... "Ukrainian"
}

function configure_cpu() {
    HOST_CPU_VENDOR=$(get_cpu_info 'Vendor')
    case ${guest_os} in
        macos)
            CPU="-cpu ${CPU_MODEL},-pdpe1gb,+hypervisor"
            ;;
        windows|windows-server)
            CPU="-cpu ${CPU_MODEL},+hypervisor,+invtsc,hv_passthrough"
            ;;
    esac
}
```

**Applicable Insights**:

- Function-based extensibility for new OS variants
- Per-OS CPU tuning for performance/compatibility
- Separation of concerns: image fetching vs. runtime configuration

---

### Patterns from User's NixVirt Setup

**Strengths** (from `~/dotfiles/windows-vm.nix`):

- Declarative libvirt domain configuration via NixVirt templates
- VirtIO drivers for high performance (network, storage, FS)
- VirtIO-FS for shared folders (host → guest)
- SPICE graphics with 3D acceleration
- Hugepages for memory performance

**Key Code Pattern**:

```nix
virtualisation.libvirt.connections."qemu:///system".domains = {
  windows-vm = {
    definition = config.NixVirt.lib.domain.writeXML (
      config.NixVirt.lib.domain.templates.windows {
        name = "windows-vm";
        memory = { count = 24; unit = "GiB"; };
        storage_vol = { pool = "default"; volume = "windows-vm.qcow2"; };
        virtio_iso = "${virtioIso}";
        virtio_drive = true;
        virtio_net = true;
      } // {
        devices.filesystems = [{
          type = "mount";
          driver = { type = "virtiofs"; };
          source = { dir = "/home/zahary/projects"; };
          target = { dir = "shared-builds"; };
        }];
      }
    );
  };
}
```

**Applicable Insights**:

- Desktop users need persistent VMs with SPICE/VNC for interactivity
- VirtIO-FS enables seamless host/guest file sharing
- NixVirt provides type-safe libvirt domain configuration

---

### Patterns from Current VM Recipes (M0-M6)

**Strengths** (from `crates/ah-harness-vm/src/lib.rs`):

- Direct QEMU for headless testing (no libvirt overhead)
- Cloud-init for Ubuntu user provisioning and package installation
- SSH-based lifecycle: `start()`, `wait_for_ssh()`, `exec()`, `stop()`
- Test harness integration with enrollment (`enroll_follower()`)
- Nix packages for VM images (reproducible, cacheable)

**Key Code Pattern**:

```rust
pub struct VMConfig {
    pub name: String,
    pub vm_package: String,  // Nix package like "ubuntu-2404-vm-with-followerd"
    pub ssh_port: u16,
    pub ssh_username: String,
    pub ssh_key_path: PathBuf,
}

impl VMInstance {
    pub async fn start(&mut self) -> Result<(), VMError> {
        // Build VM package via Nix
        let nix_build = Command::new("nix")
            .args(["build", &format!(".#packages.x86_64-linux.{}", self.config.vm_package)])
            .output().await?;

        // Launch QEMU with user-mode networking and SSH port forwarding
        let qemu_cmd = Command::new("qemu-system-x86_64")
            .args(["-m", "2048", "-enable-kvm", "-nographic", "-snapshot"])
            .args(["-netdev", &format!("user,id=net0,hostfwd=tcp::{}-:22", self.config.ssh_port)])
            .spawn()?;
    }
}
```

**Applicable Insights**:

- Headless QEMU is perfect for CI (fast, no GUI dependencies)
- Nix packages enable reproducible VM builds
- SSH-based control is simple and cross-platform

---

## Proposed Architecture

### Layer 1: Image Builders

**Purpose**: Produce base QCOW2 VM images as Nix packages.

**Structure**:

```
metacraft-labs/nixos-modules/
└── vm-images/
    ├── ubuntu/
    │   ├── 24.04/
    │   │   ├── default.nix        # Base Ubuntu 24.04 image
    │   │   ├── with-docker.nix    # + Docker pre-installed
    │   │   └── with-nix.nix       # + Nix pre-installed
    │   └── 22.04/
    │       └── default.nix
    ├── windows/
    │   ├── 11/
    │   │   ├── default.nix        # Windows 11 Pro
    │   │   └── with-wsl.nix       # + WSL2 pre-configured
    │   ├── 10/
    │   │   └── default.nix
    │   └── server-2022/
    │       └── default.nix
    ├── macos/
    │   ├── sequoia/
    │   │   └── default.nix
    │   ├── sonoma/
    │   │   └── default.nix
    │   └── ventura/
    │       └── default.nix        # Based on NixThePlanet
    └── common/
        ├── fetch-iso.nix          # ISO fetching utilities
        ├── cloud-init.nix         # Cloud-init generator
        ├── autounattend.nix       # Windows answer file generator
        └── expect-automation.nix  # Tesseract + Expect helpers
```

**API Contract**:

```nix
# Example: Ubuntu 24.04 builder
{ pkgs, lib, ... }:
{ diskSizeBytes ? 40000000000
, provisioning ? {}  # Cloud-init config
, extraPackages ? []
}:
pkgs.runCommand "ubuntu-2404.qcow2" {
  outputHashAlgo = "sha256";
  outputHash = "...";  # Fixed-output derivation
  buildInputs = [ pkgs.qemu_kvm pkgs.cloud-utils ];
} ''
  # 1. Fetch Ubuntu 24.04 ISO
  # 2. Create disk image
  # 3. Boot with cloud-init for automated install
  # 4. Install extraPackages
  # 5. Shutdown and output QCOW2
  qemu-img create -f qcow2 $out ${toString diskSizeBytes}
  # ... (installation automation)
''
```

**Key Features**:

- Each builder is a **function** that produces a QCOW2 derivation
- Parameters: disk size, provisioning config, extra packages
- Fixed-output hash ensures reproducibility
- Automated installation (no manual steps)

---

### Layer 2: Configuration Generators

**Purpose**: Generate OS-specific provisioning configs (cloud-init, autounattend.xml, YAML automation).

**Current Location** (before extraction): `fleets/nix/vm-recipes/`

**Target Structure** (after extraction to metacraft-labs/nixos-modules):

```
metacraft-labs/nixos-modules/
└── vm-configs/
    ├── cloud-init/
    │   ├── default.nix        # Cloud-init generator function
    │   └── templates/
    │       ├── user-data.yaml.template
    │       └── meta-data.yaml.template
    ├── autounattend/
    │   ├── default.nix        # Windows answer file generator
    │   └── templates/
    │       └── autounattend.xml.template
    └── yaml-automation/       # Cross-platform YAML automation
        ├── default.nix        # Automation runner builder
        ├── automation_engine.py  # Python implementation
        └── configs/
            ├── windows-11.yml
            ├── macos-sequoia.yml
            └── macos-ventura.yml
```

**✅ Completed Structure** (M7-M9 extraction complete):

```
metacraft-labs/nixos-modules/
├── packages/vm-automation/    # YAML automation engine (EXTRACTED)
│   ├── default.nix           # Builder that wraps automation_engine.py
│   ├── automation_engine.py  # Python script (684 lines)
│   └── configs/              # Example YAML configs
│       ├── windows-11.yml
│       ├── macos-sequoia.yml
│       └── README.md
└── vm-images/ubuntu/          # Ubuntu VM builders (EXTRACTED)
    ├── default.nix           # makeLinuxVM function
    └── cloud-init.nix        # Cloud-init generator
```

**API Contract**:

```nix
# Example: Cloud-init generator
{ pkgs, lib, ... }:
{ username
, password
, sshPublicKey
, packages ? []
, writeFiles ? []
, runCmd ? []
}:
pkgs.runCommand "cloud-init.iso" {
  buildInputs = [ pkgs.cloud-utils ];
} ''
  cat > user-data <<EOF
  #cloud-config
  users:
    - name: ${username}
      ssh_authorized_keys:
        - ${sshPublicKey}
  packages: ${lib.concatMapStringsSep " " (p: "- ${p}") packages}
  runcmd: ${lib.concatMapStringsSep "\n" (c: "  - ${c}") runCmd}
  EOF
  cloud-localds $out user-data
''
```

**Key Features**:

- Declarative provisioning configs
- Template-based generation
- Composable (can combine multiple configs)

---

### Layer 3A: Headless Runtime (CI/Testing)

**Purpose**: Direct QEMU launcher for headless CI testing.

**Structure**:

```
metacraft-labs/nixos-modules/
└── vm-runtime/
    └── headless/
        ├── default.nix        # Headless QEMU runner function
        ├── qemu-flags.nix     # Per-OS QEMU flag builders
        └── snapshot.nix       # QCOW2 overlay helpers
```

**API Contract**:

```nix
# Example: Headless runner
{ pkgs, lib, vmImage, ... }:
{ name
, memory ? "2G"
, cpus ? 2
, sshPort ? 2222
, sshKeyPath
, snapshotMode ? true  # Use QCOW2 overlay for ephemeral runs
}:
let
  qemuFlags = import ./qemu-flags.nix { inherit pkgs lib vmImage; };
  diskImage = if snapshotMode
    then pkgs.runCommand "${name}-overlay.qcow2" {} ''
      ${pkgs.qemu_kvm}/bin/qemu-img create -b ${vmImage} -F qcow2 -f qcow2 $out
    ''
    else vmImage;
in pkgs.writeShellScriptBin "run-${name}" ''
  ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 \
    -m ${memory} \
    -smp ${toString cpus} \
    -enable-kvm \
    -nographic \
    -drive file=${diskImage},if=virtio,format=qcow2 \
    -netdev user,id=net0,hostfwd=tcp::${toString sshPort}-:22 \
    -device virtio-net-pci,netdev=net0 \
    ${qemuFlags}
''
```

**Key Features**:

- Direct QEMU (no libvirt dependency)
- Snapshot mode for ephemeral testing
- SSH port forwarding for lifecycle control
- Per-OS QEMU flag optimization

---

### Layer 3B: Desktop Runtime (Workstation)

**Purpose**: NixVirt-based libvirt domain definitions for desktop VMs.

**Structure**:

```
metacraft-labs/nixos-modules/
└── vm-runtime/
    └── desktop/
        ├── default.nix        # NixOS module for desktop VMs
        ├── templates/
        │   ├── ubuntu.nix     # Ubuntu domain template
        │   ├── windows.nix    # Windows domain template
        │   └── macos.nix      # macOS domain template
        └── virtio/
            ├── drivers.nix    # VirtIO driver fetchers
            └── fs.nix         # VirtIO-FS helpers
```

**API Contract**:

```nix
# Example: NixOS module for desktop VMs
{ config, lib, pkgs, ... }:
let
  cfg = config.services.desktop-vms;
in {
  options.services.desktop-vms = {
    enable = lib.mkEnableOption "desktop VMs via NixVirt";

    vms = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule {
        options = {
          osType = lib.mkOption { type = lib.types.enum [ "ubuntu" "windows" "macos" ]; };
          image = lib.mkOption { type = lib.types.package; };
          memory = lib.mkOption { type = lib.types.int; default = 4096; };
          cpus = lib.mkOption { type = lib.types.int; default = 2; };
          sharedFolders = lib.mkOption { type = lib.types.attrsOf lib.types.str; default = {}; };
          graphics = lib.mkOption { type = lib.types.bool; default = true; };
        };
      });
    };
  };

  config = lib.mkIf cfg.enable {
    virtualisation.libvirt.enable = true;
    virtualisation.libvirt.connections."qemu:///system".domains =
      lib.mapAttrs (name: vmConfig:
        let
          template = import ./templates/${vmConfig.osType}.nix { inherit config lib pkgs; };
        in {
          definition = config.NixVirt.lib.domain.writeXML (template {
            inherit name;
            inherit (vmConfig) image memory cpus;
            sharedFolders = lib.mapAttrsToList (source: target: {
              type = "mount";
              driver = { type = "virtiofs"; };
              source = { dir = source; };
              target = { dir = target; };
            }) vmConfig.sharedFolders;
          });
        }
      ) cfg.vms;
  };
}
```

**Key Features**:

- Declarative libvirt domain configuration
- SPICE/VNC graphics for interactivity
- VirtIO-FS for shared folders
- Per-OS templates (CPU flags, devices)

---

## Cross-Cutting Concerns

### VirtIO Drivers

**Challenge**: Windows and macOS need VirtIO drivers for optimal performance.

**Solution**: Centralized driver fetchers in `vm-runtime/desktop/virtio/drivers.nix`:

```nix
{ pkgs, ... }:
{
  # Fedora VirtIO drivers for Windows
  windowsVirtioIso = pkgs.fetchurl {
    url = "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso";
    hash = "sha256-...";
  };

  # macOS VirtIO drivers (if needed)
  macosVirtioKext = pkgs.fetchurl {
    url = "...";
    hash = "sha256-...";
  };
}
```

**Integration**:

- **Image Builders**: Can pre-install drivers during image creation
- **Desktop Runtime**: Attaches VirtIO ISO as CD-ROM for manual/automated install

---

### Automated Installation Strategies

| OS          | Strategy               | Tools                |
| ----------- | ---------------------- | -------------------- |
| **Ubuntu**  | Cloud-init             | `cloud-localds`      |
| **Windows** | Autounattend.xml       | Windows Answer File  |
| **macOS**   | Tesseract OCR + Expect | NixThePlanet pattern |

**Design Principle**: All installations are **fully automated** and **hermetic** (no manual steps).

---

### Snapshot and Overlay Management

**Use Cases**:

- **CI Testing**: Each test run uses a fresh QCOW2 overlay (discard changes after test)
- **Desktop Workstation**: Persistent disk, but snapshots for rollback

**Implementation**:

```nix
# Headless (ephemeral)
snapshotMode = true;  # Creates overlay, discards on exit

# Desktop (persistent with snapshots)
snapshotMode = false;  # Direct disk, manual snapshots via libvirt
```

---

## Migration Path from Current Implementation

### Phase 1: Extract Image Builders (M7-M9) ✅ COMPLETED

**Goal**: Move Ubuntu image building from `fleets/nix/vm-recipes/` to `metacraft-labs/nixos-modules/vm-images/ubuntu/`.

**Status**: COMPLETED (2026-01-23)

**Completed Tasks**:

1. ✅ Extracted `makeLinuxVM` function to `nixos-modules/vm-images/ubuntu/default.nix`
2. ✅ Extracted cloud-init generator to `nixos-modules/vm-images/ubuntu/cloud-init.nix`
3. ✅ Published YAML automation engine to `nixos-modules/packages/vm-automation/`
4. ✅ Updated `fleets/flake.nix` to consume from `nixos-modules` input
5. ✅ Fixed lib.fileset evaluation issues (used pkgs.lib instead of flake-parts lib)
6. ✅ Removed local copies from `fleets/nix/vm-recipes/builders/linux/`
7. ✅ All tests passing: `ubuntu_lifecycle` (17s)

**File Structure**:

```bash
# nixos-modules (shared infrastructure)
metacraft-labs/nixos-modules/
├── packages/vm-automation/          # YAML automation engine
│   ├── default.nix                 # Package builder
│   ├── automation_engine.py        # Python implementation (684 lines)
│   └── configs/                    # Example YAML configs
│       ├── windows-11.yml
│       ├── macos-sequoia.yml
│       └── README.md
└── vm-images/ubuntu/               # Ubuntu VM builders
    ├── default.nix                 # makeLinuxVM function
    └── cloud-init.nix              # Cloud-init generator

# fleets (consumer)
agent-harbor/fleets/
└── flake.nix                       # Imports from nixos-modules
```

**Actual Implementation**:

```nix
# In fleets/flake.nix (AFTER migration)
inputs.nixos-modules.url = "github:metacraft-labs/nixos-modules";

# Import Ubuntu builders from nixos-modules
linuxVMBuilder = if hostIsLinux
  then import (inputs.nixos-modules + /vm-images/ubuntu) {
    pkgs = pkgs;
    lib = pkgs.lib;
  }
  else null;

# Use yaml-automation from nixos-modules packages
yaml-automation-runner = if hostIsLinux
  then inputs.nixos-modules.packages.${system}.yaml-automation-runner
  else null;

ubuntu-2404-vm = if hostIsLinux
  then linuxVMBuilder.makeLinuxVM {
    name = "ubuntu-2404-vm";
    cloudImage = ubuntu-cloud-image-2404;
    hostname = "ubuntu-follower";
    username = "agent";
    sshPort = 2224;
    memory = 2048;
    cpus = 2;
    diskSize = "20G";
  }
  else null;
```

**Verification (all passing)**:

```bash
# Build both shared packages
$ nix build .#yaml-automation-runner .#ubuntu-2404-vm
✓ Both packages built successfully

# Test yaml-automation-runner
$ ./result/bin/yaml-automation-runner --help
WARNING: vncdotool not available, VNC functionality disabled
usage: automation_engine.py [-h] --config CONFIG [--vnc-host VNC_HOST]
                            [--vnc-port VNC_PORT] [--vm-ip VM_IP] [--debug]
✓ Binary works correctly

# Test ubuntu-2404-vm
$ ls -lh result/
total 25K
dr-xr-xr-x 2 root root    3 Jan  1  1970 bin
-r--r--r-- 1 root root 193K Jan  1  1970 disk.qcow2
-r--r--r-- 1 root root  758 Jan  1  1970 README.txt
-r--r--r-- 1 root root 366K Jan  1  1970 seed.iso
dr-xr-xr-x 2 root root    4 Jan  1  1970 ssh-key
✓ VM package structure correct

# Test VM lifecycle
$ just test-rust-single ubuntu_lifecycle
test ubuntu_lifecycle ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 16.98s
✓ Full lifecycle test passed
```

**Key Technical Fixes**:

1. **lib.fileset issue**: Changed from `lib.fileset` (flake-parts) to `pkgs.lib.fileset` (nixpkgs-unstable) in fleets/flake.nix:258
2. **Path imports**: Used `inputs.nixos-modules + /vm-images/ubuntu` instead of trying to export as package
3. **Flake lock**: Updated with local override during development, tested with --override-input flag

**Branches**:

- nixos-modules: `vm-automation-engine` (commits: 0437351, 4cbb720, df4e69a)
- fleets: `multi-os-fleets-plans-2` (commits: f0e18b12, c1edc6cb, c0dadabf, be1bc99c)

---

### Phase 2: Add Windows Image Builders (M10-M15)

**Goal**: Implement Windows 11/10/Server images using autounattend.xml automation.

**Tasks**:

1. Create `vm-images/windows/11/default.nix` builder
2. Implement `vm-configs/autounattend/default.nix` generator
3. Fetch VirtIO drivers from Fedora stable repo
4. Add Windows-specific QEMU flags (Hyper-V enlightenments)

**Reference**: User's `~/dotfiles/windows-vm.nix` for VirtIO driver integration.

---

### Phase 3: Add macOS Image Builders (M16-M19)

**Goal**: Implement macOS Ventura/Sonoma/Sequoia images using NixThePlanet patterns.

**Tasks**:

1. Port NixThePlanet's `makeDarwinImage` to `vm-images/macos/ventura/default.nix`
2. Implement Tesseract OCR + Expect automation in `vm-configs/expect/default.nix`
3. Add OpenCore boot integration
4. Add macOS-specific QEMU flags (SMC, HPET disable)

**Reference**: NixThePlanet's `makeDarwinImage/default.nix` for full automation.

---

### Phase 4: Implement Desktop Runtime Module (M20-M22)

**Goal**: Create NixOS module for desktop VMs using NixVirt.

**Tasks**:

1. Create `vm-runtime/desktop/default.nix` NixOS module
2. Implement per-OS templates (Ubuntu, Windows, macOS)
3. Add VirtIO-FS support for shared folders
4. Add SPICE graphics configuration

**Reference**: User's `~/dotfiles/windows-vm.nix` for NixVirt integration.

---

### Phase 5: Fleet Integration Testing (M23-M24)

**Goal**: Test all OS images with ah-followerd enrollment.

**Tasks**:

1. Run `test_ubuntu_enrollment` (already passing)
2. Implement `test_windows_enrollment` (Windows + ah-followerd)
3. Implement `test_macos_enrollment` (macOS + ah-followerd)
4. Validate cross-OS enrollment in multi-OS fleets

---

## Usage Examples

### Example 1: CI Testing (Headless Ubuntu)

```nix
# In fleets/flake.nix
{
  inputs.nixos-modules.url = "github:metacraft-labs/nixos-modules";

  outputs = { self, nixpkgs, nixos-modules, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};

      # Build Ubuntu VM image
      ubuntuImage = nixos-modules.lib.vm-images.ubuntu."24.04" {
        diskSizeBytes = 40000000000;
        provisioning = {
          username = "agent";
          sshPublicKey = (builtins.readFile ./ssh-key/id_ed25519.pub);
          packages = [ "docker" "git" ];
        };
      };

      # Create headless runner
      ubuntuRunner = nixos-modules.lib.vm-runtime.headless {
        inherit ubuntuImage;
        name = "test-ubuntu";
        sshPort = 2222;
        snapshotMode = true;  # Ephemeral for CI
      };
    in {
      packages.${system}.ubuntu-vm-runner = ubuntuRunner;
    };
}
```

**Usage in Rust test**:

```rust
let config = VMConfig {
    name: "test-ubuntu-ci",
    vm_package: "ubuntu-vm-runner",  // Nix package
    ssh_port: 2222,
    ssh_username: "agent",
    ssh_key_path: PathBuf::from("result-test-ubuntu-ci/ssh-key/id_ed25519"),
};
let mut vm = VMInstance::new(config)?;
vm.start().await?;
vm.wait_for_ssh(Duration::from_secs(120)).await?;
vm.enroll_follower("my-fleet", None, "linux", Duration::from_secs(30)).await?;
```

---

### Example 2: Desktop Workstation (Windows with Shared Folders)

```nix
# In ~/.config/nixos/configuration.nix
{
  imports = [
    inputs.nixos-modules.nixosModules.desktop-vms
  ];

  services.desktop-vms = {
    enable = true;

    vms.windows-dev = {
      osType = "windows";
      image = inputs.nixos-modules.packages.${system}.windows-11-pro;
      memory = 24576;  # 24GB
      cpus = 4;
      sharedFolders = {
        "/home/zahary/projects" = "shared-builds";
      };
      graphics = true;  # SPICE
    };
  };
}
```

**Result**:

- Declarative Windows 11 VM with 24GB RAM, 4 vCPUs
- VirtIO-FS shares `/home/zahary/projects` as `Z:\shared-builds`
- SPICE graphics for interactive desktop
- Managed via `virsh` or Virt-Manager

---

### Example 3: Multi-OS Fleet Testing

```rust
// Test enrollment across Ubuntu, Windows, macOS
#[tokio::test]
async fn test_multi_os_fleet() {
    let ubuntu_vm = create_vm("ubuntu-2404-vm-runner", 2222).await?;
    let windows_vm = create_vm("windows-11-vm-runner", 2223).await?;
    let macos_vm = create_vm("macos-ventura-vm-runner", 2224).await?;

    // Enroll all VMs to same fleet
    ubuntu_vm.enroll_follower("prod-fleet", None, "linux", timeout).await?;
    windows_vm.enroll_follower("prod-fleet", None, "windows", timeout).await?;
    macos_vm.enroll_follower("prod-fleet", None, "darwin", timeout).await?;

    // Verify all 3 appear in followers list
    assert_eq!(get_followers("prod-fleet").len(), 3);
}
```

---

## Integrating Lume's YAML Automation

Lume's YAML-based automation is **superior to Expect scripts** for macOS Setup Assistant automation. We should adopt this approach, but implement it in a **cross-platform way**.

### Proposed: Unified YAML Automation Engine

Instead of separate implementations (Expect for NixThePlanet, YAML for Lume), create a **unified YAML automation engine** in `vm-configs/yaml-automation/`:

```nix
# vm-configs/yaml-automation/default.nix
{ pkgs, lib, ... }:
{ config           # YAML config file path
, vncHost ? "127.0.0.1"
, vncPort ? 5900
, ocrBackend ? "tesseract"  # "tesseract" (Linux) or "vision" (macOS)
, debug ? false
}:
pkgs.writeShellScriptBin "run-unattended-setup" ''
  ${pkgs.python3}/bin/python3 ${./automation_engine.py} \
    --config ${config} \
    --vnc-host ${vncHost} \
    --vnc-port ${toString vncPort} \
    --ocr-backend ${ocrBackend} \
    ${lib.optionalString debug "--debug"}
''
```

**Implementation**: Python script (`automation_engine.py`) that:

- Parses YAML config (same format as Lume)
- Connects to VNC server (using `vncdotool` library)
- Uses **Tesseract** (Linux) or **ctypes → Vision.framework** (macOS) for OCR
- Executes boot commands sequentially with 200ms inter-command delay
- Polls OCR every 1 second while waiting for text (configurable timeout)
- Saves debug screenshots with red crosshairs + OCR JSON tree
- Runs SSH health checks with configurable retries

**Complete implementation details**: See [`vendor/vm-research/cua/IMPLEMENTATION_GUIDE.md`](../../vendor/vm-research/cua/IMPLEMENTATION_GUIDE.md) which extracts all key patterns from Lume's Swift sources.

**Key Benefits**:

- **Cross-platform**: Works on Linux (CI) and macOS (desktop)
- **Declarative**: Same YAML format as Lume
- **Debuggable**: Screenshot + OCR tree logs
- **Reusable**: One config works for both QEMU (Linux) and Virtualization.framework (macOS)

### YAML Config Reusability Matrix

| OS      | CI (Linux/QEMU)     | Desktop (macOS/Vz.framework) | Desktop (Linux/libvirt) |
| ------- | ------------------- | ---------------------------- | ----------------------- |
| Ubuntu  | ❌ (cloud-init)     | ❌ (cloud-init)              | ❌ (cloud-init)         |
| Windows | ✅ (YAML for OOBE)  | ✅ (same YAML)               | ✅ (same YAML)          |
| macOS   | ✅ (YAML for Setup) | ✅ (same YAML)               | N/A (requires Apple HW) |

**Rationale**:

- **Ubuntu**: Cloud-init is simpler and more reliable than GUI automation
- **Windows/macOS**: No equivalent to cloud-init; GUI automation is necessary
- **YAML configs are OS-version-specific** but **platform-agnostic** (same YAML works on QEMU or Vz.framework)

---

## Python Implementation Pseudocode

### Core Automation Engine

```python
import yaml
import pytesseract
from PIL import Image
from vncdotool import api
import asyncio
import paramiko  # For SSH health checks

class UnattendedSetup:
    def __init__(self, config_path, vnc_host, vnc_port, debug=False):
        self.config = yaml.safe_load(open(config_path))
        self.vnc = api.connect(f'{vnc_host}:{vnc_port}')
        self.debug = debug
        self.poll_interval = 1.0  # seconds
        self.inter_command_delay = 0.2  # seconds

    async def run(self):
        """Execute full unattended setup"""
        # Wait for boot
        await asyncio.sleep(self.config['boot_wait'])

        # Execute commands
        for i, cmd_str in enumerate(self.config['boot_commands']):
            print(f"[{i+1}/{len(self.config['boot_commands'])}] {cmd_str}")
            cmd = self.parse_command(cmd_str)
            await self.execute_command(cmd)
            await asyncio.sleep(self.inter_command_delay)

        # Health check
        if 'health_check' in self.config:
            await self.run_health_check(self.config['health_check'])

    def parse_command(self, cmd_str):
        """Parse <command args> format"""
        import re

        # Extract command and args from <command args>
        match = re.match(r'<(.+?)>', cmd_str)
        if not match:
            raise ValueError(f"Invalid command format: {cmd_str}")

        content = match.group(1)

        # Parse different command types
        if content.startswith('wait '):
            # <wait 'text', timeout=120>
            pattern = r"wait '(.+?)'(?:, timeout=(\d+))?"
            m = re.match(pattern, content)
            text = m.group(1)
            timeout = int(m.group(2)) if m.group(2) else 120
            return {'type': 'wait', 'text': text, 'timeout': timeout}

        elif content.startswith('click '):
            # <click 'text', index=-1, xoffset=10>
            pattern = r"click '(.+?)'(?:, index=(-?\d+))?(?:, xoffset=(-?\d+))?(?:, yoffset=(-?\d+))?"
            m = re.match(pattern, content)
            return {
                'type': 'click',
                'text': m.group(1),
                'index': int(m.group(2)) if m.group(2) else None,
                'xoffset': int(m.group(3)) if m.group(3) else 0,
                'yoffset': int(m.group(4)) if m.group(4) else 0
            }

        elif content.startswith('click_at '):
            # <click_at 960,540>
            x, y = map(int, content.split()[1].split(','))
            return {'type': 'click_at', 'x': x, 'y': y}

        elif content.startswith('type '):
            # <type 'hello'>
            text = re.match(r"type '(.+?)'", content).group(1)
            return {'type': 'type', 'text': text}

        elif content.startswith('delay '):
            # <delay 2>
            duration = float(content.split()[1])
            return {'type': 'delay', 'duration': duration}

        elif '+' in content:
            # <cmd+space> or <shift+tab>
            parts = content.split('+')
            modifiers = parts[:-1]
            key = parts[-1]
            return {'type': 'hotkey', 'modifiers': modifiers, 'key': key}

        else:
            # <enter>, <tab>, etc.
            return {'type': 'keypress', 'key': content}

    async def execute_command(self, cmd):
        """Execute a single command"""
        if cmd['type'] == 'wait':
            await self.wait_for_text(cmd['text'], cmd['timeout'])

        elif cmd['type'] == 'click':
            await self.click_on_text(cmd['text'], cmd.get('index'),
                                      cmd.get('xoffset', 0), cmd.get('yoffset', 0))

        elif cmd['type'] == 'click_at':
            self.vnc.mouseMove(cmd['x'], cmd['y'])
            self.vnc.mousePress(1)  # Left button

        elif cmd['type'] == 'type':
            self.vnc.type(cmd['text'])

        elif cmd['type'] == 'keypress':
            self.vnc.keyPress(cmd['key'])

        elif cmd['type'] == 'hotkey':
            # Hold modifiers, press key, release all
            for mod in cmd['modifiers']:
                self.vnc.keyDown(mod)
            self.vnc.keyPress(cmd['key'])
            for mod in reversed(cmd['modifiers']):
                self.vnc.keyUp(mod)

        elif cmd['type'] == 'delay':
            await asyncio.sleep(cmd['duration'])

    async def wait_for_text(self, text, timeout):
        """Poll OCR until text appears"""
        deadline = time.time() + timeout
        poll_count = 0

        while time.time() < deadline:
            poll_count += 1
            framebuffer = self.vnc.captureScreen('/tmp/fb.png')
            observations = self.recognize_text(framebuffer)

            print(f"  OCR poll {poll_count}: found {len(observations)} text elements")

            if self.find_text(text, observations):
                print(f"  Text '{text}' found!")
                return

            await asyncio.sleep(self.poll_interval)

        raise TimeoutError(f"Text '{text}' not found after {timeout}s")

    def recognize_text(self, image_path):
        """Run OCR on image, return list of TextObservations"""
        image = Image.open(image_path)
        width, height = image.size

        # Tesseract returns bounding boxes + confidence
        data = pytesseract.image_to_data(image, output_type=pytesseract.Output.DICT)

        observations = []
        for i in range(len(data['text'])):
            if float(data['conf'][i]) < 30:  # 0.3 confidence threshold
                continue

            text = data['text'][i].strip()
            if not text:
                continue

            # Bounding box in pixels (top-left origin)
            x, y, w, h = data['left'][i], data['top'][i], data['width'][i], data['height'][i]

            observations.append({
                'text': text,
                'bbox': (x, y, w, h),
                'confidence': float(data['conf'][i]) / 100,
                'center': (x + w//2, y + h//2)
            })

        # Sort top-to-bottom
        observations.sort(key=lambda o: o['bbox'][1])
        return observations

    def find_text(self, pattern, observations, index=None):
        """Find text in observations, optionally by index"""
        # Exact match first (case-insensitive)
        matches = [o for o in observations if o['text'].lower() == pattern.lower()]

        # Fallback to substring
        if not matches:
            matches = [o for o in observations if pattern.lower() in o['text'].lower()]

        if not matches:
            return None

        # Select by index if specified
        if index is not None:
            if index >= 0:
                return matches[index] if index < len(matches) else None
            else:
                # Negative index: -1 = last
                return matches[index] if abs(index) <= len(matches) else None

        return matches[0]  # Return first match

    async def click_on_text(self, text, index, xoffset, yoffset):
        """Find text and click it"""
        framebuffer = self.vnc.captureScreen('/tmp/fb.png')
        observations = self.recognize_text(framebuffer)

        observation = self.find_text(text, observations, index)
        if not observation:
            # Save debug screenshot if enabled
            if self.debug:
                self.save_debug_screenshot(framebuffer, None, text, failed=True, observations)
            raise ValueError(f"Text '{text}' not found")

        # Calculate click point
        cx, cy = observation['center']
        click_x = cx + xoffset
        click_y = cy + yoffset

        print(f"  Clicking '{text}' at ({click_x}, {click_y})")

        # Save debug screenshot before clicking
        if self.debug:
            self.save_debug_screenshot(framebuffer, (click_x, click_y), text, False, observations)

        self.vnc.mouseMove(click_x, click_y)
        self.vnc.mousePress(1)

    def save_debug_screenshot(self, image_path, click_point, text, failed, observations):
        """Save annotated screenshot + OCR JSON"""
        from PIL import ImageDraw
        import json

        image = Image.open(image_path).convert('RGB')
        draw = ImageDraw.Draw(image)

        # Draw red crosshair at click point
        if click_point:
            cx, cy = click_point
            size = 20
            draw.line([(cx-size, cy), (cx+size, cy)], fill='red', width=3)
            draw.line([(cx, cy-size), (cx, cy+size)], fill='red', width=3)
            draw.ellipse([(cx-size, cy-size), (cx+size, cy+size)], outline='red', width=2)

        # Save PNG
        status = 'FAILED' if failed else 'click'
        filename = f"{self.command_index:03d}-{status}-{text[:30]}.png"
        image.save(f"/tmp/debug/{filename}")

        # Save OCR JSON
        ocr_data = {
            'timestamp': datetime.now().isoformat(),
            'searchText': text,
            'failed': failed,
            'clickPoint': {'x': click_point[0], 'y': click_point[1]} if click_point else None,
            'observations': [
                {
                    'text': o['text'],
                    'confidence': o['confidence'],
                    'bbox': {'x': o['bbox'][0], 'y': o['bbox'][1],
                             'w': o['bbox'][2], 'h': o['bbox'][3]},
                    'matchesSearch': text.lower() in o['text'].lower()
                }
                for o in observations
            ]
        }
        with open(f"/tmp/debug/{filename[:-4]}-ocr.json", 'w') as f:
            json.dump(ocr_data, f, indent=2)

    async def run_health_check(self, config):
        """Run SSH health check"""
        if config['type'] != 'ssh':
            raise ValueError(f"Unknown health check type: {config['type']}")

        timeout = config.get('timeout', 30)
        retries = config.get('retries', 3)
        retry_delay = config.get('retry_delay', 5)

        for attempt in range(1, retries + 1):
            print(f"Health check attempt {attempt}/{retries}")
            try:
                ssh = paramiko.SSHClient()
                ssh.set_missing_host_key_policy(paramiko.AutoAddPolicy())
                ssh.connect(
                    hostname=self.vm_ip,
                    username=config['user'],
                    password=config['password'],
                    timeout=timeout
                )
                stdin, stdout, stderr = ssh.exec_command("echo 'SSH OK'")
                if stdout.channel.recv_exit_status() == 0:
                    print("Health check PASSED: SSH connection successful")
                    ssh.close()
                    return
            except Exception as e:
                print(f"  SSH failed: {e}")

            if attempt < retries:
                await asyncio.sleep(retry_delay)

        raise RuntimeError(f"Health check FAILED after {retries} attempts")

# Usage
async def main():
    setup = UnattendedSetup(
        config_path='unattended-sequoia.yml',
        vnc_host='127.0.0.1',
        vnc_port=5900,
        debug=True
    )
    await setup.run()

if __name__ == '__main__':
    asyncio.run(main())
```

**Dependencies** (add to Nix devShell):

```nix
python3Packages = with pkgs.python3Packages; [
  pyyaml          # YAML parsing
  pytesseract     # OCR (Linux)
  pillow          # Image processing
  vncdotool       # VNC client
  paramiko        # SSH client
];

buildInputs = [
  pkgs.tesseract  # Tesseract OCR engine
];
```

**Estimated Implementation**: ~500 lines of Python for MVP (without debug mode).

---

## Comparison with Existing Solutions

| Feature                        | Lume | NixThePlanet | quickemu | User's NixVirt | Current VM Recipes | **This Design** |
| ------------------------------ | ---- | ------------ | -------- | -------------- | ------------------ | --------------- |
| **Nix-based builds**           | ❌   | ✅           | ❌       | ✅ (partial)   | ✅                 | ✅              |
| **Automated install**          | ✅   | ✅ (macOS)   | ❌       | ❌             | ✅ (Ubuntu)        | ✅ (all OSes)   |
| **Headless CI support**        | ❌   | ✅           | ✅       | ❌             | ✅                 | ✅              |
| **Desktop support**            | ✅   | ⚠️ (basic)   | ✅       | ✅             | ❌                 | ✅              |
| **Multi-OS support**           | ⚠️   | ✅           | ✅       | ⚠️ (manual)    | ⚠️ (Ubuntu only)   | ✅              |
| **Orthogonal components**      | ⚠️   | ⚠️           | ⚠️       | ⚠️             | ⚠️                 | ✅              |
| **VirtIO-FS support**          | ✅   | ❌           | ❌       | ✅             | ❌                 | ✅              |
| **Snapshot/overlay**           | ✅   | ✅           | ✅       | ✅             | ✅                 | ✅              |
| **YAML automation**            | ✅   | ❌           | ❌       | ❌             | ❌                 | ✅              |
| **Debug screenshots**          | ✅   | ❌           | ❌       | ❌             | ❌                 | ✅              |
| **Cross-platform (Linux+Mac)** | ❌   | ✅ (QEMU)    | ✅       | ⚠️             | ✅ (QEMU)          | ✅              |

**This design** is the **only solution** that:

1. Supports all three OSes (Ubuntu, Windows, macOS) with automated installation
2. Works for both headless CI (Linux) and desktop workstation (macOS/Linux) use cases
3. Uses fully orthogonal components (mix any image with any runtime)
4. Is built entirely on Nix (reproducible, cacheable, declarative)
5. Uses Lume's superior YAML automation format (cross-platform implementation)

---

## Open Questions and Future Work

### Q1: How to handle Windows activation keys?

**Options**:

- Use evaluation licenses (180-day trial)
- Inject product key via autounattend.xml (users provide via secrets)
- Pre-activate in image builder (not reproducible, but pragmatic)

**Recommendation**: Start with evaluation licenses for CI, allow key injection for desktop.

---

### Q2: How to handle macOS licensing?

**Legal Constraints**: macOS EULA only permits virtualization on Apple hardware.

**Options**:

- Only support macOS VMs on Mac hosts (check `sysctl hw.model`)
- Provide documentation disclaimer
- Require users to provide their own InstallAssistant.pkg

**Recommendation**: Check host hardware, fail gracefully with clear error message on non-Apple hosts.

---

### Q3: Should we support ARM64 VMs?

**Use Cases**:

- ARM64 Linux (for Raspberry Pi testing)
- macOS on Apple Silicon (native virtualization)

**Recommendation**: Add ARM64 support in Phase 2-3 after x86_64 is stable.

---

### Q4: How to handle VM updates and patches?

**Challenge**: VM images become stale over time (security patches, package updates).

**Options**:

- Rebuild images monthly with latest ISOs
- Use live package managers inside VM (apt, winget, brew)
- Version images explicitly (`ubuntu-2404-vm-2026-01`, `ubuntu-2404-vm-2026-02`)

**Recommendation**: Versioned images + automated monthly rebuilds in CI.

---

## Conclusion

This architecture provides a **comprehensive, modular, and orthogonal** VM infrastructure that:

1. **Supports all three operating systems** (Ubuntu, Windows, macOS) with automated installation
2. **Serves both CI testing and desktop workstation** use cases
3. **Uses Nix for reproducibility** (fixed-output derivations, declarative configs)
4. **Composes cleanly** (mix any image with any runtime)
5. **Can be extracted to metacraft-labs/nixos-modules** for reuse across projects

**Next Steps**:

1. Review and approve this design
2. Begin Phase 1: Extract Ubuntu image builders to metacraft-labs/nixos-modules
3. Implement Phases 2-5 per milestone plan (M7-M24)

---

---

## Development Workflow & Directory Structure

### Project Structure

**Note**: As of M7-M9 completion (2026-01-23), Ubuntu VM builders and YAML automation have been extracted to `metacraft-labs/nixos-modules` for reusability. See Phase 1 section for details.

```
metacraft-labs/nixos-modules/               # Shared VM infrastructure (M7-M9)
├── packages/vm-automation/                # YAML automation engine
│   ├── default.nix                       # Package builder
│   ├── automation_engine.py              # Python implementation (684 lines)
│   └── configs/                          # Example YAML configs
│       ├── windows-11.yml
│       ├── macos-sequoia.yml
│       └── README.md
└── vm-images/ubuntu/                      # Ubuntu VM builders
    ├── default.nix                       # makeLinuxVM function
    └── cloud-init.nix                    # Cloud-init generator

agent-harbor/fleets/
├── flake.nix                              # Root Nix flake (imports from nixos-modules)
├── nix/
│   ├── vm-recipes/                         # VM-related utilities
│   │   ├── lib/
│   │   │   └── iso-fetchers.nix           # ISO/cloud image fetchers
│   │   └── builders/
│   │       ├── windows/                    # Windows VM builders (future - M10-M15)
│   │       │   ├── default.nix            # makeWindowsVM function
│   │       │   └── autounattend.nix       # Autounattend.xml generator
│   │       └── macos/                      # macOS VM builders (future - M16-M19)
│   │           ├── default.nix            # makeMacOSVM function
│   │           └── yaml-automation.nix    # YAML automation runner
│   ├── rust-toolchain.nix                  # Rust toolchain config
│   └── ah-cli.nix                          # Includes the in-process `ah lint` status/milestone linter
├── crates/
│   └── ah-harness-vm/                      # Rust VM lifecycle management
│       ├── src/
│       │   └── lib.rs                      # VMInstance, VMConfig, enroll_follower()
│       ├── tests/
│       │   ├── ubuntu_lifecycle.rs         # M0-M5 tests
│       │   └── ubuntu_enrollment.rs        # M6 test
│       └── Cargo.toml
├── specs/
│   ├── Public/
│   │   └── VM-Recipes-for-Multi-OS-Testing.status.md  # Milestone tracker
│   └── Internal/
│       └── Multi-OS-VM-Infrastructure-Architecture.md  # This document
└── vendor/
    └── vm-research/                        # Research repos (Lume, NixThePlanet, quickemu)
        ├── cua/
        │   ├── IMPLEMENTATION_GUIDE.md     # Extracted Lume patterns
        │   └── libs/lume/
        │       ├── src/Unattended/         # Swift reference implementation
        │       └── resources/              # Example YAML configs
        ├── NixThePlanet/                   # Expect-based macOS automation
        └── quickemu/                       # Multi-OS support patterns
```

### Nix Development Workflow

**IMPORTANT**: Always use `nix develop --command <cmd>` during development to ensure you're using the latest flake definitions.

#### Why `nix develop --command`?

When you modify `flake.nix` or any files in `nix/`, the Nix flake lock and evaluation cache may not pick up changes immediately. Using `nix develop --command` forces re-evaluation:

```bash
# ❌ BAD: May use stale flake evaluation
just build

# ✅ GOOD: Always uses latest flake definitions
nix develop --command just build
```

#### Common Development Commands

```bash
# Enter development shell (with all tools available)
nix develop

# Build specific VM package
nix develop --command nix build .#ubuntu-2404-vm

# Run tests with latest flake definitions
nix develop --command just test-rust-single ubuntu_enrollment

# Run all tests
nix develop --command just test-rust

# Check compilation
nix develop --command just check

# Lint code
nix develop --command just lint-rust

# Format code
nix develop --command just fmt-rust
```

#### Testing VM Images Locally

```bash
# Build Ubuntu VM image
nix build .#ubuntu-2404-vm

# The result is a symlink to the Nix store
ls -l result/
# result/ contains:
#   - ubuntu-2404.qcow2       # VM disk image
#   - cloud-init.iso          # Cloud-init configuration
#   - ssh-key/id_ed25519      # SSH key for 'agent' user
#   - run-vm.sh               # Helper script to start VM

# Run the VM (SSH on port 2224)
./result/run-vm.sh

# In another terminal, test SSH access
ssh -i ./result/ssh-key/id_ed25519 -p 2224 agent@localhost

# Stop the VM (from SSH)
sudo poweroff
```

#### Iterating on Flake Changes

When modifying `flake.nix` or `nix/vm-recipes/`:

```bash
# 1. Make changes to nix files
vim nix/vm-recipes/builders/linux/default.nix

# 2. Test changes with --command
nix develop --command nix build .#ubuntu-2404-vm

# 3. If successful, rebuild tests
nix develop --command just test-rust-single ubuntu_lifecycle

# 4. Commit when tests pass
git add nix/
git commit -m "feat(vm-recipes): add XYZ feature"
```

#### Using direnv for Automatic Shell Entry

The project uses `direnv` to automatically enter the Nix shell when you `cd` into the directory:

```bash
# One-time setup
direnv allow .

# Now the shell is automatically activated
cd /path/to/agent-harbor/fleets
# Environment loaded with all tools!

# Check available tools
which just
which cargo-nextest
which claude-code
```

**Note**: `direnv` caches the flake evaluation, so you may still want to use `nix develop --command` when testing flake changes to force re-evaluation.

---

## For Implementers: Where to Start

### If you're implementing from scratch (no access to external repos)

**Read these files in this repository**:

1. **This document** - High-level architecture, design decisions, and Python pseudocode
2. **`vendor/vm-research/cua/IMPLEMENTATION_GUIDE.md`** - Detailed implementation patterns extracted from Lume
   - YAML command format reference
   - OCR integration patterns (Apple Vision → Tesseract translation)
   - VNC automation engine architecture
   - Debug screenshot saving
   - Health check implementation
   - Common pitfalls and solutions

3. **Example YAML configs** (these work as-is):
   - `vendor/vm-research/cua/libs/lume/resources/unattended-sequoia.yml` - Full macOS Sequoia setup (300 lines)
   - `vendor/vm-research/cua/libs/lume/resources/unattended-tahoe.yml` - macOS 15 variant

4. **Reference implementations**:
   - `vendor/vm-research/cua/libs/lume/src/Unattended/VNCAutomation.swift` - Core execution engine (500 lines)
   - `vendor/vm-research/cua/libs/lume/src/Unattended/OCRService.swift` - Apple Vision OCR wrapper (200 lines)
   - `vendor/vm-research/NixThePlanet/makeDarwinImage/default.nix` - Expect script alternative (120 lines)

5. **Current VM infrastructure**:
   - `crates/ah-harness-vm/src/lib.rs` - Current Rust VM lifecycle management
   - `nix/vm-recipes/` - Existing Ubuntu VM builders

**You have everything needed to implement this without external network access.**

### Implementation order

1. **Phase 1** (Week 1): YAML parser + command enum + basic VNC integration
   - Use Python pseudocode from this document as starting point
   - Test with simple YAML: `<click_at 100,100>`, `<type 'hello'>`, `<delay 2>`

2. **Phase 2** (Week 2): OCR integration + text search
   - Tesseract on Linux, pytesseract wrapper
   - Exact match → substring match → regex fallback logic
   - Index-based selection (`index=-1` for last occurrence)

3. **Phase 3** (Week 3): Full command set + debug mode
   - All commands: wait, click, type, hotkey, delay
   - Debug screenshots with red crosshairs
   - OCR JSON tree logging

4. **Phase 4** (Week 4): Health checks + Nix packaging
   - SSH health check with retries
   - Wrap in Nix derivation
   - Create Ubuntu/Windows/macOS test configs

**Total estimated effort**: 4-6 weeks for full implementation with tests.

---

## References

### Local Resources (in this repo)

- **Implementation Guide**: `vendor/vm-research/cua/IMPLEMENTATION_GUIDE.md` - Extracted patterns from Lume
- **Example Configs**: `vendor/vm-research/cua/libs/lume/resources/unattended-*.yml`
- **Reference Implementation**: `vendor/vm-research/cua/libs/lume/src/Unattended/` (Swift sources)
- **Alternative Approach**: `vendor/vm-research/NixThePlanet/makeDarwinImage/` (Expect scripts)
- **Current VM Harness**: `crates/ah-harness-vm/src/lib.rs`
- **VM Recipes Status**: `specs/Public/VM-Recipes-for-Multi-OS-Testing.status.md`

### External Resources (optional, for background)

- [Lume (cua.ai)](https://github.com/trycua/cua/tree/main/libs/lume) - Original implementation
  - [Unattended Setup Documentation](https://cua.ai/docs/lume/guide/fundamentals/unattended-setup)
- [NixThePlanet](https://github.com/matthewcroughan/NixThePlanet) - Expect-based macOS automation
- [quickemu](https://github.com/quickemu-project/quickemu) - Multi-OS VM launcher
- [NixVirt](https://github.com/AshleyYakeley/NixVirt) - Declarative libvirt configuration
