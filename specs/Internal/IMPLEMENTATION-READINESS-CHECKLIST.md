# Implementation Readiness Checklist

**Document**: Multi-OS-VM-Infrastructure-Architecture.md
**Updated**: 2026-01-23
**Status**: ✅ M7-M9 COMPLETED, Ready for M10-M15

---

## What Changed (M7-M9 Completion Update)

### 1. ✅ Phase 1 Migration COMPLETED

**Status**: Ubuntu VM builders and YAML automation extracted to nixos-modules

Current paths after M7-M9 completion:

- **Shared Infrastructure** (in `metacraft-labs/nixos-modules`):
  - `packages/vm-automation/` - YAML automation engine
  - `vm-images/ubuntu/` - Ubuntu VM builders (makeLinuxVM, cloud-init)
- **Local Utilities** (in `fleets`):
  - `nix/vm-recipes/lib/` - ISO fetchers
  - `crates/ah-harness-vm/` - Rust VM lifecycle management
  - `vendor/vm-research/cua/` - Lume reference implementation

### 2. ✅ Nix Development Workflow

**Added**: Comprehensive `nix develop --command` instructions

Key commands documented:

```bash
# ✅ GOOD: Always uses latest flake definitions
nix develop --command just build
nix develop --command nix build .#ubuntu-2404-vm
nix develop --command just test-rust-single ubuntu_enrollment

# ❌ BAD: May use stale flake evaluation
just build
```

**Why**: Nix flake evaluation cache can become stale when modifying `flake.nix` or `nix/` files.

### 3. ✅ Local Testing Instructions

Added step-by-step instructions for testing VM images:

```bash
# Build VM image
nix build .#ubuntu-2404-vm

# Inspect result
ls -l result/
# - ubuntu-2404.qcow2
# - cloud-init.iso
# - ssh-key/id_ed25519
# - run-vm.sh

# Run and test
./result/run-vm.sh
ssh -i ./result/ssh-key/id_ed25519 -p 2224 agent@localhost
```

### 4. ✅ Iteration Workflow

Added concrete example for modifying Nix files:

```bash
# 1. Make changes
vim nix/vm-recipes/builders/linux/default.nix

# 2. Test with --command
nix develop --command nix build .#ubuntu-2404-vm

# 3. Run tests
nix develop --command just test-rust-single ubuntu_lifecycle

# 4. Commit when passing
git commit -m "feat(vm-recipes): add XYZ"
```

### 5. ✅ direnv Integration

Documented automatic shell activation:

```bash
direnv allow .
cd /path/to/fleets
# Environment automatically loaded!
```

**Note**: direnv caches evaluations, so still use `nix develop --command` for flake changes.

### 6. ✅ Phase 1 Migration COMPLETED

**Status**: COMPLETED (2026-01-23)

**What was done**:

- ✅ Extracted `makeLinuxVM` from `fleets/nix/vm-recipes/builders/linux/` to `nixos-modules/vm-images/ubuntu/`
- ✅ Extracted cloud-init generator
- ✅ Created YAML automation engine in `nixos-modules/packages/vm-automation/`
- ✅ Updated fleets to import from nixos-modules
- ✅ Fixed lib.fileset evaluation issues
- ✅ Removed local copies from fleets
- ✅ All tests passing

**Current structure**:

```
metacraft-labs/nixos-modules/
├── packages/vm-automation/    # YAML automation (684 lines Python)
└── vm-images/ubuntu/          # Ubuntu VM builders

fleets/
└── flake.nix                  # Imports from nixos-modules
```

---

## Can a Third Party Implement Without External Repos?

### ✅ YES - Everything is in the repo

**Required files** (all present):

1. This architecture document - High-level design + Python pseudocode
2. `vendor/vm-research/cua/IMPLEMENTATION_GUIDE.md` - Extracted Lume patterns
3. `vendor/vm-research/cua/libs/lume/resources/*.yml` - Example YAML configs
4. `vendor/vm-research/cua/libs/lume/src/Unattended/*.swift` - Reference implementation
5. `vendor/vm-research/NixThePlanet/makeDarwinImage/default.nix` - Alternative approach
6. `crates/ah-harness-vm/src/lib.rs` - Rust VM harness
7. **✅ Completed**: Ubuntu builders and YAML automation in `metacraft-labs/nixos-modules`

**No external network access required** (besides nixos-modules dependency).

---

## Implementation Checklist for Third Party

### ✅ M7-M9: COMPLETED (Ubuntu + YAML Automation)

All base infrastructure is now in place:

- ✅ Ubuntu VM builders in nixos-modules
- ✅ YAML automation engine (684 lines Python)
- ✅ Example configs for Windows/macOS
- ✅ All tests passing

### M10-M15: Next Phase (Windows VMs)

**Goal**: Add Windows 11/10/Server image builders

#### Week 1: Setup & Familiarization

- [ ] Clone repo: `git clone <repo-url> && cd fleets`
- [ ] Allow direnv: `direnv allow .`
- [ ] Build existing Ubuntu VM: `nix build .#ubuntu-2404-vm`
- [ ] Test YAML automation: `nix build .#yaml-automation-runner`
- [ ] Run existing tests: `just test-rust-single ubuntu_lifecycle`
- [ ] Read architecture doc: `specs/Internal/Multi-OS-VM-Infrastructure-Architecture.md`
- [ ] Study YAML automation: `nixos-modules/packages/vm-automation/automation_engine.py`

