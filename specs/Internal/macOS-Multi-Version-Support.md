# macOS Multi-Version Support Technical Design

**Date**: 2026-01-28
**Status**: Implemented
**Related ADR**: [ADR-macOS-Installation-Images.md](./ADR-macOS-Installation-Images.md)

## Overview

This document describes the technical architecture for supporting multiple macOS versions (Ventura 13.x, Sonoma 14.x, Sequoia 15.x, Tahoe 16.x) in Agent Harbor's VM infrastructure. The implementation enables reproducible, automated macOS VM builds on Linux/QEMU for multi-OS fleet testing.

### Goals

1. **Multi-Version Support**: Build VMs for macOS 13 (Ventura), 14 (Sonoma), 15 (Sequoia), and 16 (Tahoe)
2. **Linux/QEMU Compatibility**: Run on Linux hosts using QEMU/KVM (no macOS host required)
3. **Reproducibility**: Deterministic builds via Nix fixed-output derivations
4. **Automation**: Fully automated OOBE (Out-of-Box Experience) using VNC + OCR
5. **Offline Installation**: No internet required during VM build

## Architectural Decision: Software Update Catalog vs IPSW

**Decision**: Use Apple's Software Update Catalog approach (InstallAssistant.pkg + BaseSystem.dmg)

### Rationale

| Criterion                | Software Update Catalog                       | IPSW Files                                              |
| ------------------------ | --------------------------------------------- | ------------------------------------------------------- |
| Linux/QEMU Compatibility | ✅ Works with standard QEMU                   | ❌ Requires Apple Virtualization Framework (macOS only) |
| Tooling                  | ✅ Simple HTTP downloads, standard tools      | ❌ Proprietary format, complex extraction               |
| Determinism              | ✅ Nix FOD with SHA256 verification           | ⚠️ Requires custom hash computation                     |
| Documentation            | ✅ Community projects (OSX-KVM, NixThePlanet) | ❌ No official documentation                            |
| Future-proof             | ✅ All versions in catalog                    | ⚠️ IPSW availability varies                             |

### IPSW Analysis

IPSW (iPhone Software) files are Apple's restore image format, primarily designed for:

- Apple Silicon Macs using Apple Virtualization Framework
- Recovery/restore operations on physical devices
- macOS hosts running virtualization software (UTM, Parallels, etc.)

**Why IPSW doesn't work for our use case**:

1. **Platform Dependency**: Requires `VZMacOSRestoreImage` API from Apple's Virtualization Framework
2. **macOS Host Required**: Virtualization Framework only available on macOS 11+
3. **No Linux Support**: No documented way to extract/use IPSW contents on Linux
4. **Proprietary Format**: Binary structure with firmware, recovery, and system partitions
5. **QEMU Incompatibility**: QEMU lacks support for IPSW-specific features

See [ADR-macOS-Installation-Images.md](./ADR-macOS-Installation-Images.md) for detailed decision rationale.

## Component Architecture

### 1. Installation Image Fetchers

Located in: `nix/vm-recipes/lib/iso-fetchers.nix`

#### BaseSystem Fetcher

Downloads recovery image from Apple CDN using OSX-KVM's `fetch-macOS-v2.py`:

```nix
fetchMacOSBaseSystem {
  release = "sequoia";  # or "sonoma", "ventura"
  sha256 = "sha256-...";
}
```

**Output**: `BaseSystem.img` (HFS+ disk image containing macOS Recovery)

**Process**:

1. Run `fetch-macOS-v2.py --release <version>`
2. Download `BaseSystem.dmg` from Apple CDN
3. Convert DMG to raw IMG format using `qemu-img convert`
4. Hash verification via Nix fixed-output derivation

#### InstallAssistant Fetcher

Downloads full installer from Apple's Software Update Catalog:

```nix
fetchMacOSInstallAssistant {
  majorVersion = 15;  # Sequoia
  sha256 = "sha256-...";
}
```

**Script**: `nix/vm-recipes/lib/fetch-installassistant.py`

**Output**: ISO containing:

