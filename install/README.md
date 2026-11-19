# Agent Harbor Installation Scripts

This directory contains the installation scripts for Agent Harbor.

## Installation Methods

### Canonical Install Script

**URL:** <https://install.agent-harbor.com/install.sh>

**Usage:**

```bash
curl -fsSL https://install.agent-harbor.com/install.sh | sh
```

The served file is a bundle of this directory, made by
`scripts/bundle-install-script.sh`: the POSIX `sh` entry (`posix-entry.sh`)
followed by the bash installer, so it runs under whatever `sh` is (dash on
Debian and Ubuntu, busybox on Alpine). Without bash it installs bash on Alpine,
after confirmation, and stops elsewhere.

The canonical install script (`install.sh`) is the one dispatcher, in this
directory and in the bundle. It:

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
   - Optionally uses Attic binary cache for faster installation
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

- **posix-entry.sh** - The bundle's POSIX `sh` entry, which finds bash and runs the installer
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
ls /var/run/agent-harbor/
```

## Testing

The install script's tests run the bundle and `install.sh` on faked hosts
(fake package managers on a closed `PATH`; no packages are installed). They
need the dev shell, which provides dash and busybox:

```bash
just test-install-script-posix-entry     # runs under dash, busybox sh and bash
just test-install-script-one-dispatcher  # the bundle's dispatcher is install.sh's
just test-install-script-native-routes   # distribution detection, plans, --dry-run, verification
just test-install-script-ci-contract     # CI runs the served script
just test-install-script-intel-macos     # an Intel Mac is refused
```

`scripts/verify-install-script-e2e.sh` pipes the bundle into `sh` in real
distribution containers against test repositories (ci.yml "Verify the install
script").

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
