<!-- cspell:words HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert unref libonnxruntime ABRT -->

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
- Any platform, when `AH_HOME` is set: `$AH_HOME/webui.pid`. The daemon writes the shim beside its `server.pid`, which `AH_HOME` relocates ([Auto-Daemonization.md](Auto-Daemonization.md) §_PID file_), and the GUI, whose `userData` also follows `AH_HOME`, reads it there.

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
   GET http://127.0.0.1:<port>/api/v1/healthz
   ```

   - Expected response: HTTP 200

   The route is `/api/v1/healthz`, not `/api/health`: the REST router
   registers `/healthz` and nests it under `/api/v1`
   ([`crates/ah-rest-server/src/server.rs`](../crates/ah-rest-server/src/server.rs)),
   and it is exempt from tenant resolution and rate limiting so the probe is
   never bounced. `/api/health` is served only by `webui/mock-server` and 404s
   against a real daemon.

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
        |--GET /api/v1/healthz-------------->|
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
        |--GET /api/v1/healthz-------------->|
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

Desktop-app settings that are not about the webui subprocess are in the `gui` section of the
same store:

| Setting                          | Type     | Default | Description                                                                                                                                                                                                 |
| -------------------------------- | -------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `gui.accountLimitsNotifications` | boolean  | false   | Notify when a pinned account becomes available again or one of its windows crosses 90 % ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) § Electron app). A value of another type reads as false |
| `gui.pinnedAccounts`             | string[] | `[]`    | The pinned accounts, by dashboard account id (`<agent>:<name>`)                                                                                                                                             |
| `gui.windowFrame`                | string   | `auto`  | The main window's frame: `auto`, `overlay` or `native` (§ Window Management). Read when the window is created; another value reads as `auto`                                                                |

A change made through the app takes effect at once; an edit of the settings file while the app
runs is read at its next start.

Note: Port configuration has been removed from GUI settings. Port discovery is now handled
entirely by `ah webui` which writes the chosen port to the PID file.

### Window Management

- **Single Window Mode**: Embeds WebUI in a single Electron window; the WebUI draws the whole window and the OS window controls are drawn over its top bar (below)
- **Multiple Window Mode**: Opens separate windows for different tasks/sessions
- Window state persistence and restoration

**Window controls over the WebUI.** "Can we implement similar handling in
Electron for the OS Windows chrome on all operating systems (in other words,
we draw the entire window, but we leave room for the window control buttons
and we let the desktop system to draw them?)" (the operator, 2026-11-24). On
every OS the main window has no title bar: the WebUI is drawn up to the
window's top edge, the window controls are drawn over its top bar by the
Window Controls Overlay (`titleBarOverlay`), and the WebUI leaves room for
them where the overlay says they are
(`electron-app/src/main/window-controls.ts`):

| OS      | Window options                                                                                    | Controls (drawn by)                                                                       | Reported free titlebar area (CSS px, window width W) |
| ------- | ------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| macOS   | `titleBarStyle: 'hiddenInset'`, `trafficLightPosition: { x: 16, y: 25 }`, `titleBarOverlay: true` | the traffic lights, top-left, centred on y = 32 (macOS)                                   | `{ x: 86, y: 0, width: W - 86, height: 64 }`         |
| Windows | `titleBarStyle: 'hidden'`, `titleBarOverlay: { color, symbolColor, height: 54 }`                  | minimize / maximize / close, top-right, 54 px tall (Windows-style, drawn by Electron)     | `{ x: 0, y: 0, width: W - ~138, height: 54 }`        |
| Linux   | as Windows                                                                                        | minimize / maximize / close, top-right, 3 x 32 px, 54 px tall (Electron, not the desktop) | `{ x: 0, y: 0, width: W - 96, height: 54 }`          |

The WebUI **must** keep the controls' room free and provide the window's drag
area, from the overlay's geometry and with one code path on every OS
(`webui/app/src/lib/window-controls.ts`): at client start, and at every
`geometrychange` of `navigator.windowControlsOverlay`, it turns the free
titlebar area (`getTitlebarAreaRect()`) into the room the controls take at
each edge and marks the root element `data-window-controls="start|end|both"`
with `--window-controls-inset-start`, `--window-controls-inset-end`,
`--window-controls-center-y` and `--window-titlebar-height`. Under that mark
every top bar keeps its controls clear of both insets, is draggable
(`-webkit-app-region: drag`) and keeps every control in it (buttons, links,
inputs, menus, the activity strip, popups) `no-drag`; a page frame without a
top bar draws a blank drag band as tall as the overlay. With no visible
overlay (a browser, the native frame) nothing is marked. In full screen
every OS hides the controls: the main process reports full screen
(`window:full-screen`) and the WebUI drops the mark (the overlay's own
`geometrychange` follows, late on Linux). The overlay's colours on Windows
and Linux are the theme's top-bar colours: the WebUI reports
`--surface-chrome` and `--text-secondary` as `#rrggbb`
(`window:title-bar-colors`, at start and on every theme change) and the main
process repaints the overlay (`win.setTitleBarOverlay`); before the first
report it is the loading page's colour. When the window loses focus Electron
dims the symbols itself (the bar's colour does not change). Sizes are CSS px,
so high-DPI scaling needs nothing of its own
([WebUI-Design-Brief.md](Design-System/WebUI-Design-Brief.md) WUI-SH-9).

**The frame setting and the Linux fallback.** `gui.windowFrame` (`auto`, the
default; `overlay`; `native`) picks the frame when the window is created (a
change applies at the next start). `native` keeps the OS title bar and
controls on any OS, with nothing drawn over the WebUI. `auto` is the overlay,
except on a Linux tiling window manager or compositor (detected from
`XDG_CURRENT_DESKTOP` / `XDG_SESSION_DESKTOP` / `DESKTOP_SESSION` naming
Hyprland, sway, i3, niri, river, bspwm, awesome, dwm, qtile, xmonad and
similar, or from `HYPRLAND_INSTANCE_SIGNATURE`, `SWAYSOCK`, `I3SOCK`,
`NIRI_SOCKET`): there minimize and maximize have no use and the compositor
draws no controls (Hyprland) or its own title bar (sway), so the window keeps
the native frame and gets no controls of ours. What Electron 41.10 does on
Linux (read from its source, `shell/browser/ui/views/opaque_frame_view.cc`,
and run under Xvfb (X11) and a headless sway (Wayland), 2026-11-24): with
`titleBarOverlay` Electron draws the three buttons itself, in Chromium's
style, always at the right (its button order is fixed; the desktop's
`gtk-decoration-layout` / button-layout setting is not read), on X11 and on
Wayland alike, and hides them in full screen; a compositor with server-side
decorations (sway) still draws its own title bar above the window. The
WebUI's safe area takes controls at either edge from the overlay, so a
future Electron that follows the desktop's layout needs no WebUI change
(Storybook's `linux-left` variant checks it). With `titleBarStyle: 'hidden'`
there is no menu bar on Windows and Linux. Not verified on real hardware:
Windows (button sizes, snap layouts on hover over maximize), macOS (the
reported rect is read from Electron's `native_window_mac.mm`), GNOME and KDE
on Wayland and X11, fractional scaling, and the app menu's accelerators
without the menu bar.

### App Navigation

The window's home screen is the WebUI's new-conversation page (`/`,
[WebUI-PRD.md → WHOME-AREQ1](WebUI-PRD.md#whome-areq1-the-app-opens-on-the-new-conversation-page-the-dashboard-is-a-page-of-its-own)). Its top bar is the
app's main navigation and **must** reach every portal page (`/portal/*`) the
connected deployment offers: a page appears exactly when the portal's side
navigation would show it for that deployment's mode and capabilities
(hosted-only pages only against a hosted deployment, capability-gated pages
only with the capability), so the app never offers a dead link and never
shows a hidden page. The app adds no navigation of its own for this: it
loads the WebUI, whose "Portal" group (the pinned "Account limits" link and
the "Portal pages" menu, keyboard and screen-reader behaviour included) is
specified once in
[WebUI-PRD.md § Portal navigation from the home screen](WebUI-PRD.md#portal-navigation-from-the-home-screen),
built from the single nav registry the portal sidebar uses
(Account-Limits-Dashboard AL47; done in that campaign at the operator's
request, and kept there by the operator's decision of 2026-11-04). The application menu and the tray keep
their single "Account limits" entry (AL21) and are not required to list
every portal page: the main process does not know the deployment's
capabilities, and a menu entry it cannot gate could be a dead link.

### Custom URL Scheme Handler

- Registers `agent-harbor://` protocol on installation and acts as the preferred handler when the GUI is present. Headless systems use the standalone AH URL Handler binary.
- Routes incoming URLs to appropriate WebUI pages or delegates to an existing GUI window via IPC to reuse the window/tab instead of spawning a new one.
- Handles URL scheme conflicts and fallbacks.

### Native OS Integration

- System tray presence with quick actions (see [Animated Tray Icon](#animated-tray-icon) below). The tray icon is owned by the resident Tier-1 launcher (`ah-background`, see [Auto-Daemonization.md](Auto-Daemonization.md) §_Tier 1_), not by this app, so a running GUI never adds a second icon; the GUI ensures Tier 1 is installed and running, and passes its own executable (`AH_BACKGROUND_APP_BIN`; the AppImage path for an AppImage) so the tray's "Open Agent Harbor" can start it on Linux and Windows. Tier 1 remembers the path for its login launches; on macOS it opens the bundle by identifier.
- Native OS notifications for task completion, and for incoming calls ([Incoming Calls](#incoming-calls-proposed))
- Global keyboard shortcuts for common operations
- Platform-specific protocol association (registry, launch services, MIME types)

#### Animated Tray Icon

> **Ownership.** This section specifies the tray icon's behavior. The icon is
> rendered by the Tier-1 launcher (`crates/ah-background`), which is the only process
> that creates an Agent Harbor tray icon. The Electron implementation referenced
> below (`electron-app/src/main/tray*.ts`) is the reference being ported to Tier
> 1 and is retired once the port is complete; "WebUI ready" below reads as "the
> full daemon is awake" for Tier 1. Decided 2026-11-18 (operator): the dead
> Electron tray code and its tests are deleted, and Electron's keyboard shortcuts
> become in-app and non-global, so one process owns global input. Tier 1 shows
> only the two daemon states, asleep and awake (no separate amber or red daemon
> icon). The tray hides after 30 minutes of calm (Regime A,
> [Auto-Daemonization.md](Auto-Daemonization.md)); activity brings it back.
> Windows is in scope for Tier 1 and the tray, with parity to macOS and Linux.

The tray/menu-bar icon doubles as a live productivity indicator. At a glance it conveys:

1. **The number of running agents that are not idling** — shown as a numeric badge in the icon's bottom-right corner.
2. **How the current aggregate LLM token-consumption rate compares to a user-configured target** — encoded as the icon's body color and (optionally) a slow breathing animation.

##### Design philosophy: calm at target

The animation is deliberately quiet. High-frequency pulsing is fatiguing, so the on-target zone is **static** — when the user has hit their target rate, the icon is steady, not blinking. Pulses appear only when the user is meaningfully off-target, and even then they are slow (period ≥ 1.3s) and shallow (alpha never drops below 0.6 of full brightness). The most pronounced pulse is reserved for the `stalled` state, where active agents are producing no tokens and the user genuinely needs to investigate.

##### Activity states

Classification depends on the active-agent count, the current rate, the configured target rate (`tray.targetTokensPerSec`), and (for idle) how long the user has been idle. When no target is configured (`<= 0`), the rate is not graded and the icon stays in the calm zone.

Idle is **time-graded**: when the active count first falls to 0 we treat it as a warning — the user may have just stopped giving instructions and not realize agents stopped working. Over time the urgency relaxes; after ~10 minutes the icon goes quiet (the user clearly walked away — that's fine, we shouldn't nag).

| State          | Condition                                                   | Color (body)         | Animation          | Intent                          |
| -------------- | ----------------------------------------------------------- | -------------------- | ------------------ | ------------------------------- |
| `idleFresh`    | 0 agents, idle for < `IDLE_FRESH_MS` (default: 2 min)       | red-orange (#f15a3a) | 1500ms, depth 0.65 | warning — did you mean to stop? |
| `idleSettling` | 0 agents, idle for `IDLE_FRESH_MS`–`IDLE_CALM_MS` (≤10 min) | amber (#f59e0b)      | 2500ms, depth 0.85 | relaxing — winding down         |
| `idleCalm`     | 0 agents, idle for ≥ `IDLE_CALM_MS` (≥10 min)               | gray (#9ca3af)       | static             | quiet — user is away            |
| `stalled`      | active agents, rate < 1 tok/s                               | red (#ef4444)        | 1300ms, depth 0.60 | attention — agents stuck        |
| `low`          | < 25% of target                                             | orange (#f97316)     | 1700ms, depth 0.70 | nudge — far below target        |
| `belowTarget`  | 25%–75% of target                                           | yellow (#eab308)     | 2200ms, depth 0.78 | gentle nudge                    |
| `nearTarget`   | 75%–125% of target                                          | green (#22c55e)      | **static (calm)**  | reassurance — on target         |
| `aboveTarget`  | > 125% of target                                            | blue (#3b82f6)       | 3500ms, depth 0.85 | celebratory — beating target    |

Animation depth is the alpha at the dim trough of a cosine curve (1.0 = full brightness, 0.5 = half-transparent). Frames are redrawn at ~12 fps, which is plenty smooth for 1.3s+ periods and keeps idle CPU at zero (the timer is stopped while a static state is showing). The animation timer also re-classifies on each tick so idle states transition autonomously (`idleFresh → idleSettling → idleCalm`) without needing the data feed to push fresh snapshots.

Two states share the red family (`idleFresh` and `stalled`); they're distinguished at static frames by hue (idleFresh leans orange) and by the badge — `stalled` always carries an agent-count badge, `idleFresh` never does (zero agents).

If the data feed omits `idleSinceMs`, the classifier defaults to `idleCalm` rather than `idleFresh`. This is a deliberate UX guard: a missing field should never produce a permanent "urgent" red icon for an idle user.

##### Icon shape: the AH constellation

The icon is **not** a filled disk — it's the 13-dot constellation pattern from the Agent Harbor logo (`apps/agent-harbor.com/public/logo.png`). Every dot is uniformly tinted with the activity state's color, matching the website logo as users encounter it elsewhere in the product.

Geometry: the 13 dot centers are normalized from the logo's 261×261 viewBox to `[-1, 1]` and scaled to the icon size at render time. At the native 22px tray size each dot is roughly 1.8px in radius.

##### "Full container" fill-level plot

The constellation is treated as a **container that fills as the user approaches their target rate**. The fill level is computed once for every state, with no reliance on a separate chart line:

```
fillLevel = clamp(currentRate / targetTokensPerSec, 0, 1)
```

- At target (or above) → fill 1.0 → the whole constellation is fully lit.
- At half-target → fill 0.5 → lower half lit, upper half dims to ~30% opacity.
- Idle (no active agents) → fill 0.0 → only the very bottom row anchors; the rest of the constellation reads as a faint silhouette.
- A one-row-wide soft taper around the boundary keeps the transition between bright and dim rows organic rather than blocky.

The metaphor is intentional: the icon is "fully colorized" when the user is on-target, and progressively "drains" as they fall away. The user reads the rate by seeing how much of the brand mark is filled in — the same intuition as a battery indicator or a fuel gauge, but expressed through the AH logo.

Stalled (active agents but ~0 token rate) reads as an empty container with the urgency color and pulse — distinct from idle by virtue of carrying an agent-count badge.

Fallback: when `targetTokensPerSec ≤ 0` (no target configured) we render every dot at full brightness rather than guessing. The implicit plot only kicks in once the user has set a meaningful target.

`rateHistory` is preferred when supplied (averaged over the last 8 samples for stability), but the renderer falls back to `tokensPerSec` so the plot works the moment the data feed connects, before any history accumulates.

##### Platform-specific rendering

Per Apple's HIG, macOS menu bar icons conventionally use template-style grayscale rendering so the system can tint them for light/dark appearance, accent colors, and accessibility settings. We honor this convention while still preserving the colored agent-count badge — a pattern used by Bartender, Dropbox, Backblaze, etc. (template-style monochrome glyph + small colored status pip, shipped as a single non-template composited image).

| Platform          | Constellation dot color                          | Badge   |
| ----------------- | ------------------------------------------------ | ------- |
| **macOS**         | `#000000` on light appearance, `#ffffff` on dark | colored |
| **Linux/Windows** | per-state color (red/orange/yellow/green/blue)   | colored |

On macOS the loss of hue is compensated for by the fill-level (closeness to target), pulse cadence (urgency), and badge color/presence (state). The Electron main process listens for `nativeTheme.updated` and repaints the icon when the user toggles dark mode.

##### Numeric badge

A small dark disk in the bottom-right corner shows the active-agent count, rendered as a white digit on a slate-900 disk with a 1px white outer ring. The badge sits on top of the constellation and may overlay one or two of the bottom-right dots — at native size this is barely perceptible, and overlaid dots are typically in the always-lit bottom row anyway, so the plot is not meaningfully affected.

- 0 active agents → no badge (the constellation alone).
- 1–9 → digit.
- 10+ → `9+`.

##### Layered display with WebUI status

The tray icon serves two roles. The activity icon takes precedence **only when the WebUI subprocess is `ready`**:

- WebUI not ready (`starting`, `restarting`, `error`, `stopped`): the existing status icon (gray/amber/red template/colored disk) is shown. The tray's responsibility in this state is to communicate that the local server is unhealthy, not LLM activity.
- WebUI ready, no activity feed yet: the activity icon shows `idle` (gray, no badge) until the first snapshot arrives.
- WebUI ready, activity snapshot present: the activity icon takes over, animating per the table above.

##### Tooltip + context menu

The hover tooltip reflects the current snapshot:

- `idleFresh`: `Agent Harbor — Idle (no agents running — start something?)`
- `idleSettling`: `Agent Harbor — Idle (winding down)`
- `idleCalm`: `Agent Harbor — Idle (no active agents)`
- `stalled`: `Agent Harbor — 3 active · stalled (no token activity)`
- Active: `Agent Harbor — 3 active · 1.2k tok/s · 78% of target`
- No target configured: `Agent Harbor — 3 active · 1.2k tok/s` (the % suffix is omitted)

The secondary-click menu is the Tier 1 menu described next (the Electron WebUI-status menu of Show Window / Start–Stop WebUI / Quit is retired with the Electron tray).

Tier 1's menu (`crates/ah-background/src/tray.rs`) lists New Task… and New Chat…, then the
feedback requests and fleet machines the daemon reports, then "Account limits" (the app on its
account limits dashboard, through `agent-harbor://account-limits`;
[Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) § Electron app), "Open Agent Harbor"
and "Quit Agent Harbor". The app's application menu has the same "Account limits" entry at the
top of its View menu.

Approved (operator, 2026-11-18, as written, not staged): a primary click on the
icon opens the **fleet popup** instead of the menu, which moves to the secondary
click and gains a first item, "Fleet overview…". The popup shows the balance of inference, compute and backlog
and the fleet at a glance
([Fleet-Balance/Fleet-Popup.md](Fleet-Balance/Fleet-Popup.md)).

The legacy WebUI-status icon (shown while the WebUI subprocess is starting / errored / stopped) remains a template image so the menu bar still adapts to light/dark appearance during that phase. Once the WebUI is ready and the activity feed kicks in, the activity icon takes over with the platform-specific rendering described in the table above.

##### Data source

The visual layer is decoupled from any specific transport. Consumers feed it `TrayActivity` snapshots:

```ts
interface TrayActivity {
  activeAgents: number; // running agents that are not idling
  tokensPerSec: number; // aggregate LLM consumption rate
  targetTokensPerSec: number; // user-configured target (<= 0 disables grading)
  idleSinceMs?: number | null; // Date.now() when activeAgents last fell to 0
  rateHistory?: number[]; // recent rate samples, oldest first (cap 16)

  // Fleet-scope extension (additive; older consumers ignore these).
  scope?: 'local' | 'fleet'; // what the counts cover; defaults to 'local'
  degraded?: boolean; // true when a fleet feed fell back to local
  executors?: TrayExecutorActivity[]; // per-machine breakdown when scope === 'fleet'
}

interface TrayExecutorActivity {
  deviceName: string; // human-readable machine name
  activeAgents: number;
  tokensPerSec: number;
  online: boolean;
}
```

###### Fleet scope

The counts are **local** on a machine that is not connected to a remote server,
and **fleet-wide** on one that is. When the user has signed in with `ah login`
and their daemon is auto-enrolled with that server
([Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)),
the tray stops reporting "agents on this laptop" and starts reporting "agents I
am running anywhere" — across every executor in the user's fleet, this machine
included. That is the payoff the user bought by signing in, and the menu bar is
where they should see it without opening anything.

The transport does not change: the daemon still serves
`GET /api/v1/metrics/tokens` locally, and the GUI still subscribes to exactly
that one stream. The daemon decides the scope and re-publishes the server's
rollup when one is available (see
[Auto-Daemonization.md](Auto-Daemonization.md) §_Local scope vs. fleet scope_).
The GUI never talks to the remote server for tray data, so nothing about the
tray's wiring, tests, or offline behavior changes.

Rendering differences when `scope === 'fleet'`:

- **Tooltip** names the breadth: `Agent Harbor — 12 active on 5 machines · 3.4k
tok/s · 88% of target`. With `degraded: true` it appends
  `(fleet offline — showing this machine)` so a fallback is never mistaken for
  a real drop in activity.
- **Context menu** gains a read-only fleet section listing each executor from
  `executors` with its agent count, offline machines dimmed. Selecting one opens
  the WebUI fleet view for that machine.
- **The icon itself is unchanged.** Fill level, color grading, badge, and
  animation all read the same `activeAgents` / `tokensPerSec` / target inputs;
  only their meaning widened. A user who signs in sees their badge go from `2`
  to `12`, not a different visual language.

`degraded` never changes the activity classification — a fleet feed dropping to
local is a **reporting** problem, and rendering it as `stalled` or `idleFresh`
would be a lie about the agents themselves.

These snapshots come from the REST service defined in [REST-Service/API.md](REST-Service/API.md):

- **Active-agent count**: derived from `GET /api/v1/sessions?status=running` (count of sessions whose attached agent is currently producing output, i.e. has emitted a `tool_use`/`thought`/`log` event in the last N seconds — exact predicate TBD when the data feed is implemented).
- **Token rate**: aggregated from per-session SSE streams (`GET /api/v1/sessions/{id}/events`) and/or a future fleet-wide rollup endpoint. The current API exposes per-session token counts via `GET /api/v1/sessions/{id}/context`; a streaming/rollup endpoint suitable for the tray (e.g., `GET /api/v1/metrics/tokens` over SSE) is anticipated as part of the data-feed work.
- **Idle timestamp**: the data-feed component is responsible for tracking when `activeAgents` last transitioned from > 0 to 0 and including that timestamp on every snapshot. The visual layer never tracks state across snapshots — every render is a pure function of the current snapshot + `Date.now()`.
- **Rate history**: the data-feed component buffers the last ~16 samples (corresponding to roughly the last 30s at a 2s sample interval) and includes them on snapshots. The visual layer never accumulates; missing or short history falls back to using `tokensPerSec` directly so the fill plot still works on the very first snapshot.

Until the feed is wired, the tray module accepts manual `updateTrayActivity()` calls from the main process and falls back to the static status icon. This isolates the visual rendering work — which is testable in isolation — from the API integration.

##### Configuration

Tray settings belong to Tier 1, which owns the icon. Like its hotkey and voice
settings they are read from the command line and the environment at startup:

| Setting                   | Type    | Default | Tier-1 flag / environment                                                         | Description                                                                                                              |
| ------------------------- | ------- | ------- | --------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `tray.targetTokensPerSec` | number  | unset   | `--tray-target-tokens-per-sec <n>` / `AH_BACKGROUND_TRAY_TARGET_TOKENS_PER_SEC`   | Target rate against which to grade the current consumption. Unset keeps the target the daemon reports; `0` = no grading. |
| `tray.animationEnabled`   | boolean | true    | `--tray-animation=<bool>`, `--no-tray-animation` / `AH_BACKGROUND_TRAY_ANIMATION` | Master switch for the breathing animation. When false, all states render static.                                         |

##### Testing

- **Unit tests** (`electron-app/src/main/__tests__/tray-activity.test.ts`): exercise the pure classifier (including idle decay boundaries), animation tables, alpha curve, formatters, fill-level computation, and SVG output (constellation dot count, monochrome override, badge construction).
- **Visual gallery** (`electron-app/scripts/capture-tray-icon-gallery.ts`): renders every state × animation phase × agent-count variant — plus the macOS monochrome rows — into a single PNG sprite-sheet (`screenshots/tray-icon-gallery.png`) against a split light/dark background. The renderer has no Electron dependencies, so the gallery rasterizes via `sharp` without booting the full app. Used with the [visual review workflow](../docs/contributors/how-to-iterate-on-visual-designs.md) to iterate on legibility, contrast, fill discrimination, and badge centering.
- **Storybook stories** (`webui/app/src/stories/electron/TrayIcon.stories.tsx`): mount the same pure renderer (via the `@agent-harbor/tray-activity` alias) for live, interactive design review. Provided stories include the full state gallery (static and animated), per-state focused views, an Idle Decay Timeline that fast-forwards the 10-minute decay in ~10 seconds, a streaming-rate demo, and dedicated **macOS — light appearance** / **macOS — dark appearance** stories that mirror the activity gallery in monochrome. The Playground story exposes every TrayActivity input plus an `appearance` selector (`state` / `mac-light` / `mac-dark`) so any input combination can be previewed in either rendering mode. The Storybook test runner verifies all stories render without errors.

## Incoming Calls `(proposed)`

The app shows the WebUI's incoming calls
([WebUI-PRD.md → Incoming Calls](WebUI-PRD.md#incoming-calls)): its window
rings, answers and holds the call as any WebUI tab does, and the first answer on
any surface stops the ring in the app too. It adds what only a desktop app can:

- **A native notification** for each ring, raised by the main process from the
  same ring stream, even while the window is hidden or minimised, and removed
  when the ring ends. On macOS it carries **Answer** and **Decline** (Electron's
  notification actions are macOS-only,
  [Electron `Notification`](https://www.electronjs.org/docs/latest/api/notification)).
  On Windows and Linux, clicking it opens the window on the ring.
- **The window comes to the front on Answer**, from the notification or the
  window, and shows the call panel.
- **The microphone.** The app grants the `media` permission only to the WebUI's
  own origin (`session.setPermissionRequestHandler`). On macOS the bundle
  declares `NSMicrophoneUsageDescription` and the
  `com.apple.security.device.audio-input` entitlement, and the system prompt
  appears on the first Answer, never at launch.
- **"In a call" on the tray icon.** Tier 1, which owns the icon (Native OS
  Integration), shows a call state while a call of the user is active, from the
  daemon, with "Return to the call" in its menu.
- **Through the daemon.** The app talks only to its daemon, as for the inbox
  (DAPP-AREQ3). The daemon relays the connected hub's ring stream, the call's
  events and its audio, as it relays fleet terminals (Self-Hosted-Fleet M15).
  The hub's credential never reaches the renderer.

The launcher's incoming-call overlay is unchanged
([Slint-Tier1-Launcher-PRD.md → Incoming Calls](Slint-Tier1-Launcher-PRD.md#incoming-calls)).
Until presence is known
([Voice-Channel.md → How the call reaches the user](Voice-Channel.md#how-the-call-reaches-the-user)),
both ring, and the first answer on either stops the other.

**Tests.** The notifier over a scripted ring stream through an injected fetch:
one notification per ring, removed when the ring ends, none for a ring that
ended before the app started. Answer from the notification focuses the window
and answers once. The permission handler grants `media` to the WebUI's origin
and refuses every other.

_Approved 2026-11-27 by Zahary Karadjov (call-demo question 10, decision 1; the
text: call-surfaces question 1; relayed by voice-mgr). Agreed by BPP
(bg-packaging@voice-mgr), 2026-11-27._

## The App Works and Shows the Fleet `(proposed)`

> **Status:** ☐ Proposed, pending the operator. Written for the operator's
> report of 2026-11-05 on the Nix-built app of agent-harbor `f0c31f91`
> (operator-request ledger row R30). Plan:
> [2026-11-05-macOS-App-Packaging-and-Fleet-View.milestones.org](../milestones/2026-11-05-macOS-App-Packaging-and-Fleet-View.milestones.org).

The operator's report, verbatim: "it was showing me a black screen for quite
some time before loading the dashboard"; "The app doesn't show me inbox
notifications like the hub's webui. I also don't see the hub's tasks on the
dashboard. It shows 'No executors'. Clicking on Account limits doesn't do
anything." and "Actually, clicking on anything doesn't work." DevTools showed
`Unable to load preload script: …/dist-electron/renderer/preload.mjs` (ENOENT).

### DAPP-AREQ1: Every window of a packaged app works

Every packaged build (the Nix-built macOS app, the DMG and `.pkg`, the Linux
and Windows packages) contains every file its main process loads: the
preloads of the main, onboarding and Health windows and the onboarding and
Health renderers. In the main window `window.electronAPI` exists, an IPC call
(`getAppVersion`) answers, and the WebUI responds to clicks, including the top
bar's "Account limits".

**Cause of the report (2026-11-05).** db609145a (2026-11-04) added the Health
window's preload as a second input of the one preload build in
`electron-app/vite.config.ts`. `vite-plugin-electron/simple` builds every
preload with `output.inlineDynamicImports: true` (a sandboxed preload must be
one CommonJS file), which Rollup refuses for more than one input, so the
preload build failed. `build:dev` ran `(vite build || true)`, which hid the
failure; `index.js` and the two renderers come from other builds, so the
payload looked complete. The DMG pipeline runs the same `build:dev`.

**Design.**

- One preload build per preload (`preloadBuild()` in `vite.config.ts`, the
  flat `vite-plugin-electron` API with the output options the `simple` API
  used). `build:dev` no longer ignores a failed `vite build`.
- `electron-app/bundle-files.json` lists every file the main process loads
  relative to `dist-electron/`. `scripts/check-electron-app-payload.py` checks
  a `dist-electron/` directory or a finished `.app`: each file present and not
  empty, each local `src`/`href` of the HTML files present, each preload one
  CommonJS file. It runs in the Nix derivation (`electronAppDist`, and the
  finished bundle before signing) and in `scripts/build-macos-electron-app.sh`
  before electron-builder. The Linux and Windows packages run the same
  `build:dev`, so a failed preload build now fails them too; running the
  checker in their pipelines is a follow-up.
- A unit test fails when `src/main` gains a `join(__dirname, …)` path that the
  manifest neither lists nor names as development-only.

**Tests.** `scripts/test_check_electron_app_payload.py` (the checker and the
source scan; it fails on the payload of `f0c31f91`). `electron-app/tests/packaged-app.spec.ts`
launches a copy of a built `Agent Harbor.app` (path in `AH_PACKAGED_APP`) the
way the [packaged-build check](#tests) does (its own `AH_HOME`, `WEBUI_URL` at
the Electron tests' mock server, `PLAYWRIGHT_TEST=1`, the Background Process
binary removed so nothing is registered for login) and asserts: no
`preload-error` and no "Unable to load preload script" console message,
`window.electronAPI` present, `getAppVersion()` equal to the bundle's
`CFBundleShortVersionString`, and the top bar's "Account limits" opening the
dashboard. On the payload of `f0c31f91` (the copy with its preloads removed)
it fails.

### DAPP-AREQ2: The window shows a branded loading state at once

Launching the app shows its window within 2 seconds of its main process
starting (Electron's own start, about 0.8 s on an M1, included), with the
Agent Harbor mark and "Starting Agent Harbor…" on the WebUI's page colour, never an empty
or black window. The loading state stays until the WebUI's first page has
rendered its content, then gives way to it without a flash. A start that
fails replaces it with the existing error page.

**Cause.** The main window was created hidden and shown on its first
`ready-to-show` or `did-finish-load`, but nothing was loaded into it until
`ah webui` was ready and the GUI token obtained (`ah webui --gui-token`, a
spawn and a daemon round trip). When the WebUI page did load, the window
appeared on the WebUI's page colour (`--surface-page`, `#05070d`) while the
WebUI fetched its first data. The measured phases are recorded in the plan.

**Design.** The main window is created with `backgroundColor` set to the
WebUI's page colour (in its default theme on a dark OS, Graphite: `#181818`,
[Themes.md THM-5a](Design-System/Themes.md#thm-5-choosing-a-theme)) and immediately loads the loading page
(`electron-app/src/main/loading-page.ts`): a `data:` URL, so nothing is
packaged for it, with no script and a CSP that allows none. It draws the
mark (the 13-dot geometry the tray icon uses, in the logo gradient), the app
name and a status line, which the main process sets with
`executeJavaScript` as start-up proceeds ("Starting Agent Harbor…",
"Connecting…", "Loading…"). The window is shown on that page's first paint.
The WebUI URL is loaded when the subprocess is ready, as before; Electron
keeps the loading page on screen until the WebUI's page commits.

**Test.** `electron-app/tests/startup-timing.spec.ts` launches the app (the
unpackaged build with a stand-in `ah webui` that becomes ready after 3 s,
and with `AH_PACKAGED_APP` the packaged copy whose WebUI serves its first
page 3 s late) and asserts: the window is visible within 2 s of the main
process starting and shows the loading page then, a `capturePage` sample
has the mark's colours, the status line is set, and the WebUI's top bar
replaces it after the delay. It records the times in its log. On the code
before this change the window first appeared at 3.8 s, on the WebUI.

### DAPP-AREQ3: The app shows the configured hub like the hub's own WebUI

On a workstation whose daemon is connected to a hub (`[servers.<name>]`,
[Self-Hosted-Fleet.md §3.8](Self-Hosted-Fleet.md#38-a-desktop-workstation-as-the-interface-to-the-fleet)),
the app shows what the hub's WebUI shows the operator, through the local
daemon (the app still talks to nothing else):

1. **Tasks and sessions.** The dashboard lists the hub's sessions with their
   server and executor (Self-Hosted-Fleet M15, implemented), and they open
   when clicked.
2. **Executors.** The executor summary counts the hub's executors: the
   daemon's `GET /api/v1/executors/summary` adds each connected server's own
   summary (its `GET /api/v1/executors/summary`, read over the daemon's
   connection with the catalog entry's credential, M13–M15) to its own
   counts and lists it under `servers` (`server`, `total`, `available`,
   `byOs`, or `error` when the server is not online or did not answer
   within 3 s, in which case it is not counted). The daemon asks each server
   for `?scope=local`, its own executors only, so two daemons connected to
   each other never ask each other in a loop and a hub two of them share is
   counted once. "No executors" means none anywhere; with nothing counted
   and a server unreachable the badge says so ("No executors (1 server
   unreachable)").
3. **Inbox.** The daemon's `GET /api/v1/inbox` includes the connected hub's
   inbox items, each tagged with its server (an optional item field; absent
   for a local item), in one order; an item opens its fleet session through
   the daemon (M15's routing). A hub that cannot be asked leaves the local
   items and marks the response `degraded` with the server's name. The
   order across servers is specified in
   [Inbox-Prioritization.md](Inbox-Prioritization.md) (an amendment the
   inbox work owns). The WebUI's inbox list (the bell's dropdown) names a
   hub item's server after its label, and while the response is `degraded`
   it says which server could not be read and that its items are missing,
   not answered ("macbook-2012 could not be read: its items are not
   shown"), also when no item is listed: an unreachable hub must not look
   like an empty inbox.
4. **Notifications.** An inbox item that waits for the operator's input
   (`blocked_question`, `permission_gate`, `login_request` or `ended_turn`;
   not `async_feedback`), local or from the hub, raises one OS notification
   from the app, once per item (its `id` with its server). A `login_expired`
   item raises it once its `rotation.outcome` is `login_requested` or
   `needs_operator`, not while it is `rotating`: until then nobody is needed
   (☐ decided 2026-12-27 by the principles council; not implemented yet).
   Clicking a notification opens the item's session in the app. This is the
   "needs input" notification of Self-Hosted-Fleet §3.8 (its M16).

The hub's credential and address never reach the renderer, as for M15's
terminal bridge.

**Tests.** A Rust integration test per relay against a stub hub (the existing
fleet-session test harness of M15): the summary adds the hub's counts and
lists it under `servers`; an unreachable hub is listed with `error` and the
summary still answers within the timeout; the inbox includes the hub's items
tagged with their server and is `degraded` when the hub is down. The
app's notifier (`electron-app/src/main/inbox-notifications.ts`) is tested
over scripted inbox bodies through an injected fetch: only the three
awaiting-input kinds notify, the items waiting at start are the baseline,
each later item notifies once, and neither a failed poll, a daemon restart
nor an item that drops out and returns notifies again. A live check on m1
against `macbook-2012` compares the app's executor count and inbox length
with `ah inbox list --server macbook-2012`.

**Notifications, design.** The main process polls the daemon's inbox every
15 s while the WebUI is ready. The items waiting when the app starts raise
no notification (the WebUI's inbox shows them; 86 items on the operator's
hub would otherwise be a burst at every launch). Item ids stay remembered
after the item leaves the inbox (up to 5,000), so an item that disappears
while a hub is unreachable and returns does not notify twice.

## Health Page `(proposed)`

> **Status:** ☐ Proposed, pending the operator. Serves
> [HLTH-AREQ3](CLI/repo.md#hlth-areq3-the-electron-app-shows-the-same-health-with-a-fix-button-per-issue).
> The check registry, issue ids and fix actions are defined in
> [CLI/repo.md § Check registry and issues](CLI/repo.md#check-registry-and-issues-proposed);
> this section defines only the page. Nothing below is implemented.

A window of the app, opened from the application menu ("Health…", beside "Account
limits", `electron-app/src/main/menu.ts:80`) and by a tray entry, that mirrors
`ah health`: it lists the detected issues and gives each a button that runs
the fix. It lists what `ah health --checks all --json` reports: a missing
Accessibility or Screen Recording grant (including the tmux-hosted case), proxy
trust, a daemon of another build or not running, and whatever a later check adds.

**It is not a WebUI route.** The WebUI is served by the daemon behind the door
gate ([PLCS-AREQ1](Platform-Login-and-Credential-Sync.md#plcs-areq1-an-unauthenticated-webui-session-sees-no-internal-page)),
and the page must render when the daemon is stopped, unreachable or another
build, which are the situations it exists to explain. It is a local renderer
window like the onboarding wizard (`electron-app/src/main/onboarding-wizard/wizard-window.ts`,
`vite.onboarding.config.ts`), with its own small preload. [WebUI-PRD.md](WebUI-PRD.md#health-page-electron-only-proposed)
records the cross-reference.

**Data source (decision).** The main process runs the CLI, `ah health --checks all --json`,
and does not call a daemon endpoint. Reasons: the daemon may be the thing that
is broken (an endpoint would make the page fail exactly when it matters, and a
daemon-served route is gated and returns `401` before sign-in); the grants
belong to local processes the daemon does not speak for; one implementation
serves the CLI, the scripts and the page; and the app already runs `ah` this
way (`electron-app/src/main/daemon-ui-token.ts:139` for `ah webui --gui-token`).
The cost is a process spawn per refresh. A daemon endpoint for the hosted WebUI
is a separate, later decision. The `--checks` mode omits the credential, agent
and file-system sections, and the main process validates the reply against the
`schemaVersion: 1` schema, drops unknown fields, caps string lengths and sends
the renderer only `id`, `severity`, `summary`, `detail`, `fix.action`,
`fix.interactive`. The renderer never receives paths of key files, tokens or
account names, never sees the `ah` binary path, and cannot name a command: it
sends an issue id; the main process looks up the `fix.argv` from its own last
validated reply and refuses any action not in the allow-list
(`fix-accessibility`, `fix-screen-recording`, `fix-proxy-trust`, and
`fix-daemon` when it exists). If `ah` cannot be run or its output is not valid,
the page shows one synthetic issue, "Agent Harbor's command-line tool could not
be run" with the reason, and the app version; it is never blank.

**Issue list.** Ordered error, warning, info, then by id. Each row shows a
severity (an icon and the word, never colour alone), the summary, an expandable
detail and, when the issue has a `fix`, a **Fix** button labelled with the
action ("Request Accessibility access"). An issue without a `fix` shows its
remedy text and a Copy command button. The page re-checks on open, on the
**Re-check** button, and when the window regains focus (the user has just come
back from System Settings). After a fix it re-runs only the check of that issue.

**Fix states** (per issue, announced to assistive technology):

| State               | Meaning                                                                                                                          | Shown                                                                     |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `idle`              | Not run.                                                                                                                         | Fix button enabled.                                                       |
| `running`           | The command was started with `--json --yes` (the click is the confirmation).                                                     | Button disabled, "Working…", the other Fix buttons stay enabled.          |
| `succeeded`         | Exit `0` and the issue is gone after the re-check.                                                                               | The row leaves the list, with a polite announcement.                      |
| `needs-user-action` | JSON `outcome: needs-user-action`: the OS was asked, the user must act (press the dialog, switch the entry on, restart the app). | The `next_steps` text, an Open System Settings button, a Re-check button. |
| `failed`            | Any other non-zero exit, a failed change, a timeout (120 s) or unparsable output.                                                | The failure reason, a Retry button; the raw output is not shown.          |

At most one fix runs per issue, and `fix-*` commands that need the user at the
screen (`interactive`) run one at a time. A timed-out child is killed. The
fix runs in the daemon ([DMI-AREQ1](Computer-Use/Computer-Use.md#dmi-areq1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere)),
so the OS attributes the grant to Agent Harbor whichever process started the
spawned `ah`; the page says "Agent Harbor" and never names a terminal.

**Accessibility.** A single `main` landmark with a heading; the list is a real
list; every button's accessible name includes the issue summary; status changes
go to one `aria-live="polite"` region; focus moves to the row's status text
after a fix finishes and never jumps while one is running; everything is
operable by keyboard; text and icons meet WCAG 2.2 AA contrast in light and
dark themes; motion follows the WebUI's `ui.motion` setting (off means no
transition or animation; Design-System.md § Motion, "Other surfaces"). Every
element has a `data-testid`.

**Tests (hermetic).** Renderer component tests with a fake bridge (justified: the
real bridge needs a spawned `ah` and an Electron preload, which the main-process
tests cover separately) over the five states and the empty state; a main-process
test with an injected command runner (the `CommandRunner` seam of
`daemon-ui-token.ts:127`) that checks the action allow-list, field filtering,
timeout and kill, invalid JSON, a missing binary, and that no secret-shaped value
in a hostile fixture reaches the renderer; an axe pass and a keyboard-only
Playwright test of the page against a fake `ah` script that prints the fixtures
(no daemon, no Mac); and a test that the page renders its issues with the
daemon-mismatch fixture and with no daemon at all. NEEDS-LIVE: a real prompt from
the packaged app on a Mac.

## Background Process Problems

> **Status:** ✓ Implemented (BPP-M3, 2026-11-03), with the interim Help-menu
> dialog (Option A). Approved on 2026-11-03 by Zahary Karadjov (operator), who
> chose Option A ([Decision](#open-questions-for-background-process-problems)).
> ☐ NEEDS-LIVE: a person sees the banner and the dialog once on m4 (end of
> [Tests](#tests)). This is BPP-M3 in
> [2026-11-02-Background-Process-Packaging.milestones.org](../milestones/2026-11-02-Background-Process-Packaging.milestones.org),
> whose initiative goal is that "a build that lacks it is visible rather than
> silent". Code: `electron-app/src/main/background-process.ts` (detection,
> output capture) and `background-process-status.ts` (the record, the
> notification, the dialog).

A packaged GUI build tells the user when the Background Process (`ah-background`,
the Tier-1 launcher of [Auto-Daemonization.md](Auto-Daemonization.md) §_Tier 1_)
is missing, does not start or stops. Without it there is no Agent Harbor tray or
menu-bar icon, no launcher shortcuts and no voice entry
([Native OS Integration](#native-os-integration)). Today the user is told
nothing (below). The GUI reports the problem in two ways: a **notification**,
shown once, and a **diagnostics entry** that stays until the process runs again.

### Current behavior (2026-11-02)

| #   | Fact                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | Where                                                                                                                                                    |
| --- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| B1  | In normal mode, after the main window is created, the app calls `ensureBackgroundProcessRunning` once per launch. Automation mode never calls it. It passes `registerAutostart: app.isPackaged`.                                                                                                                                                                                                                                                                                                                                                                                                                      | `electron-app/src/main/index.ts` (`app.whenReady` handler)                                                                                               |
| B2  | A packaged app expects the binary in the macOS LoginItems bundle (`Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background`) or in `<resourcesPath>/cli/ah-background[.exe]` on Linux and Windows. An unpackaged run uses `AH_BACKGROUND_BIN`, then the cargo target directory, then, on Linux, the `ah-background` beside the selected `ah` CLI: in its directory when `getAhBinaryPath` returns an absolute path, or, when it returns the bare `ah` PATH fallback, beside the first executable `ah` on `PATH` and only there. That is where the Nix Linux packages install it. | `background-process.ts` `getBackgroundProcessBinaryPath`                                                                                                 |
| B3  | When the binary is missing, the app writes one `console.warn` (`[background] ah-background not found; the tray icon and launcher hotkeys are unavailable`) and returns. The main process's console goes only to stdout and stderr, and no log file captures it (only the renderer's messages go to `<userData>/logs/renderer.log`), so the user never sees it.                                                                                                                                                                                                                                                        | `background-process.ts` `ensureBackgroundProcessRunning`                                                                                                 |
| B4  | The child is spawned with `detached: true` and `stdio: 'ignore'`, then `unref()`'d. A spawn `error` is only `console.warn`ed. There is no `exit` listener and no restart. Its output goes nowhere.                                                                                                                                                                                                                                                                                                                                                                                                                    | `background-process.ts`                                                                                                                                  |
| B5  | A second copy finds the instance lock taken, writes `ah-background is already running (instance lock …)` to stderr and exits with code 0. The tray's "Quit Agent Harbor" also ends the process with code 0. A returned error exits with code 1, after Rust prints it to stderr. Release builds use `panic = "abort"`, so a panic ends the process with `SIGABRT` on Unix.                                                                                                                                                                                                                                             | `crates/ah-background/src/lib.rs` `run_until_quit`, `TrayAction::Quit`; `Cargo.toml` `[profile.release]`                                                 |
| B6  | Each packaged launch also runs `ah-background install --binary <path>`. This writes the login registration: a LaunchAgent `com.agent-harbor.background` (`RunAtLoad`, `KeepAlive` false), a `systemd --user` unit `agent-harbor-background.service` (`Restart=on-failure`, `RestartSec=5s`) or the `HKCU\…\Run` value "Agent Harbor Background Process". A failure is only logged.                                                                                                                                                                                                                                    | `background-process.ts`; `crates/ah-core/src/resident/autostart.rs`                                                                                      |
| B7  | One toggle, "Start at startup" (`daemon.autostart`), covers both the daemon and the Background Process (Tier 1, the tray): off removes both login registrations, on writes both (operator, 2026-11-18; amended from "a separate one"). There is no other setting that turns the Background Process off.                                                                                                                                                                                                                                                                                                               | `electron-app/src/main/onboarding-wizard/fleet-steps.ts`; `crates/ah-core/src/resident/mod.rs`                                                           |
| B8  | `showNotification` checks `Notification.isSupported()`, returns `{ success, error }`, never throws, and logs `[notifications] Notification shown: <title>` when the OS shows one. The GUI's notifications come from the app's own bundle, so they still work when the Background Process bundle is missing.                                                                                                                                                                                                                                                                                                           | `electron-app/src/main/notifications.ts`                                                                                                                 |
| B9  | The app has no diagnostics surface yet. The Help menu has Documentation, Run Setup Wizard and Report Issue. The [Health Page](#health-page-proposed) is proposed (GUI plan M9, `planned`, depends on GA8).                                                                                                                                                                                                                                                                                                                                                                                                            | `electron-app/src/main/menu.ts`; `milestones/Agent-Harbor-GUI.plan.org`                                                                                  |
| B10 | The electron-builder builds (DMG, `.pkg`, AppImage, `.deb`, `.rpm`, Windows installers) flip the hardened Electron fuses in `afterPack.cjs`, which turn off the Node inspector. Playwright's `_electron.launch` needs the inspector, so it cannot drive those builds. The Nix-built macOS app is assembled without electron-builder and does not flip the fuses. The existing Electron E2E fixture runs the unpackaged `dist-electron/index.js`, where `app.isPackaged` is false.                                                                                                                                     | `electron-app/build-resources/fuses.config.cjs`, `afterPack.cjs`; `scripts/assemble-macos-app.py`; `electron-app/tests/fixtures/electron-app.fixture.ts` |

### Scope

The rules apply only when `app.isPackaged` is true and the app is in normal
mode, which is where the app already calls `ensureBackgroundProcessRunning`
with `registerAutostart: true`. They cover every packaged layout:

| Platform | Packaged builds                                                                                                                                                                                                                                                                        | Expected path                                                                                        | Login registration (B6)                     |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------- |
| macOS    | DMG and `.pkg` (electron-builder), Nix-built app ([Packaging.md](Packaging.md) §_Nix-Built macOS App_)                                                                                                                                                                                 | `<app>/Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background` | LaunchAgent, not restarted by launchd       |
| Linux    | AppImage (electron-builder) and the `agent-harbor` package (`.deb`, `.rpm`, Arch), which carries the same unpacked app in the activated payload ([Packaging.md](Packaging.md) §_Package Hierarchy_). The Nix Linux packages have no GUI; they install `ah-background` beside `ah` (B2) | `<resourcesPath>/cli/ah-background`, which for an AppImage is inside its temporary mount             | `systemd --user` unit, restarted on failure |
| Windows  | electron-builder installers                                                                                                                                                                                                                                                            | `<resourcesPath>\cli\ah-background.exe`                                                              | `HKCU\…\Run` value, no supervisor           |

The expected path is the one `getBackgroundProcessBinaryPath` returns. These
rules do not add a second resolver. The Linux packages ship
the binary from BPP-M2 on: `resources/cli/ah-background` is a launcher that runs
the helper and its bundled runtime in `resources/lib/ah-background/`
([Packaging.md](Packaging.md) §_Linux_ binary verification). A Linux packaged
build made before BPP-M2 reports `missing`. That report is correct. An AppImage
on its runtime's mount or extraction directory starts the Background Process
through the image from BPP-M2i on, so a failed start or an exit is reported
with the image's path as the expected path; `missing` still names the
launcher inside the mount. When `install` reports the login unit running,
the GUI starts no child and reads the unit's state instead (Detection, below;
[Background Process Login Start From an AppImage](#background-process-login-start-from-an-appimage),
rule 3).

Unpackaged and development runs are unchanged: they write the existing console
warning and nothing else. They show no notification, keep no record and have no
menu item.

### Detection

The app starts `ah-background` as it does today (B1, B4), with two changes.
It listens for `spawn`, `error` and `exit` on the child. It sends the child's
stdout and stderr to a log file (below) instead of discarding them. The GUI does
not wait for the outcome, and starting up never waits on it. `index.ts` calls
`startBackgroundProcess`, which creates the status (packaged builds only) and
then calls `ensureBackgroundProcessRunning`; the application menu is built
after it, so the Help-menu item can open that status.

The **startup window** is 10 seconds from the child's `spawn` event. This is the
same window the GUI uses for the WebUI subprocess
([Error Recovery and Restart](#error-recovery-and-restart)).

| State             | Detected when                                                                                                                                                                                                                                                                                                                      | Recorded                                       |
| ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| `missing`         | No file exists at the expected path. Nothing is spawned and `install` is not run, as today.                                                                                                                                                                                                                                        | expected path                                  |
| `failed-to-start` | The child emits `error` before `spawn`, so the OS did not run it (for example `EACCES`, `ENOEXEC`, `ENOENT`), or `spawn` itself throws. Or the child exits within the startup window with a non-zero code or a signal. This covers a binary whose libraries fail to load, such as the `@rpath/libonnxruntime` defect BPP-M1 found. | error code and message, or exit code or signal |
| `exited`          | The child exits after the startup window with a non-zero code or a signal, while the app is running.                                                                                                                                                                                                                               | exit code or signal; how long it ran           |

These outcomes are **healthy**:

- the child is still running when the startup window ends;
- the child exits with code 0 at any time. That is either "already running"
  (B5: an instance the GUI did not start holds the lock) or the user choosing
  "Quit Agent Harbor" in the tray.

An exit the app sees after its own `before-quit` is not recorded. At logout the
OS ends both processes, and that is not a fault of the Background Process.

**The AppImage's login unit.** When the GUI starts nothing itself because
`install` reported the login unit running
([Background Process Login Start From an AppImage](#background-process-login-start-from-an-appimage),
rule 3), there is no child to watch, so the GUI reads the unit once. The
startup window then runs from the moment `install` returned. When it ends,
and unless the app is quitting, the GUI runs
`systemctl --user show agent-harbor-background.service --property=ActiveState,Result,ExecMainCode,ExecMainStatus`
([org.freedesktop.systemd1(5)](https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.systemd1.html)):

- `ActiveState=active` is healthy, and so is `inactive` with
  `Result=success`, a Tier 1 that exited with code 0 (B5);
- any other state (`failed`, `activating` while a restart is pending,
  `inactive` with another `Result`) is `failed-to-start`. When
  `ExecMainCode` is 1 (`CLD_EXITED`) the record's exit code is
  `ExecMainStatus`; when it is 2 or 3 (`CLD_KILLED`, `CLD_DUMPED`) its signal
  is the name of signal `ExecMainStatus`. `ranForMs` is `null`, and the last
  output is the one line
  `unavailable: the login unit's output is in the systemd journal (journalctl --user -u agent-harbor-background.service)`,
  because the unit's output goes to the journal, not to the GUI's log file;
- when `systemctl` fails or prints no `ActiveState`, nothing is recorded and
  the failure is logged.

Later exits of the unit's Tier 1 are not watched: systemd restarts it
(`Restart=on-failure`, B6), and the next launch of the app reads the unit
again. A unit that has reached its start limit is not `active`, so `install`
reports `running: no` and the GUI falls back to its own child, which this
section watches as above.

**No restart.** The GUI keeps today's behavior (B4) and does not restart the
Background Process. A startup defect would only fail again, and a missing file
cannot be fixed by restarting. Each app launch makes one fresh attempt, so
**repeated exits** show up as consecutive failures across launches. The entry
counts them, and none of them raises a second notification for the same version
and state (below). On Linux the login instance is the systemd unit's, and
systemd restarts that one (B6).

**Output capture.** The child's stdout and stderr are appended to
`<userData>/logs/ah-background.log`. The GUI opens the file with `O_APPEND`
and passes the descriptor as the child's stdio, so the file outlives the app
and no pipe ties the detached child to it. At each spawn the GUI first renames
a file of 1 MiB or more to `ah-background.log.1`, replacing any previous one.
It then records the file's size as the start of this spawn's output. The **last
output** of a failure is the last 20 lines written after that offset, each cut
to 500 characters. If the file cannot be opened, the child is spawned with
`stdio: 'ignore'` as today, and the last output is the one line
`unavailable: <reason>`; so is it when the file cannot be read back. The file is under `userData` rather than Electron's `logs` path. On
macOS the `logs` path is `~/Library/Logs/<name>` whatever `userData` is, and
keeping the file under `userData` lets a test or an `AH_HOME` run isolate it.

### The record

The main process keeps one record, in memory and in
`<userData>/background-process-status.json`. The notification, the diagnostics
entry and the tests all read this one record:

```json
{
  "schemaVersion": 1,
  "problem": {
    "state": "exited",
    "expectedPath": "/Applications/Agent Harbor.app/Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background",
    "spawnError": null,
    "exitCode": null,
    "signal": "SIGABRT",
    "ranForMs": 412,
    "detectedAt": "2026-11-02T21:14:03.120+02:00",
    "consecutiveFailures": 2,
    "appVersion": "0.6.16 (1a2b3c4d5e6f)",
    "lastOutput": ["…"],
    "logPath": "/Users/me/Library/Application Support/agent-harbor-gui/logs/ah-background.log"
  },
  "lastHealthyAt": "2026-11-01T09:02:11.004+02:00",
  "notified": ["0.6.16 (1a2b3c4d5e6f)|exited"]
}
```

`problem` is `null` while there is none. `lastHealthyAt` is `null` until the
GUI first sees a healthy start. `spawnError` is `{ code, message }`
for an `error` event. `appVersion` is `<version> (<revision>)`
(`electron-app/src/main/app-version.ts`; [Packaging.md § Version and revision
stamp](Packaging.md#version-and-revision-stamp)). Timestamps are ISO 8601 with the local
offset. The rules for the file:

- It is written with `fs/promises` and is never on the startup path. It is
  written to a temporary file and renamed over the record, so a reader never
  sees half of it.
- A write failure is logged, and the in-memory record still drives this
  session.
- A file that is unreadable, not valid JSON, of another `schemaVersion` or not
  of this shape is treated as empty and overwritten.

**Clearing.** A healthy outcome sets `problem` to `null`, resets the failure
count and sets `lastHealthyAt`. The entry then reads as clear. If the GUI's
child exits with code 0 because another instance holds the lock, the entry is
also cleared: the Background Process is running, even though the GUI did not
start it.

### The notification

**When.** It is shown as soon as a problem is recorded, at most once for each
pair of app version and state. Its key, `<appVersion>|<state>`, goes into
`notified` when the GUI tries to show it, whether or not the OS shows it. Keys
of other versions are dropped on write. A successful run does not remove a key.

**Why per version and state.** Showing it on every launch would be nagging. A
missing file does not change until Agent Harbor is reinstalled or updated, and
a crash at startup repeats on every launch, so later launches would repeat a
report the user has already had. An update can fix or break the binary, so a new
version that still fails notifies again. A different state on the same version
is a different fault (a crash after a reinstall fixed a missing file), so it
notifies too. The diagnostics entry keeps the full count either way.

**Text.** `{icon}` is "menu-bar icon" on macOS and "tray icon" on Linux and
Windows. `{exit}` is "exit code 3" or "signal SIGSEGV".

| State             | Title                                             | Body                                                                                                                                                                                                 |
| ----------------- | ------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `missing`         | `Agent Harbor Background Process is missing`      | `This copy of Agent Harbor is incomplete, so the {icon}, the launcher shortcuts and voice entry are unavailable. Reinstall Agent Harbor to restore them. Details: Help → Background Process Status.` |
| `failed-to-start` | `Agent Harbor Background Process could not start` | `The {icon}, the launcher shortcuts and voice entry are unavailable. Details: Help → Background Process Status.`                                                                                     |
| `exited`          | `Agent Harbor Background Process stopped`         | `It exited unexpectedly ({exit}), so the {icon}, the launcher shortcuts and voice entry are unavailable until you quit and reopen Agent Harbor. Details: Help → Background Process Status.`          |

It is sent through `showNotification` (B8) with `urgency: 'normal'` and no
`silent` override. Clicking it opens the diagnostics entry and focuses the app,
as `focusAppWindow` does. The body names the menu path because some Linux
notification servers do not deliver clicks. When the Health page replaces the
interim entry (below), the body names the Health page's menu item ("Health…",
beside "Account limits") instead.

**It never blocks the GUI.** Detection is event-driven, and
`ensureBackgroundProcessRunning` stays synchronous and returns before the
outcome is known. The notification is fire-and-forget. No dialog opens unless
the user asks for one. When notifications are unsupported or turned off,
`showNotification` reports it, the GUI logs it, and the diagnostics entry is
the only report.

### The diagnostics entry

The entry shows the current record. In this order:

| Field                | Content                                                                              |
| -------------------- | ------------------------------------------------------------------------------------ |
| State                | `missing`, `failed-to-start` or `exited`, with the notification title as its heading |
| Expected path        | `expectedPath`                                                                       |
| Exit                 | `exit code N`, `signal NAME`, or `spawn error CODE: message`; absent for `missing`   |
| Ran for              | `ranForMs`, in seconds to one decimal place; absent for `missing` and spawn errors   |
| Detected             | `detectedAt`                                                                         |
| Consecutive failures | `consecutiveFailures`                                                                |
| App version          | `appVersion`                                                                         |
| Log                  | `logPath`                                                                            |
| Last output          | `lastOutput`, verbatim, one line each; "No output" when empty; absent for `missing`  |

With no problem, it reads "No Background Process problem recorded. Last
healthy start: `<lastHealthyAt>`." It reads "… not yet checked" when the GUI
has never seen a healthy start. The remedy is text: "Reinstall Agent Harbor."
for `missing`, and "Report the details below." for the other states. It is the
first line of the dialog's detail, followed by a blank line and then the
fields. "Last output" with output is its label alone on a line, followed by the
lines; without output it is the one line `Last output: No output`. The entry
has no Fix button. It shows the path and the output only as text, and no action
takes a path or a command from what it displays. The details stay on the
machine and are sent nowhere.

**Where it appears.** The intended surface is the
[Health Page](#health-page-proposed), the GUI's place for "what is wrong and
how to fix it". There the record becomes one issue with id `background.missing`,
`background.failed-to-start` or `background.exited` and severity `warning`. The
main process adds it to the issues it gets from `ah health`, because only the
GUI sees its own child. In the row, "Copy details" replaces "Copy command".
The Health page is not implemented (B9), so until it is, the entry is a
Help-menu item, **Background Process Status…**, placed above "Report Issue" in
packaged builds only. It opens an asynchronous `dialog.showMessageBox`:

- the message is the state heading, or "No Background Process problem
  recorded." when there is none (the detail is then the one line
  `Last healthy start: <lastHealthyAt or "not yet checked">.`);
- the detail is the remedy line, a blank line and the fields above, one
  `Label: value` line each;
- the buttons are **Copy Details** (`clipboard.writeText` of exactly that text),
  **Report Issue** (the existing issues URL) and **Close**.

When the Health page ships, the menu item opens it instead, and the dialog is
removed. BPP-M3 builds this interim surface (the decision below, Option A).

### Interaction with the login registration and with turning the process off

- **The GUI may not be the parent.** At login, launchd, systemd or the Run key
  may already have started the Background Process. The GUI's own copy then
  exits with code 0 at once (B5). That outcome is healthy and clears the
  entry. The GUI watches only the child it spawned. A copy started by the login
  registration that crashes later is not reported: on Linux systemd restarts
  it, and on macOS and Windows the next app launch starts it again, where a
  failure is reported.
- **The child outlives the app.** When the app quits, its detached child keeps
  running (B4) and nobody watches it. The next launch finds it holding the lock
  and records a healthy outcome.
- **`install`.** A missing binary skips `install`, as today. The registration
  can then still point at the missing path, and launchd or systemd fail at
  login without saying so. Telling the user so is out of scope here. An
  `install` failure is still only logged (B6).
- **Turning it off.** The one "Start at startup" toggle (B7, operator,
  2026-11-18) covers the daemon and the Background Process. While it is off the
  GUI makes no attempt to start the Background Process, records nothing and
  clears any problem: turning it off is a supported configuration, not a fault.
  The tray's "Quit Agent Harbor" exits with code 0 and is not a fault either.

### Tests

**Main-process test against a fake packaged layout** (required; this is
`gui_reports_missing_background_process`).
`electron-app/src/main/__tests__/background-process-problems.test.ts`, in the
`unit` Playwright project, is built the way
`background-process.test.ts` is: esbuild bundles the module with a stub for
`electron`. The stub is justified in the header: the `unit` project has no
Electron runtime, and Playwright cannot drive the electron-builder builds
(B10).

- **The stub.** It provides `app.isPackaged`, `app.getPath('userData')` and
  `before-quit`, and it records `Notification`, `dialog.showMessageBox`,
  `clipboard.writeText`, `shell.openExternal` and `Menu` calls. `menu.ts` is
  bundled too, with an inert stub for `onboarding-wizard/wizard-window` (it
  needs electron-store and a running Electron). `execFile` is a recorder that
  never runs, so no case runs `install` against the user's login
  registration; `spawn` is the real one.
- **What is real.** Layout resolution takes `platform` and `resourcesPath` as
  injectable inputs. The test builds real directory trees in a temporary
  directory: a macOS app with its LoginItems bundle, and a `resources/cli/`
  tree for Linux and Windows. The fake `ah-background` is a real POSIX shell
  script that the module really spawns. The record file and the log file are
  real. The startup window is injected (200 ms) so the test does not wait
  10 seconds.
- **Where the cases run.** The process cases run on macOS and Linux. The layout
  and record cases run on every platform.

The test asserts:

1. With the binary removed from the fake macOS layout:
   - exactly one notification, with the `missing` title and body verbatim and
     `{icon}` = "menu-bar icon";
   - no spawn and no `install`;
   - a record with `state: "missing"`, an `expectedPath` equal to the LoginItems
     path, and a `detectedAt` that parses;
   - a status dialog whose detail has every field the table lists for
     `missing`.

   The same holds for the `resources/cli/` layout, with "tray icon".

2. A second launch, with a fresh module, the same `userData` and the same
   version, shows no notification, and `consecutiveFailures` is 2. With
   another `appVersion`, it shows exactly one.
3. A file without the execute bit gives `failed-to-start` with a `spawnError`
   code of `EACCES`.
4. A script that prints 25 numbered lines to stderr and exits 3 gives
   `failed-to-start`, exit code 3 and exactly lines 6–25, in order.
5. A script that does `kill -ABRT $$` gives `signal: "SIGABRT"`.
6. A script that sleeps past the window and then exits 1 gives `exited` and
   `ranForMs` at least the window. The notification body names "exit code 1".
7. A script that exits 0 at once records no problem and shows no
   notification.
8. After a recorded problem, a script that is alive at the end of the window
   clears the record. The dialog then reads "No Background Process problem
   recorded".
9. An exit after `before-quit` records nothing.
10. With `isPackaged: false`, there is only the console warning: no
    notification, no record file and no menu item.
11. `ensureBackgroundProcessRunning` returns before any notification or
    record exists, which shows that startup does not wait.
12. Each process case asserts that the script ran: it writes a marker file. A
    case that spawns nothing cannot pass.

The negative control is a present, healthy binary, which gives no
notification. To falsify, delete the `exit` listener: cases 4–6 must then fail.

**Packaged-build check** (required before BPP-M3 completes; m4, macOS).
`scripts/check-gui-reports-missing-background-process.sh <Agent Harbor.app>`
does the following:

1. It copies the app to a temporary directory and deletes
   `Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background`.
   This breaks the seal over the bundle's resources, not the main executable's
   own signature.
2. It runs `Contents/MacOS/Agent Harbor` directly, with `AH_HOME` set to a
   temporary directory, so `userData` is isolated (`index.ts`) and stdout is
   captured. It also sets `WEBUI_URL` to a loopback port nothing listens on,
   so the copy starts no `ah webui` and reaches no daemon, and
   `PLAYWRIGHT_TEST=1` (the app's test mode), so the copy does not register
   itself as the `agent-harbor://` handler. The check must not disturb the
   user's daemon, sessions or running app.
3. It waits up to 30 s for
   `$AH_HOME/.config/agent-harbor-gui/background-process-status.json`.
4. It asserts `state: "missing"` and the copy's LoginItems path. It asserts the
   line `[notifications] Notification shown: Agent Harbor Background Process is missing`
   in stdout (B8).
5. It quits the app by its pid (never by bundle id, which would also quit the
   user's running Agent Harbor), fails if any process from the copy is left,
   and removes the copy. It never touches the user's login registration,
   because a missing binary skips `install`.

The recipe is `just check-gui-reports-missing-background-process <app>`. It
launches the GUI, so it is not a commit hook.

NEEDS-LIVE: the banner in Notification Center and the status dialog, seen once
by a person on m4. On Linux, the same check on an extracted AppImage
(`--appimage-extract`, removing `squashfs-root/resources/cli/ah-background`)
is added when BPP-M2 ships the binary.

### Open questions for Background Process problems

> **Decided (2026-11-03, Zahary Karadjov, operator): Option A.** BPP-M3 builds
> the interim Help-menu item and dialog now, and it is folded into the Health
> page when GUI plan M9 lands. The alternative, Option B, would have shown the
> entry only on the Health page, which made BPP-M3 depend on GUI plan M9 (and
> GA8) and left the notification pointing at a page that did not exist yet.

## Background Process Login Start From an AppImage

> **Status:** ✓ Implemented (BPP-M2i, 2026-11-08): Option 1, `AppRun`
> dispatch, approved 2026-11-08 by Zahary Karadjov (operator), with all three
> of its defaults ([Decision](#open-questions-for-appimage-login-start)).
> The implementation amendments of 2026-11-08 were approved on 2026-11-12 by
> Zahary Karadjov, as amended by the independent review of 2026-11-12. The
> follow-up amendments of 2026-11-12 (BPP-M2i Spec Changes: the argument form
> of extract-and-run, `NO_CLEANUP`, `APPIMAGE_SILENT_INSTALL`,
> `ConditionFileIsExecutable=`, no direct start while the unit runs, the
> `Environment=` escaping and the private extraction directory of
> [rule 6](#recommendation)) were approved in principle on 2026-11-12 and
> in their final text on 2026-11-13 by Zahary Karadjov.
> ✓ The [Real runtime](#tests-1) test passed on 2026-11-13
> (`just test-linux-appimage-runtime-incus`, an Incus Ubuntu 24.04 container
> on home-pc). It found two defects that the operator brought into BPP-M2i on
> 2026-11-13. The first is the login ordering, now
> [rule 4](#recommendation)'s binding to the graphical session. That
> amendment was approved 2026-11-14 by Zahary Karadjov (final text, as
> written; operator answer in the bg-packaging driver session). The second
> is the dead FUSE mount, whose cause is the runtime (A19). For it the
> operator chose on 2026-11-14 to move the daemon out of the unit and then use
> `KillMode=mixed`, approved in principle on 2026-11-14 by Zahary Karadjov.
> Designing it showed that choice unsound: Tier 1 also starts tmux servers and
> agent sessions inside the unit, which hold the mount as the daemon does. On
> 2026-11-15 Zahary Karadjov chose design D from
> [the dead-mount issue](../issues/2026-11-13-a-logout-can-leave-the-appimage-runtimes-fuse-mount-dead-in-tmp.org):
> ship our own AppImage runtime with the teardown fixed, through an
> electron-builder upgrade, and offer the fix upstream. Its spec text is
> [Our own AppImage runtime](#our-own-appimage-runtime-design-d).
> **Status: Approved 2026-11-16 by Zahary Karadjov (operator answer in the bg-packaging driver session).** The operator also
> decided that BPP-M2i verifies the macOS and Windows packages the upgraded
> electron-builder builds, and that the fork is `agent-harbor/type2-runtime`.
> This is BPP-M2i in
> [2026-11-02-Background-Process-Packaging.milestones.org](../milestones/2026-11-02-Background-Process-Packaging.milestones.org),
> filed as
> [the AppImage login registration issue](../issues/2026-11-03-an-appimage-registers-the-background-process-for-login-at-a-path-inside-its-temporary-mount.org).
> Code: `electron-app/build-resources/linux-dispatcher.sh` (the dispatcher)
> and `afterPack.cjs` (its installation), `electron-app/src/main/background-process.ts`
> (`appImageBackgroundTarget`, the registration and the spawn),
> `crates/ah-background/src/autostart.rs` (`appimage_background_spec`) and
> `crates/ah-core/src/resident/autostart.rs` (`ConditionFileIsExecutable=`).

When the GUI runs from an AppImage, its login registration for the Background
Process (B6) must name a program that still exists at the next login. Today it
names a path inside the image's temporary mount, which is gone once the app
quits.

### Why the approved specs do not decide it

- [Auto-Daemonization.md](Auto-Daemonization.md) §_Tier 1_ makes Tier 1 the
  always-alive process, and §_The mode matrix_ makes "Start at startup" on by
  default. §_Toggling afterwards_ requires a registration "pointing at a stale
  binary path" to be rewritten on the next `enable` or daemon start. None of
  them says what an AppImage, whose path is new on every launch, registers.
- [Native OS Integration](#native-os-integration) says the GUI "ensures Tier 1
  is installed and running" and passes "the AppImage path for an AppImage" as
  `AH_BACKGROUND_APP_BIN`. That is the app Tier 1 opens, not the program the
  registration starts.
- [Background Process Problems](#background-process-problems) §_Scope_ records
  that the expected path "for an AppImage is inside its temporary mount", and
  §_Interaction with the login registration_ puts a registration that points
  at a missing path out of its scope.
- [Packaging.md](Packaging.md) §_Canonical Locations_ gave the AppImage channel
  a side-by-side root under `~/.local/share/agent-harbor/versions/<version>/`
  that exposes `bin/ah`. That row belonged to the CLI's hot-upgrade activation
  store, did not list `ah-background`, and the electron-builder AppImage
  creates no such root. The channel was retired on 2026-11-18 (BPP-M2n), and
  Canonical Locations now says the Electron AppImage is not an activation
  channel.

### Facts (2026-11-05)

| #   | Fact                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | Source                                                                                                                                                                                                                                                                                                                             |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A1  | Each packaged launch runs `<resourcesPath>/cli/ah-background install --binary <resourcesPath>/cli/ah-background` (B6). For an AppImage, `resourcesPath` is inside the image's mount. `render_linux_systemd_unit` writes that path into `ExecStart=` verbatim.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `background-process.ts` `ensureBackgroundProcessRunning`; `crates/ah-core/src/resident/autostart.rs`                                                                                                                                                                                                                               |
| A2  | The AppImage runtime mounts the image at a new directory, `/tmp/.mount_<name><random>/`, on every launch, and removes the mount when the app's main process exits ([AppImage runtime](https://github.com/AppImage/type2-runtime), [AppImage specification](https://github.com/AppImage/AppImageSpec/blob/master/draft.md)). A10 gives the exact rule.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | AppImage documentation                                                                                                                                                                                                                                                                                                             |
| A3  | The unit has `Restart=on-failure`, `RestartSec=5s`, and, since commit 96aac56a6e, `StartLimitIntervalSec=300` and `StartLimitBurst=5`. systemd counts an `ExecStart=` it cannot execute (status `203/EXEC`) as a failure. Such a unit is therefore started 5 times, about 5 s apart, at each login, and is then left failed with `Result=start-limit-hit`, which `ah-background`'s registration status reports ([systemd.service(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Restart=), [systemd.unit(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#StartLimitIntervalSec=interval)). This is read from the documentation and the source and was not observed. The first draft of this section said the retries never stop; that was before 96aac56a6e.                                                                                                                                                                                                                                                                                                                                                                                                                                  | `render_linux_systemd_unit`; `STARTUP_SERVICE_START_LIMIT_*`                                                                                                                                                                                                                                                                       |
| A4  | The copy the GUI spawns also runs from the mount, and it gets `AH_BACKGROUND_AH_BIN=<resourcesPath>/cli/ah`. Whether it keeps working after the GUI quits depends on how long the runtime keeps serving the mount (A10). By A10 the spawned child inherits the GUI runtime's keepalive descriptor, because libuv's Linux spawn, which Node's `child_process` uses, closes no descriptor beyond the child's stdio; it would then hold the GUI's mount open itself. That is read from the sources and was not measured: home-pc cannot run the type-2 runtime, because `/lib64/ld-linux-x86-64.so.2` is a stub loader on NixOS.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `background-process.ts`; `electron-app/src/main/index.ts`                                                                                                                                                                                                                                                                          |
| A5  | A Tier 1 started at login has no `AH_BACKGROUND_AH_BIN`, so it starts the daemon with the `ah` it finds on `PATH`. An AppImage puts nothing on `PATH`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `crates/ah-background/src/lib.rs` `submit_task_to_daemon`                                                                                                                                                                                                                                                                          |
| A6  | On NixOS an AppImage runs through `appimage-run`, which extracts it into `$XDG_CACHE_HOME/appimage-run/<sha256>/` and keeps that directory. The registration then works until that cache is removed. `$APPIMAGE` itself cannot be executed there unless NixOS's `programs.appimage.binfmt` routes it through `appimage-run`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | BPP-M2 smoke evidence (`login_registration_exec_start`)                                                                                                                                                                                                                                                                            |
| A7  | electron-builder's `AppRun` is a bash script whose `EXIT` trap `exec`s `$APPDIR/agent-harbor-gui` with its own arguments, so every start of the image reaches whatever file has that name. app-builder (`app-builder-bin` 5.0.0-alpha.10) writes `AppRun` from its built-in template. Its `appimage` command accepts `--template`, but app-builder-lib 25.1.8's `AppImageTarget` never passes it, and no [AppImage option](https://www.electron.build/appimage) replaces `AppRun`: `executableArgs` only changes the `.desktop` `Exec=` line (`AppRun --no-sandbox %U`). Electron 33 ships Node 20, which has no `process.execve` (added in Node 22.15 and 23.11), so the Electron main process cannot replace itself with the launcher. (Since 2026-11-18 the app pins Electron 41, whose Node.js 24.18 has `process.execve` ([Packaging.md](Packaging.md) PKG-AREQ5); the design below was not revisited.)                                                                                                                                                                                                                                                                                                                                                  | `AppRun` of `Agent Harbor-0.6.16.AppImage`; `node_modules/app-builder-lib/out/targets/AppImageTarget.js`; [app-builder `appLauncher.go`](https://github.com/develar/app-builder/blob/master/pkg/package-format/appimage/appLauncher.go)                                                                                            |
| A8  | The Linux helper is `resources/cli/ah-background`, an 807-byte launcher, plus `resources/lib/ah-background/`, 429 files and 106 MiB for x64 0.6.16. The launcher finds its runtime at `../lib/ah-background` relative to itself and starts it through its own loader with `--library-path`, so `AppRun`'s `LD_LIBRARY_PATH` does not affect how it loads. `runtime.json` lists the SHA-256 of every runtime file.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `linux-unpacked/resources/` of the 0.6.16 x64 build; [Packaging.md](Packaging.md) §_Linux_                                                                                                                                                                                                                                         |
| A9  | The AppImage's file name carries its version (`Agent Harbor-<version>.AppImage`), so a downloaded update is a new file at a new path. Agent Harbor ships no in-app updater on Linux; on Windows it updates itself ([Packaging.md § Windows Updates](Packaging.md#windows-updates)). [AppImageLauncher](https://github.com/TheAssassin/AppImageLauncher) moves an image it integrates into its applications directory (`~/Applications` by default), and its "Remove" action deletes the file. It does not know about Agent Harbor's registration.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `electron-app/electron-builder.yml`; AppImageLauncher documentation                                                                                                                                                                                                                                                                |
| A10 | The runtime in the 0.6.16 image is AppImageKit's type-2 runtime: dynamically linked (`libz.so.1`, and `libfuse.so.2` through `dlopen`). It forks a FUSE daemon that serves the mount, sets `APPIMAGE`, `APPDIR` and `ARGV0`, and `exec`s `AppRun` in its own process. The daemon unmounts when every process holding the read end of its keepalive pipe has exited. That descriptor is not close-on-exec, so `AppRun`, the program it `exec`s and their children all keep the mount alive. With `APPIMAGE_EXTRACT_AND_RUN` set, or with the argument `--appimage-extract-and-run`, the runtime extracts the whole image under `$TMPDIR` (`/tmp` when unset) instead (A16). The argument form removes the argument and sets only `APPIMAGE`, `APPDIR` and `ARGV0`, so the program it starts sees no `APPIMAGE_EXTRACT_AND_RUN`. When extracting, the runtime does not `exec` `AppRun`: it forks, runs `AppRun` in the child, waits for it, then removes the directory unless `NO_CLEANUP` is set, and exits with the child's exit status (or its own error status when the child was killed by a signal). The static [type2-runtime](https://github.com/AppImage/type2-runtime) (`src/runtime/runtime.c`) does the same.                                       | `readelf -d` and `strings` of the 0.6.16 runtime; [AppImageKit `runtime.c`](https://github.com/AppImage/AppImageKit/blob/master/src/runtime.c)                                                                                                                                                                                     |
| A11 | A probe on home-pc used nixpkgs' `squashfuse`, because the image's own runtime cannot run there. Mounting the 0.6.16 image (253 MB, gzip, 128 KiB blocks) took 0.05 s. The first `resources/cli/ah-background --help` from the new mount took 0.94 s, and later ones took 0.05 s. From `linux-unpacked/` the times were 0.37 s and 0.05 s. `squashfuse` used 8.7 MiB of resident memory afterwards. The image file was in the page cache. The image's own runtime was measured by the Real runtime test on 2026-11-13, in an Incus Ubuntu 24.04 container with the image in the page cache: its FUSE daemon used about 2 MiB of resident memory with Tier 1 running (1,844 to 2,044 KiB in three runs), and the tray appeared 6.3 s to 7.3 s after the session opened, most of it the 5 s restart of A18. A start from an image that is not in the page cache was not measured.                                                                                                                                                                                                                                                                                                                                                                               | home-pc, 2026-11-05                                                                                                                                                                                                                                                                                                                |
| A12 | `appimage-run` hashes the whole image with `sha256sum` on every start (1.5 s for the 0.6.16 image on home-pc, file cached), sets `APPIMAGE_SILENT_INSTALL=1` and `exec`s `$APPDIR/AppRun` with the arguments it was given.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `appimage-exec.sh` of nixpkgs' `appimage-run`                                                                                                                                                                                                                                                                                      |
| A13 | AppImageLauncher registers itself as the handler for AppImages. Executing an image it has not integrated shows a dialog that asks whether to run it once or integrate it ("Run once", "Integrate and run"). With `APPIMAGELAUNCHER_DISABLE` set, it runs the image directly.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | AppImageLauncher [README](https://github.com/TheAssassin/AppImageLauncher#readme), `src/binfmt-bypass/interpreter_main.cpp`, `src/ui/integration_dialog.ui`                                                                                                                                                                        |
| A14 | `install` rewrites a registration whose arguments differ, in place, and then runs `systemctl --user start` on the unit. So every launch of the app re-registers it for the file the app now runs from, and also starts the registered command in the current session if it is not running.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `crates/ah-core/src/resident/autostart.rs` `enable_linux`                                                                                                                                                                                                                                                                          |
| A15 | Because `electron-builder.yml` gives the AppImage a `license`, its `AppRun` checks for `${XDG_CONFIG_HOME:-~/.config}/Agent Harbor/eulaAccepted` before it `exec`s anything, unless `APPIMAGE_SILENT_INSTALL` is set. When that file is missing and `zenity` or `kdialog` is installed, it shows the licence, and creates the file when the user agrees. `AppRun` runs under `set -e` and starts the app from its `EXIT` trap unless `isEulaAccepted` is 0. With `zenity` it sets that to 0 first, so when the dialog exits non-zero, because the user chose "Disagree" or because it could not open the display, `AppRun` exits with status 1 at that line and starts nothing; its `exit 0` branch for a refusal is never reached. With `kdialog` it leaves `isEulaAccepted` at 1, so the trap starts the app after a refusal or a dialog that could not open. The first draft of this section said declining exits 0.                                                                                                                                                                                                                                                                                                                                       | `AppRun` of `Agent Harbor-0.6.16.AppImage`; `electron-app/electron-builder.yml` `appImage.license`                                                                                                                                                                                                                                 |
| A16 | When extracting (A10, the variable or the argument), the runtime extracts the image into `$TMPDIR/appimage_extracted_<md5 of the image>`, so every extracting start of the same image uses the same directory, and it removes that directory when the program it started exits, unless `NO_CLEANUP` is set. It keeps an existing file whose size matches the one in the image instead of writing it again, and creates missing directories with mode 0755. A GUI and a Tier 1 that both extract the same image into the same `$TMPDIR` therefore share one directory, and the first of them to exit removes it under the other; so does a second start that only finds Tier 1 already running (B5). Because the name is predictable, another local user can create `/tmp/appimage_extracted_<md5>` first and put files of the right sizes into it, which the runtime then runs. The x64 0.6.16 image extracts to 684 MiB. The Real runtime test observed, with the 0.6.17 image, the directory's name, the size check (the runtime prints "File exists and file size matches, skipping"), the missing base created 0755, the extraction removed when the program exits without `NO_CLEANUP` and kept with it. The other statements are read from the runtime. | `strings` of the 0.6.16 runtime (`/appimage_extracted_`, `NO_CLEANUP`); [AppImageKit `runtime.c`](https://github.com/AppImage/AppImageKit/blob/master/src/runtime.c)                                                                                                                                                               |
| A17 | `AppRun` prepends directories of `$APPDIR` to `PATH`, `LD_LIBRARY_PATH`, `XDG_DATA_DIRS` and `GSETTINGS_SCHEMA_DIR` and exports them, so the GUI's environment, and that of any child it spawns, carries them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `AppRun` of `Agent Harbor-0.6.16.AppImage`; app-builder's `templates/AppRun.sh`                                                                                                                                                                                                                                                    |
| A18 | At login the unit starts before the compositor has exported its display. pam_systemd starts the user manager when the session opens, and the manager reaches `default.target`, which wants the unit, at once; the compositor then runs `systemctl --user import-environment WAYLAND_DISPLAY ...`. `After=graphical-session.target` orders nothing when no unit starts that target, as with sway's stock Ubuntu configuration. The first start therefore exits 1 (Slint finds no `WAYLAND_DISPLAY`), and `Restart=on-failure` starts Tier 1 5 s later, which then shows the tray. Observed at every login of the Real runtime test, in both modes, while the unit was installed into `default.target`. Rule 4 (amendment of 2026-11-13) installs it into `graphical-session.target` in a session that starts that target, where the first start succeeds, and keeps `default.target`, with this first failed start, only in a session that does not.                                                                                                                                                                                                                                                                                                           | Real runtime test, 2026-11-13 (`journal.txt` of its re-login steps); [systemd.special(7)](https://www.freedesktop.org/software/systemd/man/latest/systemd.special.html#graphical-session.target)                                                                                                                                   |
| A19 | The runtime can leave its mount dead (still in `/proc/mounts`, "Transport endpoint is not connected") when its FUSE daemon is asked to stop at the moment its last client exits. Its keepalive thread writes to the pipe whose read end the clients hold; when they are gone the write fails and the thread sends the daemon `SIGTERM`. The daemon's teardown first removes libfuse's signal handlers, which restores the default action of `SIGTERM` and `SIGPIPE`, and only then unmounts with `fusermount -u -z`. A second `SIGTERM` in that window, or the keepalive thread's next write raising `SIGPIPE`, kills it before it unmounts. A unit with the default `KillMode=control-group` sends `SIGTERM` to Tier 1 and the FUSE daemon together, at every stop and when Tier 1 exits on its own. Reproduced without systemd or Agent Harbor code: `SIGTERM` to an `--appimage-mount` client and its FUSE daemon together left 16 dead mounts in 40 rounds, and to either alone none in 30 and 40. Traced with `strace`: the dead mounts came from a daemon killed by `SIGTERM` or `SIGPIPE` after its handlers were removed and before `fusermount` ran. The newer type2-runtime has the same order.                                                     | AppImageKit `runtime.c` `write_pipe_thread` and `fuse_mounted`; [type2-runtime `src/runtime/runtime.c`](https://github.com/AppImage/type2-runtime/blob/main/src/runtime/runtime.c) `write_pipe_thread` and `fusefs_main` (`fuse_remove_signal_handlers` before `sqfs_ll_unmount`); the Real runtime test's exploration, 2026-11-13 |

### Options

Options 2 to 4 are Options 1 to 3 of the first draft of this section, renumbered.

**Option 1: `AppRun` dispatch to `ah-background`.** The registration starts
the image itself, with an argument that skips Electron:

```ini
ExecStart=<$APPIMAGE> --background-process
Environment="APPIMAGELAUNCHER_DISABLE=1"
Environment="APPIMAGE_SILENT_INSTALL=1"
ConditionFileIsExecutable=<$APPIMAGE>
PartOf=graphical-session.target
WantedBy=graphical-session.target
```

(`WantedBy=default.target` in a session that never starts
`graphical-session.target`, [rule 4](#recommendation).)

A GUI that runs from an extracted image adds the variables of
[rule 6](#recommendation). At login the image's runtime mounts the image (A10). `AppRun` runs unchanged
and `exec`s `agent-harbor-gui` (A7), which is now a dispatcher. With
`--background-process` as its first argument, the dispatcher `exec`s
`resources/cli/ah-background` from the same mount with the remaining
arguments. Its loader and closure under `resources/lib/ah-background/` are
read from the mount too (A8). No Electron process starts, and nothing is
copied. Every other start of the image reaches Electron as before.

electron-builder offers no way to supply `AppRun` (A7). What `AppRun` runs is a
file in the packaged app, so the Linux branch of `afterPack.cjs` provides the
dispatcher. After the fuse flip, it renames the Electron executable to
`agent-harbor-gui.bin` and installs this POSIX shell script,
`electron-app/build-resources/linux-dispatcher.sh`, as `agent-harbor-gui`
(comments shortened here). It finds Electron as its own resolved path plus
`.bin`, so it does not depend on the executable's name:

```sh
#!/bin/sh
# readlink -f: a .deb or .rpm starts this through a symlink in /usr/bin.
self=$(readlink -f -- "$0") || exit 1
here=$(dirname -- "$self") || exit 1
if [ "${1-}" = --background-process ]; then
  shift
  # Only the login start needs these (A13, A15); the app Tier 1 opens must not
  # inherit them.
  unset APPIMAGELAUNCHER_DISABLE APPIMAGE_SILENT_INSTALL
  # Rule 6: the runtime extracted into the private directory; Tier 1 and the
  # programs it starts get the temporary directory they would have had.
  if [ -n "${AH_BACKGROUND_OUTER_TMPDIR+set}" ]; then
    if [ -n "$AH_BACKGROUND_OUTER_TMPDIR" ]; then
      export TMPDIR="$AH_BACKGROUND_OUTER_TMPDIR"
    else
      unset TMPDIR
    fi
    unset AH_BACKGROUND_OUTER_TMPDIR
  fi
  if [ -n "${APPIMAGE-}" ]; then
    export AH_BACKGROUND_APP_BIN="$APPIMAGE"
  fi
  export AH_BACKGROUND_AH_BIN="$here/resources/cli/ah"
  exec "$here/resources/cli/ah-background" "$@"
fi
exec "$self.bin" "$@"
```

The `agent-harbor` packages carry the same `linux-unpacked/` tree, so they
get the dispatcher too. Nothing registers the flag there, so it only passes
the arguments on. The three other
ways to get a dispatching `AppRun` are worse. A Yarn patch to app-builder-lib
could pass `--template` to app-builder, but electron-builder's current
mainline writes `AppRun` in TypeScript
(`packages/app-builder-lib/src/targets/linux/appimage/appLauncher.ts`), so the
patch would have to be redone at the next upgrade. A wrapper around app-builder,
named by the `CUSTOM_APP_BUILDER_PATH` variable that `app-builder-bin` honours,
could add `--template` to its `appimage` calls, but it would sit in front of
every app-builder call of the build and would stop applying, without an error,
in any build that did not set the variable. Repacking the image after the build
would leave the blockmap and the SHA-512 in `latest-linux.yml` describing the
old image.

The entry point is an argument, not an environment variable. Tier 1 opens the
app by running `$APPIMAGE`, and that child would inherit an environment
variable and dispatch again. An `argv0` symlink (the runtime sets `ARGV0`)
would be a second file outside the image whose target goes stale the same
way.

**Option 2: register the AppImage, through Electron.** The registration is
`ExecStart=$APPIMAGE --background-process`. The main process sees the flag
before it takes the single-instance lock, starts the launcher from the new
mount and stays alive while it runs, because the mount lasts only as long as
the main process (A2, A7). The GUI's own spawn could go the same way.

**Option 3: copy the helper to a stable per-user directory.** The GUI copies
the launcher and its runtime to
`$XDG_DATA_HOME/agent-harbor/background/<id>/{cli/ah-background,lib/ah-background/}`
(`$XDG_DATA_HOME` defaults to `~/.local/share`). `<id>` is the SHA-256 of the
packaged launcher followed by `runtime.json`. The GUI registers and spawns
that copy. It removes other copies that are neither registered nor in use.
This option's rules are kept in [If Option 3 is chosen](#if-option-3-is-chosen).

**Option 4: register nothing from an AppImage.** The GUI starts Tier 1 on each
launch as today, writes no login registration and removes one that points
into an AppImage mount. It tells the user once that the tray and shortcuts
start with the app, and that the `.deb` or `.rpm` starts them at login.

| Situation                                 | Option 1: `AppRun` dispatch                                                                                                                                                                                                                                                     | Option 2: `$APPIMAGE` through Electron                                                                                                                                     | Option 3: stable copy                                                                                                     | Option 4: no login start                                       |
| ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| App quits, next login                     | Starts                                                                                                                                                                                                                                                                          | Starts                                                                                                                                                                     | Starts                                                                                                                    | Nothing starts; this is stated                                 |
| Resident cost at login                    | Tier 1, plus one FUSE daemon for the session (about 2 MiB for the image's own runtime, 8.7 MiB for nixpkgs' `squashfuse`, A11)                                                                                                                                                  | An Electron main process for the whole session, plus a FUSE mount. Tier 1's sub-50 MiB budget (Auto-Daemonization.md §_Tier 1_) was set to exclude Electron. Not measured. | Tier 1 only                                                                                                               | None                                                           |
| Time to start at login                    | Mount, then the helper read from the image: 0.94 s against 0.37 s from a directory, with the file cached (A11). At a real login the tray appeared 6.3 s to 7.3 s after the session opened, including one failed start (A18). A start with the image not cached was not measured | Mount, then Electron's start, then the helper. Not measured                                                                                                                | The helper from a directory                                                                                               | None                                                           |
| Needs at login                            | FUSE 2 and `/dev/fuse`, as the GUI does when it starts from the image                                                                                                                                                                                                           | The same as Option 1                                                                                                                                                       | Nothing beyond the helper's own runtime                                                                                   | Nothing                                                        |
| New version downloaded (new file, A9)     | The old file keeps starting at login until the new one is launched once; then the registration is rewritten (A14). A file replaced at the same path is followed at once                                                                                                         | The same as Option 1                                                                                                                                                       | A new `<id>`. The old copy keeps starting until the new version is launched once, then it is removed when nothing uses it | Nothing to update                                              |
| Image moved or renamed                    | `ConditionFileIsExecutable=` skips the unit at login until the app is launched from the new place. AppImageLauncher launches an image right after moving it, so integration re-registers at once (A14)                                                                          | `203/EXEC` five times at each login, then failed (A3), until the app is launched from the new place                                                                        | Unaffected                                                                                                                | Unaffected                                                     |
| Image deleted (AppImageLauncher "Remove") | The unit is skipped at every login. Its file stays until the user removes it or launches another copy of the app                                                                                                                                                                | `203/EXEC` five times at every login, then failed (A3), until the user removes the unit                                                                                    | The copy keeps starting Tier 1 for an app that is gone, unless [rule 5](#if-option-3-is-chosen) removes it                | Nothing left behind                                            |
| AppImageLauncher installed (A13)          | `APPIMAGELAUNCHER_DISABLE=1` in the unit prevents its dialog at login                                                                                                                                                                                                           | Shows its dialog at login for an image it has not integrated                                                                                                               | Not involved                                                                                                              | Not involved                                                   |
| NixOS with `appimage-run` (A6)            | Falls back to today's registration of the extracted launcher (rule 2)                                                                                                                                                                                                           | Does not start: `$APPIMAGE` cannot be executed directly; the unit would have to name `appimage-run`                                                                        | Starts: the runtime brings its own loader                                                                                 | Nothing starts                                                 |
| What the GUI's own spawn runs from (A4)   | Nothing while `install` reports the unit running; otherwise a mount of its own, through `$APPIMAGE --background-process` (rule 3)                                                                                                                                               | A second mount, if routed through the flag                                                                                                                                 | The copy, which does not depend on the GUI's mount                                                                        | The mount, as today                                            |
| `ah` for the login instance (A5)          | The image's own, set by the dispatcher                                                                                                                                                                                                                                          | Can be set the same way                                                                                                                                                    | `PATH` only                                                                                                               | Not applicable                                                 |
| Disk and cleanup                          | None with FUSE. When extracting (rule 6), one 684 MiB extraction per image version in the user's cache, kept between logins and removed once unused                                                                                                                             | None                                                                                                                                                                       | About 106 MiB for each version kept, plus copy, verification and cleanup code                                             | None                                                           |
| Packaging change                          | The Electron executable is renamed and a dispatcher takes its name                                                                                                                                                                                                              | None                                                                                                                                                                       | None                                                                                                                      | None                                                           |
| Conflicts with an approved spec           | None                                                                                                                                                                                                                                                                            | Tier 1's memory budget                                                                                                                                                     | None                                                                                                                      | "Start at startup" is on by default and Tier 1 is always alive |

### Recommendation

Option 1, with these rules. The operator approved it on 2026-11-08
([Decision](#open-questions-for-appimage-login-start)), and BPP-M2i
implements it.

1. **What is registered.** When the app is packaged, `APPIMAGE` is an
   absolute path and `APPDIR` is a directory the image's own runtime made,
   the GUI registers `$APPIMAGE --background-process`, with
   `APPIMAGELAUNCHER_DISABLE=1`, `APPIMAGE_SILENT_INSTALL=1` and
   `ConditionFileIsExecutable=$APPIMAGE`, in place of
   `install --binary <mount path>`. Those directories are the runtime's mount
   (its name starts with `.mount_`) and its extraction directory (its name
   starts with `appimage_extracted_`, A16). The name alone decides, because a
   GUI started with the argument `--appimage-extract-and-run` has no
   `APPIMAGE_EXTRACT_AND_RUN` in its environment (A10). The launcher in
   `APPDIR` runs `install --appimage <path>`, which takes an absolute path and
   cannot be combined with `--binary`; from an extraction directory it adds
   `--extract-base <directory>` ([rule 6](#recommendation)). The mode is
   passed as an argument rather than read by `install` from the environment
   it inherits, because the argument form leaves no variable to read, and so
   that the one decision the GUI makes governs both the registration and its
   own start. `AutostartSpec` gains the condition,
   `condition_file_is_executable`: it is written into `[Unit]` with `%`
   doubled, read back, and a unit whose condition differs is stale, so a unit
   written with the `ConditionPathExists=` of the first implementation is
   rewritten. A path systemd would not read back unchanged is refused: one
   ending in whitespace or `\` (the unit parser strips the first and joins
   the next line for the second) or with a `..` component (systemd ignores
   such a condition). launchd and the Run key cannot express it, so their
   renderers refuse a spec that has one. `ConditionFileIsExecutable=` rather
   than `ConditionPathExists=`: an image replaced at the same path by a file
   without the execute bit is skipped too, instead of failing five times with
   `203/EXEC` (A3).
2. **NixOS.** When `APPDIR` is an `appimage-run` extraction directory (A6),
   `$APPIMAGE` may not be executable, so the GUI keeps today's registration of
   `$APPDIR/resources/cli/ah-background`. That directory stays until the
   `appimage-run` cache is removed.
3. **The GUI's own start.** Under rule 1 the GUI waits for `install`, which
   starts the unit in the running session (A14), and starts nothing itself
   when `install` reports the unit running afterwards. `install` prints
   `running: yes` on its standard output when the login supervisor reports
   the registration running after it, and `running: no` otherwise. Tier 1
   then inherits nothing from the GUI: neither the GUI runtime's keepalive
   descriptor (A4, A10), which would hold the GUI's mount for as long as
   Tier 1 runs, nor `AppRun`'s `PATH`, `LD_LIBRARY_PATH`, `XDG_DATA_DIRS` and
   `GSETTINGS_SCHEMA_DIR` (A17). And no second Tier 1 races the unit's for
   the instance lock. Background Process Problems then reads the unit's state
   instead of watching a child
   ([§ Detection](#background-process-problems)). Only when `install` fails or
   reports `running: no` (no `systemd --user` manager, a `systemctl` that
   cannot reach it, a unit that is skipped or failing) does the GUI spawn
   `$APPIMAGE --background-process` itself, with the unit's variables:
   `APPIMAGELAUNCHER_DISABLE=1`, so AppImageLauncher does not ask again about
   the image the user is already running (A13), `APPIMAGE_SILENT_INSTALL=1`,
   and the variables of rule 6 when extracting. The dispatcher removes the
   first two before Tier 1 starts. This fallback child does inherit the GUI's
   environment and keepalive descriptor; that is accepted on a host without a
   user manager, where nothing else would start Tier 1. Background Process
   Problems applies to it with `$APPIMAGE` as `expectedPath`. Its `missing`
   check still looks for the launcher in the GUI's own directory, with that
   path as `expectedPath`, because an image that lacks it could not start
   Tier 1 either. Under rule 2 the GUI registers and spawns as today, without
   waiting.
4. **Login, logout, and moved or deleted images.** The unit belongs to the
   graphical session. Its `[Unit]` has `After=graphical-session.target` and
   `PartOf=graphical-session.target`. `install` asks the user manager whether
   `graphical-session.target` is active (`systemctl --user is-active
graphical-session.target`). When it is active (or starting), the unit is
   `WantedBy=graphical-session.target`, enabled by a link in
   `graphical-session.target.wants`. A desktop's session target starts that
   target with `BindsTo=` once its display is up and exported, and stops it at
   logout ([systemd.special(7)](https://www.freedesktop.org/software/systemd/man/latest/systemd.special.html#graphical-session.target)).
   So Tier 1 starts with the display already there, instead of failing first
   (A18). `PartOf=` stops it with the session
   ([systemd.unit(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#PartOf=)).
   Because systemd stops units in the reverse of their start order, `After=`
   makes Tier 1 stop before the session's own units, the compositor among
   them, so it stops while the display still exists. On Ubuntu 24.04, GNOME
   (`gnome-session.target`, gnome-session-common 46.0) and KDE Plasma 5.27
   (`plasma-workspace.target`, plasma-workspace 5.27.12) bind that target.
   Xfce (its session file runs `startxfce4` directly), MATE, Cinnamon,
   Budgie, LXQt, LXDE, i3 and sway (Ubuntu 24.04 packages neither
   `sway-systemd` nor `uwsm`) ship nothing that starts it.

   A unit wanted only by a target that nothing starts would never run. So
   when the target is not active, or `systemctl` cannot reach a user manager,
   the unit keeps `WantedBy=default.target`, with the same `[Unit]` lines:
   `After=` and `PartOf=` change nothing where the target never starts. It
   then starts when the user manager starts, and its first start can fail
   before the compositor exports its display and be restarted 5 s later
   (A18). Every registration asks again, so the unit follows the desktop the
   user last started the app from. A unit installed into the other target,
   or without `PartOf=`, is stale and is rewritten, and the link under the
   other target's `.wants` directory is removed. So the unit an earlier build
   wrote (`WantedBy=default.target` with no `PartOf=`) moves to the session at
   the next start of the app. `disable` removes both links. This is the
   Background Process unit of every package, the `.deb` and `.rpm`
   registration of `install --binary` included, because they share one
   renderer. The daemon's unit, `agent-harbor-daemon.service`, is not a
   graphical-session service and is unchanged.

   `ConditionFileIsExecutable=` makes systemd skip the unit, with one
   journal line and no failure or retry, when the image is missing, is not a
   regular file or is not executable
   ([systemd.unit(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#ConditionFileIsExecutable=)).
   The next launch of the app from any path rewrites the registration (A14).
   Nothing removes the unit of a deleted image. A skipped unit does nothing,
   and Tier 1 could not open a deleted app anyway.

5. **The daemon.** The dispatcher sets `AH_BACKGROUND_AH_BIN` to the image's
   own `ah`, so a Tier 1 started at login needs no `ah` on `PATH` (A5). The
   daemon it starts holds the mount open as well (A10).
6. **Extract-and-run.** When `APPDIR` is an extraction directory, the host
   has no working FUSE, so the login start must extract too, and the
   directory it extracts into must survive the other starts of the same
   image (A16). The GUI passes `install` the extraction base
   `${XDG_CACHE_HOME:-$HOME/.cache}/agent-harbor/appimage-extract`, and the
   unit, and the GUI's fallback spawn, carry four more variables:
   - `APPIMAGE_EXTRACT_AND_RUN=1`, so the runtime extracts instead of
     mounting. A variable rather than the argument, so `ExecStart=` is the
     same in both modes.
   - `NO_CLEANUP=1`, so a runtime whose Tier 1 exits, including a second
     start that finds Tier 1 already running (B5), does not remove a
     directory that other processes run from (A16). The dispatcher keeps it:
     the GUI that Tier 1 opens extracts into the ordinary temporary
     directory, which a GUI the user started may share, and must not remove
     it from under that GUI when it quits. That GUI's extraction is then left
     for the system's temporary-file cleanup.
   - `TMPDIR=<base>`, the extraction base, so the runtime extracts into
     `<base>/appimage_extracted_<md5>`, a directory only this user can
     write: no other user can create it first (A16), and a GUI the user
     starts, which extracts under `/tmp`, cannot remove it when it quits. The
     base is under the user's cache directory, not `$XDG_RUNTIME_DIR`: that
     is a memory-backed file system that logind limits to 10% of RAM by
     default (`RuntimeDirectorySize=`,
     [logind.conf(5)](https://www.freedesktop.org/software/systemd/man/latest/logind.conf.html#RuntimeDirectorySize=)),
     too small for a 684 MiB extraction on many hosts. A directory on disk
     also outlives the session, so the next login finds the extraction and
     the runtime only checks the file sizes (A16) instead of extracting the
     image again. `install` creates the base with mode 0700, and so does the
     GUI before a fallback spawn. It is an absolute path, written into the
     unit verbatim with `%` doubled.
   - `AH_BACKGROUND_OUTER_TMPDIR=<the TMPDIR to restore>`: empty in the unit,
     and the GUI's own `TMPDIR` (empty when unset) in its fallback spawn. The
     dispatcher sets `TMPDIR` back to it, or unsets `TMPDIR` when it is
     empty, and removes the variable, so Tier 1 and every program it starts
     use the temporary directory they would have had.

   `NO_CLEANUP` means nothing removes an extraction, so `install` prunes the
   base each time it registers with `--extract-base`, before it starts the
   unit. It removes each directory directly in the base whose name is
   `appimage_extracted_` followed by 32 lowercase hexadecimal digits, except
   the one of the image being registered (named, as the runtime names it,
   by the MD5 of the image file) and any directory a process of the user
   still uses: one that a `/proc/<pid>/exe`, `/proc/<pid>/cwd`, a
   `/proc/<pid>/fd/*` link or a `/proc/<pid>/maps` entry names a path in.
   Nothing else in the base is touched, removal does not follow symbolic
   links, and a directory that cannot be removed is logged and left; pruning
   never makes `install` fail. The image being registered is never pruned,
   so a login start extracting it while the GUI starts is safe. The one race
   left is an extraction of another image file that begins between the check
   and the removal; that start fails, is retried by the unit or reported, and
   needs two versions of the app started within the same instant.

Under systemd, from a mount (the runtime mounts the image), the runtime,
`AppRun`, the dispatcher and the launcher each `exec` the next, so the unit's
main process ends as `ah-background`. The FUSE daemon is a second process in
the unit's control group. When Tier 1 exits, systemd stops the rest of the
group
([systemd.kill(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.kill.html#KillMode=)),
which unmounts the image, and a restart mounts it again at a new path 5 s
later. A FUSE daemon killed with `SIGKILL` can leave an empty `/tmp/.mount_*`
directory. When extracting (rule 6), the runtime stays the unit's main
process: it forks `AppRun`, whose `exec` chain ends as `ah-background`, waits
for it, and exits with its status (A10). `Restart=on-failure` therefore sees
Tier 1's exit status, or the runtime's own error status when Tier 1 was
killed by a signal. When the unit stops, systemd signals every process of
the group, the runtime included, and with `NO_CLEANUP` the extraction stays
for the next start. The Real runtime test observed all of this on
2026-11-13: from a mount, `ah-background` as the main process and one FUSE
daemon beside it in the control group, and no mount left after
`systemctl --user stop`; when extracting, the runtime as the main process
with Tier 1 its child, and the extraction kept after `systemctl --user stop`.
It also observed that a stop can leave the mount behind dead (still in
`/proc/mounts`, "Transport endpoint is not connected"). This is the runtime's
teardown race of A19. With the unit's default `KillMode=control-group`,
systemd sends `SIGTERM` to Tier 1 and the FUSE daemon together. This happens
at every stop, including the logout stop of rule 4, and also when Tier 1
exits on its own, as it did at logout before rule 4 when its compositor went
away. `KillMode=mixed` would send it to Tier 1 alone, and the FUSE daemon
would then stop by itself once its last client is gone. In the test session
it left no dead mount in 13 stops. But it would leave every other process
of the unit to the final `SIGKILL` after the stop timeout (90 s by default).
That includes the daemon Tier 1 starts on demand (rule 5, which holds the
mount open). It is therefore not adopted without a decision. The
alternatives and what remains are recorded in the issue (a logout can leave
the AppImage runtime's FUSE mount dead in `/tmp`).

Option 1 starts Tier 1 at login without an Electron process, like Option 3,
but with nothing copied: no 106 MiB per version, no copy to verify, no state
outside the image and nothing to clean up on a host with FUSE. It follows an
image replaced at the same path, gives the login instance an `ah` (A5), keeps
Tier 1 out of the GUI's mount and environment (A4, rule 3), and leaves a
skipped unit rather than a running orphan when the image is deleted. It costs
one FUSE daemon per session, needs FUSE at login or rule 6's extraction,
renames the Electron executable and needs the NixOS fallback.

The rename changes `process.execPath` to `agent-harbor-gui.bin`. That is what
`index.ts` passes as the app path for a `.deb` or `.rpm`, and it still starts
Electron directly. Chromium starts its helper processes through
`/proc/self/exe`, so they are unaffected. The fuse flip in `afterPack.cjs` must
run before the rename, and `linux-background-package.py verify` must check
both files: `afterPack.cjs` passes it the app directory, the executable's
name, the dispatcher's source and the hardened fuses by wire index
(`flip-fuses.cjs` `hardenedFuseWire`). It requires the executable to be that
source byte for byte and executable, and `<name>.bin` to be an executable ELF
of the build's architecture with one fuse wire whose values match. A second
run of the hook on the same tree, which only tests make, flips the fuses on
`<name>.bin` and leaves the dispatcher. Linux artifacts are not signed, and
the change is made before the image is built, so the blockmap and
`latest-linux.yml` stay correct.

The login start would run `AppRun`'s licence check before the dispatcher
(A15). At login the check can fail even for a user who accepted the licence:
if the file has been removed since, the dialog appears, and with `zenity`, if
it cannot open the display or the user declines, `AppRun` exits 1, which
`Restart=on-failure` retries, so up to five dialogs follow (A3). The unit
therefore sets `APPIMAGE_SILENT_INSTALL=1`, as `appimage-run` does (A12), and
skips the check. The GUI registers only after a start of the image that
passed the check, or that the user started with the check turned off, so the
licence was accepted for the image the unit starts. The dispatcher removes the
variable, so the GUI that Tier 1 opens runs the check like every other start
of the image.

Option 3 remains the better choice only for hosts without FUSE, where Option 1
keeps one extraction of each version in the user's cache (rule 6). Those
hosts cannot start the GUI from its image without extracting it either.

#### If Option 3 is chosen

These are the copy option's rules from the first draft, unchanged:

1. **When.** On every packaged launch with `APPIMAGE` set, and before
   `install`, the GUI makes sure the copy for this image's `<id>` exists. A copy
   is made in `<id>.tmp-<pid>` beside the final directory, every file is checked
   against `runtime.json` and the launcher against the packaged one, and then
   the directory is renamed to `<id>`. An existing `<id>` is reused after
   checking that each file listed in `runtime.json` exists with the right size.
   Startup does not wait for the copy.
2. **What is registered and spawned.** `<copy>/cli/ah-background` is both the
   `install --binary` argument and the program the GUI spawns. Background
   Process Problems applies to it unchanged, with this path as `expectedPath`.
3. **Failure.** If the copy cannot be made, the GUI logs why, leaves the
   existing registration alone and spawns the launcher from the mount, as it
   does today.
4. **Cleanup.** After registering, the GUI removes every other directory under
   `background/` that is not the registered copy and that no running process
   maps (any `/proc/<pid>/maps` entry under it). It also removes stale
   `*.tmp-<pid>` directories whose process is gone.
5. **A deleted image.** A Tier 1 started at login (no `AH_BACKGROUND_APP_BIN` in
   its environment) whose recorded app path (`ah-background-app-path`) no
   longer exists removes its login registration, removes its own copy, and
   exits with code 0. The next launch of the app from anywhere registers it
   again. The cost is that a moved image that is not launched again stops
   starting the tray at login. In that state the tray could not open the app
   anyway.

With Option 3, A5 stays open. Copying the 242 MB bundled `ah` as well is the
variant that Packaging.md's side-by-side AppImage root describes. That variant
needs that root to exist, so it is a change to Packaging.md, not to this
section.

### Tests

These are the tests BPP-M2i has for Option 1. Each was written, and seen to
fail on the code before the change it covers: the tests of the first
implementation before BPP-M2i, and those of the amendments of 2026-11-12
before those amendments.

- **AppImage smoke** (`tests/linux_appimage_background_smoke.py`). home-pc
  cannot run the image's runtime, so the smoke runs the image through
  `appimage-run`, which runs the real `AppRun` and dispatcher in its FHS
  environment (A12). Under rule 2 the registration it sees stays today's, and
  it still asserts that. After the GUI quits, it runs the registered
  `ExecStart=` and requires a new Active tray item from the packaged helper.
  Then it runs `appimage-run <image> --background-process` and requires a new
  Active tray item whose owner maps
  `<extraction>/resources/lib/ah-background/ah-background` and carries
  `AH_BACKGROUND_APP_BIN=<image>` and
  `AH_BACKGROUND_AH_BIN=<extraction>/resources/cli/ah`. From that start until
  10 s after the item appears, no process of the run may be the Electron
  executable and no window of the app may appear. The image built before the
  dispatcher fails: the flag reaches Electron. A third part covers rules 1, 3
  and 6 from an extraction directory. It starts the GUI through an emulated
  extract-and-run runtime, a script that does what the runtime's
  extract-and-run branch does (A10, A16: the directory named by its own MD5
  under `$TMPDIR`, the argument removed, `APPIMAGE`, `APPDIR` and `ARGV0`
  set, a forked `AppRun` waited for, the directory removed unless
  `NO_CLEANUP`) and runs `AppRun` with `appimage-run -w`; it refuses to start
  without the argument or the variable, as a host without FUSE would. The
  GUI is started with `--appimage-extract-and-run`, so its environment has
  no `APPIMAGE_EXTRACT_AND_RUN`. The unit must then be rule 1's for the
  emulated image, with rule 6's variables and the private base under the
  run's `XDG_CACHE_HOME`; without a reachable user manager `install` reports
  `running: no`, and the GUI's fallback child must give a tray item whose
  owner maps the helper from the private base and carries `NO_CLEANUP=1`,
  `APPIMAGE_EXTRACT_AND_RUN=1`, the run's own `TMPDIR` and no
  `APPIMAGE_SILENT_INSTALL` or `AH_BACKGROUND_OUTER_TMPDIR`. After the GUI
  quits, its own extraction must be gone and Tier 1 must still run from the
  private base. After Tier 1 is stopped, the private extraction must remain;
  the registered `ExecStart=`, run with the unit's environment, must start
  Tier 1 from it again; and a second such start, which finds Tier 1 running,
  must exit 0 and leave the directory. The smoke has no `systemd --user`
  manager (its runtime directory is private), so the GUI's start while the
  unit runs (`running: yes`, no child of the GUI) is left to the Real
  runtime test.
- **Dispatcher test** (`electron-app/src/main/__tests__/appimage-dispatch.test.ts`,
  unit project, real filesystem). It runs the real dispatcher script with
  `/bin/sh` in a temporary layout where `agent-harbor-gui.bin` and
  `resources/cli/ah-background` are small scripts that record their arguments
  and environment. Those two stand in for Electron and the helper's ELF, which
  the smoke runs for real. With `--background-process` first, the helper gets
  the remaining arguments, `AH_BACKGROUND_APP_BIN=$APPIMAGE` and
  `AH_BACKGROUND_AH_BIN=<layout>/resources/cli/ah`, and no
  `APPIMAGELAUNCHER_DISABLE` or `APPIMAGE_SILENT_INSTALL`, while
  `APPIMAGE_EXTRACT_AND_RUN` and `NO_CLEANUP` stay. `TMPDIR` is set back to
  `AH_BACKGROUND_OUTER_TMPDIR`, removed when that is empty, and left alone
  when it is unset; the marker variable is removed. Without the flag,
  Electron gets every argument and variable unchanged (`--no-sandbox` and a
  URL included), and the flag in a later position is not dispatched. Through
  a `/usr/bin` symlink, as a `.deb` or `.rpm` installs it, both reach the
  files beside the real script. It failed before the dispatcher existed, and
  its 2026-11-12 cases failed before rule 6 and the A15 amendment.
- **Packaging check** (`scripts/linux-background-package.py verify`, which
  `afterPack.cjs` runs, and `tests/linux_background_package_test.py`). The
  real hook runs on a tree holding the real pinned Electron and a portable
  runtime built from a GTK fixture. `agent-harbor-gui` must then be the
  dispatcher and `agent-harbor-gui.bin` the Electron ELF with the hardened
  fuses flipped, and the dispatcher's `--background-process` must start the
  real bundled launcher. `verify` rejects the tree with the Electron ELF under
  the dispatcher's name, with an Electron whose fuses are not flipped, with a changed dispatcher
  and with a dispatcher that is not executable. It fails on the 0.6.16 build
  output.
- **Registration test** (Rust, real files,
  `crates/ah-background/tests/appimage_login_registration.rs`, and the
  `ConditionFileIsExecutable=` and `Environment=` rendering in
  `crates/ah-core/tests/resident_autostart.rs`). `install --appimage <path>`
  writes a unit with `ExecStart=<path> --background-process`, exactly the
  environment lines `APPIMAGELAUNCHER_DISABLE=1` and
  `APPIMAGE_SILENT_INSTALL=1`, and `ConditionFileIsExecutable=<path>` in
  `[Unit]`. The same call again reports `unchanged`, and another path
  rewrites the same unit. With `--extract-base <base>` the unit carries rule
  6's four variables, `TMPDIR` with `%` doubled and `$` kept, and dropping
  it rewrites the unit. `--extract-base` is refused without `--appimage`,
  relative, with a control character or twice. `install` reports
  `running: yes` against a user manager whose unit is active and
  `running: no` without a user bus. The extraction directory is named by
  the image's MD5. Pruning, on real directories with real processes, removes
  an unused extraction of another image and keeps the registered image's,
  one that a process uses as its working directory, its executable, an
  open file or only a mapping, every name that is not the runtime's, and a symbolic link and
  what it points to; it removes the used ones once their processes exit. In
  `ah-core`, the condition round-trips, a differing one is stale and so is a
  unit with `ConditionPathExists=`, launchd and Run-key renderers refuse it,
  and an `Environment=` value keeps `$` and doubles `%`, while a unit written
  with `$$` is stale. The 0.6.16 `install` rejects `--appimage`. Rule 4
  (`install_binds_the_unit_to_the_graphical_session_when_the_session_has_one`
  and, in `ah-core`,
  `test_graphical_session_registration_binds_to_the_session_or_falls_back`):
  the unit carries `PartOf=graphical-session.target`. It is installed into
  `graphical-session.target` when `systemctl --user is-active
graphical-session.target` answers `active`, `activating` or `reloading`
  (which `is-active` reports with a non-zero exit), and into
  `default.target` when the answer is `inactive` or there is no user bus,
  with only that target's link. Without an answer from
  `systemctl --user is-enabled`, `status` reads the link under the unit's own
  target and names it. The unit an earlier build wrote reads stale and is rewritten, and its
  `default.target.wants` link is removed. A change of session moves the link
  back. `disable` removes both links. The daemon's unit is unchanged and
  never probes. The `.deb` and `.rpm` removal script (`preremove.sh`) removes the unit's link
  under either target (`test_package_postinstall_activates_no_resident_mode`
  in `crates/ah-cli/tests/fleet_connect_m4.rs`).
- **Main-process test** (`electron-app/src/main/__tests__/background-process.test.ts`,
  and cases in `background-process-problems.test.ts`). With `APPIMAGE` set
  and `APPDIR` named `.mount_*`, the GUI runs `install --appimage $APPIMAGE`
  and, when `install` reports `running: no` or fails, spawns
  `$APPIMAGE --background-process` with `APPIMAGELAUNCHER_DISABLE=1` and
  `APPIMAGE_SILENT_INSTALL=1`, and not before `install` has answered. When
  `install` reports `running: yes` it spawns nothing. With `APPDIR` named
  `appimage_extracted_*`, with or without `APPIMAGE_EXTRACT_AND_RUN`, it
  passes `--extract-base` with the base under `XDG_CACHE_HOME` or
  `$HOME/.cache` (a relative `XDG_CACHE_HOME` is ignored), creates the base with mode 0700 and spawns with rule 6's
  variables, `AH_BACKGROUND_OUTER_TMPDIR` being its own `TMPDIR` or empty.
  With `APPDIR` under `appimage-run`'s cache or named `squashfs-root`, for a
  `.deb` or `.rpm` and for an unpackaged run, it registers and spawns the
  launcher as before. A spawned image that exits 3 is recorded as
  `failed-to-start` with the image as `expectedPath`. When the unit runs, the
  GUI spawns nothing and reads the unit once with `systemctl --user show`:
  `active` and an exit 0 are healthy, a pending restart after exit code 3 and
  a core dump on signal 6 are `failed-to-start` with that code or `SIGABRT`
  and the journal line as output, and an unanswered `systemctl` records
  nothing. The first cases failed before BPP-M2i, because the GUI registered
  the mount path; the 2026-11-12 cases failed before those amendments.
- **Real runtime** (`tests/linux_appimage_runtime_incus.py`,
  `just test-linux-appimage-runtime-incus <image>`). It creates a uniquely
  named, ephemeral, unprivileged Incus Ubuntu 24.04 container (4 CPUs,
  8 GiB), installs FUSE 2, sway, waybar, zenity and Electron's libraries, runs
  the image there through its own runtime, collects the evidence and always
  deletes the container. Each login is a real logind session (`runuser -l`
  under pam_systemd) running headless sway and waybar against a real
  `systemd --user`. A logout is `loginctl terminate-user`. The GUI is started
  through `swaymsg exec` with the `.desktop` entry's `--no-sandbox`. From the
  mount, the unit must be rule 1's: the image path, the condition, the two
  variables, and systemd reading them back unchanged. `install` must report
  `running: yes`, and the GUI must start no Tier 1 of its own: every
  `ah-background` runs in the unit's control group, with one FUSE daemon.
  The tray item must belong to the unit's Tier 1, which carries the
  dispatcher's variables, and the GUI must record the unit healthy. Tier 1
  must outlive the GUI, and a second start must exit 0 with "already
  running". With the licence file removed, a start without
  `APPIMAGE_SILENT_INSTALL` must show zenity's dialog and, declined, exit 1
  (A15). The unit's start, and the next login, must show none. After a
  logout and login the tray must come back (time and the FUSE daemon's
  memory are recorded, A11), and `systemctl --user stop` must leave no mount.
  An image without its execute bit, and a moved image, must be skipped at
  login with no `203/EXEC`, and a launch from the new place must rewrite the
  unit. With the user manager's `WAYLAND_DISPLAY` naming no compositor, the
  unit's Tier 1 really fails. `install` still reports `running: yes`, and the
  GUI must record `failed-to-start` with exit code 1 against the image. Then,
  with FUSE hidden in the container (`/dev/null` bound over its `/dev/fuse`),
  the GUI is started with `--appimage-extract-and-run`, and later with
  `APPIMAGE_EXTRACT_AND_RUN=1`, with an `XDG_CACHE_HOME` that contains `%`
  and `$`. The unit must carry rule 6's six variables, and systemd must read
  `TMPDIR` back literally. The base must be 0700. The runtime must be the
  unit's main process, and Tier 1 its child from the base with `NO_CLEANUP`,
  `APPIMAGE_EXTRACT_AND_RUN` and no `TMPDIR`. `install` must prune another
  image's unused extraction, keep one that a process uses, and prune that
  one once it is unused; the other image is a copy of the image with bytes
  appended, which the runtime extracts for real. Quitting the GUI must remove
  only its own extraction under `/tmp`. A second start must exit 0 and keep
  the extraction, which must also survive a logout and
  `systemctl --user stop`. Four runs on 2026-11-13: the third and the
  fourth, on the final tree, passed all 162 checks. The first stopped on a defect in the test's licence step,
  since fixed, and the second on the Electron startup crash recorded in
  [the SIGILL issue](../issues/2026-11-13-the-electron-gui-sometimes-dies-of-sigill-in-its-allocator-at-startup.org),
  which the test reports rather than retries. The page cache is warm, so
  the login time is not a cold one. Since rule 4's amendment, the run takes
  two kinds of session. Most of it runs in a systemd-managed session shaped
  like Ubuntu 24.04's GNOME units: a session target that binds
  `graphical-session.target`, with the compositor and the panel as user
  services, and a logout that stops the session target. The fallback runs in
  Ubuntu's own sway session. In the systemd-managed session the unit must be
  installed into `graphical-session.target` only. With `--previous-image`,
  the unit the previous build wrote at the same image path must be
  rewritten. Every login start there must succeed the first time
  (`NRestarts=0`, no failure in the journal), and every logout must stop the
  unit before the compositor without a failure. In Ubuntu's sway session the
  unit must fall back to `default.target` and still start at login, and the
  next start of the app back in the systemd-managed session must move it
  back. Three closing login and logout cycles without the GUI must leave no
  dead FUSE mount (A19). On 2026-11-14, with the image rebuilt for rule 4,
  the second run passed all 273 checks. The first stopped on the Electron
  startup crash. The login start succeeded the first time in 1.3 s, against
  6.5 s with one restart in Ubuntu's sway session. Other logouts of the
  passing run still left dead mounts, so the closing cycles' assertion stays
  probabilistic until A19's race is avoided, and so is the FUSE step's
  `systemctl --user stop`, which left the mount dead in one run of the
  review of 2026-11-15; such a failure names the dead-mount issue. Since
  design D ([Our own AppImage runtime](#our-own-appimage-runtime-design-d),
  Tests, "Real runtime"), a dead mount left anywhere in the run fails it, the
  closing part has at least 10 cycles, and the known-open-defect report is
  gone. In the systemd-managed session the
  test waits for `graphical-session.target` to be reached before it checks
  it, because the panel's tray host appears on the bus before the session
  target starts.

If Option 3 is chosen instead, the tests are the first draft's: the smoke
requires a registered copy that starts after the extraction directory is
deleted; a main-process test copies, reuses, refuses a tampered copy and
cleans up; and a Tier 1 test covers the deleted-image rule.

### Our own AppImage runtime (design D)

> **Status: Approved 2026-11-16 by Zahary Karadjov (operator answer in the bg-packaging driver session).**
> Implemented 2026-11-16 (BPP-M2i deliverable 5); the release dry run that
> verifies the macOS and Windows packages (deliverable 6) is pending, and the
> upstream pull requests await the operator. Facts D5 and the A11 row, and
> the Tests, were amended during implementation (BPP-M2i Spec Changes).
> Amended 2026-11-16 by the operator's decision (Zahary Karadjov) on the
> extract-and-run cleanup defect found during implementation (D8): the
> runtime carries a second fix, for `rm_recursive`, with its own regression
> test and its own upstream pull request (change 3). The
> operator's decision of 2026-11-15 (design D of
> [the dead-mount issue](../issues/2026-11-13-a-logout-can-leave-the-appimage-runtimes-fuse-mount-dead-in-tmp.org)):
> upgrade electron-builder to the release that builds AppImages with the
> static type2-runtime, build that runtime ourselves with the teardown fixed,
> ship it through electron-builder, and offer the fix upstream as a pull
> request. He asked for this text, the electron-builder upgrade and the
> runtime build input, before any code, and for the code to be written
> test-first and verified in Incus. The build side is in
> [Packaging.md](Packaging.md#the-appimage-runtime-and-the-electron-builder-toolset).

**Verdict on feasibility.** Design D is feasible, with one supported way to
supply our runtime (D3). It is larger than a toolset switch, for two reasons.
First, the toolset exists only in electron-builder 26, so this is a major
upgrade from 25.1.8 that also changes how the macOS and Windows packages are
built (D5). Second, electron-builder 26 writes a different `AppRun`, which
passes `--no-sandbox` to the dispatcher before `--background-process` on hosts
that restrict user namespaces (D6). Without the dispatcher change below, the
login start would reach Electron there. electron-builder 25.1.8 has no
supported way to change the runtime: app-builder reads
`<cache>/appimage-12.0.1/runtime-<arch>` from its download cache
([`linuxTools/tool.go`](https://github.com/develar/app-builder/blob/master/pkg/linuxTools/tool.go),
[`appImage.go`](https://github.com/develar/app-builder/blob/master/pkg/package-format/appimage/appImage.go)).
Replacing a file in that cache would be a workaround, not a fix. Repacking
the image afterwards is already ruled out above (the blockmap and
`latest-linux.yml`). So no narrower variant of D exists. The narrowest
alternative that removes the dead mount is still design C.

#### Facts it rests on (2026-11-15)

Sources were downloaded to the session scratchpad and read, not run. They are
the npm packages `app-builder-lib@26.18.1` and `builder-util@26.18.1`,
electron-builder's git tags `electron-builder@26.18.1` and
`electron-builder@27.0.0-alpha.14`, the release asset of
electron-builder-binaries `appimage@1.0.3`, AppImage/type2-runtime at `main`
`fedfad5` and tag `20251108` (`dd6cebe`), and libfuse 3.15.0.

| #   | Fact                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | Source                                                                                                                                                                                |
| --- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| D1  | `toolsets.appimage` first appeared in electron-builder 26.8.0 (2026-02-12, "support for static appimage runtime via new toolset", #9558). The stable line is 26.x: 26.18.1 (2026-10-26) is the newest, under npm's `v26` tag, and npm's `latest` tag is 26.18.0. 27.0.0 is still in alpha (`next`, 27.0.0-alpha.14). In 26.18.1 the option accepts `"0.0.0"` (the legacy FUSE 2 runtime and the default), `"1.0.2"` and `"1.0.3"`. Its documentation calls 1.0.2 and 1.0.3 "Betas", both with type2-runtime 20251108. The toolsets `1.1.0` and `1.2.0`, and a custom toolset given by URL with a checksum (`ToolsetCustom`), exist only in 27.0.0-alpha.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `app-builder-lib/CHANGELOG.md` (26.8.0); `src/configuration.ts` `ToolsetConfig` at both tags; npm registry `dist-tags`                                                                |
| D2  | With a toolset other than `0.0.0`, `buildStaticRuntimeAppImage` writes `AppRun`, the `.desktop` file and the icons into a stage directory. It copies the toolset's `lib/<arch>` into `usr/lib` and the packed app over the stage. It runs the toolset's `mksquashfs` with `-offset <runtime length>`, writes the runtime file's bytes at the start of the image and appends the blockmap. The default compression is `zstd`; `appImage.compression: gzip` keeps gzip, and `xz` is mapped to `zstd`, because the static runtime reads only zlib and zstd. Without `appImage.executableArgs`, the `.desktop` `Exec=` line is `AppRun %U`, without the `--no-sandbox` that the `0.0.0` toolset adds.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `out/targets/appimage/appImageUtil.js`, `AppImageTarget.js`                                                                                                                           |
| D3  | `getAppImageTools` takes the toolset from the directory named by the environment variable `APPIMAGE_TOOLS_PATH` instead of downloading it. The value must be an absolute path to a directory. For a toolset other than `0.0.0` it then uses `<dir>/mksquashfs`, `<dir>/desktop-file-validate`, `<dir>/runtimes/runtime-<arch>` and `<dir>/lib/<arch>` (`x64`, `arm64`). Each must exist; nothing else about them is checked, and `desktop-file-validate` is not run. When the variable is unset, the release `appimage@<version>` is downloaded and checked against a SHA-256 built into electron-builder. That is the only way 26.x offers to supply our own runtime.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `out/toolsets/linux.js` `getAppImageTools`; `builder-util` `out/envUtil.js` `resolveEnvToolsetPath`                                                                                   |
| D4  | The `appimage@1.0.3` asset (`appimage-tools-runtime-20251108.tar.gz`, SHA-256 `84021a78…7665`, the hash in electron-builder) holds type2-runtime 20251108 (`dd6cebe`). `runtime-x64` is a 944,632-byte static PIE without `PT_INTERP`; 25.1.8's `runtime-x64` is 188,392 bytes. The asset has `lib/x64` and `lib/arm64` with `libappindicator3.so.1`, `libindicator3.so.7`, `libnotify.so.4`, `libXss.so.1`, `libXtst.so.6` and `libgconf-2.so.4`. 25.1.8's toolset has the GTK 2 `libappindicator.so.1` and `libindicator.so.7` instead, and only for x64. Its `mksquashfs` is a wrapper script for bundled binaries.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `runtimes/VERSION.txt`, `readelf -lW`, `ls` of the asset and of `~/.cache/electron-builder/appimage/appimage-12.0.1/`                                                                 |
| D5  | electron-builder 26 drops `app-builder-bin`, the Go app-builder: AppImage support moved to TypeScript in 26.13.0, and `app-builder-bin` was removed after that. `USE_SYSTEM_MKSQUASHFS` and `USE_SYSTEM_7ZA` are no longer read; `USE_SYSTEM_FPM` and `CUSTOM_FPM_PATH` still are, and `ELECTRON_BUILDER_7ZIP_PATH` names a 7-Zip. Downloads are cached as `<cache>/<release>/<file stem>-<URL hash>/`, so the `<cache>/<name>/<name>-<version>/` layout that `scripts/materialize-electron-builder-cache.sh` writes for Windows is no longer read. `ELECTRON_BUILDER_NSIS_DIR`, `ELECTRON_BUILDER_NSIS_RESOURCES_DIR` and `SIGNTOOL_PATH` name the NSIS, plugin and signing toolsets instead (`ELECTRON_BUILDER_WINDOWS_KITS_PATH` only for AppX and a non-default `winCodeSign` toolset). WiX has no such variable: the MSI target still downloads `wix-4.0.0.5512.2.7z` and checks its built-in SHA-256 (corrected 2026-11-16 during implementation). 26.0.0 made `linux.desktop` an object with an `entry` map, and its schema rejects other keys (`LinuxDesktopFile`, `additionalProperties: false`), so this repository's flat `MimeType`, `Categories`, `Keywords` and `StartupWMClass` keys must move under `desktop.entry`. `msiProjectCreated`, `win.signtoolOptions`, `beforePack`, `afterPack` and the `AfterPackContext` fields `afterPack.cjs` reads (`electronPlatformName`, `arch` with x64 = 1 and arm64 = 3, `appOutDir`, `packager.projectDir`, `packager.appInfo`) are unchanged. | `app-builder-lib/CHANGELOG.md` (26.0.0, 26.13.0 and later); `out/util/electronGet.js` `downloadBuilderToolset`; `scheme.json`; `out/configuration.d.ts`; `builder-util` `out/arch.js` |
| D6  | 26.x writes `AppRun` itself (`generateAppRunScript`), with any toolset, `0.0.0` included. Its exports are those of A17, with `$APPDIR/usr/sbin` also added to `PATH`. Since 26.9.0, when no argument is `--no-sandbox` and `unshare -Ur true` fails, its `EXIT` trap runs `exec "$BIN" --no-sandbox <arguments>`. That happens wherever unprivileged user namespaces are restricted, as on Ubuntu since 23.10 ([Ubuntu](https://ubuntu.com/blog/ubuntu-23-10-restricted-unprivileged-user-namespaces)). The licence check still reads `${XDG_CONFIG_HOME:-$HOME/.config}/<productFilename>/eulaAccepted` and is skipped with `APPIMAGE_SILENT_INSTALL`. It now sets `isEulaAccepted=0` before zenity, Xdialog and kdialog alike, so under `set -e` a refusal or a dialog that cannot open exits 1 and starts nothing with any of them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `out/targets/appimage/appImageUtil.js` `generateAppRunScript`; `CHANGELOG.md` 26.9.0 (#9590)                                                                                          |
| D7  | type2-runtime (`src/runtime/runtime.c`) is built in an Alpine chroot. It is linked statically with musl, libfuse 3.15.0 (with its `patches/libfuse/mount.c.diff`, which takes the `fusermount` path from `FUSERMOUNT_PROG`), squashfuse 0.5.2, zstd, zlib and mimalloc, as a static PIE built with `-T data_sections.ld`. That linker script reserves the zero-filled sections `.digest_md5` (16 bytes), `.upd_info` (1 KiB), `.sha256_sig` (1 KiB) and `.sig_key` (8 KiB), plus the `.appimage` and `.static` markers. The magic `AI\x02` is written at offset 8 after stripping. Upstream CI signs the release files with GPG; electron-builder fills none of the sections.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/common/install-dependencies.sh`, `src/runtime/Makefile`, `scripts/build-runtime.sh`, `.github/workflows/build.yaml`, `scripts/sign.sh`                                       |
| D8  | Compared with A10 and A16, type2-runtime's mount branch mounts at `$TMPDIR/.mount_<first 6 characters of the name><6 random>` (`/tmp` when `TMPDIR` is unset). It needs no libfuse 2: it finds a setuid-root `fusermount*` on `PATH`, runs it with `--version`, and gives it to the FUSE daemon as `FUSERMOUNT_PROG`. The keepalive pipe and the `exec` of `AppRun` work as A10 says. It also keeps a descriptor to the mount directory at fd 1023 in the process that `exec`s `AppRun`, and sets `OWD`. The extract-and-run branch is A10's and A16's: the same argument handling and the three variables, `$TMPDIR/appimage_extracted_<MD5>`, the size check ("File exists and file size matches, skipping"), `NO_CLEANUP`, and the child's exit status or 127. On `main` since `8f39b89` (2026-09-28, after release 20251108), it creates missing directories with mode 0700 instead of 0755. Corrected 2026-11-16 (observed, BPP-M2i): as built upstream, with musl, the branch never removes the directory. `rm_recursive` calls `nftw` with an `fd_limit` of 0, and musl's `nftw` then walks nothing and returns 0 (glibc's treats 0 as 1); its callback also returns 0, "continue", when a removal fails. Upstream's 20251108 binary and `main` do the same. Our runtime carries the fix (change 3, second fix; [the issue](../issues/2026-11-16-the-type2-runtime-never-removes-its-extract-and-run-directory.org)).                                                                          | type2-runtime `runtime.c` `build_mount_point`, `find_fusermount`, `main`, `mkdir_p`; `git log 20251108..main`                                                                         |
| D9  | A19 is unchanged on `main`. libfuse 3.15's `fuse_set_signal_handlers` installs `exit_handler` for `SIGHUP`, `SIGINT` and `SIGTERM` and `do_nothing` for `SIGPIPE`. `fuse_remove_signal_handlers` sets a signal back to `SIG_DFL` only while its handler is still libfuse's own. `fuse_kern_unmount` closes the `/dev/fuse` descriptor first, then tries `umount2`, then forks `fusermount3 -u -q -z` and waits for it. The daemon dying anywhere between handler removal and that fork leaves the mount dead.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | libfuse 3.15.0 `lib/fuse_signals.c`, `lib/mount.c`; `runtime.c` `fusefs_main`                                                                                                         |
| D10 | Upstream on 2026-11-15: #154 (open, behind `main`) makes `write_pipe_thread` wait until no process uses the mount before it sends `SIGTERM`. It adds functions above `write_pipe_thread` and one line in `main`. #138 (open, behind) makes the runtime fork before `exec`ing `AppRun` and wait for it, so the runtime would stay the main process, as it does when extracting. Neither touches `fusefs_main`. A draft of the change below applies with `git apply --check` to `main`, to `20251108`, to #154's head `9dc5b93` and to #138's head `38a08cc`. #99 (a systemd service leaves mounts behind) and #153 (Electron helpers get `SIGBUS` when the mount goes away at quit) are open.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | GitHub API for AppImage/type2-runtime; the PR diffs                                                                                                                                   |

#### The changes

1. **electron-builder.** `electron-builder` `^25.1.8` becomes `26.18.1`, an
   exact pin, in `electron-app/package.json`, with Yarn's lockfile; the
   26.x line is the newest stable one (D1). `electron-builder.yml` gains
   `toolsets: { appimage: "1.0.3" }`, `appImage.compression: gzip`, which
   keeps today's compression, so A11's timings and the tools that read the
   image (A12) stay comparable, and `appImage.executableArgs: ["--no-sandbox"]`,
   which keeps today's `.desktop` `Exec=` line (D2). The flat `linux.desktop`
   keys move under `linux.desktop.entry` (D5). The Linux recipes drop
   `USE_SYSTEM_MKSQUASHFS` and `USE_SYSTEM_7ZA`, which 26 no longer reads,
   and keep `USE_SYSTEM_FPM`.
2. **The runtime build input.** Every Linux build of the AppImage sets
   `APPIMAGE_TOOLS_PATH` to the Nix-built toolset of
   [Packaging.md](Packaging.md#the-appimage-runtime-and-the-electron-builder-toolset)
   (D3). Its `runtimes/runtime-x64` and `runtimes/runtime-arm64` are our
   type2-runtime build. Its `mksquashfs` and `desktop-file-validate` come
   from nixpkgs, and its `lib/<arch>` is copied unchanged from the pinned
   `appimage@1.0.3` asset (D4). `beforePack.cjs` refuses a Linux build in
   which `APPIMAGE_TOOLS_PATH` is unset, or names a directory whose runtime
   does not match the manifest the toolset carries. Without that check,
   electron-builder would download the stock runtime without a word. After the
   build, the Linux recipes check that the image's first bytes are exactly
   that runtime.
3. **The two patches, and only they.** Our runtime is type2-runtime `main`,
   or the upstream commit the pull requests are based on, plus two changes to
   `src/runtime/runtime.c`, each with its regression test. The first is the
   teardown fix, the one this design was chosen for. The second fixes the
   extract-and-run cleanup that implementing it showed to be broken (D8). The
   operator decided on 2026-11-16 (Zahary Karadjov) to fix that in our fork
   too, with a regression test, and to offer it upstream as a second pull
   request, separate from the first.

   The teardown fix: as soon as `fuse_session_loop` returns, and
   before `fuse_remove_signal_handlers`, the daemon sets `SIGHUP`, `SIGINT`,
   `SIGTERM` and `SIGPIPE` to `SIG_IGN`. It keeps them ignored until it
   exits. These must hold:
   - From the moment the daemon has decided to stop until the unmount has
     been handed to the kernel or to the forked `fusermount`, no signal the
     service manager or the daemon's own threads send can kill it. Only
     `SIGKILL` can (D9).
   - Ignoring, not blocking: dispositions are process-wide, but a signal mask
     belongs to one thread. The keepalive thread's `SIGPIPE` is raised in that
     thread, so masking it in the main thread would not stop it.
   - Libfuse's handlers are not kept through the unmount instead.
     `sqfs_ll_unmount` destroys the session, so a later `exit_handler` would
     call `fuse_session_exit` on freed memory.
   - `fuse_remove_signal_handlers` leaves a signal alone when its handler is
     no longer libfuse's, so it keeps the `SIG_IGN` and still clears its
     session pointer (D9).
   - The keepalive thread needs no change. Its next write fails with `EPIPE`,
     and the `SIGTERM` it then sends is ignored.
   - The forked `fusermount` inherits the ignored signals, so the stop's
     `SIGTERM` does not interrupt the unmount either.
   - The session loop, the mount and the error paths are unchanged. A daemon
     still stops on the first `SIGTERM` or on the keepalive pipe breaking.

   The cleanup fix: `rm_recursive` passes `nftw` a positive `fd_limit`,
   `PATH_MAX / 2`, and its callback returns 1 instead of 0 when `remove` or
   `rmdir` fails. These must hold:
   - Without `NO_CLEANUP`, the extract-and-run branch removes
     `$TMPDIR/appimage_extracted_<MD5>` once its child has exited, whatever
     the child's exit status, also for nested directories, hard links and
     symbolic links, and files the program wrote there itself. With
     `NO_CLEANUP` the directory stays (rule 6 relies on that).
   - The limit is positive because musl returns 0 at once for 0 or less. It is
     that large because musl also uses it as the number of levels it descends,
     while glibc uses it as the number of directories open at once. No tree
     reachable within `PATH_MAX` is deeper than `PATH_MAX / 2` levels, and with
     both libraries only as many descriptors as the tree has levels are open.
   - `FTW_DEPTH | FTW_MOUNT | FTW_PHYS` stay, so symbolic links are removed
     and never followed, and their targets outside the directory survive.
   - A removal that fails stops the walk. `rm_recursive` then returns false,
     so the runtime prints "Failed to clean up cache directory" and, if its
     child exited 0, exits with 127, as `main` was written to do.

   Nothing else is in scope. That excludes `KillMode=`, #154's
   still-in-use wait, #138's fork, and the window at start-up between the mount
   and `fuse_set_signal_handlers`. A daemon killed there could leave a mount
   behind too, but no observation points to it: every traced dead mount
   came from the teardown. It also excludes making the cleanup add write
   permission to directories before it empties them, which only matters if
   upstream's #157 (stored directory modes) is merged. The teardown fix
   touches only `fusefs_main` and adds one helper just above it, so it
   applies unchanged on #154 and on #138 (D10). The cleanup fix touches only
   `rm_recursive` and its callback. The two touch different functions and add
   different test files, so each applies on the upstream commit alone and on
   top of the other.

4. **Where the source lives.** The fix lives upstream; our pin is only a
   stopgap. Its source is a fork of AppImage/type2-runtime under the
   `agent-harbor` GitHub organisation, `agent-harbor/type2-runtime` (decided
   2026-11-16 by Zahary Karadjov). The branch we pin,
   `agent-harbor-runtime`, carries the two commits on an upstream commit,
   each the whole series of one upstream pull request, the teardown fix
   first. The Nix derivation fetches its head with a fixed hash, so the
   binary we ship is built from the commits we propose, and no patch file can
   drift from them. Each pull request is pushed from its own branch, built
   from its bundle's patch on upstream's head when it is submitted (the
   plan below).
5. **The dispatcher.** Option 1's dispatcher also dispatches when its first
   argument is `--no-sandbox` and its second is `--background-process`. It
   removes both, because `AppRun` adds `--no-sandbox` itself on hosts that
   restrict user namespaces (D6). The flag in any other position still goes
   to Electron, unchanged.

#### What the existing facts and rules become

| Item                  | Becomes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A1, A3, A5, A8, A9    | Unchanged.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| A2                    | Unchanged in substance; the source becomes type2-runtime's `build_mount_point` and keepalive pipe (D8).                                                                                                                                                                                                                                                                                                                                                                                                                    |
| A4                    | The inheritance is unchanged, and the fd 1023 directory descriptor is added (D8). "home-pc cannot run the type-2 runtime" no longer holds: the runtime is a static PIE (D4), so it runs on NixOS, and NixOS provides a setuid `fusermount3` in `/run/wrappers/bin`. What home-pc cannot run is the Electron executable. The runtime test below therefore runs on home-pc.                                                                                                                                                  |
| A6                    | `$APPIMAGE` can now mount itself on NixOS, and `AppRun` (`#!/usr/bin/env bash`) runs there. Electron still needs `appimage-run`'s FHS environment, so the GUI still runs through it, and rule 2 is unchanged.                                                                                                                                                                                                                                                                                                              |
| A7                    | `AppRun` comes from app-builder-lib's `generateAppRunScript` (26.x), not app-builder's template, and there is still no option to replace it (D6). app-builder, its `--template` and `CUSTOM_APP_BUILDER_PATH` no longer exist (D5), so the paragraph after the dispatcher script loses those two alternatives. `AppRun` may add `--no-sandbox` before the arguments (D6, change 5).                                                                                                                                        |
| A10                   | The runtime is our static type2-runtime build (D7, change 3), not AppImageKit's dynamic one. It needs `/dev/fuse` and a setuid `fusermount3` or `fusermount` on `PATH`, and no `libfuse.so.2` or `libz.so.1`. Everything else A10 states holds (D8). If upstream merges #138, the runtime stays the main process in mount mode too. The paragraph on the unit under systemd would then change, and moving our pin past #138 needs this section updated first.                                                              |
| A11                   | The figures are for the old runtime. The Incus run re-measures the FUSE daemon's memory and the login time with our runtime, and records the image's size, which grows by the runtime: ours is 986,080 bytes for x64 and 1,010,496 for arm64 (upstream's 20251108 is 944,632 for x64, D4), against 188,392.                                                                                                                                                                                                                |
| A12                   | Unchanged: `appimage-run` finds the squashfs offset from the ELF headers and extracts with `unsquashfs`. The image stays gzip (change 1).                                                                                                                                                                                                                                                                                                                                                                                  |
| A13                   | Unchanged as read. The static runtime carries the `.static` marker AppImageLauncher's binfmt bypass looks for (D7). Not observed: the Incus test installs no AppImageLauncher.                                                                                                                                                                                                                                                                                                                                             |
| A14, A18              | Unchanged.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| A15                   | With zenity, Xdialog or kdialog, a refusal or a dialog that cannot open exits 1 and starts nothing; kdialog no longer starts the app anyway (D6). `APPIMAGE_SILENT_INSTALL` still skips the check, so the unit is unchanged.                                                                                                                                                                                                                                                                                               |
| A16                   | Unchanged except that missing directories are created 0700 (D8), and that a cleanup that fails is reported (exit status 127 when the program exited 0). Upstream's runtime as built does not remove the extraction directory at all (D8); ours does, because it carries the cleanup fix (change 3). The other-user pre-creation stays possible, because an existing directory is accepted, so rule 6's private base stays necessary.                                                                                       |
| A17                   | The same four variables, with `$APPDIR/usr/sbin` also on `PATH`. `$APPDIR/usr/lib` now holds the GTK 3 indicator libraries and the others of D4, for arm64 too. Tier 1 is unaffected, because its launcher loads through its own loader (A8).                                                                                                                                                                                                                                                                              |
| A19                   | The race stays in upstream's runtime until upstream fixes it. The runtime we ship no longer has it (change 3), which the runtime test proves before the change is used.                                                                                                                                                                                                                                                                                                                                                    |
| Option 1's dispatcher | Change 5.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Rules 1 to 6          | Unchanged. Rule 6's private base is still needed (A16).                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| The systemd paragraph | Its first half stands. The dead mount it describes stops being possible from our runtime. `KillMode=control-group` stays, so a stop still sends `SIGTERM` to Tier 1 and the FUSE daemon together, and the daemon then unmounts and exits. The daemon, tmux and agent sessions keep their lifetimes. The `KillMode=mixed` alternative and the pointer to the issue are dropped. A daemon killed with `SIGKILL`, at the end of a stop timeout, can still leave a dead mount; nothing in this design sends `SIGKILL` on time. |
| The comparison table  | The row "Needs at login" of Option 1 becomes "`/dev/fuse` and a setuid `fusermount3` or `fusermount`, as the GUI does when it starts from the image".                                                                                                                                                                                                                                                                                                                                                                      |

#### Tests (test-first)

Each test is written and run before the code it covers, and fails on the
code before it. The failures are recorded in BPP-M2i's Verification.

- **Runtime teardown test** (`tests/appimage_runtime_teardown_test.py`,
  `just test-appimage-runtime-teardown`, on home-pc, which can run the static
  runtime). It reuses the issue's reproduction (`--appimage-mount` and
  `SIGTERM` to the client and the FUSE daemon together; the issue's
  `repro.sh`). It finds the daemon by its `/dev/fuse` descriptor rather than
  by its parent process: the test is a child subreaper, so the daemonized
  daemon becomes its child, and the daemon is the child that runs this run's
  image and holds `/dev/fuse`. It builds a minimal image with the toolset's
  own `mksquashfs` and runtime: an `AppRun` that records `$APPDIR`, waits
  until the test has found the daemon, and `exec`s `sleep`; no Electron. It
  runs three kinds of round. In the first, `SIGTERM` goes to the client and
  the daemon together. In the second, the daemon also gets `SIGTERM` every
  millisecond until it exits, at most for 2 s, which covers the window
  whenever it opens. In the third, the client exits on its own, 0 to 30 ms
  after the daemon's storm begins, the `SIGPIPE` path. After each round, a dead mount
  (in `/proc/self/mountinfo`, `stat` failing with `ENOTCONN`) is counted and
  removed with `fusermount3 -u -z`. With our runtime: 0 dead mounts in 200
  rounds of each kind. The negative control is the same derivation built
  from the upstream commit without the fixes, and it must leave at least one dead mount; a control
  without one makes the run inconclusive, not passing. It signals only the
  processes it started. The test file's header justifies the stand-in
  `AppRun`.
- **Extract-and-run cleanup test**
  (`tests/appimage_runtime_extract_cleanup_test.py`,
  `just test-appimage-runtime-extract-cleanup`, on home-pc; it needs no
  FUSE). It builds a minimal image from the runtime under test and the
  toolset's `mksquashfs`, whose stand-in `AppRun` records `$APPDIR` and exits
  with a chosen status, and runs it in extract-and-run mode with `TMPDIR` set
  to a private directory. With our runtime, `$TMPDIR/appimage_extracted_<MD5>`
  must be gone after the argument form and after the variable form, both
  exiting 0; after a non-zero exit, whose status the runtime must pass on;
  and after a tree of 48 nested directories with a hard link and symbolic
  links, two of them pointing outside the extraction, whose targets must
  survive, plus files `AppRun` wrote itself. With `NO_CLEANUP=1` it must stay.
  When `AppRun` leaves a directory the user cannot write, the runtime must
  report "Failed to clean up cache directory" and exit 127. The negative
  control is the same derivation without the fixes (`passthru.unpatched`): at
  least one cleanup case must find the extraction left behind, and
  `NO_CLEANUP` must still hold, or the run is inconclusive (exit 2). The test
  file's header justifies the stand-in `AppRun`.
- **Toolset check** (Nix `checks`, and `tests/appimage_toolset_test.py`).
  Each runtime is a static PIE with no `PT_INTERP` and no `DT_NEEDED`, of the
  right architecture. It has `AI\x02` at offset 8 and the four zero-filled
  sections of D7 at their sizes, and `--appimage-version` prints the fork
  commit. `nix build --rebuild` reproduces it bit for bit. The manifest names
  the runtime's SHA-256, the fork commit and the `appimage@1.0.3` asset hash.
  `beforePack.cjs` refuses an unset `APPIMAGE_TOOLS_PATH`, a relative one,
  and a toolset whose runtime does not match its manifest. The post-build
  check refuses an image built with the stock runtime.
- **Dispatcher test** (the existing file). New cases: `--no-sandbox
--background-process <args>` reaches the helper with `<args>` and no
  `--no-sandbox`. `--no-sandbox` followed by anything else, and
  `--background-process` in a third position, reach Electron unchanged. They
  fail on today's dispatcher.
- **Packaging check and AppImage smoke** (the existing files), re-run on an
  image built by 26.18.1 with our toolset. The packaging check also requires
  `linux.desktop.entry` to produce today's `.desktop` keys, `MimeType`
  included, because the protocol handler depends on it.
- **Real runtime** (`tests/linux_appimage_runtime_incus.py`), changed as
  follows. The container no longer installs `libfuse2t64`. The image must
  start, mount and run Tier 1 without libfuse 2, and its runtime must be
  our toolset's, compared byte for byte. The one exception is the migration
  step (`--previous-image`): the previous build is electron-builder 25.1.8's,
  whose runtime needs libfuse 2, as it did on every host it ran on. So that
  step installs `libfuse2t64`, runs the previous build, and purges it again,
  and the run checks that libfuse 2 is gone before the build under test
  starts (amended 2026-11-16, when the first full run stopped there). That
  step also ends what the previous build still runs from its mounts after its
  unit's stop (the `ah` daemon its GUI spawned), so nothing of it is left
  when the build under test starts. A dead mount that the previous build's
  runtime leaves in that step is recorded and removed, not counted: that
  runtime still has the race of A19, which is not what the run verifies. The
  extract-mode steps keep requiring that quitting removes the GUI's own
  extraction, which our runtime does again (change 3). The closing part grows to at
  least 10 cycles, and every cycle must leave zero dead `/tmp/.mount_*`
  mounts. The cycles are at least 4 logouts (`loginctl terminate-user`), at
  least 3 `systemctl --user stop` of a healthy unit, and at least 3 rounds of
  `systemctl --user kill --kill-whom=all --signal=SIGTERM`. Those rounds send
  `SIGTERM` to Tier 1 and the FUSE daemon at once, the race of A19; the unit
  then stops (`Restart=on-failure` does not restart after `SIGTERM`, a clean
  signal for systemd.service(5); observed 2026-11-16), and the test starts it
  again for the next round. A dead mount left by any logout of the
  run, the GUI's own mounts in Ubuntu's sway session included, now fails
  the run. The `known_open_defects` path for the dead-mount issue is
  removed. The same cycles against an image built with the unpatched
  runtime are the negative control and must leave at least one dead mount.
  The run also records A11's measurements and the image size.

#### The upstream pull requests

Each of change 3's two fixes is offered upstream as its own pull request,
prepared as a bundle under metacraft-dev-guidelines'
`policies/preparing-prs-for-internal-review.md`, in this repository's
`upstream-patches/` (operator decision of 2026-11-16, Zahary Karadjov):
`type2-runtime-ignore-termination-signals-during-teardown/` and
`type2-runtime-remove-extract-and-run-directory/`, with
`upstream-patches/SERIES.md` stating their order (the teardown fix first) and
that each stands alone. Each bundle holds:

1. `bundle.toml`: upstream AppImage/type2-runtime, `main`, the full base
   commit (upstream's head when the bundle was cut), the fork
   `agent-harbor/type2-runtime` (decided 2026-11-16 by Zahary Karadjov), a
   neutral branch name, and a `forbid` list of our private identifiers that
   must not reach the published diff, messages, title or body.
2. The `git format-patch` series cut on a clean upstream clone at that base:
   one signed-off commit with the fix and its regression test in upstream's
   tree (`tests/`), standalone, using nothing of ours. The message is
   user-facing: it describes the bug and the fix in AppImage terms and says
   nothing of Agent Harbor's design.
3. `PR.md`: the title and the body for upstream (summary, the bug with source
   lines, impact, the fix and the alternatives rejected, the tests with the
   commands and their results with and without the fix, known limitations,
   how it was found in neutral terms). The teardown body notes that the
   change applies on #154 and #138 and that #99 may be the same race.
4. `verify.sh`: the bundle's own test, taken from its patch, run against the
   runtime built from the base commit with and without the patch, and
   against upstream's release binary; exit 0 fixed, 1 reproduced, 2
   inconclusive. `NOTES.md` records, for us only, the status, the evidence,
   the prior-art search of the upstream tracker and the identity in the
   sign-off.

`submit-prepared-pr --verify --against-head` and its dry run must pass on
each bundle. Opening a pull request is public, so nothing is created on
AppImage/type2-runtime until a named reviewer has approved the bundle
(`submit-prepared-pr --approve`); only then is it submitted, by the account
the operator chooses. Whether to file an issue first is the operator's call.

#### Risks and rollback

- **The upgrade touches every platform** (D5). The packaged `node_modules`
  of 26's TypeScript collector, macOS signing and the DMG, and the Windows
  NSIS, MSI and `msiProjectCreated` path are all rebuilt by new code. The
  Windows cache materialisation (`scripts/materialize-electron-builder-cache.sh`,
  `repro.nim`) no longer matches 26's layout and moves to the
  `ELECTRON_BUILDER_NSIS_DIR` family of variables. So before `agents` is
  promoted, each platform's package must build and pass its existing checks,
  which needs a release dry run. The operator decided on 2026-11-16 that
  this verification is part of BPP-M2i: a release dry run must build the
  macOS and Windows packages with electron-builder 26.18.1 and pass their
  existing checks before BPP-M2i closes.
- **The toolset is labelled Beta in 26.18.1** (D1), but we supply the whole
  toolset ourselves, so only the stage layout and the `mksquashfs` arguments
  come from it. Both are covered by the smoke and the Incus run.
- **A silent fallback to the stock runtime** is closed by `beforePack.cjs`
  and the post-build check (change 2).
- **Maintenance.** Until the exit criterion, we own the runtime's
  dependencies (libfuse 3.15.0, squashfuse 0.5.2, zstd, zlib, mimalloc) and
  move the pin when upstream moves.
- **Behaviour that changes for users**: no libfuse 2 needed, and `fusermount3`
  or `fusermount` with `/dev/fuse` needed instead (A10). The image is about
  0.75 MiB larger (A11). The licence refusal now behaves the same with every
  dialog (A15). The bundled indicator libraries change (A17). Extraction
  directories are 0700 (A16). The runtime itself, though not Electron, now
  runs on NixOS (A4, A6). AppImageLauncher with a static runtime is not tested
  (A13). #153's `SIGBUS` at quit is not addressed.
- **Rollback.** Revert the commits: electron-builder 25.1.8 and the previous
  `electron-builder.yml`. Images are self-contained and the registration
  (`$APPIMAGE --background-process`) is the same, so no user state needs
  migrating. A partial rollback keeps 26.18.1 with `toolsets.appimage:
"0.0.0"`, the legacy runtime. The dispatcher change is safe either way.

#### Exit criterion for our runtime

We stop building the runtime once both of these hold. First, upstream
type2-runtime has merged a fix for the teardown race and one for the
extract-and-run cleanup, ours or equivalents, and published a release that
contains both. Second, our runtime teardown test and our extract-and-run
cleanup test pass against that release's binary, with their negative
controls still failing on an older one. The toolset's runtime then becomes that release's
binary, fetched with a fixed hash and checked against upstream's GPG
signature, until an electron-builder stable release ships a toolset that
carries it. The fork's branch is then archived, and both tests stay
as regression tests on whatever runtime we ship. Until upstream merges both,
a move of our pin to a newer upstream commit re-runs both tests and the
Incus run; once upstream has merged one of them, our branch drops that
commit.

### Open questions for AppImage login start

> **Decided (2026-11-08, Zahary Karadjov, operator, relayed by voice-mgr):
> Option 1, `AppRun` dispatch, with all three of its defaults.** An AppImage
> registers `$APPIMAGE --background-process` for login, with the five rules
> of the [Recommendation](#recommendation). The dispatcher is a script that
> `afterPack.cjs` installs in place of the renamed Electron executable, not a
> Yarn patch passing app-builder an `AppRun` template. The GUI's own spawn
> also goes through `$APPIMAGE --background-process` (rule 3). Under NixOS's
> `appimage-run` the registration of the extracted launcher stays (rule 2).
> The alternatives were Option 2 (`$APPIMAGE --background-process` through
> Electron, keeping an Electron main process resident), Option 3 (a verified
> copy under `$XDG_DATA_HOME/agent-harbor/background/<id>/`, with cleanup and
> the deleted-image rule) and Option 4 (no login start from an AppImage).
>
> **Amended (2026-11-12; approved 2026-11-13 by Zahary Karadjov, final
> text):** the GUI's own start through `$APPIMAGE --background-process`
> is now a fallback, made only when `install` does not report the unit
> running (rule 3), and an image the runtime extracts follows rule 6.
>
> **Dead FUSE mount (2026-11-15, Zahary Karadjov, operator): design D.**
> Ship our own type2-runtime with the teardown fixed, through an
> electron-builder upgrade, and submit the fix upstream. The spec text,
> [Our own AppImage runtime](#our-own-appimage-runtime-design-d),
> was approved 2026-11-16 by Zahary Karadjov (operator answer in the
> bg-packaging driver session), with the macOS and Windows verification in
> BPP-M2i and the fork at `agent-harbor/type2-runtime`.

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
   # Example: /Applications/Agent Harbor.app/Contents/Resources/cli/ah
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
Build Electron app (yarn build:dev: libraries, main, preloads, renderers, output check)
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
- **[Configuration.md](Configuration.md)**: Configuration system and file formats
- **[CLI.md](CLI.md)**: CLI command specifications and behavior
  - **[Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)**: URL scheme desired behavior. See the `.milestones.org` sibling for milestones and tests.