- `Install macOS <Version>.app/` - Full installer application
- `SharedSupport.dmg` - Installation resources

**Process**:

1. Download and parse Apple's software update catalog (plist format)
2. Filter products by macOS version (e.g., `VERSION_NAMES[15] = "Sequoia"`)
3. Extract `InstallAssistant.pkg` URL from catalog
4. Download PKG file (~12-14 GB)
5. Extract `Install macOS.app` from PKG using `pkgutil --expand-full`
6. Create ISO9660 image with `mkisofs`
7. Delete PKG to save disk space
8. Hash verification via Nix FOD

**Version Support**:

```python
VERSION_NAMES = {
    11: "Big Sur",
    12: "Monterey",
    13: "Ventura",
    14: "Sonoma",
    15: "Sequoia",
    16: "Tahoe",
}
```

### 2. VM Builder (Darwin)

Located in: `nix/vm-recipes/builders/darwin/default.nix`

#### Two-Stage Boot Process

**Stage 1: Installation**

1. Boot from BaseSystem.img via OpenCore
2. Mount InstallAssistant ISO at `/Volumes/InstallAssistant/`
3. Mount run_offline ISO at `/Volumes/run_offline/`
4. Run `run_offline.sh` to partition disk and trigger installation
5. Reboot into installed system

**Stage 2: OOBE Automation**

1. Boot from installed macOS disk
2. YAML automation engine navigates Setup Assistant
3. Create user account (`admin/admin`)
4. Enable SSH via `launchctl load -w /System/Library/LaunchDaemons/ssh.plist`
5. Health check via SSH (`sw_vers`)

#### Key Components

**OpenCore Bootloader**:

- Source: `github:kholia/OSX-KVM`
- Provides UEFI firmware for macOS on QEMU
- Files: `OpenCore.qcow2`, `OVMF_VARS.fd`

**run_offline.sh Script**:

- Disk detection with size-based matching (±1GB tolerance)
- Validation checks (not virtual, not read-only, not removable)
- Partition as APFS: `diskutil eraseDisk APFS "macOS" /dev/$diskToErase`
- Trigger installation: `open "Install macOS <Version>.app"`

**YAML Automation Engine**:

- Provided by: `inputs.nixos-modules.packages.yaml-automation-runner`
- VNC client + Tesseract OCR for screen text recognition
- Commands: `wait`, `click`, `click_at`, `type`, `key`, `hotkey`, `delay`

### 3. YAML Automation Configs

Located in: `nix/vm-recipes/configs/macos/`

#### Format Comparison

**Native YAML Format** (used by our configs):

```yaml
boot_wait: 30
boot_commands:
  - wait:
      text: 'Continue'
      timeout: 300
  - delay: 5
  - click: 'Continue'
```

**Lume's String-Based DSL** (not used):

```yaml
boot_commands:
  - "<wait 'Continue', timeout=300>"
  - '<delay 5>'
  - "<click 'Continue'>"
```

We use native YAML for better validation, IDE support, and consistency with the automation runner.

#### Version-Specific Configurations

| Version      | Config File              | Boot Wait | Key Differences                                                                                                                                                      |
| ------------ | ------------------------ | --------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Ventura (13) | `unattended-ventura.yml` | 45s       | Standard OOBE flow                                                                                                                                                   |
| Sonoma (14)  | `unattended-sonoma.yml`  | 45s       | Similar to Ventura                                                                                                                                                   |
| Sequoia (15) | `unattended-sequoia.yml` | 30s       | • Apple Account confirmation popup<br>• Siri 2-screen flow<br>• Update Mac Automatically screen                                                                      |
| Tahoe (16)   | `unattended-tahoe.yml`   | 30s       | • Migration Assistant: 3 tabs to "Set up as new"<br>• Account Creation: 6 tabs for avatar picker<br>• FileVault encryption screen<br>• Welcome: "Get Started" button |

#### Common OOBE Stages (All Versions)

