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
2. Takes the one route for that host (there is no method choice)
3. Delegates to the native installation (`install-native.sh`), or on NixOS
   prints the NixOS module configuration

### Linux Installation

On Linux the script installs the **native packages**, whether or not the host
has Nix:

- Uses platform-specific package managers (apt, dnf/yum, pacman, apk)
- Downloads pre-built .deb, .rpm, .pkg.tar.zst, or .apk packages
- Brings the system services (the snapshot daemon's systemd units and group)
- Automatic updates via package manager

### NixOS

On NixOS the script installs nothing. It prints how to enable the
`services.agent-harbor` NixOS module of the
[agent-harbor/nixpkgs](https://github.com/agent-harbor/nixpkgs#installing) fork
(a flake input on the fork's channel branch, then
`services.agent-harbor.enable = true;`).

The installer's former Nix route (`--nix`, `--with-agents`, `--without-agents`,
`INSTALL_MODE=nix`) never installed the system services Agent Harbor needs and
was retired: those options exit with status 2 before any change. `--native`
and `--auto` are still accepted and change nothing.

### macOS Installation

On macOS, installation is always via **DMG** (native app bundle):

- Downloads Agent Harbor.dmg from GitHub releases
- User drag-and-drops to /Applications
- CLI binaries bundled at `/Applications/Agent Harbor.app/Contents/Resources/cli/`
- Daemon and CLI symlink can be set up via GUI wizard or install script

**Note:** The install script does not use Nix on macOS. The DMG approach provides:

- Native macOS integration
- System extension (FSKit) support
- Code-signed and notarized app bundle
- Standard macOS user experience

## Files

### Scripts

- **posix-entry.sh** - The bundle's POSIX `sh` entry, which finds bash and runs the installer
- **install.sh** - Canonical dispatcher script
- **install-native.sh** - Native package installation (Linux) and the DMG (macOS)

### Libraries

- **lib/common.sh** - Shared utility functions used by all scripts

## macOS Daemon Setup

### Manual Installation

The install script does not install the daemon on macOS. Users can install it
manually:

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
