# Migration Plan: VM Recipes from Fleets to nixos-modules

## Executive Summary

This plan outlines the migration of VM installation automation infrastructure from `agent-harbor/fleets` to `metacraft-labs/nixos-modules`, enabling other projects to create VMs by depending on nixos-modules.

**Goal**: Create a reusable VM infrastructure library in nixos-modules that supports:

- CI VMs (headless, automated testing)
- Desktop VMs (high-performance, interactive use)
- Multi-OS support (Ubuntu, Windows, macOS)

## Current State Analysis

### Code Location Comparison

| Component                | fleets Location                                 | nixos-modules Location                             | Status                              |
| ------------------------ | ----------------------------------------------- | -------------------------------------------------- | ----------------------------------- |
| Linux VM Builder         | -                                               | `vm-images/ubuntu/`                                | ✅ Already in nixos-modules         |
| Python Automation Engine | `builders/yaml-automation/automation_engine.py` | `packages/vm-automation/automation_engine.py`      | ⚠️ Duplicated (different versions)  |
| macOS Configs            | `configs/macos/*.yml` (4 versions)              | `packages/vm-automation/configs/macos-sequoia.yml` | ❌ fleets has more complete configs |
| Windows Configs          | `configs/windows/*.yml`                         | `packages/vm-automation/configs/windows-11.yml`    | ❌ fleets has more complete configs |
| macOS VM Builder         | `builders/darwin/default.nix`                   | -                                                  | ❌ Not in nixos-modules             |
| Windows VM Builder       | `builders/windows/default.nix`                  | -                                                  | ❌ Not in nixos-modules             |
| ISO Fetchers             | `lib/iso-fetchers.nix`                          | -                                                  | ❌ Not in nixos-modules             |
| Rust Harness             | `crates/ah-harness-vm/`                         | -                                                  | ⏸️ Fleets-specific, consider later  |

### Critical Finding: YAML Format Inconsistency

**nixos-modules has a bug**: The `automation_engine.py` was updated (commit f673171) to remove legacy string format support, but the YAML configs still use the legacy format:

```yaml
# nixos-modules config (BROKEN - uses legacy string format)
- '<wait "Continue", timeout=300>'
- '<delay 5>'
- '<click "Agree", index=-1>'
```

**fleets configs use the correct native YAML format**:

```yaml
# fleets config (CORRECT - native YAML)
- wait:
    text: 'Continue'
    timeout: 300
- delay: 5
- click:
    text: 'Agree'
    index: -1
```

**Resolution**: The fleets configs should replace the broken nixos-modules configs.

## Migration Phases

### Phase 1: Fix nixos-modules Configs (Urgent)

**Goal**: Fix the broken YAML configs in nixos-modules by migrating the correct native-format configs from fleets.

**Files to migrate**:

- `fleets/configs/macos/unattended-sequoia.yml` → `nixos-modules/packages/vm-automation/configs/macos-sequoia.yml`
- `fleets/configs/macos/unattended-sonoma.yml` → `nixos-modules/packages/vm-automation/configs/macos-sonoma.yml` (NEW)
- `fleets/configs/windows/unattended-windows11.yml` → `nixos-modules/packages/vm-automation/configs/windows-11.yml`

**Actions**:

1. Copy the native YAML format configs from fleets to nixos-modules
2. Update references and comments for the new location
3. Verify configs work with the updated automation engine
4. Delete the broken legacy-format configs

### Phase 2: Migrate ISO Fetchers Library

**Goal**: Move image fetching functions to nixos-modules for reuse.

**Files to migrate**:

- `fleets/lib/iso-fetchers.nix` → `nixos-modules/vm-images/lib/iso-fetchers.nix`
- `fleets/lib/fetch-installassistant.py` → `nixos-modules/vm-images/lib/fetch-installassistant.py`

**Functions to include**:

- `fetchUbuntuCloudImage` - Ubuntu cloud images from official CDN
- `fetchMacOSBaseSystem` - macOS BaseSystem from Apple CDN (via OSX-KVM)
- `fetchMacOSInstallAssistant` - macOS InstallAssistant with dynamic version discovery
- `fetchVirtIODrivers` - Windows VirtIO drivers from Fedora
- `validateWindowsISO` - Windows ISO structure validation

**Dependencies**:

- Add `osx-kvm` as a flake input to nixos-modules
- Add required packages: `dmg2img`, `cdrkit`, `xar`, `pbzx`, `cpio`, `p7zip`

### Phase 3: Migrate macOS VM Builder

**Goal**: Enable building macOS VMs from nixos-modules.