1. Language/Region Selection
2. Accessibility Setup (skip)
3. Network Connection (offline mode)
4. Data & Privacy Notice
5. Migration Assistant (skip)
6. Terms and Conditions (agree)
7. Account Creation
8. Apple Account Sign-In (skip)
9. Location Services (disable)
10. Time Zone (UTC)
11. Analytics (disable)
12. Screen Time (skip)
13. Siri Setup
14. Choose Your Look (light/dark mode)
15. Desktop Setup
16. Enable SSH

#### Sequoia-Specific Stages

**Apple Account Confirmation Popup**:

```yaml
- wait:
    text: "Don't Skip"
    timeout: 30
- key: tab
- key: enter
```

**Siri 2-Screen Flow**:

```yaml
# Screen 1: Enable Siri
- click: 'Continue'

# Screen 2: Select Voice
- click: 'Choose For Me'

# Screen 3: Improve Siri
- click: 'Not Now'
- click: 'Continue'
```

**Update Mac Automatically**:

```yaml
- wait:
    text: 'Update Mac Automatically'
    timeout: 60
- click: 'Continue'
```

#### Tahoe-Specific Stages

**Migration Assistant Tab Navigation**:

```yaml
- wait:
    text: 'Transfer Your Data'
    timeout: 60
- delay: 20
# 3 tabs to reach "Set up as new"
- key: tab
- delay: 2
- key: tab
- delay: 2
- key: tab
- delay: 2
- key: space
```

**Account Creation with Avatar Picker**:

```yaml
- wait:
    text: 'Create a Mac Account'
    timeout: 120
# 6 tabs to skip avatar picker icons
- key: tab # Icon 1
- key: tab # Icon 2
- key: tab # Icon 3
- key: tab # Icon 4
- key: tab # Icon 5
- key: tab # Icon 6
# Now at Full Name field
- type: 'admin'
```

**FileVault Encryption Screen**:

```yaml
- wait:
    text: 'FileVault'
    timeout: 60
- click: 'Not Now'
- wait:
    text: 'Securely Encrypted'
    timeout: 30
- click: 'Continue'
```

### 4. Disk Detection Fix (Sonoma M14)

**Problem**: Original implementation used fragile JSON grep:

```bash
diskToErase=$(diskutil list -plist | plutil -convert json -o - - -r | \
  grep -B2 50000000000 | awk -F '"' '{print $4}' | tr -d '\n')
```

**Issues**:

- Assumed exact byte size appears in JSON
- Failed with Sonoma's different `diskutil` output format
- Silent failure led to cryptic error: `diskutil eraseDisk ... /dev/`

**Solution**: Multi-layered disk detection using `diskutil info`

Location: `nix/vm-recipes/builders/darwin/default.nix:89-155`

```bash
TARGET_SIZE=${toString diskSize}  # 50000000000
MIN_SIZE=$((TARGET_SIZE - 1073741824))  # -1GB tolerance
MAX_SIZE=$((TARGET_SIZE + 1073741824))  # +1GB tolerance

for disk in $DISKS; do
    # Extract size from stable "Total Size: ... (NNNNNN Bytes)" format
    disk_size=$(diskutil info "$disk" | grep "Total Size:" | \
                grep -oE '\([0-9]+ Bytes\)' | grep -oE '[0-9]+')

    # Size tolerance check
    if [ "$disk_size" -lt "$MIN_SIZE" ] || [ "$disk_size" -gt "$MAX_SIZE" ]; then
        continue
    fi

    # Validation checks
    disk_info=$(diskutil info "$disk")

    # Skip virtual disks (e.g., disk images)
    if echo "$disk_info" | grep -q "Virtual:.*Yes"; then
        continue
    fi

    # Skip read-only media
    if echo "$disk_info" | grep -q "Read-Only Media:.*Yes"; then
        continue
    fi

    # Skip removable media (e.g., USB drives)
    if echo "$disk_info" | grep -q "Removable Media:.*Yes"; then
        continue
    fi

    found_disk="$disk"
    break
done

if [ -z "$found_disk" ]; then
    echo "ERROR: Could not find suitable disk to erase"
    echo "Expected size: $TARGET_SIZE bytes (±1GB)"
    echo "Available disks:"
    diskutil list
    exit 1
fi
```

**Benefits**:

