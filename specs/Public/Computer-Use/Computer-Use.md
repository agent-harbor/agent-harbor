<!-- cspell:words XCUI Accessib Sagent undisrupted winsta avfoundation screencapture videotoolbox ddagrab gdigrab DXGI rustdesk DTLS framebuffers toolkits libei kwin atspi Odilia enigo nvaccess -->

## Computer Use Automation

### Overview

Computer Use Automation extends Agent Harbor's existing browser automation capabilities to **native desktop applications**. Where browser automation drives web pages via Playwright's DOM/accessibility APIs, computer use automation drives arbitrary GUI applications through OS-level accessibility APIs (AT-SPI on Linux, UI Automation on Windows, NSAccessibility on macOS) with screenshot-based visual verification as a fallback.

The system is exposed as both:

- An **MCP server** — so AI agents (Claude Code, etc.) can drive desktop applications during coding tasks.
- A **CLI tool** — `ah use desktop` and `ah use browser` — accepting JavaScript/TypeScript automation scripts and producing structured output (text, screenshots, saved files).

### Motivation

Agent Harbor already automates cloud AI services through browser automation (see [Browser-Automation](../Browser-Automation/README.md)). However, many development tools are native desktop applications — IDEs, simulators, design tools, system settings, terminal emulators — that have no web interface. AI agents currently cannot interact with these tools. Computer use automation fills this gap using the same architectural patterns established by browser automation.

### Goals

