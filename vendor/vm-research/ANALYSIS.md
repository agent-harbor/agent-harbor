# VM Research Projects Analysis

**Date**: 2026-01-21
**Purpose**: Analysis of NixThePlanet and quickemu projects to inform improvements to Agent Harbor's VM-Recipes-for-Multi-OS-Testing implementation

## Executive Summary

This document analyzes two mature Nix-based VM building projects to extract best practices for the Agent Harbor VM testing infrastructure. Both projects demonstrate production-ready approaches to automating macOS, Windows, and Linux VM creation with Nix.

**Key Finding**: The Agent Harbor VM-Recipes implementation (M0-M4 complete) is on the right track but can benefit from several proven patterns from these reference implementations.

---

## Reference Projects Overview

### NixThePlanet

- **Repository**: <https://github.com/MatthewCroughan/NixThePlanet>
- **Focus**: Deterministic, reproducible VM images for macOS, Windows (3.0, 3.11, 98), MS-DOS
- **Key Innovation**: Tesseract OCR + TCL Expect for reliable GUI automation
- **Status**: Production-ready, CI-tested, includes repeatability tests

### quickemu

- **Repository**: <https://github.com/quickemu-project/quickemu>
- **Focus**: Simple QEMU wrapper supporting ~1000 OS editions
- **Key Innovation**: "Does the right thing" - automatic optimization and configuration
- **Status**: Mature project with extensive OS support and active community

---

## Technical Patterns Analysis

### 1. macOS VM Building (NixThePlanet)

#### Approach

```nix
# Two-stage installation process
1. Stage 1: Install from InstallAssistant.pkg to hard drive
   - Uses OpenCore bootloader
   - VNC + Tesseract OCR for screen reading
   - TCL Expect scripts for automation
   - Mouse jiggler prevents screensaver timeout

2. Stage 2: Continue installation without installer attached
   - OpenCore boot ordering issue workaround
   - SSH verification via ssh-keyscan
   - Graceful shutdown via sshpass
```

#### Key Techniques

**Fixed-Output Derivations**:

```nix
baseSystem-img = runCommand "BaseSystem.img" {
  outputHashAlgo = "sha256";
  outputHash = "sha256-Qy9Whu8pqHo+m6wHnCIqURAR53LYQKc0r87g9eHgnS4=";
  outputHashMode = "recursive";
} ''
  ./fetch-macOS-v2.py --shortname ventura
  dmg2img -i BaseSystem.dmg $out
''
```

**OCR-Based Automation**:

```bash
# Tesseract continuously monitors screen for text changes
tesseractScript = writeShellScript "tesseractScript" ''
  while true; do
    vncdo -s 127.0.0.1::5901 rcapture cap.png
    NEW_TEXT="$(tesseract cap.png stdout 2>/dev/null)"
    if [ "$TEXT" != "$NEW_TEXT" ]; then
      echo "$NEW_TEXT"
      TEXT="$NEW_TEXT"
    fi
  done
''
```

**Expect-Based Flow Control**:

```tcl
spawn ${tesseractScript}
expect "Continue"
exec ${qemuSendKeys} "\\<shift-meta_l-t>"
expect "Terminal"
exec ${qemuSendKeys} "sh /Volumes/run_offline/run_offline.sh<kp_enter>"
expect "Select Your Country or Region"
# ... continues through entire installation flow
```

**QEMU Interaction**:

```bash
# Send commands via QEMU monitor socket
qemuSendKeys = writeScript "qemuSendKeys" ''
  ruby ${./sendkeys} "$cleaned_input" | socat - unix-connect:qemu-monitor-socket
''

qemuSendMouse = writeScript "qemuSendMouse" ''
  echo mouse_move $1 $2 | socat - unix-connect:qemu-monitor-socket
  echo mouse_button 1 | socat - unix-connect:qemu-monitor-socket
''
```

**Performance Optimizations**:

- Virtio drivers for all disks and GPU
- Snapshot mode with QCOW2 overlays (base images remain pristine)
- Single CPU core/thread for determinism (avoids macOS race conditions)
- Network disabled during installation (offline mode)

