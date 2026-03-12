# System Extension Activator

Minimal CLI utility to activate macOS system extensions via `OSSystemExtensionManager`.

## Purpose

This utility provides a simple command-line interface for activating system extensions on macOS. It's used by the Agent Harbor Electron app to trigger FSKit extension activation on first launch.

## Usage

```bash
activate-system-extension <bundle-identifier>
```

**Example:**

```bash
activate-system-extension com.agentharbor.AgentHarbor.AgentHarborFS
```

## Exit Codes

- `0` - Success (extension activated or already active)
- `1` - Invalid arguments
- `2` - Activation request failed
- `3` - User cancelled or denied authorization

## Building

```bash
make
```

This produces two architecture-specific binaries:

- `activate-system-extension-arm64` (Apple Silicon)
- `activate-system-extension-x64` (Intel)

The binaries are bundled with the Electron app in `Resources/cli/`.

## How It Works

1. Creates an `OSSystemExtensionRequest.activationRequest` for the specified bundle ID
2. Submits the request to `OSSystemExtensionManager.sharedManager`
3. Implements the delegate protocol to handle success/failure callbacks
4. Runs the event loop until the request completes or times out (60 seconds)
5. Exits with appropriate status code

## Requirements

- macOS 10.15 or later (SystemExtensions framework)
- Xcode Command Line Tools

## Integration

The Electron app spawns this utility during first launch from `/Applications/`:

```typescript
spawn(activatorPath, ['com.agentharbor.AgentHarbor.AgentHarborFS']);
```

The activation triggers the macOS system dialog prompting the user to approve the extension.