**Files to migrate**:

- `fleets/builders/darwin/default.nix` → `nixos-modules/vm-images/darwin/default.nix`

**Key Functions**:

- `makeDarwinVM` - Full macOS VM installation with OpenCore
- `makeDarwinCachedBootTest` - Boot verification for pre-built VMs
- `makeDarwinRunScript` - Manual run script generation

**Configuration**:

- Support multiple macOS versions (Ventura, Sonoma, Sequoia, Tahoe)
- Two-stage boot process (install + continue)
- Apple SMC emulation for Mac hardware
- SSH-based graceful shutdown

**Dependencies**:

- OpenCore bootloader (from OSX-KVM)
- Apple SMC key for QEMU
- YAML automation runner (already in nixos-modules)

### Phase 4: Migrate Windows VM Builder

**Goal**: Enable building Windows VMs from nixos-modules.

**Files to migrate**:

- `fleets/builders/windows/default.nix` → `nixos-modules/vm-images/windows/default.nix`
- `fleets/configs/windows/autounattend.xml` → `nixos-modules/vm-images/windows/autounattend.xml`
- `fleets/configs/windows/virtio-driver-check.ps1` → `nixos-modules/vm-images/windows/virtio-driver-check.ps1`

**Key Functions**:

- `generateAutounattendXml` - Parametric answer file generation
- `makeAutounattendFloppy` - Floppy disk image creation
- `makeWindowsVM` - Full Windows VM installation
- `makeWindowsCachedBootTest` - Boot verification

**Configuration**:

- Support Windows 10, 11, Server 2019, Server 2022
- VirtIO driver integration
- TPM 2.0 emulation for Windows 11
- UEFI/SecureBoot support
- Timezone mapping (IANA → Windows format)

### Phase 5: Create Unified Module Interface

**Goal**: Provide a clean API for consuming projects.

**New file**: `nixos-modules/vm-images/default.nix`

```nix
{ pkgs, lib, ... }:
{
  # Image fetchers
  iso-fetchers = import ./lib/iso-fetchers.nix { inherit pkgs lib; };

  # VM builders
  linux = import ./ubuntu { inherit pkgs lib; };
  darwin = import ./darwin { inherit pkgs lib; };
  windows = import ./windows { inherit pkgs lib; };

  # Automation engine
  yaml-automation-runner = pkgs.callPackage ../packages/vm-automation { };

  # Pre-built image packages (for flake outputs)
  packages = {
    # Ubuntu variants
    ubuntu-2404-vm = linux.makeLinuxVM { ... };
    ubuntu-2404-vm-with-nix = linux.makeLinuxVM { installNix = true; ... };

    # macOS variants (Linux-only, requires KVM)
    macos-sonoma-vm = darwin.makeDarwinVM { release = "sonoma"; };
    macos-sequoia-vm = darwin.makeDarwinVM { release = "sequoia"; };

    # Windows variants (requires user-provided ISO)
    windows-11-vm = windows.makeWindowsVM { version = "11"; };
  };
}
```

### Phase 6: Update Fleets to Use nixos-modules

**Goal**: Remove duplicated code from fleets and depend on nixos-modules.

**Changes to fleets**:

1. Remove `nix/vm-recipes/builders/` directory (migrated to nixos-modules)
2. Remove `nix/vm-recipes/configs/` directory (migrated to nixos-modules)
3. Remove `nix/vm-recipes/lib/` directory (migrated to nixos-modules)
4. Update `nix/vm-recipes/default.nix` to import from nixos-modules
5. Keep `crates/ah-harness-vm/` (fleets-specific Rust integration)

**New fleets integration**:

```nix
# nix/vm-recipes/default.nix (simplified)
{ inputs, ... }:
let
  vmImages = import (inputs.nixos-modules + /vm-images) {
    inherit pkgs lib;
  };
in {
  packages = vmImages.packages // {
    # Fleets-specific: VMs with ah-followerd installed
    ubuntu-2404-vm-with-followerd = vmImages.linux.makeLinuxVM {
      ahFollowerdPath = packages.ah-followerd;
    };
  };
}
```

## Directory Structure After Migration

### nixos-modules Repository