- Stable output format across macOS versions
- Size tolerance (±1GB) handles minor variations
- Multiple validation checks prevent wrong disk selection
- Clear error messages for debugging

## Package Structure

### Nix Packages (per version)

```
macos-<version>-basesystem       # BaseSystem.img fetcher
macos-<version>-installassistant # InstallAssistant ISO fetcher
macos-<version>-vm               # Full VM builder (30-60 min)
macos-<version>-vm-test          # Cached boot test (3 min)
```

### Build Configuration

| Version | SSH Port | VNC Display | Disk Size | Memory | CPUs |
| ------- | -------- | ----------- | --------- | ------ | ---- |
| Sonoma  | 2225     | 1           | 50GB      | 4GB    | 2    |
| Sequoia | 2226     | 2           | 50GB      | 4GB    | 2    |
| Tahoe   | 2227     | 3           | 50GB      | 4GB    | 2    |

### Health Check

All VMs include SSH-based health check:

```yaml
health_check:
  type: ssh
  host: 127.0.0.1
  port: 2226 # version-specific
  user: admin
  password: admin
  timeout: 30
  retries: 10
  retry_delay: 15
  command: 'sw_vers'
```

Expected output:

```
ProductName:  macOS
ProductVersion:  15.x.x
BuildVersion:  24Axxxx
```

## Testing Strategy

### Level 1: Fetcher Tests (Fast - 5 min)

```bash
nix build .#macos-sequoia-basesystem
nix build .#macos-sequoia-installassistant
```

**Validates**:

- Download URLs work
- Hashes match
- Files are valid disk images/ISOs

### Level 2: VM Build Tests (Slow - 30-60 min)

```bash
nix build .#macos-sequoia-vm --option sandbox false --no-link
```

**Validates**:

- Full OOBE automation
- SSH setup
- Account creation
- All UI screens handled correctly

**VNC Monitoring**:

```bash
vncviewer localhost:5902  # Sequoia (display 2)
vncviewer localhost:5903  # Tahoe (display 3)
```

### Level 3: Cached Boot Tests (Fast - 3 min)

```bash
nix build .#macos-sequoia-vm-test
```

**Validates**:

- Pre-built VMs boot correctly
- SSH works
- No regressions from VM image changes

### Manual Verification Checklist

Per version:

- [ ] VM boots within expected time
- [ ] All OOBE screens navigated correctly
- [ ] No unexpected popups or dialogs
- [ ] Account creation succeeds
- [ ] SSH enabled and accessible
- [ ] Auto-login configured
- [ ] Screen lock/sleep disabled
- [ ] Full disk access enabled
- [ ] Health check passes (`sw_vers` via SSH)

## Maintenance Guide

### Adding New macOS Versions

1. **Update fetch-installassistant.py**:

   ```python
   VERSION_NAMES = {
       # ... existing versions ...
       17: "NewVersion",  # Add new version
   }
   ```

2. **Create YAML config**:
   - Copy most recent version as template
   - Test manually via VNC to identify UI changes
   - Update `boot_commands` for new screens
   - Document differences in header comments

3. **Add Nix packages**:

   ```nix
   macos-newversion-basesystem = ...
   macos-newversion-installassistant = ...
   macos-newversion-vm = ...
   macos-newversion-vm-test = ...
   ```

4. **Build and iterate**:

   ```bash
   # Get hashes (use lib.fakeSha256 initially)
   nix build .#macos-newversion-basesystem --impure
   nix build .#macos-newversion-installassistant --impure

   # Update hashes in default.nix

   # Build VM and iterate on YAML config
   nix build .#macos-newversion-vm --option sandbox false --no-link
   ```

### Updating InstallAssistant Hashes

When Apple releases a new macOS update (e.g., 15.1.2):

1. Build will fail with hash mismatch:

   ```
   error: hash mismatch in fixed-output derivation
            specified: sha256-OLDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD=
               got:    sha256-NEWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW=
   ```

2. Copy new hash from error message

