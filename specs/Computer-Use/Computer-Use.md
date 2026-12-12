<!-- cspell:words XCUI Accessib Sagent undisrupted winsta avfoundation screencapture videotoolbox ddagrab gdigrab DXGI rustdesk DTLS framebuffers toolkits libei kwin atspi Odilia enigo nvaccess Xephyr unviable asid PPPC dlopen dlsym SLSCreateLoginSession SLSCopySessionList SLSReleaseSession loginwindow collab TEMPFAIL wlrctl guiassert HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert -->

## Computer Use Automation

### Overview

Computer Use Automation extends Agent Harbor's existing browser automation capabilities to **native desktop applications**. Where browser automation drives web pages via Playwright's DOM/accessibility APIs, computer use automation drives arbitrary GUI applications through OS-level accessibility APIs (AT-SPI on Linux, UI Automation on Windows, NSAccessibility on macOS) with screenshot-based visual verification as a fallback.

The system is exposed as both:

- An **MCP server** — so AI agents (Claude Code, etc.) can drive desktop applications during coding tasks.
- A **CLI tool** — `ah desktop` and `ah browser` — accepting JavaScript/TypeScript automation scripts and producing structured output (text, screenshots, saved files).

### Motivation

Agent Harbor already automates cloud AI services through browser automation (see [Browser-Automation](../Browser-Automation/README.md)). However, many development tools are native desktop applications — IDEs, simulators, design tools, system settings, terminal emulators — that have no web interface. AI agents currently cannot interact with these tools. Computer use automation fills this gap using the same architectural patterns established by browser automation.

### Goals

