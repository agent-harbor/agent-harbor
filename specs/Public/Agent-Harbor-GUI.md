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

##### PID File and Port Discovery

The `ah webui` command uses a PID file to enable process sharing and port discovery. This allows multiple clients (Electron app, CLI tools, browser) to share a single WebUI server instance.

**PID File Location**:

- macOS: `~/Library/Application Support/agent-harbor/webui.pid`
- Linux: `~/.local/share/agent-harbor/webui.pid`
- Windows: `%APPDATA%\agent-harbor\webui.pid`

**PID File Format** (JSON):

```json
{
  "pid": 12345,
  "port": 3001,
  "host": "127.0.0.1",
  "started_at": "2024-01-15T10:30:00Z"
}
```

**Port Allocation Strategy** (implemented in `ah webui`):

1. **Sequential Port Discovery**: Start from default port (3001) and increment until a free port is found
2. **Maximum Attempts**: Try up to 100 ports before failing
3. **Port Override**: `--port <port>` flag forces a specific port (fails if unavailable)
4. **Environment Override**: `AH_WEBUI_PORT` environment variable for development/testing

```rust
// Port discovery pseudocode
const DEFAULT_PORT: u16 = 3001;
const MAX_PORT_ATTEMPTS: u16 = 100;

fn find_available_port(start_port: u16) -> Result<u16> {
    for offset in 0..MAX_PORT_ATTEMPTS {
        let port = start_port + offset;
        if is_port_available(port) {
            return Ok(port);
        }
    }
    Err("No available port found")
}
```

**PID File Lifecycle**:

1. **Creation**: Written atomically after server binds to port successfully
2. **Validation**: Contains PID for liveness checking
3. **Cleanup**: Removed on graceful shutdown (SIGTERM/SIGINT)
4. **Stale Detection**: Clients verify PID is still running before trusting file

##### Process Discovery and Spawning

The Electron app checks for an existing `ah webui` process before spawning:

1. **Check Existing Process**:
   - Read PID file if it exists
   - Verify process with that PID is still running
   - Verify health endpoint responds at the recorded port
   - If all checks pass, reuse existing server

2. **Spawn New Process** (if no existing server):
   - Resolve `ah` binary (bundled or PATH)
   - Spawn `ah webui` (it handles port discovery internally)
   - Wait for PID file to appear
   - Read port from PID file

3. **Binary Resolution**:
   - **Bundled**: Look for `ah` in `Contents/Resources/cli/` (macOS), `resources/cli/` (Windows/Linux)
   - **PATH Fallback**: If bundled binary not found, try `ah` from system PATH
   - **Development**: Use `AH_CLI_PATH` environment variable if set

4. **Spawn Arguments**:

   ```bash
   ah webui --host 127.0.0.1
   ```

   Note: Port is no longer passed; `ah webui` discovers it automatically.

5. **Environment Variables**:
   - Inherit parent environment
   - Set `AH_GUI_PARENT_PID` to allow CLI to detect GUI context
   - Set `AH_LOG_FORMAT=json` for structured log parsing

6. **Output Handling**:
   - Capture stdout/stderr for logging
   - Parse JSON log lines for status updates
   - Buffer output for crash diagnostics

##### Readiness Detection

The GUI waits for `ah webui` to be ready before loading the BrowserWindow:

1. **PID File Polling** (primary): Wait for PID file to appear and contain valid data:
   - Poll interval: 50ms
   - Timeout: 10 seconds (configurable via `webui.startupTimeout`)

2. **HTTP Health Check** (validation): After PID file appears, verify server responds:

   ```
   GET http://127.0.0.1:<port>/api/health
   ```

   - Expected response: HTTP 200

3. **Startup Sequence** (new process):

   ```
   [Electron Main]                   [ah webui subprocess]
        |                                    |
        |--spawn("ah webui")---------------->|
        |                                    |
        |        [finds port 3001]           |
        |        [binds to port]             |
        |        [writes PID file]           |
        |                                    |
        |--poll for PID file---------------->|
        |<--PID file exists-------------------|
        |                                    |
        |--GET /api/health------------------>|
        |<--200 OK---------------------------|
        |                                    |
        |--BrowserWindow.loadURL()---------->|
   ```

4. **Startup Sequence** (existing process):
   ```
   [Electron Main]                   [existing ah webui]
        |                                    |
        |--read PID file-------------------->|
        |<--{pid: 123, port: 3001}-----------|
        |                                    |
        |--check process 123 alive---------->|
        |<--yes------------------------------|
        |                                    |
        |--GET /api/health------------------>|
        |<--200 OK---------------------------|
        |                                    |
        |--BrowserWindow.loadURL()---------->|
   ```

##### Graceful Shutdown Sequence

**Server-side shutdown** (`ah webui`):

1. **Signal Handling**: Handle SIGTERM and SIGINT for graceful shutdown
2. **PID File Cleanup**: Remove PID file before exiting
3. **Connection Draining**: Allow in-flight requests to complete (max 5 seconds)

**Electron-side shutdown**:

When the Electron app closes and it spawned the `ah webui` process:

1. **Normal Shutdown** (user closes window):
   - Send SIGTERM to subprocess
   - Wait up to 5 seconds for graceful exit
   - If still running, send SIGKILL

2. **Shared Process**: If Electron connected to an existing `ah webui` (not spawned by it):
   - Do NOT terminate the process (other clients may be using it)
   - Simply disconnect and close the window

3. **Crash Recovery** (subprocess dies unexpectedly):
   - Detect via `exit` event on ChildProcess
   - PID file should be removed by the dying process (or will be detected as stale)
   - Show error UI with restart option
   - Log crash details for diagnostics

4. **App Quit Coordination**:
   ```typescript
   app.on('before-quit', async () => {
     // Only kill if we spawned it
     if (webuiProcess && weSpawnedIt) {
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

| Setting                    | Type    | Default | Description                                        |
| -------------------------- | ------- | ------- | -------------------------------------------------- |
| `webui.autoStart`          | boolean | true    | Start webui automatically on app launch            |
| `webui.startupTimeout`     | number  | 10000   | Max ms to wait for webui ready (PID file + health) |
| `webui.restartOnCrash`     | boolean | true    | Auto-restart on unexpected exit (if we spawned it) |
| `webui.maxRestartAttempts` | number  | 3       | Max restart attempts before giving up              |

Note: Port configuration has been removed from GUI settings. Port discovery is now handled
entirely by `ah webui` which writes the chosen port to the PID file.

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
