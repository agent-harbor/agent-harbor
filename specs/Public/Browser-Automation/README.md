## Browser Automation

Each document in this folder describes an automation targeting a specific site that agents‑workflow interacts with. Automations share the Agent Browser Profiles convention in [../Agent Browsers/Agent-Browser-Profiles.md](../Agent Browsers/Agent-Browser-Profiles.md) for persistent, named profiles.

Browser automation serves as the foundation for cloud agent support, enabling seamless integration between local CLI workflows and cloud-based AI platforms. All cloud agents currently require browser automation for authentication, task submission, and progress monitoring.

### Structure

- `<site>.md` — High‑level behavior of the automation (e.g., `Codex.md`).
- `<site>-Testing.md` — Testing strategy and edge cases for the automation.

### Common Principles

- Use Playwright-driven automation running inside the Electron browser host, bound to a selected Agent Browser Profile.
  - Electron sets `userData` to `<profile>/browsers/chromium`, sharing cookies and authentication across sessions.
  - Reuse the Electron-bundled Node runtime; keep Electron/Node versions within Playwright's supported matrix (Node 20/22/24) to avoid driver drift.
- Prefer a hidden automation window by default:
  - The automation `BrowserWindow`/`<webview>` is created with `show: false` and runs in the background.
  - When login is missing/expired or UI drift is detected, the browser viewport is surfaced to the user via CDP screencast (see [User Intervention](#user-intervention--remote-display)); no restart is required.
- Detect UI drift and fail fast with actionable diagnostics. When possible, surface the browser viewport to help the user investigate.
- Integrate with `ah agent record` for session recording and `ah agent follow-cloud-task` for real-time monitoring.
- Support completion notifications with custom `agent-harbor://` links for seamless WebUI integration.
- Enable dual monitoring: browser automation can run alongside TUI interfaces for comprehensive progress tracking.

### Why Electron (not standalone Playwright/Chromium)

Electron is the required browser host for all automations — standalone Playwright Chromium is **not** used. This is a deliberate design choice driven by bot-detection:

- **Browser fingerprinting**: Services like ChatGPT, Claude, and others deploy bot-detection systems (Cloudflare Turnstile, etc.) that reliably identify and block standalone Playwright/Chromium instances. These systems detect the `navigator.webdriver` flag, headless rendering characteristics, and non-standard Chromium builds.
- **Electron as a regular browser**: Electron embeds a stock Chromium engine and presents as a normal desktop application. It does not trigger the automation-detection heuristics that flag standalone Playwright browsers.
- **Cookie encryption compatibility**: Chromium encrypts cookies using OS-specific keystores (GNOME Keyring on Linux, Keychain on macOS, DPAPI on Windows). A standalone Playwright Chromium uses a different password store context and cannot decrypt cookies created by Electron or the user's regular browser. By using Electron consistently, all sessions share the same encryption context.

### Headless Operation — Nested Compositors

When no desktop display is available (SSH sessions, CI, headless servers), Agent Harbor launches a **nested Wayland compositor** to provide a fully-functional display environment for Electron:

- **Linux**: A headless sway compositor is launched automatically. Electron connects to it via `WAYLAND_DISPLAY` and renders normally inside the compositor. Sway uses `WLR_BACKENDS=headless` with software rendering (pixman) and creates no visible windows.
- **No `--ozone-platform=headless`**: We avoid Chromium's built-in headless mode because it produces detectable rendering artifacts that trigger bot-detection. The nested compositor provides a real display server, making Electron's rendering indistinguishable from a desktop session.
- **Sway over weston**: Sway (wlroots-based) is preferred because wayvnc — the primary VNC server for Wayland — only works with wlroots compositors. Weston does not support wayvnc and cannot switch from headless to visible mode at runtime. Sway also supports virtual output management (`swaymsg create_output`) and has an active render loop required for video capture.

### Isolated Agent Sessions (Windows/macOS)

On Windows and macOS, the native window system is always available for basic operation. For fully isolated agent sessions (e.g., multiple agents with separate browser profiles running concurrently), these platforms support **concurrent desktop sessions**:

- **Windows**: Dedicated agent user accounts with `CreateProcessAsUser`, or Windows Station/Desktop isolation APIs. Windows cannot move windows between sessions — this is a kernel-enforced security boundary.
- **macOS**: `launchctl asuser` or `CGSCreateLoginSession` create separate login sessions. Background sessions continue running but have no direct display or input access.

Each agent gets its own desktop environment with independent clipboard, focus state, and window management — without interfering with the user's active session.

### User Intervention — Remote Display

When the agent detects that user intervention is needed (expired login, CAPTCHA, UI drift), it must surface the browser viewport for interactive use. Since the agent's browser runs in an isolated display session (nested compositor on Linux, separate desktop session on Windows/macOS), **windows cannot be moved to the user's session** — a remote display protocol is required.

#### Primary: CDP Screencast (cross-platform)

The simplest and most portable approach uses Chrome DevTools Protocol, which is already available via Electron's `--remote-debugging-port`:

- **`Page.startScreencast`** streams compressed frames (JPEG/PNG) of the browser viewport.
- **`Input.dispatchMouseEvent`** and **`Input.dispatchKeyEvent`** relay user interactions back to the browser.

Agent Harbor serves these through a lightweight WebSocket-based control page that the user opens in their own browser. This works identically on Linux, Windows, and macOS — no OS-level display manipulation needed. The user sees the browser viewport in a `<canvas>` element and can click/type to complete logins or solve CAPTCHAs.

**Limitations**: CDP screencast shows only the page viewport (not browser chrome like the address bar). Frame rate is limited (~10–30 fps). There is no audio. For login flows, where the user interacts with page content, this is sufficient.

#### Fallback: VNC + noVNC (full desktop access)

When full-desktop visibility is needed (e.g., for debugging window management issues or interacting with browser chrome), a VNC layer provides access to the entire compositor/session:

| Platform     | VNC Server              | Notes                                                                                                                      |
| ------------ | ----------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Linux (sway) | **wayvnc**              | Attaches to wlroots compositor via wlr-screencopy. Supports detached mode (start before needed, attach on demand).         |
| Windows      | TightVNC / UltraVNC     | Runs in the agent's session. Alternative: `mstsc /shadow:<SessionID> /control` for RDP session shadowing (requires admin). |
| macOS        | Built-in Screen Sharing | Each user session can run its own VNC server. Connect via `vnc://localhost:<port>` from the active session.                |

**noVNC** (browser-based VNC client via WebSocket) provides a unified frontend — the user opens a URL in their browser, no VNC client installation required. noVNC can be embedded in the Agent Harbor WebUI for a seamless experience.

#### Choosing the right approach

| Scenario                       | Protocol           | Reason                                                             |
| ------------------------------ | ------------------ | ------------------------------------------------------------------ |
| Login / CAPTCHA intervention   | CDP Screencast     | Lightweight, cross-platform, shows the page content the user needs |
| Debugging automation issues    | VNC + noVNC        | Full desktop view including compositor, window positioning, etc.   |
| Recording / streaming sessions | VNC or wf-recorder | Full-fidelity capture of the compositor output                     |
