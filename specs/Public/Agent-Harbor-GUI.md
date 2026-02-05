# Agent Harbor GUI Specification

## Overview

The Agent Harbor GUI (AH GUI) is a cross-platform Electron application that provides a native desktop wrapper around the `ah webui` process. It adds desktop-specific features like system tray integration, custom URL scheme handling, and native notifications while delegating all workflow functionality to the underlying WebUI.

## Core Responsibilities

### WebUI Process Management

- Launches and monitors the `ah webui` process
- Handles process lifecycle (start, restart, shutdown)
- Manages port conflicts and service discovery
- Provides graceful error handling for WebUI failures

#### Implementation Details

##### Port Allocation Strategy

The GUI uses dynamic port allocation to avoid conflicts with other services:

1. **Port Selection**: On startup, allocate a random port in the ephemeral range (49152-65535)
2. **Port Persistence**: Store the allocated port in memory for the session duration
3. **Conflict Handling**: If port allocation fails, retry with a different random port (max 5 attempts)
4. **Environment Override**: Support `AH_WEBUI_PORT` environment variable for development/testing

```typescript
// Port allocation pseudocode
const MIN_PORT = 49152;
const MAX_PORT = 65535;

function allocatePort(): number {
  return MIN_PORT + Math.floor(Math.random() * (MAX_PORT - MIN_PORT));
}
```

##### Process Spawning

The main Electron process spawns `ah webui` as a child process:

1. **Binary Resolution**:
   - **Bundled**: Look for `ah` in `Contents/Resources/cli/` (macOS), `resources/cli/` (Windows/Linux)
   - **PATH Fallback**: If bundled binary not found, try `ah` from system PATH
   - **Development**: Use `AH_CLI_PATH` environment variable if set

2. **Spawn Arguments**:

   ```bash
   ah webui --port <allocated-port> --host 127.0.0.1
   ```

3. **Environment Variables**:
   - Inherit parent environment
   - Set `AH_GUI_PARENT_PID` to allow CLI to detect GUI context
   - Set `AH_LOG_FORMAT=json` for structured log parsing

4. **Output Handling**:
   - Capture stdout/stderr for logging
   - Parse JSON log lines for status updates
   - Buffer output for crash diagnostics

##### Health Checking and Readiness Detection

The GUI must wait for `ah webui` to be ready before loading the BrowserWindow:

1. **Readiness Signal** (preferred): The `ah webui` process outputs a JSON log line when ready:

   ```json
   { "level": "info", "msg": "Server ready", "port": 54321, "url": "http://127.0.0.1:54321" }
   ```

2. **HTTP Health Check** (fallback): Poll the health endpoint until ready:

   ```
   GET http://127.0.0.1:<port>/api/health
   ```

   - Poll interval: 100ms
   - Timeout: 10 seconds
   - Expected response: HTTP 200

3. **Startup Sequence**:
   ```
   [Main Process]                    [ah webui subprocess]
        |                                    |
        |--spawn("ah webui --port X")------->|
        |                                    |
        |<---stdout: "Server ready"----------|
        |                                    |
        |--BrowserWindow.loadURL()---------->|
        |                                    |
   ```

##### Graceful Shutdown Sequence

When the Electron app closes, it must cleanly terminate the webui subprocess:

1. **Normal Shutdown** (user closes window):
   - Send SIGTERM to subprocess
   - Wait up to 5 seconds for graceful exit
   - If still running, send SIGKILL

2. **Crash Recovery** (subprocess dies unexpectedly):
   - Detect via `exit` event on ChildProcess
   - Show error UI with restart option
   - Log crash details for diagnostics

3. **App Quit Coordination**:
   ```typescript
   app.on('before-quit', async () => {
     if (webuiProcess) {
       webuiProcess.kill('SIGTERM');
       await waitForExit(webuiProcess, 5000);
     }
   });
   ```

##### Error Recovery and Restart

The GUI implements automatic recovery for transient failures:

1. **Subprocess Crash**:
   - If crash occurs within 10 seconds of start: show error, don't auto-restart
   - If crash occurs after stable operation: auto-restart with exponential backoff
   - Maximum 3 restart attempts before showing persistent error

2. **Health Check Failure**:
   - If subprocess is running but not responding: restart subprocess
   - If subprocess exits during health check: treat as crash

3. **User Recovery Options**:
   - "Restart WebUI" button in error UI
   - "Open in Browser" fallback (launches system browser to localhost URL)
   - "Show Logs" to display subprocess output

##### IPC Communication

The main process tracks webui status and exposes it to the renderer:

**Main → Renderer Events**:

- `webui-status-update`: Emitted when webui state changes
  ```typescript
  { status: 'starting' | 'ready' | 'error' | 'stopped', port?: number, error?: string }
  ```

**Renderer → Main Requests**:

- `webui-restart`: Request webui subprocess restart
- `webui-status-request`: Request current webui status

##### Configuration Options

GUI-specific webui settings (stored in electron-store):

| Setting                    | Type    | Default | Description                             |
| -------------------------- | ------- | ------- | --------------------------------------- |
| `webui.autoStart`          | boolean | true    | Start webui automatically on app launch |
| `webui.port`               | number  | null    | Fixed port (null = random)              |
| `webui.startupTimeout`     | number  | 10000   | Max ms to wait for webui ready          |
| `webui.restartOnCrash`     | boolean | true    | Auto-restart on unexpected exit         |
| `webui.maxRestartAttempts` | number  | 3       | Max restart attempts before giving up   |

### Window Management

- **Single Window Mode**: Embeds WebUI in a single Electron window with native window controls
- **Multiple Window Mode**: Opens separate windows for different tasks/sessions
- Window state persistence and restoration

### Custom URL Scheme Handler

- Registers `agent-harbor://` protocol on installation and acts as the preferred handler when the GUI is present. Headless systems use the standalone AH URL Handler binary.
- Routes incoming URLs to appropriate WebUI pages or delegates to an existing GUI window via IPC to reuse the window/tab instead of spawning a new one.
- Handles URL scheme conflicts and fallbacks.

### Native OS Integration

- System tray presence with quick actions
- Native OS notifications for task completion
- Global keyboard shortcuts for common operations
- Platform-specific protocol association (registry, launch services, MIME types)

## CLI Tool Integration

### Bundled CLI Tools

The GUI application bundles the complete AH CLI toolchain, making all `ah` commands available without separate installation.

### Packaging Strategy

#### Distribution Methods

- **Standalone Installers**: Platform-specific installers that bundle both GUI and CLI
- **Package Manager Integration**: System packages that install both components
- **Portable Bundles**: Self-contained applications with embedded CLI tools

#### CLI Tool Availability

The bundled CLI tools are made available through multiple mechanisms:

1. **PATH Integration**
   - Installers add the GUI's bundled CLI directory to system PATH
   - Portable versions provide wrapper scripts that set up PATH temporarily
   - Package managers create symlinks in standard bin directories

2. **Embedded Execution**

   ```bash
   # GUI provides wrapper scripts that execute bundled CLI
   # Example: /Applications/AgentHarbor.app/Contents/Resources/cli/ah
   # This ensures CLI always uses the same version as the GUI
   ```

3. **Version Synchronization**
   - GUI and CLI versions are kept in sync through unified releases
   - CLI tools detect when run from GUI bundle vs standalone installation
   - Automatic version compatibility checking

#### Cross-Platform PATH Setup

**Windows:**

- Installer adds `%PROGRAMFILES%\AgentHarbor\resources\cli` to system PATH
- Registry entries for command completion
- MSI integration for Add/Remove Programs

**macOS:**

- App bundle contains CLI in `Contents/Resources/cli/`
- Optional symlink creation in `/usr/local/bin/` (with user permission)
- Launch Services integration for command discovery

**Linux:**

- Package installs CLI tools to `/usr/bin/` or `/usr/local/bin/`
- .desktop file integration for GUI launcher
- MIME type associations for URL scheme

### Command-Line Interface

When CLI tools are invoked from the command line, they:

1. **Detect GUI Context**: Check if running from GUI bundle vs standalone
2. **Configuration Sharing**: Use same configuration files as GUI
3. **Process Coordination**: Communicate with GUI process when available
4. **Unified State**: Share session state and task data with GUI

### Development and Testing

#### Development Workflow

- GUI and CLI developed as separate but coordinated components
- Shared build system ensures version alignment
- Integration tests verify CLI-GUI interoperability

#### Standalone vs Bundled Modes

- **Standalone CLI**: Full functionality without GUI dependency
- **Bundled CLI**: Optimized for GUI integration with enhanced features
- **Detection Logic**: Automatic mode detection based on installation context

## Configuration Integration

The GUI integrates with the layered configuration system defined in [Configuration.md](Configuration.md). GUI-specific settings are stored in GUI configuration files and accessed via `ah config` commands.

## Platform-Specific Implementation

### Windows

- MSI installer with CLI PATH integration
- Registry-based URL scheme registration
- Taskbar jump lists and badges
- Windows notification integration

### macOS

- .app bundle with embedded CLI tools
- Launch Services URL scheme registration
- Dock integration and badges
- macOS notification center

### Linux

- Native package formats (.deb, .rpm, AppImage)
- .desktop file integration
- System tray support
- FreeDesktop notification specification

## Security Considerations

- Renderer process sandboxing
- Secure IPC between main and renderer processes
- File access restrictions
- Certificate validation for WebUI communication

## Installation and Updates

### Installation Options

- **GUI-Only**: Install GUI with bundled CLI (recommended for most users)
- **CLI-Only**: Standalone CLI tools without GUI
- **Full Suite**: Both GUI and standalone CLI for advanced users

### Update Mechanism

- GUI handles its own updates via Electron's auto-updater
- Bundled CLI updated as part of GUI releases
- Standalone CLI updated separately via package managers

## Error Handling

### Process Management

- Automatic WebUI process restart on failure
- Clear error messages for missing CLI dependencies
- Fallback modes when WebUI is unreachable

### User Guidance

- Installation troubleshooting guides
- Configuration validation with helpful error messages
- Links to documentation for common issues

## Testing Infrastructure

### Mock Server for Integration Tests

Integration tests require a mock server that simulates the `ah webui` backend without needing the full Rust toolchain.

**Mock Server Requirements**:

- Serves static files from the WebUI CSR build (`webui/app/dist/client/`)
- Provides `/api/health` endpoint returning `{ "status": "ok" }`
- Runs on configurable port (default: 3001)
- Supports `QUIET_MODE` environment variable to suppress output

**Location**: `webui/mock-server/`

**Test Modes**:

1. **Unit Tests** (`src/**/__tests__/*.test.ts`):
   - Test individual modules in isolation
   - No Electron runtime required
   - Run with `yarn test --project=unit`

2. **Integration Tests** (`tests/*.spec.ts`):
   - Test full Electron app with mock webui
   - Require mock server running
   - Run with `yarn test --project=electron`

3. **Live Tests** (`**/live-*.test.ts`):
   - Test against real external services
   - Require manual setup (API keys, logins)
   - Run with `yarn test:live`

### Test Lifecycle

```
[pretest]
    |
    v
Build Electron app (vite build, copy native addon)
    |
    v
[test:electron]
    |
    v
Start mock server --> Wait for /health --> Launch Electron --> Run specs --> Kill mock server
```

### CI Integration

Tests run in GitHub Actions with:

- Xvfb for headless display (Linux)
- Node.js 22.x
- Playwright browsers installed via Nix

## Integration with Existing Specs

This specification focuses on GUI-specific concerns and delegates to:

- **[WebUI PRD.md](WebUI-PRD.md)**: All WebUI functionality and user interface details
- **[Configuration.md](../Initial-Developer-Input/Configuration.md)**: Configuration system and file formats
- **[CLI.md](CLI.md)**: CLI command specifications and behavior
  - **[Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)**: URL scheme desired behavior. See the `.status.md` sibling for milestones and tests.