**Verification**:

```bash
# SSH-based completion verification
while ! ssh-keyscan -p 2222 127.0.0.1; do
  sleep 3
  echo "SSH Not Ready"
done
sshpass -p admin ssh -p 2222 admin@127.0.0.1 'shutdown -h now'
```

#### Known Issues Documented

1. CPU timer compatibility issues on some AMD CPUs (Ryzen 2700U)
2. Race conditions on slow VMs - retry usually succeeds
3. macOS unclean SSH disconnection on shutdown (exit code 255 ignored)

---

### 2. Windows VM Building (quickemu)

#### VirtIO Driver Management

```bash
# Automatic VirtIO driver download
echo "Downloading VirtIO drivers..."
web_get "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso"

# Unattended installation for Windows 10/11
case ${RELEASE} in
    10|11)
        unattended_windows "${VM_PATH}"
        ;;
esac
```

#### Features Demonstrated

- Automatic hardware enumeration and optimization
- TPM 2.0 support for Windows 11
- VirtIO-webdavd file sharing
- EFI with SecureBoot support
- Automatic SSH port forwarding
- USB/smartcard pass-through

---

### 3. General VM Management Patterns

#### Configuration File Approach (quickemu)

Simple `.conf` files for each VM:

```bash
quickget nixos unstable minimal  # Downloads ISO + creates config
quickemu --vm nixos-unstable-minimal.conf  # Runs VM
```

#### QEMU Best Practices

```bash
# From NixThePlanet OpenCore-Boot.sh
-device virtio-vga-gl
-display sdl,gl=on
-device virtio-net-pci,netdev=net0
-device virtio-keyboard-pci
-device qemu-xhci,id=xhci
-device usb-kbd,bus=xhci.0
-device usb-tablet,bus=xhci.0
```

#### Snapshot and Overlay Pattern

```bash
# Base image remains read-only
qemu-img create -f qcow2 -b ${baseSystem-img} -F raw ./BaseSystem.qcow2
qemu-img create -f qcow2 -b ${installAssistant-iso} -F raw ./InstallAssistant.qcow2
qemu-img create -f qcow2 ./mac_hdd_ng.qcow2 ${diskSize}
```

---

## Gaps in Current Implementation

### Current Status (Agent Harbor VM-Recipes M0-M4)

✅ **Completed**:

- M0: Ubuntu cloud image fetching with FOD
- M1: Ubuntu VM boots to SSH
- M2: Ubuntu VM installs Nix via cloud-init
- M3: Ubuntu VM installs ah-followerd
- M4: Rust harness manages VM lifecycle

❌ **Not Yet Implemented** (M5-M24):

- M5: Rust harness executes commands via SSH
- M6: Ubuntu enrollment with access point
- M7-M11: Windows VM support
- M12-M16: macOS VM support
- M17-M21: Cross-OS fleet tests
- M22-M23: CI integration
- M24: Documentation

### Identified Gaps

#### 1. **macOS Implementation Strategy** (M12-M16)

**Current Plan**: Uses expect scripts and Tesseract OCR (M13)
**Gap**: Missing specific implementation details from proven approaches

**Recommendations**:

- **Adopt NixThePlanet's two-stage boot approach** - solves OpenCore + Virtio boot ordering
- **Use QEMU monitor socket** for keyboard/mouse automation (more reliable than VNC)
- **Implement mouse jiggler** to prevent screensaver timeouts
- **Single-core CPU during installation** for determinism (document multi-core for runtime)
- **Board ID management** - Apple changes OS compatibility per board ID frequently (see fetch-macOS-v2.py commit history)
- **Add repeatability tests** separate from functional tests

#### 2. **Windows Implementation Strategy** (M7-M11)

**Current Plan**: User-provided ISO + autounattend.xml generation
**Gap**: No VirtIO driver management strategy documented

**Recommendations**:

- **Automate VirtIO driver download** from Fedora virtio-win stable repository
- **Bundle drivers into installation** via separate ISO or floppy image attachment
- **Document TPM 2.0 requirements** for Windows 11 (QEMU `-tpmdev` + OVMF)
- **Consider Windows Server editions** for testing (different licensing/distribution model)
- **Add unattended.xml templates** for different Windows versions (10/11/Server 2019/2022)