- **Accessibility-first interaction**: Prefer structured text (accessibility tree) over visual methods (screenshots + OCR). The agent should experience applications the way a screen reader user would — through roles, names, states, and actions — falling back to visual methods only when accessibility data is insufficient.
- **Cross-platform**: Support Linux, macOS, and Windows through platform-specific accessibility backends behind a unified API.
- **Appium as the accessibility engine**: Use [Appium](https://github.com/appium/appium) for cross-platform accessibility discovery and semantic geometry. Managed Linux Wayland sessions use narrowly scoped compositor-protocol input adapters where the AT-SPI driver cannot prove that input was delivered.
- **Dual interface**: Expose the same capabilities through both an MCP server (for agent-driven use) and a CLI (for scripting and CI).
- **Script-based execution**: Both the MCP server and CLI accept JavaScript/TypeScript scripts that produce one or more outputs. This mirrors how Playwright scripts drive browser automation.
- **Electron Node.js reuse**: Run Appium and automation scripts using the Node.js runtime bundled with Agent Harbor's Electron app, following the same pattern used for browser automation (see [Using-Electron-As-NodeJS](../../docs/research/Electron-Packaging/Using-Electron-As-NodeJS.md)).
- **Isolated agent desktop sessions**: Agents run in separate desktop sessions that don't disrupt the user's normal work.
- **Session recording and remote access**: Record video of agent desktop sessions for archival, and provide low-latency remote desktop access for user intervention.

### Non-Goals

- Replacing browser automation — web applications should continue using Playwright.
- Building a general-purpose GUI testing framework — the focus is on AI agent interaction, not test suite management.
- Mobile platform support (iOS/Android) — desktop only for now.

### Key Concepts

#### Accessibility-First, Visual-Fallback

The system provides two complementary modes of perceiving applications:

1. **Text mode (primary)**: Query the OS accessibility tree to get a structured representation of the UI — element roles, names, states, values, and available actions. This is fast, token-efficient, and deterministic. An agent working in text mode maintains 10–30x more operational history in its context window compared to screenshot-based agents.

2. **Visual mode (fallback)**: Capture screenshots, optionally with OCR, for applications that don't expose adequate accessibility information or when visual verification is needed (layout bugs, color checks, image content).

The agent skill file instructs the agent to prefer text mode and fall back to visual mode only when text mode is insufficient (e.g., the accessibility tree is empty or doesn't expose the needed elements).

#### Script-Based Execution Model

Unlike Claude's built-in computer use (which operates as a screenshot → analyze → act feedback loop with one action per round-trip), this system accepts **scripts** — JavaScript or TypeScript code that drives Appium and produces outputs. A script may:

- Query the accessibility tree and return structured text.
- Perform a series of interactions (click, type, navigate) and return the resulting state.
- Capture screenshots at specific points.
- Combine text and visual outputs in a single execution.

This reduces round-trips and gives the agent more control over execution flow. Scripts are passed via stdin or as file paths.

#### Appium as the Automation Engine

[Appium](https://github.com/appium/appium) is the most mature cross-platform desktop automation framework using accessibility APIs. Agent Harbor uses **Appium 3** as the pinned server version, with a thin internal driver-adapter layer that normalizes platform quirks. On managed Linux Sway sessions, accessibility lookup and element rectangles still come from WebDriver, while pointer delivery uses the compositor's virtual-pointer protocol and keyboard delivery uses the virtual-keyboard protocol.

Driver selection per platform:

- **Linux**: Vendored and flake-pinned KDE `selenium-webdriver-at-spi` runtime for accessibility, plus Nix-pinned `wlrctl`/`wtype` protocol adapters for input in managed Sway sessions.
- **macOS**: Appium Mac2 driver.
- **Windows**: NovaWindows Appium driver by default; Appium Windows Driver compatibility remains optional for environments that already depend on it.

Appium remains the source of accessibility identity and geometry. A platform input adapter is permitted only when an Appium driver cannot provide a reliable delivery acknowledgement. Such an adapter must be restricted to a known compositor/session type, must propagate protocol and subprocess failures, and must have an end-to-end state-change test; a successful subprocess exit alone is not evidence that input arrived.

```
┌─────────────────────────────────────┐
│  MCP Server / CLI (ah desktop)  │
├─────────────────────────────────────┤
│  Script Engine (JS/TS)              │  ← runs via Electron's Node.js
├─────────────────────────────────────┤
│  Appium Client (WebDriver)          │  ← WebDriver protocol
├─────────────────────────────────────┤
│  Appium Server + Platform Driver    │  ← manages platform backends
├──────────┬──────────┬───────────────┤
│ Linux    │ Windows  │ macOS         │
│ AT-SPI   │ UI Auto  │ NSAccessib.   │
└──────────┴──────────┴───────────────┘
```

### CLI Interface

The primary CLI commands are `ah desktop` and `ah browser`, which accept automation scripts:

```bash
# Execute a desktop automation script from a file
ah desktop path/to/script.ts

# Execute from stdin
echo 'await desktop.getTree()' | ah desktop

# Execute a browser automation script (Playwright)
ah browser path/to/browser-script.ts
```

Both commands:

- Accept JavaScript or TypeScript code.
- Run the script using the Electron-bundled Node.js runtime.
- Produce structured output: text to stdout, screenshots and other files saved to a specified output directory.
- Support `--json` for machine-readable output.
- Support `--session <name>` to target a specific agent desktop session.

#### Session Management

Desktop sessions are long-lived OS-level processes (a nested Wayland compositor on Linux; an `agent-harbor-N` account-bound login on macOS/Windows) that `ah desktop` per-target commands talk to. Multiple sessions can run simultaneously, similar to terminal multiplexer sessions.

The default-resolution algorithm (process-tree ancestor walk → env var → unique-alive fallback → auto-create), the `attach` handoff, the `AH_DESKTOP_SESSION` env var, the `--start-shell` flow, the idle reaper, and the on-disk discovery format are defined once in [Automation-Session-Lifecycle](../Automation-Session-Lifecycle.md). `ah desktop` is a direct consumer of that mechanism with the following bindings:

| Aspect             | Binding for `ah desktop`                                                                                                                                                                                                                           |
| ------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Entity noun        | **session**                                                                                                                                                                                                                                        |
| Targeting flag     | `--session ID\|NAME`                                                                                                                                                                                                                               |
| Fresh-spawn flag   | `--new`                                                                                                                                                                                                                                            |
| Env var            | `AH_DESKTOP_SESSION`                                                                                                                                                                                                                               |
| Discovery dir      | `<runtime-dir>/agent-harbor/desktop-entities/`                                                                                                                                                                                                     |
| Concurrency rule   | Linux: unlimited (one nested Wayland compositor per session). macOS/Windows: capped by the count of pre-provisioned executor accounts (one session per `agent-harbor-N` account); `--new` returns `EX_TEMPFAIL` (75) when all accounts are in use. |
| Cost-to-create     | 10–60 s (compositor spin-up on Linux, account login on macOS/Windows).                                                                                                                                                                             |
| Cost-to-keep-alive | Whole desktop session (compositor + driver + any apps the agent launches).                                                                                                                                                                         |
| Idle default       | **30 min**, matching `ah browser` for consistency. Heavyweight sessions that an agent owns should be created with `--idle-timeout 0` to opt out — see below.                                                                                       |

```bash
# Create a session
ah desktop session new                          # auto-named, returns ID
ah desktop session new --name "debug-ui"        # named session
ah desktop session new --idle-timeout 0         # opt out of the reaper (agent-owned use case)

# Drive it
ah desktop tree    --session debug-ui
ah desktop click   100 200 --session debug-ui
ah desktop screenshot --session debug-ui --output screenshot.png

# Lifecycle (semantics identical to `ah browser instance` — see the shared spec)
ah desktop session list   [--json]
ah desktop session info   debug-ui [--json]
ah desktop session attach debug-ui
ah desktop session shell  debug-ui
ah desktop session kill   debug-ui
ah desktop session kill   --all

# Or capture the ID via the standard stdout contract
export AH_DESKTOP_SESSION=$(ah desktop session new)
ah desktop screenshot --output one.png
ah desktop screenshot --output two.png

# Or jump into a subshell with the env var set
ah desktop session new --start-shell
```

**Idle reaper trade-off.** Desktop sessions are expensive to spawn (10–60 s) and to retain (whole compositor or RDP session), so the 30-min reaper is a meaningful default. Agent-owned sessions should opt out by passing `--idle-timeout 0` to `session new` — and `ah agent start --with-desktop` does this automatically: any session it allocates is created with the reaper disabled because the agent's lifetime is the right bound there. Manual users running long interactive workflows should also pass `--idle-timeout 0` (or extend the window) when 30 min is too short.

**Platform session limits:**

| Platform | Max Concurrent Sessions | How                                                                                                    |
| -------- | ----------------------- | ------------------------------------------------------------------------------------------------------ |
| Linux    | Unlimited               | Each session is a nested Wayland compositor — no second OS login needed                                |
| macOS    | N (account-limited)     | Each session uses a separate `agent-harbor-N` account; N is the number of pre-provisioned accounts     |
| Windows  | N (account-limited)     | Each session uses a separate `agent-harbor-N` RDP session; N is the number of pre-provisioned accounts |

The remainder of this section describes only the desktop-specific surface; see the [shared spec](../Automation-Session-Lifecycle.md) for resolution order, `attach` semantics, `--start-shell`, env-var rules, on-disk discovery format, exit codes, and future expansion items.

#### Executor and OS Targeting

When Agent Harbor is connected to a server with enrolled executors (see [Executor-Enrollment](../Executor-Enrollment.md)), automation scripts can be dispatched to a specific executor or operating system. This enables cross-platform workflows — e.g., running a macOS GUI automation from a Linux host.

```bash
# Run on a specific executor
ah desktop --executor macos-build-01 path/to/script.ts

# Run on any available executor matching an OS
ah desktop --os macos path/to/script.ts
ah desktop --os windows path/to/script.ts

# Combine with labels for finer targeting
ah desktop --os linux --label gpu=true path/to/script.ts

# Browser automation also supports executor targeting
ah browser --os windows path/to/browser-script.ts
```

**Flags:**

| Flag                           | Description                                                                                                                                    |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `--executor <NAME\|ID>`        | Target a specific enrolled executor by name or ID. The script runs on that executor's desktop session.                                         |
| `--os <linux\|macos\|windows>` | Auto-select an available executor running the specified OS. If multiple match, the server picks the least loaded one.                          |
| `--label <KEY=VALUE>`          | Filter executors by label (repeatable). Combined with `--os` for finer selection. Uses the same label system as `ah executor enroll --labels`. |

When none of these flags are provided, the script runs locally on the current machine.

The executor targeting reuses the existing fleet infrastructure: `GET /api/v1/executors` for discovery, `POST /api/v1/tasks` with `fleet.requiredHosts` for dispatch, and the QUIC control plane for secure communication (see [REST-Service/API](../REST-Service/API.md) and [Executor-Enrollment](../Executor-Enrollment.md)).

For MCP tools, the same targeting is available via optional parameters on every tool:

| Parameter           | Description             |
| ------------------- | ----------------------- |
| `executor?: string` | Target executor name/ID |
| `os?: string`       | Target operating system |

#### Convenience Subcommands

For interactive exploration and simple one-off operations, convenience subcommands wrap pre-packaged scripts:

```bash
# Accessibility tree inspection
ah desktop tree [--app <name>] [--max-depth <n>]
ah desktop find --role button --name "Save"
ah desktop element <path>

# Window identity (for window-isolation verification by GUI-class launchers).
# Titles alone are ambiguous when two branches share a directory basename, so
# the window's document URL is reported alongside.
ah desktop windows [--app <name>] [--focused] [--workspace <path>] [--json]

# Actions
ah desktop action <path> click
ah desktop type "Hello, world"
ah desktop key "ctrl+s"
ah desktop click 500 300

# Visual
ah desktop screenshot [--app <name>] [--region <x1,y1,x2,y2>] [--output <file>]
ah desktop ocr [--region <x1,y1,x2,y2>]

# Session management
ah desktop launch "firefox" --wait-for-window
ah desktop list-apps
```

These are syntactic sugar — each maps to a pre-packaged script executed through the general `ah desktop` interface.

### MCP Tools

The MCP server exposes tools organized in three tiers, reflecting the accessibility-first philosophy. The agent skill file instructs the agent to prefer Tier 1, use Tier 2 when Tier 1 is insufficient, and resort to Tier 3 only for visual verification.

#### Tier 1: Accessibility Tree (Text-Based)

| Tool                    | Parameters                                                         | Description                                                                                                                                                            |
| ----------------------- | ------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `desktop_get_tree`      | `app?: string`, `max_depth?: number`                               | Return the accessibility tree (or subtree) as structured text: roles, names, states, values, bounds. If `app` is omitted, return the tree for the focused application. |
| `desktop_find_elements` | `role?: string`, `name?: string`, `state?: string`, `app?: string` | Search for elements by role, name pattern, or state. Returns matching elements with their paths and available actions.                                                 |
| `desktop_get_element`   | `path: string`                                                     | Get detailed information about a specific element by its tree path or unique ID: all properties, available actions, text content, and child elements.                  |
| `desktop_do_action`     | `path: string`, `action: string`, `value?: string`                 | Invoke an accessibility action on an element (e.g., `click`, `activate`, `set_value`, `select`, `expand`, `scroll`).                                                   |
| `desktop_get_text`      | `path: string`                                                     | Get the text content of an element (input fields, labels, document content).                                                                                           |
| `desktop_focus`         | `path: string`                                                     | Set keyboard focus to an element.                                                                                                                                      |

#### Tier 2: Input Simulation

| Tool                 | Parameters                                                    | Description                                                               |
| -------------------- | ------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `desktop_type`       | `text: string`                                                | Type text at the current focus.                                           |
| `desktop_key`        | `key: string`                                                 | Press a key or key combination (e.g., `ctrl+s`, `alt+F4`).                |
| `desktop_click`      | `coordinate: [x, y]`, `button?: string`, `modifiers?: string` | Click at pixel coordinates. Supports `left`, `right`, `middle`, `double`. |
| `desktop_scroll`     | `coordinate?: [x, y]`, `direction: string`, `amount: number`  | Scroll at a position or the current focus.                                |
| `desktop_mouse_move` | `coordinate: [x, y]`                                          | Move cursor without clicking.                                             |
| `desktop_drag`       | `from: [x, y]`, `to: [x, y]`                                  | Drag from one position to another.                                        |

#### Tier 2.5: Human-Cadence Options

`desktop_type`, `desktop_click`, `desktop_mouse_move`, and `desktop_drag` accept optional cadence parameters that produce realistic timing and motion (mirrors the [Browser Automation human-like interaction primitives](../Browser-Automation/README.md#human-like-interaction-primitives)):

| Tool                 | Cadence parameter            | Effect                                                                                                                                                                                               |
| -------------------- | ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `desktop_type`       | `cadence: TypingCadenceOpts` | Log-normal inter-keystroke delays, optional word/punctuation pauses, optional transient typo-and-correct. Backends translate to platform-native delays where supported (CGEvent, SendInput, AT-SPI). |
| `desktop_click`      | `motion: MouseMotionOpts`    | Bezier-curve cursor path with jitter, optional overshoot-and-correct before the click.                                                                                                               |
| `desktop_mouse_move` | `motion: MouseMotionOpts`    | Same path generator; emits intermediate mouse-move events along the curve.                                                                                                                           |
| `desktop_drag`       | `motion: MouseMotionOpts`    | Bezier curve along the drag path.                                                                                                                                                                    |

`TypingCadenceOpts` and `MouseMotionOpts` share their schema with the [browser automation helpers](../Browser-Automation/README.md#human-like-interaction-primitives) (`preset`, `target_wpm`, `jitter`, `typo_rate`; `curve`, `duration_ms`, `overshoot_rate`, `endpoint_jitter_px`). Presets — `thoughtful`, `quick`, `texting`, `careful` — pick reasonable distributions; per-call overrides refine them.

Backend-specific limitations:

- **Linux AT-SPI**: Managed Sway sessions use the bundled `wtype` virtual keyboard and the output-bound `wlrctl` virtual pointer. Pointer positioning, button delivery, scroll, and drag are submitted atomically with compositor synchronization. Unmanaged Appium sessions retain WebDriver Actions behavior.
- **macOS CGEvent / Windows SendInput**: Honor sub-millisecond timing precisely; presets work as-specified.

The [idle pacing helper](../Browser-Automation/README.md#human-like-interaction-primitives) (`ah.pacing.wait_for_natural_send_window`) is available from desktop automation scripts as `ah.desktop.pacing.wait_for_natural_send_window` with identical semantics; it is implemented by the same `ah-automation-pacing` crate.

#### Tier 3: Visual (Screenshot / OCR)

| Tool                 | Parameters                                  | Description                                                                                                |
| -------------------- | ------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `desktop_screenshot` | `app?: string`, `region?: [x1, y1, x2, y2]` | Capture a screenshot of the full screen, a specific app window, or a region. Returns base64-encoded image. |
| `desktop_ocr`        | `region?: [x1, y1, x2, y2]`, `app?: string` | Run OCR on the screen or a region. Returns recognized text with bounding boxes.                            |

#### Session Management

| Tool                | Parameters                                                | Description                                                                                                                                     |
| ------------------- | --------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| `desktop_launch`    | `command: string`, `args?: string[]`                      | Launch an application and wait for it to appear in the accessibility tree.                                                                      |
| `desktop_list_apps` | —                                                         | List running applications with accessibility support status.                                                                                    |
| `desktop_windows`   | `app?: string`, `focused?: boolean`, `workspace?: string` | List top-level windows with title, `AXDocument`, focus state and bounds (macOS). Mirrors `ah desktop windows` and takes the same three filters. |
| `desktop_wait`      | `condition: string`, `timeout?: number`                   | Wait for an accessibility tree condition (element appears, state changes, text matches).                                                        |
| `with_desktop_new`  | `name?: string`                                           | Create a new desktop session. Returns session ID and connection details.                                                                        |
| `with_desktop_list` | —                                                         | List all active desktop sessions with their state and resource usage.                                                                           |
| `with_desktop_kill` | `session: string`                                         | Destroy a desktop session and release its resources.                                                                                            |

All tools in Tiers 1–3 and Script Execution accept an optional `session?: string` parameter to target a specific desktop session. When omitted, the default session is used.

#### Agent and Task Integration

Desktop sessions are integrated with Agent Harbor's agent lifecycle and task system. When an agent or task needs desktop automation, a session is allocated automatically or by name.

##### Desktop Skill File

The desktop automation skill file teaches agents best practices for using the accessibility-first desktop tools (prefer tree queries over screenshots, use semantic actions before coordinate clicks, etc.). The canonical skill file lives in the specs directory at [`Skills/Desktop-Automation.md`](Skills/Desktop-Automation.md) and is embedded into the `ah` binary at compile time via `include_str!`.

When `--use-desktop-skill` is set, Agent Harbor writes the skill file to the agent's skill directory during `prepare_launch()`. The `AgentExecutor` trait provides a `supports_skills()` method — agents that return `true` get the skill file installed to their agent-specific skills directory; agents that return `false` rely on MCP tool descriptions alone. Per-agent skill support details are documented in the 3rd-Party-Agents specs.

The skill file is passed through the `AgentLaunchConfig.skill_files` abstraction, following the same pattern as MCP servers (`AgentLaunchConfig.mcp_servers`): the caller adds a `SkillConfig` to the config, and each agent's `prepare_launch()` writes it to the correct agent-specific directory.

**CLI flags for `ah agent start`:**

| Flag                      | Description                                                                                                                                                                                                                                                         |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--with-desktop [<name>]` | Request a desktop session. Without a name, auto-selects a free session or creates a new one. With a name, targets that specific session.                                                                                                                            |
| `--allow-desktop-sharing` | Allow sharing the session with another agent. By default, each session is exclusive to one agent. Both agents must set this flag for sharing to work.                                                                                                               |
| `--use-desktop-skill`     | Additionally install a desktop automation skill file alongside the MCP server. For agents that support skills (e.g., Claude), this provides best-practice usage guidelines for the desktop tools. The MCP server is always configured when `--with-desktop` is set. |

```bash
# Start an agent with an auto-allocated desktop session
ah agent start --agent claude --with-desktop

# Start an agent targeting a named session
ah agent start --agent claude --with-desktop debug-ui

# Allow two agents to share a session
ah agent start --agent claude --with-desktop shared-env --allow-desktop-sharing
ah agent start --agent codex --with-desktop shared-env --allow-desktop-sharing
```

**`ah task create` flags:**

The same flags are available on `ah task create`. When a task specifies `--with-desktop`, all agents started for that task inherit the session allocation.

```bash
ah task create --prompt "Test the UI" --with-desktop
ah task create --prompt "Collaborate on UI" --with-desktop collab --allow-desktop-sharing
```

**REST API:**

The `CreateTaskRequest` and `CreateSessionRequest` accept:

| Field                 | Type             | Description                                                                                                |
| --------------------- | ---------------- | ---------------------------------------------------------------------------------------------------------- |
| `withDesktop`         | `string \| null` | `"auto"` for auto-allocation, a session name/ID for targeting, or `null` (default) for no desktop session. |
| `allowDesktopSharing` | `boolean`        | Whether to allow session sharing with other agents. Default `false`.                                       |

**TUI and WebUI:**

The task creation dialog includes a "Desktop Session" checkbox. When checked, a text field allows specifying a session name (optional — blank means auto). A "Shared" checkbox controls whether multiple agents can use the same session.

**Session exclusivity:**

By default, when an agent is allocated a desktop session, that session is marked as in-use and no other agent can target it. This prevents agents from interfering with each other's UI state. The `--allow-desktop-sharing` flag overrides this for cases where intentional collaboration is needed (e.g., one agent drives the UI while another monitors screen reader output).

#### Script Execution

| Tool                 | Parameters       | Description                                                                                                                                                                                                                              |
| -------------------- | ---------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `desktop_run_script` | `script: string` | Execute a JavaScript/TypeScript automation script. The script has access to all the above tools programmatically via an Appium WebDriver session and can produce multiple outputs. Returns structured results (text, screenshots, etc.). |

### Agent Skill File

The MCP server ships with a skill file that instructs the agent on effective usage patterns:

```markdown
## Desktop Automation — Usage Guidelines

When automating desktop applications, follow this priority order:

1. **Start with the accessibility tree.** Use `desktop_get_tree` or
   `desktop_find_elements` to understand the UI structure. Most
   interactions can be performed through `desktop_do_action` without
   coordinates — this is faster, more reliable, and uses fewer tokens
   than screenshot-based approaches.

2. **Use input simulation when accessibility actions aren't available.**
   Some applications don't expose all actions through accessibility APIs.
   In these cases, use `desktop_focus` to target the element, then
   `desktop_type` or `desktop_key` for keyboard input. Use coordinate-
   based `desktop_click` only as a last resort.

3. **Use screenshots for visual verification only.** Take screenshots
   to confirm visual outcomes (layout, colors, images) or when the
   accessibility tree doesn't provide enough information to proceed.
   Do not use screenshots as the primary method of understanding the UI.

4. **Use `desktop_run_script` for multi-step workflows.** When you need
   to perform a sequence of related actions, write a script rather than
   making many individual tool calls. This reduces round-trips and
   gives you transactional control.
```

### Execution Modes

The system defines two execution modes:

- **`current_user`**: Automation runs in the currently logged-in interactive desktop of the target account.
- **`isolated_executor_session`**: Automation runs in a dedicated agent-owned desktop session on a managed executor or managed local host.

#### Selecting the execution mode

The backend is chosen by `AH_DESKTOP_SESSION_BACKEND`:

| Value   | Backend                         | Behaviour                                                                                                                                                      |
| ------- | ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| unset   | `real` (Linux), `local` (macOS) | Linux bootstraps a nested sway compositor and private AT-SPI bus; macOS attaches to the login session, since it admits no second GUI session for the same user |
| `local` | `local`                         | Attach to the desktop the operator is already logged into (`current_user` mode)                                                                                |
| `mock`  | `mock`                          | Fixture tree; no desktop required                                                                                                                              |

`local` is deliberately opt-in on Linux, and it is announced when a session
starts. Automation in this mode moves the operator's real cursor, types into
whatever currently holds focus, and reads the real accessibility tree — there
is no isolation between the agent and the human at the keyboard. Use it when
driving an application the operator needs to watch, or on a host where standing
up a nested session is not worthwhile. Prefer `real` everywhere else.

Local mode fails rather than silently falling back: if no session is reachable
(neither `WAYLAND_DISPLAY` nor `DISPLAY` set on Linux, or the Accessibility
grant missing on macOS), the error names the missing prerequisite. A caller
that asked for the local desktop and silently got a headless nested session
would "succeed" while automating a screen nobody is looking at.

#### macOS specifics

macOS routes accessibility through `AXUIElement` and input through `CGEvent`,
both of which require the calling binary to hold the **Accessibility** grant
(System Settings → Privacy & Security → Accessibility). When it is missing the
OS does not report an error — it returns empty trees and silently discards
input — so `ah desktop` checks the grant up front and fails with an actionable
message. `ah health fix-accessibility` raises the system prompt (☐ proposed,
[HLTH-AREQ2](../CLI/repo.md#hlth-areq2-the-macos-grants-can-be-requested-from-ah-health);
today it is `ah desktop doctor --request-permissions`, which becomes a deprecated
alias). Screen Recording is a separate grant, raised by
`ah health fix-screen-recording`.

Today, when running from a terminal, the grant attaches to the terminal
application, not to `ah`. ☐ Proposed: on macOS the daemon performs desktop
input and capture, and the one grant is to Agent Harbor
([DMI-AREQ1](#dmi-areq1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere)).

AX roles and actions are translated into the AT-SPI vocabulary used throughout
this document (`AXButton` → `push button`, `AXPress` → `click`), so scripts and
assertions are portable across platforms.

##### Inside a terminal multiplexer (tmux, screen, zellij) `(proposed)`

🚧 Operator's finding of 2026-11-02, unverified (no Apple source found; the
general responsible-process model it rests on is relied on in
`crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs:95-105`): inside `tmux`, the
terminal application's grant does **not** reach `ah`, because TCC attributes the
access to the tmux server, which is reparented to `launchd`. Granting iTerm or
the tmux binary is therefore not the remedy. The remedy is that the `ah` process
never performs desktop input at all:
[Daemon-mediated desktop input](#daemon-mediated-desktop-input-dmi-areq1-statusapproved).

### Daemon-mediated desktop input (DMI-AREQ1) `[status:approved]`

Stated by the operator on 2026-11-02 and confirmed on 2026-11-12, together with
decision D6 below (the daemon is always started through launchd, so the user
never meets a daemon that cannot serve desktop requests). Implementation:
GuiAssert GA7 (`milestones/2026-10-20-GuiAssert-Desktop-Substrate.milestones.org`).

#### DMI-AREQ1: One grant to Agent Harbor makes `ah desktop` work from anywhere

On macOS the desktop input and accessibility verbs (`click`, `type`,
`key`, `scroll`, `drag`, `action`, `focus`, `tree`, `find`, `element`, `windows`)
and the capture verbs (`screenshot`, `record`, `ocr`) are performed by the
auto-daemonized Agent Harbor daemon, not by the `ah` process that was typed.
Observed: after the user grants Accessibility and Screen Recording **once** to
Agent Harbor (System Settings lists "Agent Harbor", not a terminal, not `tmux`),
`ah desktop click`, `type` and `tree` succeed from a Terminal window, from iTerm,
from inside `tmux` or `screen`, over `ssh` into the user's session (subject to
the per-session consent below), and from a script, with no further grant, and
`ah health` reports the grants as present. Why: the OS attributes a grant to the
process's responsible application. An `ah` inside tmux is attributed to the tmux
server, so a grant to the terminal or to tmux does not help and a grant to either
is unstable or impossible; the long-lived daemon has one stable identity.

#### Current behavior (investigated 2026-11-02)

| #   | Fact                                                                                                                                                                                                                                                                                                                      | Where                                                                                                    |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| M1  | The native macOS verbs run in the `ah` process itself: `AXIsProcessTrustedWithOptions`, `AXUIElement*` and `CGEventPost` are called from `macos_substrate.rs` in the caller's process.                                                                                                                                    | `crates/ah-cli/src/use_cmd/desktop/macos_substrate.rs:97-135,178-186`                                    |
| M2  | The grant check is for the calling process, and the failure text tells the user to grant "the terminal application (or `ah` itself)".                                                                                                                                                                                     | `macos_substrate.rs:192-206`; `Computer-Use.md` macOS specifics                                          |
| M3  | A daemon-side path exists only for the managed executor image: each verb is dispatched as a per-invocation LaunchAgent whose program is the signed `dev.agentharbor.ah` bundle executable, because "a launchd job is its own responsible process"; it is not a standing daemon service.                                   | `use_cmd/desktop/macos_isolated.rs:95-110`, `:1020`; `provider.rs:300-305`                               |
| M4  | The `ah` CLI already auto-starts a per-user daemon, detached (`spawn_detached` of `current_exe`) and reachable on a control socket; its requests are the `ControlRequest` enum (`LaunchTask`, `SendPrompt`, `MintSessionCapability`, ...), with no desktop request.                                                       | `crates/ah-server/src/client.rs:170,246,312`; `crates/ah-core/src/control_plane_wire.rs:646-668`         |
| M5  | The control socket attests its peer: sandboxed peers are refused for credentials; on macOS the peer must be signed like the daemon; Windows cannot attest a pipe peer. A per-session capability (`MintSessionCapability`) already lets a session's wrapper write limits without being an unsandboxed Agent Harbor binary. | `crates/ah-server/src/rpc/server.rs:575-640`, `:640-680`; `crates/ah-server/src/rpc/client.rs:1209-1222` |
| M6  | Long-lived desktop sessions exist for Linux (`ah desktop session new/list/info/kill`, `SessionSupervisor`, an internal session host process); there is no macOS daemon-held session.                                                                                                                                      | `use_cmd/desktop/session.rs:49-100,182`; `use_cmd/desktop/session_supervisor.rs:1-60`                    |
| M7  | The daemon that `ensure_daemon_running` cold-starts is a detached child of whoever ran `ah`. Whether TCC treats such a child of a tmux-hosted `ah` as its own responsible process is **unverified**; if it inherits tmux's responsibility the daemon would suffer the same problem.                                       | `client.rs:246`; `Auto-Daemonization.md` (no statement)                                                  |
| M8  | A per-user autostart exists (`autostart` mode: a login registration in the user's own login items) and Tier 1 is a signed login-item bundle with its own identity (`com.agentharbor.AgentHarbor.BackgroundProcess`).                                                                                                      | `crates/ah-cli/src/daemon/modes.rs:1-30`; `Auto-Daemonization.md:1324-1334`                              |

#### Design

Serves: DMI-AREQ1.

**Architecture.** The `ah desktop` verbs listed above become a thin client on
macOS: parse arguments, ensure the daemon is running (the usual auto-start),
send one desktop request over the control socket, print the daemon's
`DesktopResult` in the existing output formats (the `--json` shapes of
[desktop.md § JSON results](../CLI/desktop.md#json-results) do not change). The
**daemon owns the TCC-attributed process** and a `DesktopBackend`:

```rust
trait DesktopBackend: Send + Sync {            // in the daemon; the fake lives here too
    fn grants(&self) -> GrantSnapshot;          // accessibility, screen-recording, holder identity
    fn request_grant(&self, g: Grant) -> RequestOutcome;
    fn act(&self, req: DesktopRequest, ctx: &DesktopCallContext) -> Result<DesktopResult, DesktopError>;
}
```

`NativeMacBackend` is today's `macos_substrate.rs` / `macos_capture.rs` code,
moved behind the trait and called only inside the daemon; `GuiAssertBackend`
(GA5b) is the same trait over the signed GuiAssert helper; `FakeBackend`
(always built, selected by the daemon's test configuration only) records calls
and returns scripted results. The wire is new `ControlRequest::Desktop(..)` and
`ControlRequest::DesktopGrants(..)` variants in `control_plane_wire.rs` carrying
the existing verb arguments (`sessionId`, element path, coordinates, text, key),
answered by `DesktopResult`/`DesktopError` with stable codes
(`grant-missing{grant}`, `not-authorized`,
`rate-limited`, `kill-switch`, `backend-unavailable`, and on macOS
`handing-over`, the retry hint of the hand-over of decision D6 below that the
client consumes and never shows, `hand-over-failed`, a hand-over launchd
refused, and `app-bundle-required`, a daemon that does not run the app bundle's
daemon binary and so cannot hold the grants, whose message names the operator
action: install the Agent Harbor app bundle; see the decision of 2026-11-21
below).

**Which process holds the grant (decision D6, operator 2026-11-12).** The
process that calls AX, `CGEvent` and the capture APIs must be one with a stable
identity that the OS does not attribute to the caller's terminal: the daemon,
started by **launchd** from the signed Agent Harbor bundle (the identity the
managed image already pre-grants, `dev.agentharbor.ah`,
`macos_isolated.rs:95-110`). On macOS the CLI **never** cold-starts the daemon
as its own child: `ensure_daemon_running` asks launchd to start the registered
LaunchAgent of the bundle (the autostart registration, M8), registering it first
if needed. A daemon already running as a child of a CLI (an older build) is
handed over to a launchd-started successor (the hand-over of
[Daemon-Hot-Upgrades](../Daemon-Hot-Upgrades.md)) before it serves a desktop
request, so the request succeeds and the user never sees a daemon that cannot
serve it. Why: the operator asked that this state be avoided, not reported
(2026-11-12). 🚧 M7 is the unverified point the first NEEDS-LIVE run settles;
if launchd does not make the daemon its own responsible process, the fallback is
a separate launchd-registered desktop helper process of the same bundle that the
daemon talks to.

**Activation on macOS hands over in place (decision, operator 2026-11-20;
authoritative, beside D6).** An activation (`ah server activate-installed-version`,
`ah upgrade apply`) never starts a successor daemon on macOS: launchd runs one
instance per label, and a forked successor would be neither launchd's job nor the
identity the grants follow. The launchd-started daemon drains its in-flight
requests and execs the new build under its own pid, passing its listening sockets
across the exec, so it stays launchd's job with the same identity and no client is
refused meanwhile. The exec target must be the signed bundle's own daemon binary
(`<App>.app/Contents/Resources/cli/ah`, the program the LaunchAgent registration
names), updated in place, whenever the running daemon runs that binary (the
decision of 2026-11-21 below). A new build that cannot become ready is replaced
in place by the previous one, once. Mechanism and failure handling:
[Daemon-Hot-Upgrades.md § In-place hand-over (macOS)](../Daemon-Hot-Upgrades.md#in-place-hand-over-macos).

**Never displace the bundle (decision, operator 2026-11-21; authoritative,
beside D6).** On macOS the grants follow the code identity of the signed app
bundle, so whenever the Agent Harbor app bundle is installed, nothing replaces
its daemon with a build that is not the bundle's daemon binary
(`<App>.app/Contents/Resources/cli/ah`), such as a Nix-store or
activation-store build:

- An activation refuses a non-bundle build only when it would hand over a
  daemon that runs the bundle's daemon binary, naming the operator action
  (install or update the signed app bundle in place, then rerun the activation
  naming its daemon binary). Otherwise the activation proceeds (a daemon of
  another build is handed over in place to what it names, and with no daemon
  running only the pointer is published), so nix-darwin and Home Manager
  switches keep working.
- A client never replaces a live daemon that runs the bundle's daemon binary
  (or the retained previous build standing in for it after a failed in-place
  hand-over) with a non-bundle build; it keeps that daemon.
- With the bundle installed, the LaunchAgent registration is never written or
  rewritten to name another program: a registration that already names an
  existing bundle daemon binary keeps it, and one written while the bundle is
  installed (in `/Applications` or `~/Applications`) names the bundle's daemon
  binary. Its environment names no other program either: an `AH_BIN` the
  registration carries names the bundle's daemon binary, because the daemon
  identifies itself by `AH_BIN` and starts its sessions with it
  ([Live-Upgrades.md § Daemon identity (LU-M1)](../Live-Upgrades.md#daemon-identity-lu-m1)),
  and a registration that kept the `AH_BIN` of the process that wrote it (a
  wrapper on that process's `PATH`) would start a bundle daemon that names
  the wrapper as its build. An installer's registration is the installer's and is left as it
  is, but it cannot displace the bundle either: nix-darwin's LaunchAgent
  `com.agent-harbor.daemon` starts `ah server start --no-access-point-loop
--at-startup` from the Nix profile. So the daemon checks this itself, as the
  first step of a fresh start (before configuration, logging or binding): a
  daemon that is not the bundle's daemon binary, on a Mac where the app bundle
  is installed, execs the bundle's daemon binary in place with the same
  arguments, under the same pid, so it stays launchd's job. A bundle binary
  never execs away (no loop), nor does the retained previous build standing in
  for one, and an installed bundle binary that is the known-bad build of a
  failed in-place hand-over is not exec'd.
- With no bundle installed there is nothing to displace: the registration may
  name the Nix-store or activation-store build, and the daemon is still started
  through launchd (D6). Such a daemon cannot hold the grants, so a desktop
  request or a grant prompt request is refused with `app-bundle-required`, whose
  message names the operator action (install the Agent Harbor app bundle), and
  `ah health` reports one finding, `desktop.app-bundle-required`, instead of
  two grants the user could never give. This is an explicit, actionable refusal
  and not a silent "not eligible" state.

The unconditional refusal of an activation-store or Nix store binary written
earlier was an over-specification of the 2026-11-20 decision; this rule
replaces it.

**The bundle wins on fleet Macs too (decision, operator 2026-11-23;
authoritative, beside D6).** The rules above stand as built, fleet Macs
included: on macOS the daemon always starts through launchd, and where the
signed app bundle is installed, the bundle's daemon binary is the one that
runs, not the Nix-pinned `ah`. The fleet's pinned build reaches a fleet Mac as
that bundle: its deploy installs the CI-signed full end-user app and activates
it
([Packaging.md § PKG-AREQ8](../Packaging.md#pkg-areq8-a-fleet-macs-deploy-installs-the-full-end-user-app-activates-every-part-of-it-and-checks-it-statusapproved),
operator decision of 2026-11-21, planned as BPP-M4). This settles the
conflict with the live-upgrade route described for fleet Macs (a daemon
started by `ah`, handed over to an overlapping successor), whose description
its owner is to align.

**Authorization of a desktop request** (the daemon holds a standing OS grant, so
this is the security boundary):

1. Same user only: the control socket is owner-only, as today; a peer with
   another uid is refused. Windows keeps the owner-only pipe as the boundary.
2. An **attested Agent Harbor client** (`ah` signed like the daemon, or the app,
   M5) may send desktop requests for an interactive session the user started.
3. A **sandboxed or agent-launched caller** (the usual case of an agent driving
   the desktop) needs a **per-session desktop capability**, minted at launch for
   a GUI-class session whose launch policy allows desktop control, exactly as
   `MintSessionCapability` mints the limit-ingest capability: bound to the
   session id, the verbs allowed (`read` only, or `input`), the target
   applications, and an expiry. A sandboxed caller without it gets
   `not-authorized`; a capability is never accepted for another session.
4. **Per-session consent:** the first input request of a session that has not
   been approved shows a native confirmation (Agent Harbor's own, not
   scriptable), naming the session, the agent and the applications; the choice
   is remembered for the session only. `ah desktop` run by the user at a
   terminal in an attested client needs no extra dialog (the user is the
   operator).
5. **Audit:** every request is logged (session, caller, verb, target
   application; the text typed is recorded as its length, never the text; no
   screenshots in the log). **Rate limit:** a per-session token bucket (default
   20 input events per second, burst 50). **Kill switch:** `ah desktop stop-all`,
   a tray item and a global shortcut revoke every capability and refuse new
   requests until the user re-enables; password and secure fields stay excluded
   as in the Screen Activity Archive's exclusions. **Visible indicator:** while
   any desktop session is active the tray shows the automation state (the Tier-1
   icon takes an "automating" badge) and a request that moves the pointer or
   types raises a throttled notification on the first event after 30 s idle.

**Application scope enforcement.** The target applications a capability names
(item 3) bind only if the daemon decides them from what the OS reports, for
every verb, and binds the other things a request could point the daemon at. The
policy is one module, `ah_core::desktop_input::scope`; the daemon applies it to
every request presented with a capability. The user's own attested client
(item 2) is the operator and is not scoped.

_Status (#515):_ the policy module, its guard and its tests are in `ah-core`.
The daemon's wiring (`ah-server`: mint through the guard, resolve, admit, act
within the admission) and the native backend (`ah-cli`) are pending. Until
they land, the daemon still decides on the request's `app`, and the defect is
latent only because nothing mints an agent capability in production (consent
is `DenyConsent`).

1. **The OS-reported target, never a caller-supplied name.** A scope names
   applications by their platform application id: the macOS bundle identifier,
   the Linux desktop application id, or the Windows AppUserModelID. Ids are
   compared exactly. A mint naming anything else is refused: a pattern, a
   display name with a space, or an empty or over-long id. Immediately before
   acting, the daemon's backend reads from the OS which processes the request
   would reach, with each process's pid and the application id the OS reports
   for it:
   - for `click` and `scroll`, the owner of the topmost window under the point,
     and for `drag`, under both ends;
   - for `type` and `key`, the application holding keyboard focus;
   - for the tree verbs, the application that owns the accessibility tree;
   - for `action` and `focus`, that owner and the owner of the topmost window
     at the element's position, because a backend may perform them with events
     synthesized there; for `set_value` (an action carrying a value), also the
     application holding keyboard focus, which receives the typed value;
   - for `focus-window`, the owner of the window;
   - for the listings and captures, the running applications.

   A request is admitted only if every process it reaches belongs to an
   application in the scope. The request's `app` field is a claim. When present,
   it must equal the application id the OS reports for every target, whether or
   not the capability is scoped; otherwise the request is refused with
   `not-authorized`. A target the OS names no owner for is refused when there is
   a scope or a claim to check it against.

   The daemon reads each id for the process, so a caller cannot name its
   target. The id itself, though, is one the application declares, on every
   platform (see the limits below):
   - macOS: the bundle identifier (`CFBundleIdentifier`) in the application
     bundle's `Info.plist`, which the code signature seals but whoever signs
     the bundle chooses;
   - Linux: the application id the client sets (Wayland
     `xdg_toplevel.set_app_id`, X11 `WM_CLASS`);
   - Windows: the AppUserModelID, which a process may set for itself.
2. **Every verb.** Input, capture and query verbs all go through this one
   decision. The table that assigns each verb its targets has no default case,
   so a verb added to the vocabulary does not build until it is classified. The
   kill switch is never reached through a capability.
   - Under a scope, `windows` and `list-apps` return only the entries of
     admitted processes.
   - `screenshot`, `record` and `ocr` capture only the windows of admitted
     processes: a window capture (`screencapture -l`, or ScreenCaptureKit's
     application filter), never the screen or a region. A request naming a
     region is refused under a scope, and a backend that cannot restrict a
     capture refuses it.
   - Under a scope, `key` sends only a combination the focused application
     handles. These are refused:
     - copy, cut and paste: Command or Control with C, X or V, with any other
       modifier. Every application shares the clipboard, so a paste in an
       application in scope would bring in what was copied in one outside it.
     - the combinations the platform handles itself:
       - on macOS: Command+Tab, Command+Space and Command+Escape; Command+Control
         with any key; Command+Shift with 3, 4, 5, 6 or Q; Command+Option with
         D, H or a digit; Control with an arrow, Space or a digit;
       - on Linux and Windows: anything with Super (the Windows key); Control+Alt
         with any key; Alt with Tab, Escape or Space; Control+Escape.
     - anything but one key with modifiers, in the spelling every backend
       reads. The key is a letter, a digit, or one of return, tab, space,
       delete, escape, the arrows, home, end, page up and page down. A second
       key, an empty part, a function key or any other name is refused rather
       than guessed at; the macOS backend would press the last of two keys.
   - Under a scope, a `drag` starts and ends in the same process.
3. **Delivery bound to the decision.** Under a scope, the backend delivers
   input only to the admitted process, not to whatever window is under the
   pointer or focused when the event lands.
   - On macOS, pointer and keyboard events go through `CGEventPostToPid`.
   - `action`, `focus` and `set_value` go through accessibility calls on that
     process's own elements (`AXUIElementPerformAction`,
     `AXUIElementSetAttributeValue`). They never go through events synthesized
     system-wide, such as XCTest's in WebDriverAgentMac.
   - A backend that cannot address a process refuses the verb under a scope.
   - `type` sends characters, never modifier combinations.

   An unscoped capability's admission reaches any process: its claim is checked
   when the request is decided, but its input is not bound to the process that
   was checked (limits below).
4. **Capture output in a capability-scoped directory.** An agent's capture is
   written only as a file directly inside its capability's capture directory.
   - **The directory.** The mint fixes it as
     `<daemon state>/desktop-captures/<capability id>/`, where the capability
     id is derived from the token's digest, never the token. The daemon creates
     it with mode `0700` before the first capture. The agent's sandbox may read
     it, never write it.
   - **The file name.** The request may name the file, as a bare name or as an
     absolute path whose parent is that directory. Any other path, a nested
     path, `..`, a `:` (a Windows drive prefix or an NTFS stream) or a name
     over 255 bytes is refused. With no name, the daemon picks a fresh one.
   - **How it is written.** The capture is made at a staging path private to
     the daemon, on the same file system, and is then linked into place with
     `link(2)`. That call neither follows nor replaces anything already at the
     name, so a link planted there is refused. For an agent, the daemon never
     deletes a file at the output path and never creates directories.
5. **The accessibility endpoint is bound by the capability.** At the mint, a
   capability is bound to the accessibility (WebDriver) endpoint of its session,
   by default `http://127.0.0.1:4723`. Only `http://127.0.0.1:<port>` and
   `http://[::1]:<port>` are accepted: a host name, any other address, a path or
   user info is refused.
   - A request naming any other endpoint is refused.
   - A request naming a recorded automation session (`--session`) is refused:
     a session is reached at the endpoint its registry entry records, which
     the policy cannot see.
   - The backend uses the capability's canonical endpoint, never the request's
     string, both to connect and to start an Appium server for `--new`. For an
     agent it never looks a session up in the registry, named or default.
   - These checks, and those of point 4 and the region rule, need only the
     request. The daemon applies them before it asks the OS anything, because
     resolving an accessibility verb contacts its endpoint.
6. **No enforcement, no mint.** The daemon mints an agent capability only if
   its desktop backend declares scope enforcement at exactly the policy's
   version (`SCOPE_ENFORCEMENT_VERSION`, now 2). This means it resolves
   targets as in point 1 and applies each admission as in points 2 to 5.
   Version 2 added the window in front of an element, the keyboard focus of
   `set_value`, and the key and drag rules.
   - A backend built without enforcement declares no version, so every mint is
     refused: the build fails closed.
   - A backend declares its version as a literal in its own code, never by
     naming the policy's constant, which would follow every bump untaught.
   - The scope a capability holds can only be constructed through this guard.
   - The version is bumped whenever the policy needs something new from a
     backend, such as a new verb, a new kind of target or a new field to apply.
     A backend that has not been taught the change then stops minting instead
     of acting unchecked.
7. **Refusals and audit.** Every scope refusal is `not-authorized`.
   - Its message names no application or process the OS reported. So a refused
     request does not tell an agent what lies under a point or holds focus;
     under a scope, `windows` and `list-apps` hide that.
   - It spends the session's rate budget like an admitted request, so refused
     requests cannot probe the desktop at an unthrottled rate.
   - The audit line names the application ids the OS reported for the target,
     never the claim, and records a refusal with what the OS reported.

Each limit outside this policy is recorded as an issue:
- **Self-declared ids.** The id is declared by the application on every
  platform (point 1). So a process that declares an id in the scope is treated
  as that application: on macOS a re-signed copy of one application can declare
  another's bundle identifier, and on Linux and Windows any client can. Pinning
  a code-signing identity, and minting no scope where none can be pinned, is
  proposed in `issues/2026-12-12-a-desktop-capabilitys-application-scope-trusts-the-id-each-application-declares-for-itself-security.org`.
- **Unscoped capabilities.** An empty application list means any application,
  and an unscoped capability's input is not bound to the process that was
  checked (`issues/2026-12-12-an-unscoped-agent-desktop-capability-reaches-every-application-and-its-input-is-not-bound-to-the-checked-target-security.org`).
- **Paths around the daemon.** The policy binds what the daemon does.
  - An agent whose sandbox reaches the automation servers itself bypasses the
    daemon (Appium and WebDriverAgentMac, on loopback ports). A tree owner that
    such a server reports is then not an OS report. Two remedies are open, and
    the choice is the owner's (Q-1421-1, `issues/2026-12-12-an-agent-sandbox-with-network-reaches-the-loopback-appium-endpoint-and-drives-the-desktop-without-the-daemon-security.org`):
    - deny those ports in every agent sandbox, as the daemon's REST port is
      denied;
    - or put the servers behind an authenticated proxy, or a socket only the
      daemon can open.
  - Off macOS the desktop verbs run in the caller's own process and never reach
    the daemon (`issues/2026-12-12-off-macos-desktop-verbs-run-in-the-callers-own-process-so-no-capability-or-application-scope-applies-security.org`).
- **What an application passes on.** Refusing the clipboard combinations closes
  only the keyboard's path. An application in scope can still copy or paste
  from its menus, and can open a link or a document in another application.
  Only an isolated session, with its own compositor and clipboard ("Isolated
  Agent Desktop Sessions"), keeps those inside (`issues/2026-12-12-an-application-scope-does-not-cover-what-an-in-scope-application-passes-on-through-the-clipboard-links-or-documents-security.org`).
- **Named sessions.** A capability cannot be bound to a named automation
  session's endpoint, because the mint request carries none (`issues/2026-12-12-an-agent-desktop-capability-cannot-be-bound-to-a-named-automation-session-because-the-mint-carries-no-endpoint.org`).

**Lifecycle.** A desktop request to a stopped daemon starts it (auto-start; on
macOS through launchd as above), waits for readiness, then retries once. The
grant belongs to the code identity, so the identity must survive upgrades: the
daemon binary that serves desktop requests lives in the signed app bundle at a
stable path (`/Applications/Agent Harbor.app/...`), signed with the same
Developer ID and bundle id on every release, with the hardened runtime and the
entitlements of `electron-app/build-resources/entitlements.mac.plist`;
a Nix store path or an ad-hoc signature changes with each build and drops the
grant, so such builds are development-only and `ah health` says so (grants given
to them do not carry over). The fleet's pinned app is no longer one of them
once it is signed: by the operator's decision of 2026-11-21
([Packaging.md PKG-AREQ7](../Packaging.md#pkg-areq7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved)),
CI signs and notarizes it with the Developer ID after its Nix build (in the
dispatched workflow of the operator's decision of 2026-11-22,
[PKG-AREQ9](../Packaging.md#pkg-areq9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved)), and
fleet Macs install that signed copy at `/Applications/Agent Harbor.app`, so
it has the stable identity above and its grants survive a pin bump. ☐ Not
implemented: until then the fleet's app is ad-hoc signed and stays
development-only. The ad-hoc Nix store output that `nix build` gives a
developer stays development-only. An upgrade hands the daemon over in place (the decision of
2026-11-20 above): it drains in-flight requests, desktop ones included, and
execs the in-place-updated bundle binary under the same pid, so launchd's job
and TCC's identity stay the same. A revoked grant while running is noticed on the next request
(`grant-missing`), not cached; the daemon re-reads the state each time and
emits an event that `ah health` and the Health page show.

**Other platforms.** Linux and Windows keep their existing path in this
requirement: no per-process TCC grant exists there, and the Linux managed
sessions (Appium, AT-SPI, GuiAssert) already outlive the CLI
(M6). The `DesktopBackend` trait and the wire are platform-neutral, so a later
requirement may route them through the daemon too; until then
`ah health fix-accessibility` / `fix-screen-recording` say the grant does not
exist there and exit `0`.

**Failure modes.** The daemon lacks a grant: `DesktopError::grant-missing`, which
the CLI prints with the one-step instruction ("Grant Agent Harbor in System
Settings → Privacy & Security → Accessibility; run `ah health fix-accessibility`")
and exits non-zero with the verb's usual code; it is the same code `ah health`
reports. A daemon started outside launchd is handed over first (D6); if the
hand-over fails, the CLI reports that failure. The daemon is
unreachable or the wrong build: the CLI says so and does **not** fall back to
performing input in its own process on macOS (that would attribute the action to
the wrong identity and hide the cause); an explicit `--substrate native-local`
opt-out is not offered. Headless and CI: the daemon is started with the
`FakeBackend`; no OS API is called.

**Why not the alternatives** (recorded so they are not reopened): granting the
`tmux` binary gives every program in every tmux session control of every
application, and a Nix store or Homebrew Cellar path changes on update, dropping
the grant; granting the `ah` binary is fragile for the same reason and may not
be honored when the responsible process is the tmux server; launching `ah`
outside tmux defeats agents that live in tmux windows, which is Agent Harbor's
default arrangement; a separate always-on signed helper app is not needed when
the daemon, started by launchd from the signed bundle, already has the stable
identity, and is kept only as the fallback of M7.

**Test strategy (hermetic).**

- _Fake backend, justified._ Real AX, `CGEvent` and capture APIs need a logged-in
  Mac, a grant and a screen. The fake replaces only the backend trait; the
  client, the wire, the authorization, rate limiting, audit and error mapping are
  real, run over a real control socket in a temp directory.
- _The CLI never calls the OS._ On every platform the CLI binary is built with the
  OS input modules excluded from the macOS thin-client path (a `cfg` boundary
  tested by a build check that the CLI's macOS desktop path links no
  `macos_substrate` symbol), and a process-boundary test runs `ah desktop click`
  against a daemon with the `FakeBackend` and asserts that the fake recorded the
  call under the daemon's pid and the CLI process opened no AX or `CGEvent`
  symbol (a spy `DesktopBackend` also installed in the CLI process panics if
  called).
- _Authorization:_ other-uid peer refused; sandboxed peer without a capability
  refused; with a capability for another session refused; expired and wrong-verb
  capability refused; unattested peer refused; per-session consent required and
  remembered per session only; rate limit and burst; kill switch refuses and
  `stop-all` revokes; audit lines hold lengths and no typed text.
- _Application scope:_ each case below is refused:
  - a request whose claimed application differs from the OS-reported target;
  - every input verb aimed at a window of an application outside the scope,
    and a drag with either end outside it;
  - an `action` or `focus` on an element that another application's window
    covers, and a `set_value` while an application outside the scope holds
    keyboard focus;
  - under a scope:
    - copy, cut and paste, the platform's own combinations, and a combination
      with two keys, a function key or an unknown name;
    - a drag between two processes;
  - a tree read of an out-of-scope application;
  - a listing or capture when no application in the scope is running (an
    admitted one is restricted to the scope's processes);
  - a capture to any path outside the capability's capture directory, and a
    region capture under a scope;
  - a link planted at the admitted capture name, which is not followed;
  - a request naming another endpoint or a recorded session;
  - a mint against a backend that declares no scope enforcement, or another
    version than the policy's.

  A refusal's message names no application or process outside the scope.
- _Upgrade identity, as far as testable:_ the activation execs the bundle's own
  daemon binary in place, keeping the pid and its listening sockets (no client
  refused across the exec), refuses an activation-store or Nix store binary with
  the operator action when the running daemon runs the bundle's daemon binary
  and hands a daemon of another build over to it, and replaces a new build that cannot become ready with the
  previous one once (`crates/ah-server/tests/exec_handover.rs`,
  `crates/ah-cli/tests/daemon_exec_in_place.rs`); a store-path or ad-hoc identity
  is classified `identity-unstable` and surfaced as a health finding.
- _Health:_ `ah health` against a fake daemon reporting each grant snapshot
  (`granted`, `denied`, `not-determined`), an unreachable daemon and a
  wrong-build daemon; a desktop request to a daemon running as a CLI child is
  served after a hand-over to a launchd-started successor (fake launchd).
- _NEEDS-LIVE:_ the real grant to the signed bundle; a tmux-hosted
  `ah desktop click` and `ah desktop tree` succeeding with no terminal grant; the
  M7 question (responsible process of a launchd-started daemon versus a
  CLI-spawned one); the grant surviving an upgrade of a signed build and being
  lost on an ad-hoc one; revocation while running.

### Capability Model and Session Contract

All public desktop automation commands are gated by capabilities discovered via `ah health --checks desktop --json` (its `desktop_automation` section; `ah desktop doctor --json` prints the same report as a deprecated alias for a period, [desktop.md](../CLI/desktop.md#ah-desktop-doctor-deprecated)).

#### Capability Discovery

Capabilities are reported per `{host, executionMode, feature}` tuple. The report also names the desktop substrate that answered, `substrate`: `guiassert` (GuiAssert, the default on Linux) or `native` (Agent Harbor's own backends, the default on macOS and Windows and selectable everywhere with `--substrate native`); see [GuiAssert-Substrate.md § Configuration and selection](GuiAssert-Substrate.md#configuration-and-selection).

Each capability entry MUST contain:

| Field        | Required | Description                                                                    |
| ------------ | -------- | ------------------------------------------------------------------------------ |
| `feature`    | Yes      | Stable feature key (see below)                                                 |
| `state`      | Yes      | `supported`, `available`, `degraded`, or `unavailable`                         |
| `requires`   | Yes      | List of prerequisite capability keys or system dependencies                    |
| `reasonCode` | Yes\*    | Stable machine-readable reason when not `available` (\*omitted when available) |
| `details`    | No       | Optional human-readable explanation                                            |

Stable feature keys:

- `tree.read` — accessibility tree queries
- `tree.write` — accessibility actions, input simulation
- `script` — JS/TS script execution
- `screenshot` — screen capture
- `recording` — video recording
- `ocr` — OCR text extraction
- `screen_reader` — screen reader capture and assertions
- `remote_view` — remote desktop intervention
- `browser_profile_login` — agent-owned browser profile login continuation

Public commands MUST declare the capabilities they require. If a required capability is not `available`, the command MUST fail with a stable machine-readable error payload naming the missing capability and the affected feature.

#### Desktop Session Object

Multiple desktop sessions can coexist on the same host, each identified by a unique `sessionId`. Each live desktop session is represented by a stable `DesktopSession` object:

```json
{
  "sessionId": "stable opaque id",
  "hostId": "executor or local host id",
  "executionMode": "current_user | isolated_executor_session",
  "ownerAccount": "os account name",
  "displayHandle": "platform-specific display/session handle",
  "accessibilityHandle": "platform-specific automation handle",
  "appiumEndpoint": "local endpoint for the session-scoped Appium service",
  "remoteView": { "provider": "rustdesk", "state": "stopped|starting|running" },
  "artifactsDir": "session artifact root",
  "state": "starting|ready|degraded|stopped"
}
```

**Invariants:**

- Remote-view attach/detach, browser login continuation, and Appium restarts MUST preserve `sessionId`.
- Destroying and recreating the desktop session MUST create a new `sessionId`.
- `displayHandle` and `accessibilityHandle` are platform-specific: `WAYLAND_DISPLAY` + AT-SPI bus on Linux, Aqua session ID on macOS, Window Station + session ID on Windows.

#### Appium Topology

Appium is session-scoped, supervised by a host-level session manager:

- Each `DesktopSession` gets its own Appium process (or driver environment) bound to that session's display/bus/window station.
- On Linux, this means each Appium instance is bound to a specific `WAYLAND_DISPLAY` and AT-SPI bus instance.
- On macOS and Windows, the session manager ensures Appium targets the correct user session.
- The session manager handles crash recovery: if Appium dies, it is restarted and re-bound to the same session without changing `sessionId`.
- This architecture is established as shared infrastructure before platform feature work, not discovered mid-track.

### Isolated Agent Desktop Sessions

Agents run in **separate desktop sessions** to avoid interfering with the user's normal work. This extends the nested compositor pattern already used for headless browser automation (see [Browser-Automation — Headless Operation](../Browser-Automation/README.md#headless-operation--nested-compositors)) to all agent desktop work, including when a display is available.

#### Session Creation Options by Platform

The central challenge for isolated sessions is _creating_ a second interactive desktop session programmatically. The answer is different on each OS. The M0 milestone includes feasibility probes that evaluate each viable approach before feature work begins.

##### Linux Options

| Approach                                 | How it works                                                                                                                                           | Evaluation                                                                                                                                                                        |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Nested Wayland compositor** (selected) | Run a headless sway instance (`WLR_BACKENDS=headless`) as a subprocess. No second OS user or login required. AT-SPI bus can be private per compositor. | **Best option.** Zero-touch, no elevated privileges, full isolation, works identically headless and with a display. Already proven in KDE CI and Agent Harbor browser automation. |
| Nested X11 server (Xvfb/Xephyr)          | Run a nested X11 server.                                                                                                                               | Viable fallback but Wayland is the primary target. X11 lacks per-compositor clipboard isolation without extra work.                                                               |
| Second OS user + login                   | Create a second Linux user and use `loginctl` or `systemd-run --user` to get a session.                                                                | Unnecessary complexity — the nested compositor approach is strictly superior for Linux.                                                                                           |

##### macOS Options

| Approach                                                                 | How it works                                                                                                                                                                                                                                         | Evaluation                                                                                                                                                                                                                                                                                                                                                          |
| ------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **`SLSCreateLoginSession` (private API)** (first experimental candidate) | Load `SkyLight.framework` via `dlopen`/`dlsym` and call `SLSCreateLoginSession` (modern name) or fall back to `CGSCreateLoginSession` / `CGSCreateLoginSessionWithDataAndVisibility` (older spellings). Creates a WindowServer login session object. | **Highest potential for zero-touch local bootstrap.** Risks: private API — ABI may drift across macOS releases, incompatible with Mac App Store distribution, no Apple documentation. Must be isolated in a tiny helper binary behind a runtime probe. If it works, it is the fastest path to unattended session creation on local machines. Evaluated first in M0. |
| **Apple Remote Management virtual-display** (public-API candidate)       | Enable Remote Management, initiate a localhost ARD connection authenticating as `agent-harbor` with "Connect to a virtual display." macOS creates a real Aqua desktop session.                                                                       | **Most promising public-API path.** Creates a genuine interactive session. Caveats: enablement may require MDM since macOS 12.1; session persistence after disconnect needs probe. Evaluated in M0.                                                                                                                                                                 |
| **VNC/Screen Sharing localhost session** (public-API candidate)          | Use macOS built-in Screen Sharing to create a virtual display session.                                                                                                                                                                               | **Worth probing alongside ARD.** Uses the same underlying mechanism. May be simpler to automate via `open vnc://localhost` or the Screen Sharing framework. Evaluated in M0.                                                                                                                                                                                        |
| **Fast User Switching — manual one-time login** (fallback)               | User does Switch User → log in as `agent-harbor` → switch back. Session persists indefinitely while logged in. `launchctl asuser`/`bootstrap` manage services.                                                                                       | **Reliable but not zero-touch.** Requires one manual step at first use. Fallback if automated approaches prove unviable.                                                                                                                                                                                                                                            |
| `launchctl asuser <uid>` alone                                           | Execute commands in an existing user's bootstrap context.                                                                                                                                                                                            | **Insufficient.** Does not create a GUI session — only works after one already exists.                                                                                                                                                                                                                                                                              |
| Headless Quartz compositor                                               | Attempt to run a headless compositor similar to Linux's approach.                                                                                                                                                                                    | **Not feasible.** macOS has no supported mechanism for user-space Quartz compositor instances.                                                                                                                                                                                                                                                                      |

##### Windows Options

| Approach                                           | How it works                                                                                                                   | Evaluation                                                                                                                                                                        |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **RDP logon** (primary candidate)                  | Initiate a localhost RDP session for `agent-harbor`. Each RDP session gets its own session ID and interactive `WinSta0`.       | **Best option on supported editions.** Creates a genuinely isolated interactive desktop. Requires Pro/Enterprise/Server — Windows Home is not an RDP host. Evaluated in M0.       |
| **`CreateProcessAsUser` + `LogonUser`** (fallback) | Get a primary token via `LogonUser`, launch a process with `CreateProcessAsUser` targeting `winsta0\default` with proper ACLs. | **Partially viable.** Can launch interactive UI, but by default uses a noninteractive window station. Full session parity with RDP is conditional. Evaluated in M0 alongside RDP. |
| `CreateProcessWithLogonW`                          | Authenticate and launch directly. Simpler API than LogonUser + CreateProcessAsUser.                                            | **Worth probing.** Same fundamental limitations regarding window station interactivity.                                                                                           |
| Automatic logon + logon-triggered scheduled task   | Configure `agent-harbor` for automatic logon and use a scheduled task triggered at logon to bootstrap the session.             | **Viable for managed images.** Less dynamic than RDP — requires image pre-configuration. Good for CI/executor fleets.                                                             |
| Fast User Switching (manual)                       | User switches to `agent-harbor` at the Windows lock screen.                                                                    | **Fallback of last resort.** Disrupts user session on Windows Home (only one interactive session). On Pro/Enterprise, equivalent to RDP but manual.                               |

#### Linux: Nested Wayland Compositor

Version 1 Linux support is defined only for Agent Harbor managed Wayland sessions running in the bundled sway/wlroots compositor. This removes the unresolved compositor-fragmentation problem from the core path. GNOME/KWin host-session automation is explicitly deferred.

Linux supports both `current_user` and `isolated_executor_session` modes in version 1 because the isolated session is created on demand with a nested sway compositor. No second OS login is needed — first-use session creation is **fully automated and zero-touch**.

On Linux, each agent session runs in its own nested Wayland compositor (sway with `WLR_BACKENDS=headless`). Any number of concurrent sessions can be created — each is a separate compositor process, so there is no account-based limit. This requires no elevated privileges and provides full isolation:

- The agent's compositor has its own window management, clipboard, and focus state.
- AT-SPI2 accessibility works in nested sessions — each compositor can have its own accessibility bus instance via a separate `at-spi-bus-launcher`.
- Applications running in the nested compositor are invisible to the user and cannot interfere with the user's session.
- The same approach works identically whether the user has a display or not (headless servers, CI).
- The managed compositor exposes wlroots virtual pointer and virtual keyboard protocols. Agent Harbor binds pointer devices to the session's single active output, waits for compositor initialization and position updates, and rejects ambiguous multi-output sessions instead of reporting unverified success.
- For semantic pointer actions, AT-SPI supplies element geometry relative to its top-level window. Agent Harbor correlates that window to the managed Sway tree by process ID and title, adds Sway's content origin, and converts the result to output-local coordinates before validating the bounds.

```bash
# Launch a nested agent session
WAYLAND_DISPLAY=wayland-0 sway -Sagent-session-1 &

# Run applications inside it
WAYLAND_DISPLAY=agent-session-1 firefox &
```

#### macOS: Managed Executor Sessions

macOS supports `current_user` mode everywhere. `isolated_executor_session` mode is supported only on managed executor images that are provisioned specifically for Agent Harbor.

##### Session Creation Primitive

The hard problem on macOS is _creating_ a second logged-in interactive desktop session. Apple's `launchctl` GUI/login domains (`gui/<uid>`, `login/<asid>`) are tied to an already-existing GUI login — `launchctl asuser` executes in an existing user's bootstrap context but does not create a GUI login session.

M0 evaluates multiple session creation approaches in order of preference:

**1. Private SkyLight API (experimental, first candidate)**

The modern symbol `SLSCreateLoginSession` in `/System/Library/PrivateFrameworks/SkyLight.framework` (and older spellings `CGSCreateLoginSession`, `CGSCreateLoginSessionWithDataAndVisibility`) is a WindowServer/loginwindow primitive that can create a GUI login session programmatically. This is the only known path to fully unattended zero-touch session creation on arbitrary local macOS machines.

The approach uses `dlopen`/`dlsym` (not direct linking) to load the symbol at runtime, making it safe to probe and fail gracefully. A successful call creates a session object, but that alone does not guarantee the resulting desktop is stable for Appium, screen capture, accessibility, and RustDesk attachment — those are separately validated by the M0 probe.

If proven viable, the private API helper is:

- Isolated in a tiny helper binary with a strict runtime version-gate.
- Continuously probed in CI across every supported macOS version.
- Not the sole path — the public-API fallbacks remain available.

**Risks**: ABI may drift across macOS releases with no warning. Incompatible with Mac App Store distribution (direct distribution via notarization is unaffected in practice, but is not an Apple guarantee). Historical evidence shows the symbol area has evolved (CGS → SLS naming).

**2. Apple Remote Management or Screen Sharing virtual-display (public-API candidates)**

When Remote Management is enabled and a connection authenticates as a different user with "Connect to a virtual display," macOS creates a real interactive Aqua desktop session for that user while the primary user's session continues undisrupted. This is documented Apple behavior. macOS Screen Sharing uses the same underlying mechanism and may be simpler to automate via the Screen Sharing framework or `open vnc://localhost`. Both are evaluated in M0.

**3. One-time manual Fast User Switching login (fallback)**

User does Switch User → log in as `agent-harbor` → switch back. Session persists indefinitely while logged in. This is reliable and well-understood, but requires one manual step at first use.

##### Session Lifecycle (After Creation)

Regardless of which creation method succeeds:

1. A per-user LaunchAgent inside the `agent-harbor` account starts the Agent Harbor bridge service and publishes a heartbeat.
2. `launchctl bootstrap gui/<uid>` and `launchctl asuser <uid>` are used for ongoing service management.
3. RustDesk is attached to that session for user-facing remote intervention.
4. The session persists as long as the `agent-harbor` account remains logged in. Whether the creating connection (ARD/VNC/private API) must stay attached is validated by the M0 probes.

##### First-Use Experience

- **If private API probe succeeds**: Fully automated zero-touch on any macOS machine — no pre-provisioning or manual login required.
- **If ARD/Screen Sharing probe succeeds on managed images**: Automated on managed executor images pre-provisioned with Remote Management enabled.
- **If only manual login works**: One-time manual Fast User Switching login for `agent-harbor`, after which Agent Harbor keeps targeting that still-logged-in session.
- **Unmanaged local macOS hosts without a working automated path**: `current_user` mode only in version 1.

#### Windows: Managed Executor Sessions

Windows supports `current_user` mode on all Windows editions where the selected Appium driver works. `isolated_executor_session` mode is supported only on managed Windows Pro, Enterprise, or Server executor images.

##### Session Creation Primitive

The primary session creation path is **RDP logon** for the `agent-harbor` account. Each Remote Desktop session gets its own session ID and its own interactive `WinSta0`, providing genuine desktop isolation. This is a stronger foundation than `CreateProcessAsUser` alone, which by default uses a noninteractive window station.

The session creation flow on managed executor images is:

1. The `agent-harbor` local user is created during image provisioning.
2. Agent Harbor initiates a localhost RDP session authenticated as `agent-harbor`.
3. Windows creates an interactive desktop session with its own `WinSta0\Default`.
4. A per-user startup task or Run entry inside the `agent-harbor` account starts the Agent Harbor bridge service.
5. Automation is launched into that session's interactive desktop.
6. RustDesk is attached to that session for user-facing remote intervention.

`CreateProcessAsUser` with `LogonUser` remains available as the fallback/bootstrap path. When targeting `winsta0\default` with proper ACLs, it can launch interactive UI processes, but full session parity with RDP-created sessions is conditional and validated by an early feasibility probe (see milestones).

##### First-Use Experience

- **Managed Pro/Enterprise/Server executor images**: Fully automated — RDP host capability is built-in on supported editions.
- **Windows Home**: Explicitly out of scope for isolated executor sessions in version 1. Windows Home is not a supported Remote Desktop host. If later proven by dedicated tests, it can be added in a new milestone.

#### Agent Harbor Account Setup

On macOS and Windows, Agent Harbor creates a dedicated OS user account (`agent-harbor`) during initial setup. This account is used for all isolated agent desktop sessions. The setup process:

1. **Account creation**: Automated via `sysadminctl` (macOS) or `New-LocalUser` (Windows). Requires admin/elevated privileges — the user is prompted once during setup.
2. **AgentHarborFS access**: The `agent-harbor` account is granted filesystem permissions to access AgentHarborFS branches created for development tasks, enabling the agent to work on the same codebase across sessions.
3. **Browser profiles**: See [Agent-Owned Browser Profiles](#agent-owned-browser-profiles) below.

### Agent-Owned Browser Profiles

Cross-account browser profile sharing is removed from the core design. Sharing a browser profile created by one OS account with another OS account conflicts with per-user Keychain/DPAPI encryption on macOS and Windows and is not a reliable core design.

Each desktop session uses profiles owned by the OS account that runs that session. For isolated macOS and Windows sessions, the `agent-harbor` account owns its own Chromium/Electron profile store.

#### Authentication Acquisition

When an agent-owned browser profile needs authentication, the user authenticates inside that exact agent-owned session through the existing remote-intervention mechanism (RustDesk). No cookie export, DPAPI transfer, or Keychain sharing is required for the core system.

#### Login Continuation Contract

The automation system supports a login-continuation workflow:

1. The agent opens the target site in the agent-owned browser profile.
2. The site requires authentication — the agent pauses and requests user intervention.
3. The user connects via RustDesk to the agent's session and completes the login.
4. The user disconnects and automation resumes in the same session without restart.
5. The authenticated state persists in the agent-owned profile for subsequent runs.

#### Optional Linux Convenience Path

Linux may add an optional machine-local automation profile store using `--password-store=basic` for agent-managed automation profiles. This is a convenience feature only and is not part of the required cross-platform contract.

See [Agent-Browser-Profiles](../Agent-Browsers/Agent-Browser-Profiles.md) for the existing profile convention.

### Session Recording

Agent Harbor records video of agent desktop sessions for long-term archival and debugging. Recording runs automatically when an agent session is active.

#### Linux

- **Tool**: [wf-recorder](https://github.com/ammen99/wf-recorder) — uses wlr-screencopy protocol, works with wlroots compositors (sway).
- **Encoding**: H.264 via hardware acceleration (VAAPI) when available, software fallback otherwise.
- **Variable frame rate**: wf-recorder supports VFR — high frame rate during activity, low during idle — saving storage on long sessions.

```bash
WAYLAND_DISPLAY=agent-session-1 wf-recorder -c h264_vaapi -f /path/to/recording.mp4 &
```

#### macOS

- **Tool**: FFmpeg with `avfoundation` input or `screencapture` utility.
- **Hardware acceleration**: H.264 via VideoToolbox (`h264_videotoolbox`).

#### Windows

- **Tool**: FFmpeg with `ddagrab` (Desktop Duplication API) — available in FFmpeg 6.0+, hardware-accelerated.
- **Fallback**: `gdigrab` for older systems (30–40 FPS, higher CPU).

### Remote Desktop Access

When the user needs to intervene in an agent's desktop session (e.g., to complete authentication, solve CAPTCHAs, or debug automation issues), Agent Harbor provides remote desktop access via upstream [RustDesk](https://github.com/rustdesk/rustdesk).

**Important distinction**: RustDesk is the _remote access/viewer_ layer — it attaches to an already-existing desktop session. Session _creation_ is handled by platform-native primitives: nested Wayland compositor on Linux, Apple Remote Management virtual-display login on macOS, and RDP logon on Windows. See [Isolated Agent Desktop Sessions](#isolated-agent-desktop-sessions) for the session creation model per platform.

#### RustDesk Baseline Policy

Upstream RustDesk is the primary remote-desktop implementation from the first remote-intervention milestone. A fork is not required for the initial release.

The normative requirements are:

- Self-hosted RustDesk server components managed by Agent Harbor in tests and deployments.
- Browser access through the RustDesk web client.
- Scripted client configuration using generated config strings or equivalent non-interactive config injection.
- A provider-neutral Agent Harbor remote-view API so a later fork or alternate provider can be added without changing higher layers.

RustDesk is chosen because it is:

- **Open source** (AGPL-3.0).
- **Cross-platform** — Linux, macOS, and Windows host and client.
- **Browser client** — Web Client V2 provides HTML5 access embeddable in Agent Harbor's WebUI, unlike Sunshine/Moonlight which have no browser client.
- **Self-hosted** — no dependency on external services.
- **Rust-native** — aligns with Agent Harbor's technology stack.

#### Fork Policy

A RustDesk fork becomes justified only if the provider-neutral contract suite exposes blocking gaps in upstream RustDesk for Agent Harbor's use case. Performance optimizations and same-machine transports are post-baseline improvements, not prerequisites.

#### Future Improvements (Post-Baseline)

The following optimizations are planned for after the baseline RustDesk integration is proven:

**Zero-copy GPU pipeline** (from Parsec/Sunshine/Wolf):

- Parsec achieves ~7ms total LAN latency by keeping frames in GPU VRAM throughout the pipeline. [Wolf](https://github.com/games-on-whales/wolf) demonstrates zero-copy DMA-BUF passing from Wayland compositor to hardware encoder on Linux.

**Same-machine local transport**:

- Linux: DMA-BUF zero-copy from the agent's nested Wayland compositor to the viewer via Unix domain socket.
- macOS/Windows: Shared memory transport bypassing the encode/decode pipeline.

**Custom congestion control**: Tuned for interactive video (inspired by Parsec's BUD protocol).

#### Browser Integration

RustDesk's Web Client V2 is embedded in Agent Harbor's WebUI for browser-based access.

#### Diagnostic Fallback: VNC + noVNC

VNC/noVNC is downgraded to a **Linux-only diagnostic fallback**. It is no longer the primary first-version user-intervention path.

- **Linux**: wayvnc attaches to the agent's wlroots compositor for diagnostic use.

See [Browser-Automation — User Intervention](../Browser-Automation/README.md#user-intervention--remote-display) for the existing remote display infrastructure.

#### Human-attention handoff API

Desktop automation scripts call the same `ah.requestHumanAttention(opts)` API that `ah browser` exposes; the host populates the `visual_handoff_url` field of the resulting `Notification` from the active RustDesk session (or VNC fallback) instead of CDP screencast. The API surface, options, and response semantics are unchanged from [Browser Automation § `requestHumanAttention`](../Browser-Automation/README.md#requesthumanattention-host-bridge).

```typescript
// From a desktop script
const resp = await ah.requestHumanAttention({
  kind: 'two_factor',
  title: 'Messages app: enter SMS code',
  body_format: 'markdown',
  body: "Apple ID 2FA prompt — enter the 6-digit code that arrived on the user's phone.",
  expect_response: true,
  response_schema: { type: 'object', properties: { code: { type: 'string' } }, required: ['code'] },
  urgency: 'high',
  expires_in_secs: 300,
});
// resp.code is now available; script types it into the prompt.
```

When the configured Notification Routing sink supports interactive viewport handoff (WebUI inbox, Slack with a button to open the RustDesk web client, chat message with a URL), the user can open the desktop session directly and complete the action there. The session's idle TTL is paused while awaiting the response. See [Notification Routing](../Notification-Routing.md) for routing configuration and sink details.

#### Desktop session profile + account binding

Desktop sessions on platforms that support multiple login accounts (macOS, Windows) can be bound to a specific platform account via the session's metadata. The metadata extends `Automation-Session-Lifecycle.md`'s shared model with optional fields:

- `platform_account`: opaque identifier of the local OS account hosting the session (e.g. `agent-harbor-3` on macOS, or `AHAgent$` on Windows).
- `platform_bindings`: list of third-party platform accounts the session is dedicated to (mirrors `metadata.json` v2 `platformBindings` from Agent Browser Profiles). For an iMessage agent, this lists the Apple ID; for a Signal Desktop agent, the Signal phone number.
- `fingerprint`: stable identity hints persisted across session re-creation (locale, timezone, hostname suffix). Used to keep an agent's apparent identity stable to third-party services that fingerprint clients.

These fields are written by the host when the desktop session is provisioned and consumed by AMPA UI-automation adapters that bind to a specific session. They are advisory; sessions without them continue to work for one-off scripted automation.

### Platform Backends (Appium Drivers)

#### Linux: Selenium AT-SPI

- **Driver**: [Selenium AT-SPI](https://develop.kde.org/docs/apps/tests/appium/) — KDE project, C++/Qt, bridges WebDriver to AT-SPI2.
- **Supported toolkits**: GTK3/4, Qt5/6, Java Swing, Mozilla/Gecko, LibreOffice.
- **Wayland support**: The driver supports running in headless Wayland compositors (used in KDE CI).
- **Input simulation**: Uses AT-SPI actions where possible; falls back to xdotool (X11) or libei/compositor-specific mechanisms (Wayland).

#### macOS: mac2 Driver

- **Driver**: Appium's `mac2` driver.
- **Accessibility**: NSAccessibility protocol. Supported by all AppKit and SwiftUI applications.
- **Input simulation**: CGEvent API.

#### Windows: NovaWindows / windows Driver

- **Driver**: NovaWindows Appium driver by default; Appium Windows Driver compatibility remains optional for environments that already depend on it.
- **Accessibility**: UI Automation (UIA). Supported by WPF, WinForms, UWP, Win32, and Electron applications.
- **Input simulation**: SendInput API.

### Integration with Agent Harbor

#### Electron Node.js Runtime

Appium and automation scripts never run the Electron app's executable as Node.js: the app's `RunAsNode` fuse is off on every platform, so Electron ignores `ELECTRON_RUN_AS_NODE` ([Packaging.md PKG-AREQ11](../Packaging.md#pkg-areq11-the-app-runs-its-nodejs-programs-on-ah-node-and-never-runs-electron-as-nodejs-statusapproved)).

- **macOS:** they run on the app's `ah-node`, which starts the Node.js inside Agent Harbor's own Electron framework, so no separate Node.js installation is needed and the version is the app's ([Agent-Harbor-Electron.md § The ah-node gate](../Agent-Harbor-Electron.md#the-ah-node-gate)).
- **Linux and Windows:** they run on `node` on `PATH` until `ah-node` ships there (AHE-M4), then on `ah-node` as on macOS. Until then the Linux packages depend on `nodejs`, and on Windows Node.js is a system dependency of computer use.

The MCP server manages the Appium lifecycle:

1. Start the Appium server (if not already running) on that runtime.
2. Install/verify the required platform driver.
3. Create a WebDriver session for the target application within the agent's desktop session.
4. Execute the requested operations.
5. Return results to the agent.

#### AgentHarborFS Access

When the agent-harbor account is used for isolated sessions, it must have access to the AgentHarborFS branches created for development tasks. This is configured during account setup:

- The `agent-harbor` user is added to a shared group with read/write access to AgentHarborFS branch directories.
- On Linux, this uses standard Unix group permissions or ACLs.
- On macOS and Windows, equivalent group-based access is configured.
- The agent can check out code, run builds, and test applications within its isolated session while operating on the same AgentHarborFS branches as the main user.

### Dependencies and Feature Availability

Computer use functionality is split into **bundled components** (shipped with Agent Harbor, version-controlled) and **system dependencies** (pre-installed or user-installed, detected at runtime).

`ah desktop` MUST remain usable when optional capabilities are unavailable, and `doctor --json` MUST report which features are unavailable and why (see [Capability Model](#capability-model-and-session-contract)).

#### Bundled with Agent Harbor

These components are npm packages managed as part of Agent Harbor's Electron app. Their versions are pinned for consistency across installations.

| Component                                                                                   | License      | Purpose                                         |
| ------------------------------------------------------------------------------------------- | ------------ | ----------------------------------------------- |
| [Appium](https://github.com/appium/appium) server                                           | Apache-2.0   | Core automation engine                          |
| [Appium mac2 driver](https://github.com/appium/appium-mac2-driver)                          | Apache-2.0   | macOS desktop automation                        |
| [NovaWindows Appium driver](https://github.com/AutomateThePlanet/appium-novawindows-driver) | Apache-2.0   | Windows desktop automation (default)            |
| [Appium windows driver](https://github.com/appium/appium-windows-driver)                    | Apache-2.0   | Windows desktop automation (compat)             |
| [selenium-webdriver-at-spi](https://github.com/KDE/selenium-webdriver-at-spi)               | BSD-3-Clause | Linux desktop automation via AT-SPI             |
| [wlrctl](https://git.sr.ht/~brocellous/wlrctl)                                              | MIT          | Managed Sway virtual-pointer input              |
| Node.js runtime                                                                             | MIT          | macOS: `ah-node`; Linux, Windows: system `node` |

All are permissively licensed (Apache-2.0, BSD-3-Clause, MIT) — no restrictions on commercial redistribution. Appium and its drivers run via Electron's bundled Node.js (`ELECTRON_RUN_AS_NODE=1`), so no separate Node.js installation is needed.

These npm packages are **pre-bundled at build time** into the Electron app's `node_modules`. They ship as part of the Electron app bundle (macOS `.app`), the platform packages (`.deb`, `.rpm`, etc.), and the Nix closure. No internet connection is required at runtime — `ah desktop` works offline. Electron's bundled Node.js interpreter (`ELECTRON_RUN_AS_NODE=1`) drives Appium directly, exactly as it already drives Playwright for browser automation.

#### Dependencies by Capability

Dependencies are feature-specific, not command-global. Base accessibility read/write automation requires only the bundled Appium + platform driver.

| Capability        | Required Dependencies                                                            |
| ----------------- | -------------------------------------------------------------------------------- |
| `tree.read/write` | Bundled Appium + platform driver; managed Linux input also uses `wtype`/`wlrctl` |
| `script`          | Bundled Appium + Electron Node.js runtime                                        |
| Linux isolated    | sway/wlroots substrate + bundled `wtype` and patched `wlrctl`                    |
| `screenshot`      | FFmpeg + platform capture backend (`wf-recorder` on Linux)                       |
| `recording`       | FFmpeg + platform capture backend (`wf-recorder` on Linux)                       |
| `ocr`             | Tesseract `eng`                                                                  |
| `screen_reader`   | Orca + speech-dispatcher (Linux), VoiceOver (macOS), NVDA ≥ 2025.3 (Windows)     |
| `remote_view`     | Bundled RustDesk                                                                 |
| VNC diagnostic    | wayvnc (Linux only, optional)                                                    |

#### System Dependencies

System dependencies are detected at runtime and reported by `doctor --json`. The install script (`scripts/install.sh`) suggests installation commands using the detected distro's package manager.

| Component         | Platform | Pre-installed?                      | Install command                                                                     | Required for capability           |
| ----------------- | -------- | ----------------------------------- | ----------------------------------------------------------------------------------- | --------------------------------- |
| sway              | Linux    | Rarely                              | `apt install sway` / `pacman -S sway` / `dnf install sway`                          | Linux isolated sessions           |
| wtype             | Linux    | **Bundled**                         | Shipped with Agent Harbor                                                           | Wayland keyboard input            |
| patched wlrctl    | Linux    | **Bundled**                         | Shipped with Agent Harbor                                                           | Managed Sway pointer input        |
| FFmpeg            | All      | Often on Linux, no on macOS/Windows | `apt install ffmpeg` / `brew install ffmpeg` / `winget install ffmpeg`              | `screenshot`, `recording`         |
| wf-recorder       | Linux    | No                                  | `apt install wf-recorder` / `pacman -S wf-recorder`                                 | `screenshot`, `recording` (Linux) |
| Tesseract         | All      | No                                  | `apt install tesseract-ocr` / `brew install tesseract` / `winget install tesseract` | `ocr`                             |
| RustDesk          | All      | **Bundled**                         | Shipped with Agent Harbor                                                           | `remote_view`                     |
| wayvnc            | Linux    | No                                  | `apt install wayvnc`                                                                | VNC diagnostic (optional)         |
| Orca              | Linux    | Yes (GNOME distros)                 | `apt install orca`                                                                  | `screen_reader` (Linux)           |
| speech-dispatcher | Linux    | Yes (with Orca)                     | `apt install speech-dispatcher`                                                     | `screen_reader` (Linux)           |
| NVDA (≥ 2025.3)   | Windows  | No                                  | Download from [nvaccess.org](https://www.nvaccess.org/download/)                    | `screen_reader` (Windows)         |
| VoiceOver         | macOS    | **Always**                          | Built-in, enable via System Settings                                                | `screen_reader` (macOS)           |

Screen readers are **never bundled** — they are GPL-licensed system software. Agent Harbor detects their presence and enables accessibility testing tools (`desktop_sr_*`) only when a screen reader is available.

#### Feature Availability by Platform

| Feature                       | Linux                       | macOS                                                      | Windows                                                 |
| ----------------------------- | --------------------------- | ---------------------------------------------------------- | ------------------------------------------------------- |
| Current-user automation       | Yes                         | Yes                                                        | Yes                                                     |
| Isolated executor session     | Yes (nested sway on demand) | Yes, managed executor images only                          | Yes, managed Pro/Enterprise/Server executor images only |
| Screenshot / recording        | Yes                         | Yes, only on managed-permission images for unattended runs | Yes                                                     |
| RustDesk remote intervention  | Yes                         | Yes                                                        | Yes                                                     |
| VNC diagnostic fallback       | wayvnc (optional)           | —                                                          | —                                                       |
| Screen-reader assertions      | Yes (Orca)                  | Yes, custom voice on 14.5+ / notification fallback older   | Yes, NVDA 2025.3+                                       |
| OCR fallback                  | Tesseract `eng`             | Tesseract `eng`                                            | Tesseract `eng`                                         |
| Cross-account profile sharing | Not required                | Not required                                               | Not required                                            |

#### Install Script Integration

The install script (`scripts/install.sh`) gains a `--with-computer-use` flag (or includes it in `--full`). After installing the Agent Harbor packages, it checks for system dependencies and prints suggestions:

```
✓ Agent Harbor installed
✓ Appium + drivers bundled (in Electron app)
✓ RustDesk remote desktop bundled

Checking system dependencies...
  ✓ sway 1.9 found
  ✓ wf-recorder 0.5 found
  ✓ FFmpeg 6.1 found
  ✗ wayvnc not found (optional — VNC fallback)
    → Install with: sudo apt install wayvnc

Checking accessibility testing dependencies...
  ✓ Orca 46.0 found
  ✓ speech-dispatcher 0.11 found
    Screen reader testing: enabled
```

On macOS:

```
✓ Agent Harbor installed (app bundle includes Appium + RustDesk)

Checking system dependencies...
  ✓ FFmpeg 7.0 found
  ✓ VoiceOver available (built-in)
    Screen reader testing: enabled
```

### Permissions and Provisioning

#### No Manual Steps in the Implementation Plan

The implementation plan must not require a human to click system permission prompts, log into test services, or hand-configure executor machines. All milestones use managed fixture apps and managed executor images.

#### macOS Permission Policy

- Use PPPC profiles for services that remain policy-manageable, such as `PostEvent`, where allowed by the target OS release.
- Do not rely on PPPC to grant Screen Recording / Screen Capture. Instead, macOS screenshot and recording tests run only on managed executor images where the permission is already present for the signed Agent Harbor bundle identity.
- Treat the managed executor image as a versioned infrastructure artifact consumed by the coding agent. The coding agent never performs a manual approval step during implementation.

#### Signed Bundle Identity

All macOS helpers that need stable permissions use one stable bundle identifier and one stable code-signing identity for CI and executor images. The image build pipeline installs that signed bundle before any automated tests run.

#### RustDesk and Screen-Capture Permissions

RustDesk host-side screen capture and Agent Harbor screenshot/recording on macOS use the same managed-permission image model. If the permission is absent, `doctor --json` must report the feature as unavailable and all dependent commands must fail with a precise machine-readable reason.

### OCR Engine

Tesseract `eng` is the OCR engine for version 1 on all supported platforms. Tesseract is chosen for deterministic packaging, repeatable CI behavior, and simple fixture-based assertions. Platform-native OCR (e.g., Apple Vision) remains future work.

### Testing Policy

Every milestone must be testable with fully automated integration tests. No milestone may require:

- Manual permission approval.
- Manual login to third-party services.
- Interactive selection of test fixtures.
- Unscripted runner preparation.

Managed executor images and fixture apps are part of the test substrate and must be created, versioned, and selected by code.

#### CU-AREQ1: The m3 desktop setup for `desktop_macos_current_user` is not done `[status:approved]`

<!-- cspell:ignore appkit automationmodetool automationmode -->

Operator decision of 2026-11-11, stated literally: the m3 desktop setup for
the `desktop_macos_current_user` test cell is not done, and will not be.
`m3` is the macOS development host (macOS 26, Apple silicon) on which the
recent macOS test runs in `issues/` were made. Namespace `CU`.

The cell is `crates/ah-cli/tests/desktop_macos_current_user.rs`, the three
M3.a end-to-end tests (`e2e_macos_current_user_tree_query_against_appkit_fixture`,
`e2e_macos_current_user_form_fill_and_shortcut`,
`e2e_macos_current_user_driver_restart_recovers_cleanly`). Each asserts its
host preconditions up front (`require_macos_ui_automation_preconditions`): a
GUI console login owned by the test user, macOS Automation Mode enabled without
authentication (`automationmodetool`), a working `xcodebuild`, and `appium` on
`PATH`; the tests also need the Accessibility grant. A missing precondition
fails the test with the remedy named; it is not skipped, because a skipped
macOS UI test would read as a pass. Nobody configures these preconditions on
m3: no one runs `automationmodetool enable-automationmode-without-authentication`
or grants Accessibility there for this cell.

Rationale: this section's policy. A host prepared by hand is "unscripted
runner preparation", and the M3.a milestone already records that re-enabling
Automation Mode on a workstation is not an acceptable fix; the preconditions
belong on a managed macOS runner image, an outstanding M3.a task in
[Computer-Use.milestones.org](../../milestones/Computer-Use/Computer-Use.milestones.org).

Observed when it holds: on m3 the three tests fail at the precondition
assertion (Automation Mode still requires authentication) and report nothing
about the behaviour they test. Those three failures are known and
environmental: a macOS run on m3 reads "three known environmental failures,
and nothing else", never "zero failures" and never a regression. The tests
are neither skipped nor weakened to pass on m3; they show the M3.a contract
only on a host whose image provides the preconditions.

### Resolved Questions

The following questions from earlier drafts have been resolved:

- **Appium version and driver policy**: Appium 3 pinned, with a thin driver-adapter layer. See [Appium as the Automation Engine](#appium-as-the-automation-engine).
- **Wayland input simulation**: Scoped to Agent Harbor managed Sway sessions. Keyboard input uses `wtype`; output-bound pointer input uses a Nix-pinned `wlrctl` patch with atomic, synchronized click, scroll, and drag commands. GNOME/KWin host-session automation remains deferred.
- **macOS background sessions**: Resolved with a tiered approach. The private `SLSCreateLoginSession` API (SkyLight.framework) is the first experimental candidate for zero-touch local session creation. Apple Remote Management virtual-display login is the public-API candidate. Manual Fast User Switching is the last-resort fallback. M0 feasibility probes evaluate each approach. See [macOS: Managed Executor Sessions](#macos-managed-executor-sessions).
- **Windows Home limitations**: Windows Home is out of scope for isolated executor sessions in version 1. See [Windows: Managed Executor Sessions](#windows-managed-executor-sessions).
- **RustDesk fork scope**: No fork required for version 1. Upstream RustDesk is the baseline. See [RustDesk Baseline Policy](#rustdesk-baseline-policy).
- **Cookie/profile sharing**: Replaced with agent-owned profiles. No cross-account sharing required. See [Agent-Owned Browser Profiles](#agent-owned-browser-profiles).
- **OCR engine**: Tesseract `eng` for version 1. See [OCR Engine](#ocr-engine).

### Related Specifications

- [GuiAssert-Substrate](GuiAssert-Substrate.md) — GuiAssert as the desktop substrate behind `ah desktop`: transports, verb and error mapping, selection (the default on Linux), and the per-platform parity gates
- [VM-Powered-Computer-Use](VM-Powered-Computer-Use.md) — Visual-only driving of a guest VM through its hypervisor's screen
- [Browser-Automation](../Browser-Automation/README.md) — Web application automation via Playwright
- [Agent-Browser-Profiles](../Agent-Browsers/Agent-Browser-Profiles.md) — Profile management for persistent sessions
- [Cloud-Automation](../../milestones/Cloud-Automation.status.md) — Cloud agent integration status
- [CLI](../CLI.md) — Command-line interface specification
- [Configuration](../Configuration.md) — Configuration system

### References

- [Appium](https://github.com/appium/appium) — Cross-platform automation framework (Node.js, WebDriver protocol)
- [Selenium AT-SPI](https://develop.kde.org/docs/apps/tests/appium/) — KDE's Linux desktop automation driver for Appium
- [AT-SPI2](https://www.freedesktop.org/wiki/Accessibility/AT-SPI2/) — Linux accessibility protocol
- [RustDesk](https://github.com/rustdesk/rustdesk) — Open-source remote desktop with browser client (AGPL-3.0, fork base)
- [Parsec](https://parsec.app/technology) — Low-latency remote desktop (proprietary, architectural reference for zero-copy GPU pipeline and BUD protocol)
- [Wolf](https://github.com/games-on-whales/wolf) — Sunshine alternative demonstrating DMA-BUF zero-copy on Linux
- [Sunshine](https://github.com/LizardByte/Sunshine) — Self-hosted game streaming server (architectural reference)
- [wf-recorder](https://github.com/ammen99/wf-recorder) — Wayland screen recording (wlroots)
- [DirectShell](https://github.com/IamLumae/DirectShell) — Accessibility layer as universal app interface (Windows, proof of concept)
- [Dogtail](https://pypi.org/project/dogtail/) — AT-SPI GUI test automation (Python)
- [kwin-mcp](https://github.com/isac322/kwin-mcp) — MCP server for KDE Wayland desktop automation
- [openQA](http://open.qa/) — OS-level automated testing framework
- [Computer use tool — Claude API](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool) — Claude's built-in computer use specification
- [atspi crate (Odilia)](https://github.com/odilia-app/atspi) — Pure Rust AT-SPI2 bindings
- [AccessKit](https://github.com/AccessKit/accesskit) — Cross-platform accessibility infrastructure (Rust)
- [enigo](https://github.com/enigo-rs/enigo) — Cross-platform input simulation (Rust)