```
metacraft-labs/nixos-modules/
├── vm-images/
│   ├── default.nix              # Unified module interface
│   ├── lib/
│   │   ├── iso-fetchers.nix     # Image fetching functions
│   │   └── fetch-installassistant.py
│   ├── ubuntu/
│   │   ├── default.nix          # Linux VM builder (existing)
│   │   └── cloud-init.nix       # Cloud-init generator (existing)
│   ├── darwin/
│   │   └── default.nix          # macOS VM builder (NEW)
│   └── windows/
│       ├── default.nix          # Windows VM builder (NEW)
│       ├── autounattend.xml     # Answer file template (NEW)
│       └── virtio-driver-check.ps1 (NEW)
├── packages/
│   └── vm-automation/
│       ├── automation_engine.py # Python engine (existing, fixed)
│       ├── default.nix          # Package definition (existing)
│       └── configs/
│           ├── README.md
│           ├── macos-sequoia.yml # Native YAML (REPLACED)
│           ├── macos-sonoma.yml  # Native YAML (NEW)
│           ├── macos-tahoe.yml   # Native YAML (NEW)
│           └── windows-11.yml    # Native YAML (REPLACED)
└── flake.nix                    # Add osx-kvm input
```

### agent-harbor/fleets Repository (After Migration)

```
agent-harbor/fleets/
├── nix/
│   ├── packages.nix             # ah-followerd package
│   └── vm-recipes/
│       └── default.nix          # Thin wrapper importing nixos-modules
├── crates/
│   └── ah-harness-vm/           # Rust harness (unchanged)
└── flake.nix                    # Depends on nixos-modules
```

## Migration Order and Dependencies

```
Phase 1 ──► Phase 2 ──► Phase 3 ──┐
                                  │
                                  ▼
              Phase 4 ──► Phase 5 ──► Phase 6
```

- **Phase 1** (Configs) can start immediately
- **Phase 2** (ISO Fetchers) can start immediately, in parallel with Phase 1
- **Phase 3** (macOS Builder) depends on Phase 2
- **Phase 4** (Windows Builder) depends on Phase 2, can run parallel to Phase 3
- **Phase 5** (Unified Interface) depends on Phases 3 and 4
- **Phase 6** (Fleets Update) depends on Phase 5

## Testing Strategy

### Unit Testing

- Verify YAML configs parse correctly
- Verify ISO fetcher functions with mock URLs
- Verify autounattend.xml generation produces valid XML

### Integration Testing

- Build Ubuntu VM and verify SSH access
- Build macOS VM with VNC monitoring (manual, 40-60 min)
- Build Windows VM with VNC monitoring (manual, 30-40 min)

### Compatibility Testing

- Verify fleets still works after migration
- Verify personal Nix configurations can import VM builders
- Verify CI workflows still function

## Risks and Mitigations

| Risk                         | Impact | Mitigation                                                    |
| ---------------------------- | ------ | ------------------------------------------------------------- |
| Breaking fleets builds       | High   | Use flake override mechanism to test locally before merging   |
| macOS/Windows build failures | Medium | Keep manual verification checkpoints, document recovery steps |
| OSX-KVM dependency issues    | Medium | Pin specific commit, document Apple CDN volatility            |
| Format migration bugs        | Low    | Comprehensive YAML schema validation                          |

## Timeline Estimate

| Phase     | Effort          | Dependencies |
| --------- | --------------- | ------------ |
| Phase 1   | 2-4 hours       | None         |
| Phase 2   | 4-6 hours       | None         |
| Phase 3   | 8-12 hours      | Phase 2      |
| Phase 4   | 6-8 hours       | Phase 2      |
| Phase 5   | 4-6 hours       | Phases 3, 4  |
| Phase 6   | 4-6 hours       | Phase 5      |
| **Total** | **28-42 hours** |              |

## Success Criteria

1. ✅ nixos-modules can build Ubuntu VMs independently
2. ✅ nixos-modules can build macOS VMs independently
3. ✅ nixos-modules can build Windows VMs independently
4. ✅ YAML automation configs use native format and work correctly
5. ✅ fleets uses nixos-modules for all VM functionality
6. ✅ Personal Nix configurations can depend on nixos-modules for VMs
7. ✅ No code duplication between repositories
8. ✅ All existing tests continue to pass

## Open Questions

1. **Rust harness migration?** Should `ah-harness-vm` be migrated to nixos-modules or remain fleets-specific?
   - **Recommendation**: Keep in fleets initially; it has tight integration with ah-followerd

2. **Desktop VM configuration?** What additional features are needed for desktop VMs vs CI VMs?
   - GPU passthrough configuration
   - Larger disk/memory defaults
   - Display resolution options
   - Persistence mode (vs snapshot mode)

3. **Version pinning strategy?** How to handle Apple CDN changes for macOS images?
   - Document board ID pinning
   - Consider caching InstallAssistant packages
   - Quarterly review of macOS compatibility