3. Update `default.nix`:

   ```nix
   macos-sequoia-installassistant =
     isoFetchers.fetchMacOSInstallAssistant {
       majorVersion = 15;
       sha256 = "sha256-NEWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW=";
     }
   ```

4. Document in git commit:

   ```
   feat(vm-recipes): Update Sequoia InstallAssistant to 15.1.2

   - Updated hash from 15.1.1 to 15.1.2
   - Apple released update on 2026-XX-XX
   - Verified build completes successfully
   ```

### Handling Apple Catalog Changes

If `fetch-installassistant.py` fails to find version:

1. **Check catalog URL** in `fetch-installassistant.py`:

   ```python
   CATALOG_URL = "https://swscan.apple.com/content/catalogs/others/..."
   ```

2. **Verify version in catalog**:

   ```bash
   ./nix/vm-recipes/lib/fetch-installassistant.py --list
   ```

3. **Update parsing logic** if Apple changes plist structure

### Debugging YAML Automation Failures

1. **Connect via VNC** to watch live:

   ```bash
   vncviewer localhost:590X
   ```

2. **Identify failure point** from screen

3. **Common issues**:
   - **Timing**: Increase `delay` or `timeout` values
   - **Text recognition**: Use partial text or different wait strategy
   - **UI changes**: Update click coordinates or tab navigation
   - **New screens**: Add missing stages to YAML config

4. **Update YAML config** and rebuild

5. **Document changes** in config comments

## Known Issues and Limitations

### macOS Version Availability

- **BaseSystem**: Apple maintains recovery images for recent versions only
- **InstallAssistant**: Catalog may remove old versions (e.g., macOS 11-12)
- **Mitigation**: Cache successful downloads in Nix store or binary cache

### QEMU Performance

- **Boot time**: 1-2 minutes (slower than native or Apple Virtualization Framework)
- **CPU**: macOS detects QEMU CPU features, may limit functionality
- **GPU**: No GPU acceleration (QXL graphics only)
- **Mitigation**: Increase memory to 6GB for cached boot tests

### OCR Reliability

- **False negatives**: Tesseract may miss text due to font rendering
- **Timing sensitivity**: Race conditions if screen hasn't fully rendered
- **Mitigation**: Use multiple text patterns, increase timeouts, add delays

### Disk Detection Edge Cases

- **Multiple disks**: Script selects first matching disk (may fail with USB drives attached)
- **Non-standard sizes**: ±1GB tolerance may not cover all cases
- **Mitigation**: Run in controlled environment (no external disks), adjust tolerance if needed

## References

### External Projects

- **OSX-KVM**: <https://github.com/kholia/OSX-KVM>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>M>
  - OpenCore bootloader for QEMU
  - `fetch-macOS-v2.py` for BaseSystem downloads

- **NixThePlanet**: <https://github.com/tpwrules/nixos-apple-silicon>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>n>
  - Inspiration for Nix-based macOS VM builds
  - Similar YAML automation approach

- **Lume**: <https://github.com/cloudandheat/cua>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>a>
  - Alternative automation framework (uses Apple Virtualization Framework)
  - Reference for UI flow changes in Sequoia/Tahoe

### Internal Documentation

- [ADR-macOS-Installation-Images.md](./ADR-macOS-Installation-Images.md) - IPSW vs Catalog decision
- [YAML-AUTOMATION-SCHEMA.md](../../nix/vm-recipes/configs/YAML-AUTOMATION-SCHEMA.md) - Automation format spec
- [VM-Recipes-for-Multi-OS-Testing.status.md](../../milestones/VM-Recipes-for-Multi-OS-Testing.status.md) - Implementation status

## Changelog

### 2026-01-28: Initial Implementation

- ✅ Ventura (13.x): Working and tested
- ✅ Sonoma (14.x): Disk detection bug fixed
- ✅ Sequoia (15.x): YAML config created, VM building
- ✅ Tahoe (16.x): YAML config created, ready to build

### Future Enhancements

- [ ] Automated hash updates via CI
- [ ] Binary cache for installation images
- [ ] Support for macOS 17+ when released
- [ ] Parallel VM builds for faster CI
- [ ] Snapshot-based incremental builds