#### 3. **VM Performance and Optimization** (All Milestones)

**Gap**: Limited documentation on QEMU optimization flags

**Recommendations**:

- **Document virtio device selection** (virtio-vga-gl, virtio-net-pci, virtio-blk-pci)
- **KVM acceleration documentation** already present (crates/ah-harness-vm/src/lib.rs:412)
- **Consider virtio-9p** for file sharing (alternative to Mutagen for Linux/macOS guests)
- **SPICE support** for clipboard sharing between host/guest
- **USB device pass-through** for hardware testing scenarios

#### 4. **Determinism and Reproducibility** (M22-M23)

**Gap**: No mention of hash pinning for VM images in CI

**Recommendations**:

- **Fixed-output derivations** for all fetched ISOs/installers with SHA256 hashes
- **Cachix strategy** already documented (M9, M14) - good!
- **Add image hash verification tests** to detect upstream changes
- **Document retry strategy** for non-deterministic installation failures
- **Separate build determinism** from runtime determinism (different CPU requirements)

#### 5. **Debugging and Observability** (All Milestones)

**Gap**: Limited debugging guidance for VM installation failures

**Recommendations**:

- **VNC access during builds** for debugging (NixThePlanet uses `__impure = true;` flag)
- **Screen capture on failure** - save VNC screenshots to `$out` when expect scripts fail
- **Serial console logging** in addition to VNC (QEMU `-serial` flag)
- **Structured logging** from expect scripts (already present in M1-M4 tests)
- **Timeout watchdogs** with actionable error messages

#### 6. **Multi-OS Testing Integration** (M17-M21)

**Gap**: Port allocation strategy not documented

**Recommendations**:

- **Document port allocation scheme**:
  - macOS: 2222 (SSH), 5900 (VNC)
  - Windows: 2223 (SSH), 5901 (VNC)
  - Ubuntu: 2224 (SSH), 5902 (VNC)
- **Add port conflict detection** in ah-harness-vm tests
- **Consider dynamic port allocation** for parallel test execution
- **Network isolation** - each test should use isolated bridge or NAT

#### 7. **File Sharing and Synchronization** (Multi-OS-Testing M6-M8)

**Gap**: Mutagen-only approach may not be optimal for all OS types

**Recommendations**:

- **VirtIO-9p for Linux/macOS** - faster than Mutagen for some workloads
- **VirtIO-webdavd for Windows** - native WebDAV support
- **Mutagen as fallback** for complex sync scenarios
- **Document performance characteristics** of each approach
- **Agent Harbor filesystem sync** should detect VM type and select optimal method

---

## Recommended Status File Enhancements

### For VM-Recipes-for-Multi-OS-Testing.status.md

#### M13 Enhancement (macOS Expect Automation Scripts)

**Add to Deliverables**:

- QEMU monitor socket automation (socat + sendkeys script)
- Mouse jiggler script for screensaver prevention
- Two-stage boot script wrappers (OpenCore-Boot.sh + OpenCore-Boot2.sh)
- Board ID management documentation

**Add to Verification**:

```bash
# Additional verification steps
nix build .#macos-installer-automation
# Verify mouse jiggler prevents screensaver
test -f ./result/bin/mouse-jiggler
# Verify QEMU sendkeys script exists
test -f ./result/bin/qemu-sendkeys
# Verify two-stage boot approach
grep "OpenCore-Boot2.sh" ./result/bin/install-macos
```

**Add to Implementation Notes**:

- Document CPU core limitation (single-core during install for determinism)
- Document known AMD CPU timer issues
- Add retry strategy for race conditions on slow systems
- Reference NixThePlanet's proven expect script patterns

#### M14 Enhancement (macOS VM Installs)

**Add to Deliverables**:

- VNC screenshot capture on failure
- Serial console logging
- Repeatability test mode (`repeatabilityTest ? false` parameter)

**Add Known Issues Section**:

