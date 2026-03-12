# Agent Harbor Installation Scripts

This directory contains the installation scripts for Agent Harbor.

## Installation Methods

### Canonical Install Script

**URL:** <https://install.agent-harbor.com/install.sh>

**Usage:**

```bash
curl -fsSL https://install.agent-harbor.com/install.sh | bash
```

The canonical install script (`install.sh`) serves as a dispatcher that:

1. Detects the user's platform (Linux distribution or macOS)
2. Offers installation method choice on Linux (Nix or native package manager)
3. Delegates to the appropriate installation method

### Linux Installation

On Linux, users can choose between:

1. **Native packages** (`--native` flag, default for most distros):
   - Uses platform-specific package managers (apt, yum, pacman, apk)
   - Downloads pre-built .deb, .rpm, .pkg.tar.zst, or .apk packages
   - Automatic updates via package manager

2. **Nix** (`--nix` flag):
   - Uses the Nix package manager
   - Optionally uses Cachix binary cache for faster installation
   - Reproducible, isolated installation

### macOS Installation

On macOS, installation is always via **DMG** (native app bundle):

- Downloads Agent Harbor.dmg from GitHub releases
- User drag-and-drops to /Applications
- CLI binaries bundled at `/Applications/Agent Harbor.app/Contents/Resources/cli/`
- Daemon and CLI symlink can be set up via GUI wizard or install script

**Note:** Nix installation is **not used on macOS** by default. The DMG approach provides:

- Native macOS integration
- System extension (FSKit) support
- Code-signed and notarized app bundle
- Standard macOS user experience

## Files

### Scripts

- **install.sh** - Canonical dispatcher script
- **install-native.sh** - Native package installation (Linux)
- **install-nix.sh** - Nix-based installation (Linux, optional on macOS)

### Libraries

- **lib/common.sh** - Shared utility functions used by all scripts

## macOS Daemon Setup

### Automatic Installation

When using `install-nix.sh` on macOS (e.g., for development), the snapshot daemon is automatically installed as a LaunchDaemon:

```bash
# During install-nix.sh execution:
sudo ah-fs-snapshots-daemon install
```

This happens automatically after the CLI binary is installed, using the existing `sudo` context to avoid redundant privilege prompts.

**Implementation:** `lib/common.sh` - `setup_snapshot_daemon_launchd_for_macos()` function

### Manual Installation

If the daemon was not installed automatically, users can install it manually:

```bash
sudo ah-fs-snapshots-daemon install
```

Or via the GUI onboarding wizard (macOS .dmg users).

### Verification

Check if the daemon is running:

```bash
# Check LaunchDaemon status
launchctl list | grep com.agentharbor.snapshots-daemon

# Check daemon socket
ls ~/Library/Caches/agent-harbor/run/agentfsd/
```

## Testing

Run the install script test suite:

```bash
./scripts/test-install.sh
```

This verifies:

- Daemon installation function exists in common.sh
- Daemon setup is called in install scripts
- Daemon installation logic is valid (macOS)
- Daemon status checks (manual verification)

## Development

When developing installation scripts:

1. **Test locally first** - Run scripts in a VM or container
2. **Check exit codes** - Ensure proper error handling
3. **Verify idempotency** - Scripts should be safe to run multiple times
4. **Test privilege escalation** - Ensure sudo prompts are clear and necessary
5. **Document behavior** - Update this README for any changes

## Related Documentation

- **Packaging.md** - Complete packaging specification
- **User-Onboarding.md** - First-run onboarding flow (TUI and GUI)
- **Packaging.status.org** - Milestone tracking and implementation status
