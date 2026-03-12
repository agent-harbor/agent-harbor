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

The LaunchDaemon plist is bundled in the app at:

```
/Applications/Agent Harbor.app/Contents/Resources/daemons/com.agentharbor.daemon.plist
```

### Manual Installation

To install the daemon as a system service:

```bash
# Copy plist to LaunchDaemons directory
sudo cp "/Applications/Agent Harbor.app/Contents/Resources/daemons/com.agentharbor.daemon.plist" \
        /Library/LaunchDaemons/

# Set correct ownership
sudo chown root:wheel /Library/LaunchDaemons/com.agentharbor.daemon.plist

# Load and start the daemon
sudo launchctl load /Library/LaunchDaemons/com.agentharbor.daemon.plist
```

### Automatic Installation

The Agent Harbor app will offer to install the daemon on first launch when sandbox features are accessed.

### Logs

Daemon logs are written to:

- Standard output: `/Library/Logs/AgentHarbor/daemon.log`
- Errors: `/Library/Logs/AgentHarbor/daemon-error.log`

## Uninstallation

To remove the daemon:

```bash
# Unload the daemon
sudo launchctl unload /Library/LaunchDaemons/com.agentharbor.daemon.plist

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