- **Accessibility-first interaction**: Prefer structured text (accessibility tree) over visual methods (screenshots + OCR). The agent should experience applications the way a screen reader user would — through roles, names, states, and actions — falling back to visual methods only when accessibility data is insufficient.
- **Cross-platform**: Support Linux, macOS, and Windows through platform-specific accessibility backends behind a unified API.
- **Appium as the automation engine**: Use [Appium](https://github.com/appium/appium) for all platform abstraction. Extend Appium where it falls short rather than building an alternative.
- **Dual interface**: Expose the same capabilities through both an MCP server (for agent-driven use) and a CLI (for scripting and CI).
- **Script-based execution**: Both the MCP server and CLI accept JavaScript/TypeScript scripts that produce one or more outputs. This mirrors how Playwright scripts drive browser automation.
- **Electron Node.js reuse**: Run Appium and automation scripts using the Node.js runtime bundled with Agent Harbor's Electron app, following the same pattern used for browser automation (see [Using-Electron-As-NodeJS](../../Research/Electron-Packaging/Using-Electron-As-NodeJS.md)).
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

[Appium](https://github.com/appium/appium) is the most mature cross-platform desktop automation framework using accessibility APIs. It provides:

- A unified WebDriver-based API across platforms.
- Platform-specific drivers: [Selenium AT-SPI](https://develop.kde.org/docs/apps/tests/appium/) (Linux), WinAppDriver (Windows), XCUITest/mac2 (macOS).
- Node.js server architecture — aligns with Agent Harbor's Electron/Node.js pattern.

Appium is the sole automation engine for this system. Where Appium's drivers fall short (e.g., missing accessibility features, incomplete Wayland support), the approach is to **extend Appium** — contribute to existing drivers or develop new ones — rather than building a parallel implementation.

```
┌─────────────────────────────────────┐
│  MCP Server / CLI (ah use desktop)  │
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

The primary CLI commands are `ah use desktop` and `ah use browser`, which accept automation scripts:

```bash
# Execute a desktop automation script from a file
ah use desktop path/to/script.ts

# Execute from stdin
echo 'await desktop.getTree()' | ah use desktop

# Execute a browser automation script (Playwright)
ah use browser path/to/browser-script.ts
```

Both commands:

- Accept JavaScript or TypeScript code.
- Run the script using the Electron-bundled Node.js runtime.
- Produce structured output: text to stdout, screenshots and other files saved to a specified output directory.
- Support `--json` for machine-readable output.
- Support `--session <name>` to target a specific agent desktop session.

#### Executor and OS Targeting

When Agent Harbor is connected to a server with enrolled executors (see [Executor-Enrollment](../Executor-Enrollment.md)), automation scripts can be dispatched to a specific executor or operating system. This enables cross-platform workflows — e.g., running a macOS GUI automation from a Linux host.

```bash
# Run on a specific executor
ah use desktop --executor macos-build-01 path/to/script.ts

# Run on any available executor matching an OS
ah use desktop --os macos path/to/script.ts
ah use desktop --os windows path/to/script.ts

# Combine with labels for finer targeting
ah use desktop --os linux --label gpu=true path/to/script.ts

# Browser automation also supports executor targeting
ah use browser --os windows path/to/browser-script.ts
```

**Flags:**

| Flag                           | Description                                                                                                                                    |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `--executor <NAME\|ID>`        | Target a specific enrolled executor by name or ID. The script runs on that executor's desktop session.                                         |
| `--os <linux\|macos\|windows>` | Auto-select an available executor running the specified OS. If multiple match, the server picks the least loaded one.                          |
| `--label <KEY=VALUE>`          | Filter executors by label (repeatable). Combined with `--os` for finer selection. Uses the same label system as `ah executor enroll --labels`. |

When none of these flags are provided, the script runs locally on the current machine.

The executor targeting reuses the existing fleet infrastructure: `GET /api/v1/executors` for discovery, `POST /api/v1/tasks` with `executionHostId` for dispatch, and the QUIC control plane for secure communication (see [REST-Service/API](../REST-Service/API.md) and [Executor-Enrollment](../Executor-Enrollment.md)).

For MCP tools, the same targeting is available via optional parameters on every tool:

| Parameter           | Description             |
| ------------------- | ----------------------- |
| `executor?: string` | Target executor name/ID |
| `os?: string`       | Target operating system |

#### Convenience Subcommands

For interactive exploration and simple one-off operations, convenience subcommands wrap pre-packaged scripts:

```bash
# Accessibility tree inspection
ah use desktop tree [--app <name>] [--max-depth <n>]
ah use desktop find --role button --name "Save"
ah use desktop element <path>

# Actions
ah use desktop action <path> click
ah use desktop type "Hello, world"
ah use desktop key "ctrl+s"
ah use desktop click 500 300

# Visual
ah use desktop screenshot [--app <name>] [--region <x1,y1,x2,y2>] [--output <file>]
ah use desktop ocr [--region <x1,y1,x2,y2>]

# Session management
ah use desktop launch "firefox" --wait-for-window
ah use desktop list-apps
```

These are syntactic sugar — each maps to a pre-packaged script executed through the general `ah use desktop` interface.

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

#### Tier 3: Visual (Screenshot / OCR)

| Tool                 | Parameters                                  | Description                                                                                                |
| -------------------- | ------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `desktop_screenshot` | `app?: string`, `region?: [x1, y1, x2, y2]` | Capture a screenshot of the full screen, a specific app window, or a region. Returns base64-encoded image. |
| `desktop_ocr`        | `region?: [x1, y1, x2, y2]`, `app?: string` | Run OCR on the screen or a region. Returns recognized text with bounding boxes.                            |

#### Session Management

| Tool                | Parameters                              | Description                                                                              |
| ------------------- | --------------------------------------- | ---------------------------------------------------------------------------------------- |
| `desktop_launch`    | `command: string`, `args?: string[]`    | Launch an application and wait for it to appear in the accessibility tree.               |
| `desktop_list_apps` | —                                       | List running applications with accessibility support status.                             |
| `desktop_wait`      | `condition: string`, `timeout?: number` | Wait for an accessibility tree condition (element appears, state changes, text matches). |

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

### Isolated Agent Desktop Sessions

Agents run in **separate desktop sessions** to avoid interfering with the user's normal work. This extends the nested compositor pattern already used for headless browser automation (see [Browser-Automation — Headless Operation](Browser-Automation/README.md#headless-operation--nested-compositors)) to all agent desktop work, including when a display is available.

#### Linux: Nested Wayland Compositor

On Linux, each agent session runs in its own nested Wayland compositor (sway with `WLR_BACKENDS=headless`). This requires no elevated privileges and provides full isolation:

- The agent's compositor has its own window management, clipboard, and focus state.
- AT-SPI2 accessibility works in nested sessions — each compositor can have its own accessibility bus instance via a separate `at-spi-bus-launcher`.
- Applications running in the nested compositor are invisible to the user and cannot interfere with the user's session.
- The same approach works identically whether the user has a display or not (headless servers, CI).

```bash
# Launch a nested agent session
WAYLAND_DISPLAY=wayland-0 sway -Sagent-session-1 &

# Run applications inside it
WAYLAND_DISPLAY=agent-session-1 firefox &
```

#### macOS: Fast User Switching

On macOS, agent sessions use a dedicated `agent-harbor` user account with Fast User Switching:

- The user's session remains fully active and undisrupted — their apps continue running normally.
- The agent session runs in parallel with its own independent desktop environment.
- Processes are launched in the agent's session via `launchctl asuser <UID>`.
- Account creation is automated via `sysadminctl`:
  ```bash
  sysadminctl -addUser agent-harbor -fullName "Agent Harbor" -password - -shell /bin/zsh
  ```

**Limitation**: While Fast User Switching preserves the user's session, the exact mechanism for programmatically creating and activating a background GUI session (without briefly showing the login screen) needs further investigation. `CGSCreateLoginSession` is a private API. The practical approach may be to create the user account once during Agent Harbor setup and use `launchctl asuser` for process management within that session.

#### Windows: Separate User Account + Desktop Session

On Windows, agent sessions use a dedicated `agent-harbor` user account:

- Account creation is automated via PowerShell:
  ```powershell
  New-LocalUser -Name "agent-harbor" -Password $SecurePassword -FullName "Agent Harbor"
  ```
- **Windows Pro/Enterprise/Server**: The agent session can run as a concurrent RDP session or via `CreateProcessAsUser` with a separate Window Station/Desktop.
- **Windows Home**: Only one interactive user session at a time. The agent must run in a background Window Station (`CreateProcessAsUser` with `winsta0\default` targeting the agent's session). This provides process isolation but may limit GUI interaction for applications that require an interactive desktop.

**Limitation**: Windows Home does not support concurrent interactive desktop sessions. RDP loopback (`mstsc /v:localhost`) causes the current user to be disconnected on non-Server editions. The `CreateProcessAsUser` approach with separate Window Stations provides isolation but needs verification for full GUI automation capability.

#### Agent Harbor Account Setup

On macOS and Windows, Agent Harbor creates a dedicated OS user account (`agent-harbor`) during initial setup. This account is used for all isolated agent desktop sessions. The setup process:

1. **Account creation**: Automated via `sysadminctl` (macOS) or `New-LocalUser` (Windows). Requires admin/elevated privileges — the user is prompted once during setup.
2. **AgentFS access**: The `agent-harbor` account is granted filesystem permissions to access AgentFS branches created for development tasks, enabling the agent to work on the same codebase across sessions.
3. **Browser profile sharing**: See [Shared Browser Profiles](#shared-browser-profiles) below.

### Shared Browser Profiles

Agent browser profiles must be accessible from both the user's account and the `agent-harbor` account. This is complicated by Chromium's per-user cookie encryption:

| Platform | Encryption                       | Key Scope                 |
| -------- | -------------------------------- | ------------------------- |
| Linux    | GNOME Keyring / KWallet          | Per-user keyring          |
| macOS    | Keychain ("Chrome Safe Storage") | Per-user Keychain         |
| Windows  | DPAPI + App-Bound encryption     | Per-user DPAPI master key |

On all platforms, cookie encryption keys are tied to the OS user account. A browser profile created by user A cannot have its cookies decrypted by user B.

#### Approach: Shared Encryption Context

The recommended approach is to ensure both accounts use the same encryption context for browser profiles:

- **Linux**: Store profiles in a shared location (e.g., `/opt/agent-harbor/profiles/`) and configure both the user's and agent's Electron/Chromium instances to use the same keyring. Alternatively, use `--password-store=basic` for agent-managed profiles (the "peanuts" hardcoded key fallback) — this is acceptable because these profiles are specifically for automation, not for storing the user's personal credentials. The profiles are already protected by filesystem permissions.
- **macOS**: The most practical approach is to perform authentication in the user's session and export the required cookies/tokens to a format the agent session can consume. Alternatively, share a Keychain item between the two accounts using Keychain Access Groups.
- **Windows**: Similar to macOS — authenticate in the user's session and transfer tokens. DPAPI keys cannot be shared across accounts without domain-level backup keys.

The exact mechanism for each platform requires further prototyping to determine the best balance of security and usability. See [Agent-Browser-Profiles](../Agent%20Browsers/Agent-Browser-Profiles.md) for the existing profile convention.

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

When the user needs to intervene in an agent's desktop session (e.g., to complete authentication, solve CAPTCHAs, or debug automation issues), Agent Harbor provides low-latency remote desktop access via a forked version of [RustDesk](https://github.com/rustdesk/rustdesk).

#### Why a RustDesk Fork

RustDesk is the best starting point because it is:

- **Open source** (AGPL-3.0) — can be forked into a separate public repository.
- **Cross-platform** — Linux, macOS, and Windows host and client.
- **Browser client** — Web Client V2 provides HTML5 access embeddable in Agent Harbor's WebUI, unlike Sunshine/Moonlight which have no browser client.
- **Self-hosted** — no dependency on external services.
- **Rust-native** — aligns with Agent Harbor's technology stack.

RustDesk's standard pipeline achieves ~30–50ms latency on LAN (DXGI capture → H.264/H.265 hardware encode → custom UDP transport → hardware decode → render). This is acceptable for initial use but can be significantly improved for same-machine scenarios.

The fork (`agent-harbor-rustdesk` or similar) will be maintained as a separate public repository under AGPL, incorporating techniques from higher-performance projects (Parsec, Sunshine, Wolf) and same-machine optimizations.

#### Planned Improvements Over Upstream RustDesk

**Zero-copy GPU pipeline** (from Parsec/Sunshine/Wolf):

- Parsec achieves ~7ms total LAN latency by keeping frames in GPU VRAM throughout the pipeline: DXGI capture → GPU color conversion (pixel shaders, not CPU) → hardware encode with direct vendor APIs (not FFmpeg wrappers). RustDesk currently does CPU-side YUV conversion and uses FFmpeg for hardware encoding.
- [Wolf](https://github.com/games-on-whales/wolf) demonstrates zero-copy DMA-BUF passing from Wayland compositor to hardware encoder on Linux.

**Custom congestion control** (from Parsec BUD):

- Parsec's BUD protocol (UDP + DTLS 1.2) uses a custom congestion control algorithm tuned for interactive video over 3 years of data collection. RustDesk's networking is simpler.

#### Same-Machine Local Transport

When the agent session and the user's viewer are on the **same physical machine** (the common case for Agent Harbor), the entire encode → network → decode pipeline is unnecessary. The fork implements a local transport mode that bypasses it:

**Linux — DMA-BUF zero-copy (best case)**:

The agent's nested Wayland compositor exposes framebuffers via `ext-image-copy-capture` (or `wlr-screencopy`). DMA-BUF file descriptors are passed to the viewer process over a Unix domain socket. The viewer imports them directly as GPU textures via `EGL_EXT_image_dma_buf_import` — no encoding, no decoding, no CPU involvement. Sub-5ms latency.

```
Agent's compositor                        Viewer (Electron/WebUI)
─────────────────                         ──────────────────────
ext-image-copy-capture
  → DMA-BUF fd ──(Unix socket)──→ Import as EGL image
                                          → Render as GL texture
```

DMA-BUF fd passing works across user boundaries (the fd is transferred by the kernel, not the user session).

**Cross-platform — Shared memory**:

For macOS and Windows (or Linux without DMA-BUF support), the agent's screen capture writes raw pixels to a shared memory region. The viewer reads and renders directly. One CPU copy, no encoding/decoding.

- **Linux**: `memfd_create()` + fd passing, or `shm_open()` + `mmap()`
- **macOS**: `shm_open()` or Mach shared memory (`mach_vm_map`)
- **Windows**: `CreateFileMapping` + `MapViewOfFile` (named shared memory sections)

At 1920×1080×4 bytes = ~8 MB/frame, even at 60fps (~480 MB/s) this is well within shared memory bandwidth. Optional LZ4 compression (operating at ~5 GB/s) can reduce this to ~100 MB/s with negligible CPU cost.

**Fallback — standard RustDesk pipeline**:

For truly remote connections (agent running on a different machine), the standard RustDesk encode → network → decode pipeline is used.

**Transport selection** is automatic:

1. Same machine detected → DMA-BUF (Linux) or shared memory (macOS/Windows)
2. Same LAN → standard pipeline with hardware encoding
3. Remote → standard pipeline with adaptive bitrate

#### Browser Integration

RustDesk's Web Client V2 is embedded in Agent Harbor's WebUI for browser-based access. For same-machine local transport, the Electron app can render shared-memory or DMA-BUF frames directly in a `<canvas>` element via its GPU process, bypassing the web client entirely for lower latency.

#### Fallback: VNC + noVNC

For environments where RustDesk cannot be used (e.g., minimal server installs without GPU), the existing VNC/noVNC infrastructure from browser automation serves as a fallback:

- **Linux**: wayvnc attaches to the agent's wlroots compositor.
- **Windows**: TightVNC or UltraVNC in the agent's session.
- **macOS**: Built-in Screen Sharing.

noVNC (browser-based WebSocket client) provides access through Agent Harbor's WebUI.

See [Browser-Automation — User Intervention](Browser-Automation/README.md#user-intervention--remote-display) for the existing remote display infrastructure.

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

#### Windows: WinAppDriver / windows Driver

- **Driver**: Appium's `windows` driver (successor to Microsoft's WinAppDriver).
- **Accessibility**: UI Automation (UIA). Supported by WPF, WinForms, UWP, Win32, and Electron applications.
- **Input simulation**: SendInput API.

### Integration with Agent Harbor

#### Electron Node.js Runtime

Following the pattern established by browser automation, Appium and automation scripts run using the Node.js runtime bundled with Agent Harbor's Electron app (`ELECTRON_RUN_AS_NODE=1`). This avoids requiring a separate Node.js installation and ensures version consistency.

The MCP server manages the Appium lifecycle:

1. Start the Appium server (if not already running) using Electron's Node.
2. Install/verify the required platform driver.
3. Create a WebDriver session for the target application within the agent's desktop session.
4. Execute the requested operations.
5. Return results to the agent.

#### AgentFS Access

When the agent-harbor account is used for isolated sessions, it must have access to the AgentFS branches created for development tasks. This is configured during account setup:

- The `agent-harbor` user is added to a shared group with read/write access to AgentFS branch directories.
- On Linux, this uses standard Unix group permissions or ACLs.
- On macOS and Windows, equivalent group-based access is configured.
- The agent can check out code, run builds, and test applications within its isolated session while operating on the same AgentFS branches as the main user.

### Dependencies and Feature Availability

Computer use functionality is split into **bundled components** (shipped with Agent Harbor, version-controlled) and **system dependencies** (pre-installed or user-installed, detected at runtime). Features degrade gracefully — the install script suggests missing dependencies with platform-specific instructions.

#### Bundled with Agent Harbor

These components are npm packages managed as part of Agent Harbor's Electron app. Their versions are pinned for consistency across installations.

| Component                                                                     | License      | Purpose                             |
| ----------------------------------------------------------------------------- | ------------ | ----------------------------------- |
| [Appium](https://github.com/appium/appium) server                             | Apache-2.0   | Core automation engine              |
| [Appium mac2 driver](https://github.com/appium/appium-mac2-driver)            | Apache-2.0   | macOS desktop automation            |
| [Appium windows driver](https://github.com/appium/appium-windows-driver)      | Apache-2.0   | Windows desktop automation          |
| [selenium-webdriver-at-spi](https://github.com/KDE/selenium-webdriver-at-spi) | BSD-3-Clause | Linux desktop automation via AT-SPI |
| Node.js runtime                                                               | MIT          | Bundled via Electron                |

All are permissively licensed (Apache-2.0, BSD-3-Clause, MIT) — no restrictions on commercial redistribution. Appium and its drivers run via Electron's bundled Node.js (`ELECTRON_RUN_AS_NODE=1`), so no separate Node.js installation is needed.

These npm packages are **pre-bundled at build time** into the Electron app's `node_modules`. They ship as part of the Electron app bundle (macOS `.app`), the platform packages (`.deb`, `.rpm`, etc.), and the Nix closure. No internet connection is required at runtime — `ah use desktop` works offline. Electron's bundled Node.js interpreter (`ELECTRON_RUN_AS_NODE=1`) drives Appium directly, exactly as it already drives Playwright for browser automation.

#### System Dependencies

These components must be pre-installed on the system. Agent Harbor detects their presence at runtime and enables features accordingly. The install script (`scripts/install.sh`) suggests installation commands using the detected distro's package manager.

##### Core (required for `ah use desktop`)

| Component   | Platform | Pre-installed?                      | Install command                                                        | Purpose                                         |
| ----------- | -------- | ----------------------------------- | ---------------------------------------------------------------------- | ----------------------------------------------- |
| sway        | Linux    | Rarely                              | `apt install sway` / `pacman -S sway` / `dnf install sway`             | Nested Wayland compositor for agent sessions    |
| FFmpeg      | All      | Often on Linux, no on macOS/Windows | `apt install ffmpeg` / `brew install ffmpeg` / `winget install ffmpeg` | Session recording (H.264 encoding)              |
| wf-recorder | Linux    | No                                  | `apt install wf-recorder` / `pacman -S wf-recorder`                    | Wayland session recording (uses wlr-screencopy) |

##### Remote Desktop

| Component                               | Platform | License  | Bundled? | Purpose                                        |
| --------------------------------------- | -------- | -------- | -------- | ---------------------------------------------- |
| RustDesk fork (`agent-harbor-rustdesk`) | All      | AGPL-3.0 | **Yes**  | Low-latency remote desktop with browser client |
| wayvnc                                  | Linux    | ISC      | No       | VNC fallback for agent session access          |

The RustDesk fork is maintained as a **separate public repository** under AGPL-3.0. Bundling the binary is permitted because the full source code is publicly available in the fork repository — this satisfies AGPL's source distribution requirement. The fork binary is included in Agent Harbor's platform packages alongside the main binaries. Agent Harbor launches it as a subprocess.

##### Accessibility Testing (optional — see [Accessibility-Testing](Accessibility-Testing.md))

| Component         | Platform | Pre-installed?      | License              | Install                                                                                      |
| ----------------- | -------- | ------------------- | -------------------- | -------------------------------------------------------------------------------------------- |
| Orca              | Linux    | Yes (GNOME distros) | GPL-2.0+             | `apt install orca`                                                                           |
| speech-dispatcher | Linux    | Yes (with Orca)     | GPL-2.0+ / LGPL-2.1+ | `apt install speech-dispatcher`                                                              |
| NVDA              | Windows  | No                  | GPL-2.0+             | Download from [nvaccess.org](https://www.nvaccess.org/download/), portable version available |
| VoiceOver         | macOS    | **Always**          | Proprietary (Apple)  | Built-in, enable via System Settings                                                         |

Screen readers are **never bundled** — they are GPL-licensed system software. Agent Harbor detects their presence and enables accessibility testing tools (`desktop_sr_*`) only when a screen reader is available. On macOS, VoiceOver is always available. On Linux, Orca is pre-installed on most desktop distributions. On Windows, the user must install NVDA separately (the portable version requires no admin privileges).

#### Feature Availability by Platform

| Feature                     | Linux                        | macOS                        | Windows                 |
| --------------------------- | ---------------------------- | ---------------------------- | ----------------------- |
| Desktop automation (Appium) | Available                    | Available                    | Available               |
| Nested agent sessions       | sway (bundled or system)     | Fast User Switching          | Separate user account   |
| Session recording           | wf-recorder / FFmpeg         | FFmpeg                       | FFmpeg                  |
| Remote desktop              | RustDesk fork (bundled)      | RustDesk fork (bundled)      | RustDesk fork (bundled) |
| VNC fallback                | wayvnc (optional)            | Built-in Screen Sharing      | TightVNC (optional)     |
| Accessibility testing       | Orca (usually pre-installed) | VoiceOver (always available) | NVDA (user installs)    |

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

### Open Questions

- **Appium driver quality**: Evaluate the Selenium AT-SPI driver's coverage for common Linux toolkits (GTK, Qt, Electron). If it has significant gaps, plan contributions to the driver rather than building alternatives.
- **Wayland input simulation**: The Wayland input story is fragmented (libei, gnome-ponytail-daemon, KDE EIS). Determine which compositors need to be supported and what the minimum viable approach is. The Selenium AT-SPI driver may already handle this.
- **macOS background sessions**: Verify whether `launchctl asuser` can reliably run GUI applications in the agent's session without the user seeing a brief flash of the login screen. Investigate `CGSCreateLoginSession` (private API) or alternative approaches.
- **Windows Home limitations**: Determine whether `CreateProcessAsUser` with a separate Window Station provides sufficient GUI automation capability on Windows Home, or whether Pro/Enterprise is effectively required.
- **RustDesk fork scope**: Determine the initial set of improvements for the fork. The local transport mode (DMA-BUF / shared memory) is the highest-value optimization. Zero-copy GPU pipeline improvements can follow.
- **Cookie sharing**: Prototype the shared encryption context approach on each platform. Determine whether `--password-store=basic` is acceptable for Linux agent profiles, and what the cleanest macOS/Windows approaches are.
- **OCR engine**: If OCR fallback is needed, select an engine (Tesseract, RapidOCR, or platform-native APIs like Apple Vision).

### Related Specifications

- [Browser-Automation](../Browser-Automation/README.md) — Web application automation via Playwright
- [Agent-Browser-Profiles](../Agent%20Browsers/Agent-Browser-Profiles.md) — Profile management for persistent sessions
- [Cloud-Automation](../Cloud-Automation.status.md) — Cloud agent integration status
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
