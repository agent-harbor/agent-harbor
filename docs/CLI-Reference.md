# Agent Harbor CLI Reference

This document provides a reference for the `ah` command-line interface.

## Table of Contents

- [System Commands](#system-commands)
  - [activate-extensions](#activate-extensions)

## System Commands

System-level commands for managing Agent Harbor infrastructure and extensions.

### activate-extensions

Activate system extensions required by Agent Harbor.

**Usage:**
```bash
ah system activate-extensions [OPTIONS]
```

**Description:**

On macOS, this command activates the FSKit filesystem extension which provides
snapshot-based isolated workspaces. The command launches the Agent Harbor app,
which triggers the macOS SystemExtensions framework to request user approval
for the extension.

FSKit extensions must be explicitly activated before they appear in System Settings
and can be used by the application. This is typically done automatically on first
launch of the Electron app, but can be triggered manually using this command.

**Options:**

- `--extension-id <ID>` - Bundle identifier of the extension to activate
  - Default: `com.agentharbor.AgentHarbor.AgentHarborFS`
  - macOS only

**Platform Support:**

- **macOS**: Activates FSKit extension via SystemExtensions framework
- **Linux/Windows**: No-op (informational message only)

**Examples:**

Activate the default FSKit extension:
```bash
ah system activate-extensions
```

Activate a specific extension by bundle ID:
```bash
ah system activate-extensions --extension-id com.example.MyExtension
```

**Workflow:**

1. Command finds Agent Harbor app at `/Applications/Agent Harbor.app`
2. Launches the app using macOS `open` command
3. App's `AppDelegate` calls `OSSystemExtensionManager.shared.submitRequest()`
4. macOS displays approval dialog (if needed)
5. User approves the extension
6. Extension appears in System Settings > General > Login Items & Extensions

**Troubleshooting:**

If the extension doesn't activate automatically:

1. Check System Settings > General > Login Items & Extensions
2. Look for "AgentHarborFS" under File System Extensions
3. Manually enable the toggle if present
4. If not present, check Console.app for extension loading errors

**See Also:**

- [FSKit Integration Points](FSKit-Integration-Points.md)
- [FSKit Mounting Guide](FSKit-Mounting-Guide.md)
