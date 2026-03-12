# Agent Harbor LaunchDaemon

This directory contains the LaunchDaemon configuration for the Agent Harbor privileged sandbox daemon.

## Purpose

The `ah-fs-snapshots-daemon` is **required** for Agent Harbor's sandbox functionality on macOS. It runs as root and handles:

- Chroot-based filesystem isolation
- Privilege dropping after chroot
- Seatbelt policy application
- PTY forwarding for interactive sessions
- Session management and cleanup

See `specs/Public/Sandboxing/Local-Sandboxing-on-macOS.md` for technical details.

## Installation

The daemon provides built-in installation subcommands for easy setup.

### Automatic Installation (Recommended)

The Agent Harbor app will automatically offer to install the daemon on first launch when sandbox features are accessed. This is the recommended approach.

### Manual Installation via Daemon Binary

The daemon binary includes self-installation capability:

```bash
# Install and start the daemon (requires admin password)
sudo "/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon" install

# Check installation status (no sudo required)
"/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon" status

# Uninstall the daemon (requires admin password)
sudo "/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon" uninstall
```

The `install` subcommand performs these steps automatically:

1. Verifies it's running from the app bundle
2. Detects architecture and creates symlink
3. Copies plist to /Library/LaunchDaemons/
4. Creates log directory
5. Bootstraps the LaunchDaemon via launchctl
6. Waits for daemon socket to confirm successful start

### Legacy Manual Installation

If needed, you can also install manually:

```bash
# Copy plist to LaunchDaemons directory
sudo cp "/Applications/Agent Harbor.app/Contents/Resources/daemons/com.agentharbor.daemon.plist" \
        /Library/LaunchDaemons/

# Set correct ownership
sudo chown root:wheel /Library/LaunchDaemons/com.agentharbor.daemon.plist

# Create log directory
sudo mkdir -p /Library/Logs/AgentHarbor

# Load and start the daemon
sudo launchctl bootstrap system /Library/LaunchDaemons/com.agentharbor.daemon.plist
```

### Logs

Daemon logs are written to:

- Standard output: `/Library/Logs/AgentHarbor/daemon.log`
- Errors: `/Library/Logs/AgentHarbor/daemon-error.log`

## Uninstallation

### Via Daemon Binary (Recommended)

```bash
sudo "/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon" uninstall
```

This automatically stops the daemon and removes all LaunchDaemon configuration.

### Via Settings UI

In Agent Harbor app: Settings → Advanced → "Uninstall Sandbox Daemon"

### Manual Uninstallation

If needed, you can also uninstall manually:

```bash
# Unload the daemon (modern macOS)
sudo launchctl bootout system /Library/LaunchDaemons/com.agentharbor.daemon.plist

# Remove the plist
sudo rm /Library/LaunchDaemons/com.agentharbor.daemon.plist
```

## Architecture Detection

The plist references a symlink at:

```
/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon
```

This symlink should point to the architecture-specific binary:

- `ah-fs-snapshots-daemon-arm64` (Apple Silicon)
- `ah-fs-snapshots-daemon-x64` (Intel)

The app's first-run setup creates this symlink based on the detected architecture.
