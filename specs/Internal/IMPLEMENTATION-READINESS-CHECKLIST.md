# Implementation Readiness Checklist

**Document**: Multi-OS-VM-Infrastructure-Architecture.md
**Updated**: 2026-01-23
**Status**: ✅ Ready for third-party implementation

---

## What Changed

### 1. ✅ Correct Directory Paths

**Added Section**: "Development Workflow & Directory Structure"

All paths now match the actual repository structure:

- `fleets/nix/vm-recipes/builders/linux/` - Current Ubuntu VM builders
- `fleets/nix/vm-recipes/lib/` - ISO fetchers and utilities
- `fleets/crates/ah-harness-vm/` - Rust VM lifecycle management
- `fleets/vendor/vm-research/cua/` - Lume reference implementation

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

### 6. ✅ Phase 1 Migration with Real Paths

Updated Phase 1 (M7-M9) with actual file locations:

**Before** (vague):

- Extract from "fleets/nix/vm-recipes/default.nix"

**After** (concrete):

- Extract from `nix/vm-recipes/builders/linux/default.nix`
- Current function: `makeLinuxVM`
- Files to extract: `default.nix`, `cloud-init.nix`
- Target: `metacraft-labs/nixos-modules/vm-images/ubuntu/`

### 7. ✅ Intermediate Development Structure

Added "Intermediate Structure" section showing where to develop YAML automation:

**Develop first** (in fleets/):

```
fleets/nix/vm-recipes/builders/yaml-automation/
├── default.nix
├── automation_engine.py
└── configs/
```

**Extract later** (to nixos-modules):

```
metacraft-labs/nixos-modules/vm-configs/yaml-automation/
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
6. `nix/vm-recipes/builders/linux/default.nix` - Current Ubuntu builders
7. `crates/ah-harness-vm/src/lib.rs` - Rust VM harness

**No external network access required.**

---

## Implementation Checklist for Third Party

### Week 1: Setup & Familiarization

- [ ] Clone repo: `git clone <repo-url> && cd fleets`
- [ ] Allow direnv: `direnv allow .`
- [ ] Build existing Ubuntu VM: `nix develop --command nix build .#ubuntu-2404-vm`
- [ ] Run existing tests: `nix develop --command just test-rust-single ubuntu_lifecycle`
- [ ] Read architecture doc: `specs/Internal/Multi-OS-VM-Infrastructure-Architecture.md`
- [ ] Read implementation guide: `vendor/vm-research/cua/IMPLEMENTATION_GUIDE.md`
- [ ] Study example YAMLs: `vendor/vm-research/cua/libs/lume/resources/unattended-*.yml`

### Week 2: YAML Parser + VNC Integration

- [ ] Create `nix/vm-recipes/builders/yaml-automation/default.nix`
- [ ] Implement `automation_engine.py` (start with parse_command())
- [ ] Add dependencies to flake.nix (pytesseract, vncdotool, paramiko)
- [ ] Test basic commands: `<click_at 100,100>`, `<delay 2>`
- [ ] Build package: `nix develop --command nix build .#yaml-automation-runner`

### Week 3: OCR + Text Search

- [ ] Integrate Tesseract OCR (recognize_text())
- [ ] Implement text matching (exact → substring → regex)
- [ ] Add index-based selection (`<click 'Agree', index=-1>`)
- [ ] Test with mock screenshots
- [ ] Verify coordinate conversion (top-left vs bottom-left origins)

### Week 4: Full Commands + Debug Mode

- [ ] Implement all commands: wait, click, type, hotkey, delay
- [ ] Add debug screenshot saving (red crosshairs + OCR JSON)
- [ ] Implement SSH health checks with retries
- [ ] Create test YAML configs for Windows/macOS
- [ ] Integration test with real VNC server

### Week 5-6: Testing & Documentation

- [ ] Test Windows 11 OOBE automation
- [ ] Test macOS Sequoia Setup Assistant automation
- [ ] Document YAML config format
- [ ] Add troubleshooting guide
- [ ] Write unit tests for parser and OCR
- [ ] Create PR with implementation

---

## Testing Commands Reference

```bash
# Build Ubuntu VM (existing)
nix develop --command nix build .#ubuntu-2404-vm

# Run Ubuntu lifecycle tests (M0-M5)
nix develop --command just test-rust-single ubuntu_lifecycle

# Run Ubuntu enrollment test (M6)
nix develop --command just test-rust-single ubuntu_enrollment

# Build YAML automation runner (M7-M9, future)
nix develop --command nix build .#yaml-automation-runner

# Test YAML automation with mock VNC (future)
nix develop --command python3 nix/vm-recipes/builders/yaml-automation/automation_engine.py \
  --config configs/windows-11.yml \
  --vnc-host 127.0.0.1 \
  --vnc-port 5900 \
  --debug

# Run all tests
nix develop --command just test-rust

# Check compilation
nix develop --command just check

# Lint
nix develop --command just lint-rust

# Format
nix develop --command just fmt-rust
```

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

Implementation is complete when:

- [ ] YAML parser handles all Lume command formats
- [ ] OCR works with Tesseract on Linux
- [ ] VNC client can capture framebuffer + send events
- [ ] Index-based text selection works (`index=-1` for last match)
- [ ] Debug mode saves annotated screenshots + OCR JSON
- [ ] SSH health checks pass with retries
- [ ] Nix package builds successfully
- [ ] All existing VM tests still pass
- [ ] New YAML automation tests pass (Windows/macOS)
- [ ] Documentation is clear and complete

---

## Estimated Effort

**Total**: 4-6 weeks for one developer

**Breakdown**:

- Week 1: Setup + familiarization (8h)
- Week 2: YAML parser + VNC (20h)
- Week 3: OCR + text search (20h)
- Week 4: Full commands + debug (20h)
- Week 5-6: Testing + docs (16h)

**Total**: ~84 hours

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