#### Week 2-3: Windows Image Builders

- [ ] Create `nix/vm-recipes/builders/windows/default.nix`
- [ ] Implement autounattend.xml generator
- [ ] Fetch Windows ISOs (evaluation versions)
- [ ] Fetch VirtIO drivers from Fedora
- [ ] Create Windows QCOW2 image with automated installation
- [ ] Build package: `nix build .#windows-11-vm`

#### Week 4-5: Windows YAML Automation

- [ ] Create `configs/windows-11-oobe.yml`
- [ ] Test YAML automation against Windows OOBE
- [ ] Debug OCR issues (if any)
- [ ] Verify all OOBE steps complete
- [ ] Create `test_windows_enrollment.rs`

#### Week 6: Testing & Extraction

- [ ] All Windows VM tests passing
- [ ] Extract Windows builders to nixos-modules
- [ ] Update documentation
- [ ] Create PR with implementation

---

## Testing Commands Reference

```bash
# Build Ubuntu VM (M0-M6, ✅ working)
nix build .#ubuntu-2404-vm

# Build YAML automation runner (M7-M9, ✅ working)
nix build .#yaml-automation-runner

# Test yaml-automation-runner binary
./result/bin/yaml-automation-runner --help

# Run Ubuntu lifecycle tests (M0-M5, ✅ passing)
just test-rust-single ubuntu_lifecycle

# Run Ubuntu enrollment test (M6, ✅ passing)
just test-rust-single ubuntu_enrollment

# Test YAML automation with real VNC (example)
./result/bin/yaml-automation-runner \
  --config configs/windows-11.yml \
  --vnc-host 127.0.0.1 \
  --vnc-port 5900 \
  --debug

# Build both shared packages together
nix build .#yaml-automation-runner .#ubuntu-2404-vm

# Run all tests
just test-rust

# Check compilation
just check

# Lint
just lint-rust

# Format
just fmt-rust
```

**Note**: `nix develop --command` is no longer necessary for most commands since the dev shell is automatically activated by direnv.

---

## Key Documentation Sections

| Section               | Purpose                  | Location                                            |
| --------------------- | ------------------------ | --------------------------------------------------- |
| Architecture Overview | High-level design        | Architecture.md § "Proposed Architecture"           |
| Python Pseudocode     | Implementation reference | Architecture.md § "Python Implementation"           |
| YAML Command Format   | Config syntax            | IMPLEMENTATION_GUIDE.md § "YAML Command Format"     |
| OCR Integration       | Text recognition         | IMPLEMENTATION_GUIDE.md § "OCR Service"             |
| VNC Automation        | Execution engine         | IMPLEMENTATION_GUIDE.md § "VNC Automation Engine"   |
| Debug Mode            | Screenshot saving        | IMPLEMENTATION_GUIDE.md § "Debug Screenshot Saving" |
| Common Pitfalls       | Troubleshooting          | IMPLEMENTATION_GUIDE.md § "Common Pitfalls"         |
| Directory Structure   | File locations           | Architecture.md § "Development Workflow"            |
| Nix Workflow          | Build commands           | Architecture.md § "Nix Development Workflow"        |
| Migration Path        | M7-M24 plan              | Architecture.md § "Migration Path"                  |

---

## Success Criteria

### ✅ M7-M9 Completed

- ✅ YAML parser handles all Lume command formats
- ✅ OCR integration with Tesseract (Linux)
- ✅ VNC client framework (vncdotool integration)
- ✅ Index-based text selection (`index=-1` for last match)
- ✅ Debug mode with annotated screenshots + OCR JSON
- ✅ SSH health checks with retries
- ✅ Nix package builds successfully (`yaml-automation-runner`)
- ✅ All existing VM tests still pass (`ubuntu_lifecycle`)
- ✅ Extracted to nixos-modules for reusability

### M10-M15 Goals (Windows VMs)

- [ ] Windows image builders with autounattend.xml
- [ ] VirtIO driver integration
- [ ] Windows YAML automation tests pass
- [ ] test_windows_enrollment passes
- [ ] Extracted Windows builders to nixos-modules

---

## Estimated Effort

**M7-M9 (COMPLETED)**: ~84 hours actual

**M10-M15 (Windows VMs)**: Estimated 6 weeks

**Breakdown for M10-M15**:

- Week 1: Setup + familiarization (8h)
- Week 2-3: Windows builders + autounattend (40h)
- Week 4-5: YAML automation + testing (40h)
- Week 6: Extraction + docs (12h)

**Total**: ~100 hours for M10-M15

---

## Questions? Unclear Sections?

If any part of the documentation is unclear:

1. **Check IMPLEMENTATION_GUIDE.md** - More detailed patterns
2. **Study Swift sources** - `vendor/vm-research/cua/libs/lume/src/Unattended/*.swift`
3. **Compare with NixThePlanet** - Alternative Expect approach
4. **Read example YAMLs** - `vendor/vm-research/cua/libs/lume/resources/*.yml`

All resources are local - no external network required.

---

## Status: ✅ READY FOR IMPLEMENTATION

The architecture document is now:

- ✅ Complete with correct directory paths
- ✅ Includes Nix development workflow with `nix develop --command`
- ✅ Shows local testing procedures
- ✅ Documents iteration workflow
- ✅ References all local resources
- ✅ Provides concrete file locations
- ✅ Includes Python pseudocode (~500 lines)
- ✅ Links to detailed implementation guide
- ✅ Can be implemented by third party without external repos