```markdown
### Known Issues

1. **CPU Timer Compatibility**: Some AMD CPUs (e.g., Ryzen 2700U) experience boot failures with multiple cores. Mitigation: Use `-smp 1` during installation.
2. **Installation Race Conditions**: macOS installer may hang if VM is too slow. Mitigation: Automatic retry once; increase disk I/O if persistent.
3. **Board ID Changes**: Apple routinely updates which macOS versions are compatible with specific board IDs. Mitigation: Pin board ID in fetch-macOS-v2.py; update quarterly.
4. **Unclean SSH Shutdown**: macOS terminates SSH with exit code 255 on shutdown. Mitigation: Ignore exit code 255 in poweroff wrapper.
```

#### M8 Enhancement (Windows Unattended Install Config)

**Add to Deliverables**:

- VirtIO driver integration method (ISO attachment)
- TPM 2.0 emulation configuration for Windows 11
- Templates for Windows 10, 11, Server 2019, Server 2022

**Add to Verification**:

```bash
# Enhanced verification
nix build .#windows-autounattend-xml
xmllint --schema autounattend.xsd ./result
grep "OpenSSH.Server" ./result
grep "<ComputerName>win11-follower</ComputerName>" ./result
# NEW: Verify VirtIO driver paths
grep "virtio-win" ./result
# NEW: Verify TPM 2.0 settings for Win11
grep -i "tpm" ./result || echo "TPM not required for this version"
```

#### New Milestone: M4.5 — VM Performance Optimization

**Status**: ❌ Not Started
**Depends**: M4
**Goal**: Document and test QEMU performance optimizations

**Deliverables**:

- Performance comparison: Virtio vs IDE disks, VGA vs QXL vs virtio-vga
- KVM acceleration requirements and fallback behavior
- CPU topology recommendations (cores/threads/sockets)
- Memory allocation guidelines (minimum, recommended, maximum)
- Documentation: `docs/VM-Performance-Tuning.md`

**Verification**:

```bash
# Automated benchmarks
cargo test -p ah-harness-vm vm_performance_comparison
# Test should measure:
# 1. Boot time with different configurations
# 2. Disk I/O with virtio vs IDE
# 3. Network throughput with virtio-net vs e1000
# 4. Memory overhead comparisons
# Success: Results documented in test output, recommendations extracted
```

---

## Implementation Priority Matrix

| Enhancement                    | Complexity | Impact | Priority | Milestone             |
| ------------------------------ | ---------- | ------ | -------- | --------------------- |
| VirtIO driver automation       | Low        | High   | **P0**   | M8                    |
| QEMU monitor socket automation | Medium     | High   | **P0**   | M13                   |
| Mouse jiggler implementation   | Low        | Medium | **P1**   | M13                   |
| Two-stage macOS boot           | Medium     | High   | **P0**   | M14                   |
| Fixed-output derivations       | Low        | High   | **P0**   | M0, M7, M12 (verify)  |
| VNC screenshot on failure      | Low        | Medium | **P1**   | M14                   |
| Port allocation scheme         | Low        | High   | **P0**   | M17                   |
| Performance optimization docs  | Medium     | Medium | **P2**   | M4.5 (new)            |
| VirtIO-9p file sharing         | High       | Low    | **P3**   | M8 (Multi-OS-Testing) |
| Repeatability tests            | Medium     | Medium | **P2**   | M14                   |

**Priority Definitions**:

- **P0**: Must-have for milestone completion (blocks further progress)
- **P1**: Should-have for production quality (improves reliability significantly)
- **P2**: Nice-to-have for completeness (polish and documentation)
- **P3**: Future enhancement (alternative approaches, advanced features)

---

## Code Reuse Opportunities

### 1. NixThePlanet sendkeys Script

**Location**: `vendor/vm-research/NixThePlanet/makeDarwinImage/sendkeys`
**Language**: Ruby
**Purpose**: Converts human-readable key sequences to QEMU monitor commands

**Integration Point**: M13 (macOS Expect Automation Scripts)

**Recommendation**: Adapt or rewrite in shell/Nix for consistency with current codebase. The logic is straightforward:

```ruby
# Example key mapping
"<tab>" -> "sendkey tab"
"<shift-tab>" -> "sendkey shift-tab"
"hello" -> "sendkey h e l l o"
```

### 2. NixThePlanet Tesseract OCR Wrapper

**Location**: `vendor/vm-research/NixThePlanet/makeDarwinImage/default.nix:31-47`
**Purpose**: Continuous screen monitoring with text change detection

**Integration Point**: M13 (macOS Automation)

**Recommendation**: Reuse as-is with minor modifications:

- Add JSON output mode for structured logging
- Implement configurable polling interval
- Add region-of-interest cropping for faster OCR

### 3. quickemu OS Info Database

**Location**: `vendor/vm-research/quickemu/quickget` (os_info function)
**Purpose**: Metadata for ~1000 OS editions (URLs, credentials, descriptions)

**Integration Point**: M24 (Documentation), Future expansion

**Recommendation**: Extract as reference for:

- Default credentials documentation
- Homepage/info links for each OS
- Inspiration for additional OS support beyond Ubuntu/Windows/macOS

---

## Testing Strategy Recommendations

### 1. Separate Build Tests from Runtime Tests

```rust
// Build determinism test (M22)
#[test]
fn macos_vm_build_determinism() {
    // Build same VM twice, compare hashes
    let build1 = nix_build(".#macos-ventura-vm");
    let build2 = nix_build(".#macos-ventura-vm");
    assert_eq!(build1.hash, build2.hash);
}

// Runtime functionality test (M15)
#[test]
fn macos_vm_boots_and_ssh() {
    let vm = VMInstance::new(cached_macos_vm_config());
    vm.start()?;
    vm.wait_for_ssh(Duration::from_secs(120))?;
    let result = vm.exec("sw_vers")?;
    assert!(result.stdout.contains("macOS"));
}
```

### 2. Failure Injection Tests

```rust
// Test retry logic for installation failures
#[test]
fn macos_install_recovers_from_timeout() {
    // Simulate slow VM by limiting CPU
    let result = install_macos_with_failure_injection(FailureMode::Timeout);
    assert!(result.retry_count > 0);
    assert!(result.success);
}
```

### 3. Performance Regression Tests

```rust
#[test]
fn vm_boot_time_within_threshold() {
    let vm = VMInstance::new(ubuntu_config());
    let start = Instant::now();
    vm.start_and_wait_ssh()?;
    let boot_time = start.elapsed();

    // Regression threshold: Ubuntu should boot in <60s
    assert!(boot_time < Duration::from_secs(60),
        "Boot time {}s exceeds 60s threshold", boot_time.as_secs());
}
```

---

## Documentation Enhancements

### For Multi-OS-Testing.status.md

**M5 Enhancement** - Add reference to VM-Recipes:

```markdown
## M5 — Simulation Harness (Cross-Platform VMs)

**Implementation Plan**: See [`VM-Recipes-for-Multi-OS-Testing.md`](VM-Recipes-for-Multi-OS-Testing.md)...

**Lessons from Reference Implementations**:

- NixThePlanet demonstrates OCR + Expect automation for macOS GUI installation
- quickemu shows automatic hardware optimization and VirtIO driver management
- Both projects use fixed-output derivations for reproducible builds
- Performance considerations: Virtio drivers, KVM acceleration, snapshot overlays

**Integration Points**:

- ah-harness-vm Rust crate (M4 complete) provides lifecycle management
- Cloud-init for Linux, autounattend.xml for Windows, Expect+OCR for macOS
- VirtIO drivers improve performance across all guest OS types
- Mutagen sync can be supplemented with VirtIO-9p for Linux/macOS guests
```

### New Document: `docs/VM-Performance-Tuning.md`

