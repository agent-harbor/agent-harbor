<!-- cspell:words HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert -->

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

A change made through the app takes effect at once; an edit of the settings file while the app
runs is read at its next start.

Note: Port configuration has been removed from GUI settings. Port discovery is now handled
entirely by `ah webui` which writes the chosen port to the PID file.

### Window Management

- **Single Window Mode**: Embeds WebUI in a single Electron window with native window controls
- **Multiple Window Mode**: Opens separate windows for different tasks/sessions
- Window state persistence and restoration

### App Navigation

The window's home screen is the WebUI's tasks view (`/`). Its top bar is the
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
request, and open to reassignment). The application menu and the tray keep
their single "Account limits" entry (AL21) and are not required to list
every portal page: the main process does not know the deployment's
capabilities, and a menu entry it cannot gate could be a dead link.

### Custom URL Scheme Handler

- Registers `agent-harbor://` protocol on installation and acts as the preferred handler when the GUI is present. Headless systems use the standalone AH URL Handler binary.
- Routes incoming URLs to appropriate WebUI pages or delegates to an existing GUI window via IPC to reuse the window/tab instead of spawning a new one.
- Handles URL scheme conflicts and fallbacks.

### Native OS Integration

- System tray presence with quick actions (see [Animated Tray Icon](#animated-tray-icon) below). The tray icon is owned by the resident Tier-1 launcher (`ah-background`, see [Auto-Daemonization.md](Auto-Daemonization.md) §_Tier 1_), not by this app, so a running GUI never adds a second icon; the GUI ensures Tier 1 is installed and running, and passes its own executable (`AH_BACKGROUND_APP_BIN`; the AppImage path for an AppImage) so the tray's "Open Agent Harbor" can start it on Linux and Windows. Tier 1 remembers the path for its login launches; on macOS it opens the bundle by identifier.
- Native OS notifications for task completion
- Global keyboard shortcuts for common operations
- Platform-specific protocol association (registry, launch services, MIME types)

#### Animated Tray Icon

> **Ownership.** This section specifies the tray icon's behavior. The icon is
> rendered by the Tier-1 launcher (`crates/ah-background`), which is the only process
> that creates an Agent Harbor tray icon. The Electron implementation referenced
> below (`electron-app/src/main/tray*.ts`) is the reference being ported to Tier
> 1 and is retired once the port is complete; "WebUI ready" below reads as "the
> full daemon is awake" for Tier 1.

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

The right-click menu is unchanged from the WebUI-status menu (Show Window / Start–Stop WebUI / Quit).

Tier 1's menu (`crates/ah-background/src/tray.rs`) lists New Task… and New Chat…, then the
feedback requests and fleet machines the daemon reports, then "Account limits" (the app on its
account limits dashboard, through `agent-harbor://account-limits`;
[Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) § Electron app), "Open Agent Harbor"
and "Quit Agent Harbor". The app's application menu has the same "Account limits" entry at the
top of its View menu.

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
dark themes; reduced motion is respected. Every element has a `data-testid`.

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
- **[Configuration.md](Configuration.md)**: Configuration system and file formats
- **[CLI.md](CLI.md)**: CLI command specifications and behavior
  - **[Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)**: URL scheme desired behavior. See the `.milestones.org` sibling for milestones and tests.
