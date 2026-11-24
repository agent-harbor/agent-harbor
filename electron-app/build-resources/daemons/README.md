# Agent Harbor LaunchDaemon

This directory contains the LaunchDaemon configuration for the Agent Harbor privileged sandbox daemon.

## Purpose

The `ah-fs-snapshots-daemon` is **required** for Agent Harbor's sandbox functionality on macOS. It runs as root and handles:

- Chroot-based filesystem isolation
- Privilege dropping after chroot
- Seatbelt policy application
- PTY forwarding for interactive sessions
- Session management and cleanup

See `specs/Sandboxing/Local-Sandboxing-on-macOS.md` for technical details.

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

The `install` subcommand performs these steps automatically, and never writes
inside the app bundle (the bundle is signed, and changing a file in it makes
`codesign --verify --deep --strict` reject it):

1. Verifies it's running from `/Applications/Agent Harbor.app/Contents/Resources/cli/`
2. Copies the bundle's `cli/ah-fs-snapshots-daemon` (and `cli/lib`, when the
   bundle has one) into the root-owned
   `/Library/Application Support/Agent Harbor/privileged/versions/<version>/bin/`
3. Points `/Library/Application Support/Agent Harbor/privileged/current` at that version
4. Copies the plist to /Library/LaunchDaemons/ (it runs
   `privileged/current/bin/ah-fs-snapshots-daemon`)
5. Creates the log directory
6. Boots out a daemon that is already loaded, so a reinstall restarts it on
   the new version, then bootstraps the LaunchDaemon via launchctl
7. Waits until the daemon runs and serves its socket, and fails otherwise
8. Removes earlier versions from `privileged/versions/`

### Logs

Daemon logs are written to:

- Standard output: `/Library/Logs/AgentHarbor/daemon.log`
- Errors: `/Library/Logs/AgentHarbor/daemon-error.log`

## Uninstallation

### Via Daemon Binary (Recommended)

```bash
sudo "/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon" uninstall
```

This stops the daemon and removes its LaunchDaemon plist.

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

## What the LaunchDaemon runs

The plist runs:

```
/Library/Application Support/Agent Harbor/privileged/current/bin/ah-fs-snapshots-daemon
```

which `install` stages from the bundle, so replacing or removing the app
bundle does not change the running daemon's files. Each bundle is single-arch,
so the binary is named `ah-fs-snapshots-daemon` without an arch suffix.
`uninstall` leaves `privileged/` in place.