```markdown
# VM Performance Tuning Guide

## QEMU Device Selection

### Disk Controllers

- **virtio-blk-pci**: Best performance for Linux/Windows with VirtIO drivers
- **virtio-scsi**: Required for TRIM/discard support
- **IDE**: Fallback for older guest OSes without VirtIO support
- **NVMe**: Modern alternative to virtio-blk, supported in recent guests

### Network Adapters

- **virtio-net-pci**: Best performance (10-40 Gbps)
- **e1000e**: Intel gigabit emulation (1 Gbps, higher CPU overhead)
- **rtl8139**: Legacy fallback (100 Mbps)

### Graphics

- **virtio-vga-gl**: Hardware-accelerated, best for modern Linux
- **qxl**: SPICE-optimized, good for remote desktop scenarios
- **std VGA**: Minimal fallback

## CPU Topology

- Installation: `-smp 1` (single core for determinism)
- Runtime: `-smp cores=4,threads=1,sockets=1` (match host capabilities)
- macOS caveat: Some AMD CPUs require single-core mode always

## Memory Allocation

| Guest OS      | Minimum | Recommended | Notes                                |
| ------------- | ------- | ----------- | ------------------------------------ |
| Ubuntu 22.04  | 2 GB    | 4 GB        | 1 GB for server, 2 GB+ for desktop   |
| Windows 10    | 4 GB    | 8 GB        | TPM 2.0 requires OVMF firmware       |
| Windows 11    | 4 GB    | 8 GB        | Strict TPM + SecureBoot requirements |
| macOS Ventura | 4 GB    | 8 GB        | Graphics acceleration needs more RAM |

## Benchmarking Results

(To be populated by M4.5 tests)
```

---

## Next Steps

### Immediate Actions (Before M5)

1. ✅ **Review vendor research projects** - DONE
2. **Update M12-M14 milestones** with NixThePlanet patterns
3. **Update M7-M9 milestones** with VirtIO driver automation
4. **Add M4.5** performance optimization milestone
5. **Create VM-Performance-Tuning.md** documentation skeleton

### Short-Term (M5-M16)

1. **Implement QEMU monitor socket automation** for macOS (M13)
2. **Add VirtIO driver management** for Windows (M8)
3. **Test two-stage boot approach** for macOS (M14)
4. **Document port allocation scheme** in ah-harness-vm (M4)

### Long-Term (M17-M24)

1. **Performance comparison tests** across virtio/IDE/NVMe (M4.5)
2. **CI repeatability tests** for image builds (M22)
3. **VirtIO-9p evaluation** as Mutagen alternative (Multi-OS-Testing M8)
4. **Expand OS support** using quickemu patterns (post-M24)

---

## Conclusion

Both NixThePlanet and quickemu demonstrate mature, production-ready approaches to VM automation with Nix. The Agent Harbor VM-Recipes implementation is well-architected and on track. Key recommendations:

**Critical Path Items**:

1. Adopt NixThePlanet's two-stage macOS boot and OCR automation (M13-M14)
2. Implement VirtIO driver automation for Windows (M8)
3. Document performance optimization patterns (M4.5)
4. Ensure fixed-output derivations for all fetched images (M0, M7, M12)

**Quality Improvements**:

1. Add repeatability tests separate from functional tests
2. Implement VNC screenshot capture on failures
3. Document known issues and retry strategies
4. Create comprehensive performance tuning guide

**Future Enhancements**:

1. Evaluate VirtIO-9p vs Mutagen for file sharing
2. Expand OS support beyond Ubuntu/Windows/macOS
3. Add SPICE support for clipboard sharing
4. Consider USB pass-through for hardware testing

The vendor research has validated the current implementation direction while highlighting specific technical details that will accelerate M5-M24 completion.

---

## References

1. NixThePlanet: <https://github.com/MatthewCroughan/NixThePlanet>
2. quickemu: <https://github.com/quickemu-project/quickemu>
3. OSX-KVM: <https://github.com/kholia/OSX-KVM>
4. Fedora VirtIO Drivers: <https://fedorapeople.org/groups/virt/virtio-win/>
5. QEMU Documentation: <https://www.qemu.org/docs/master/>
6. OpenCore Bootloader: <https://github.com/acidanthera/OpenCorePkg>

---

**Analysis Prepared By**: Claude Code
**Status File Owner**: Agent Harbor Team
**Next Review**: After M5-M6 completion
