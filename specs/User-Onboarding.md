# User Onboarding

**Status:** Specification
**Audience:** Developers, Product
**Related Specs:** [CLI.md](CLI.md), [Credentials-Management.md](Credentials-Management.md), [Packaging.md](Packaging.md)

---

## Overview

User onboarding configures Agent Harbor for first-time use by:

1. Detecting available tools (terminal multiplexers, AI coding agents)
2. Configuring platform-specific components (daemon, FSKit extension on macOS)
3. Setting up agent authentication and credentials
4. Migrating browser credentials (AI service cookies) to the agent browser profile
5. **Connecting the machine to Agent Harbor** — signing in (or creating an
   account) so this machine joins the user's fleet and becomes reachable from
   the central WebUI
6. **Choosing how Agent Harbor runs on this computer** — two checkboxes, both
   on by default: whether it starts with the computer, and whether work can be
   sent to it from anywhere
7. Persisting user preferences to configuration file

Steps 5 and 6 replace what used to be an explicit executor-enrollment ceremony.
There is no "enroll this machine" step in onboarding and no bootstrap token to
paste: once the user is signed in, the running daemon enrolls the host
automatically.

Note what step 6 is **not**: it does not install anything. Service artifacts are
laid down by the installer and the OS package with the privileges that step
already has ([Packaging.md](Packaging.md)); the wizard activates _modes_ of
already-installed software, which is why neither checkbox costs a password
prompt. See
[Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)
and [Auto-Daemonization.md](Auto-Daemonization.md) §_Automatic fleet
enrollment_ and §_Resident modes_.

Agent Harbor provides two onboarding experiences:

- **TUI Onboarding** (`ah onboard`): Terminal-based interactive wizard for CLI users
- **GUI Onboarding**: Graphical multi-step wizard for Electron app users

Both experiences share the same backend logic in `ah-core` and differ only in presentation and platform-specific requirements.

---

## Architecture: Shared Backend

### Design Principle

Onboarding logic is centralized in `ah-core` and exposed via:

1. **Public Rust API**: Direct function calls for CLI (in-process)
2. **REST API**: HTTP endpoints for Electron GUI (out-of-process)

This architecture provides:

- **Consistency**: Same detection logic, same configuration format
- **Testability**: Test backend once, not each frontend
- **Maintainability**: Single source of truth for tool detection and config persistence
- **Reusability**: Future frontends (web UI, mobile) use same backend

### Shared Components

Located in `crates/ah-core/src/onboard.rs`:

#### Detection Functions

```rust
/// Detect installed terminal multiplexers (tmux, zellij, screen)
pub fn detect_multiplexers() -> Result<Vec<MultiplexerInfo>>;

/// Detect installed AI coding agents with authentication status
pub fn detect_agents() -> Result<Vec<AgentInfo>>;

/// Discover browser profiles with active AI service sessions
pub fn detect_browser_profiles() -> Vec<DetectedBrowserProfile>;

/// Migrate cookies from a browser profile to the agent browser profile
pub fn migrate_browser_cookies(source: &Path) -> Result<BrowserMigrationResult>;

/// Check macOS LaunchDaemon installation status (macOS only)
pub fn detect_daemon_status() -> Result<DaemonStatus>;

/// Report whether a platform session exists and what fleet it connects to
pub fn detect_platform_connection() -> Result<PlatformConnectionStatus>;

/// Report the state and availability of every user-facing resident mode
pub fn detect_modes() -> Result<ResidentModes>;

/// Activate or deactivate one resident mode (never elevates)
pub fn set_mode(mode: ResidentMode, enabled: bool) -> Result<ResidentModes>;

/// Check FSKit extension activation status (macOS only)
pub fn detect_fskit_extension() -> Result<FskitStatus>;
```

#### Configuration Functions

```rust
/// Persist user selections to config file
pub fn persist_selections(config: OnboardingConfig) -> Result<()>;

/// Read existing onboarding selections from config
pub fn read_existing_selections() -> Result<Option<OnboardingConfig>>;
```

#### Data Structures

```rust
pub struct MultiplexerInfo {
    pub name: String,              // "tmux", "zellij", "screen"
    pub path: PathBuf,             // /usr/bin/tmux
    pub version: Option<String>,   // "3.3a"
}

pub struct AgentInfo {
    pub name: String,              // "codex", "claude-code", etc.
    pub installed: bool,           // Binary found on system
    pub authenticated: bool,       // Valid credentials available
    pub config_path: Option<PathBuf>, // Where credentials are stored
}

pub struct DaemonStatus {
    pub installed: bool,           // LaunchDaemon plist exists
    pub running: bool,             // Socket exists and responsive
    pub socket_path: PathBuf,      // Expected socket location
}

pub struct FskitStatus {
    pub activated: bool,           // System extension approved
    pub extension_bundle_id: String, // com.agentharbor.AgentHarborFSKitExtension
}

pub struct OnboardingConfig {
    pub multiplexer: Option<String>,  // TUI only
    pub agents: Vec<String>,          // Selected agent names
    pub autostart: bool,              // Start Agent Harbor when the computer starts
}

pub struct PlatformConnectionStatus {
    pub signed_in: bool,              // A platform session exists
    pub server: String,               // Resolved server URL (default: agent-harbor.com)
    pub account: Option<String>,      // Display name / email of the signed-in user
    pub device_name: String,          // Human-readable name this machine advertises
    pub enrollment: EnrollmentSummary,
}

pub struct EnrollmentSummary {
    pub state: String,                // "connected" | "connecting" | "offline" | "denied" | "none"
    pub executor_id: Option<String>,  // Assigned by the server once enrolled
    pub fleet_size: Option<u32>,      // Machines currently in the user's fleet
    pub error: Option<String>,        // Populated when state is "denied" / "offline"
}

/// The modes a user may switch on this computer. Onboarding asks about the
/// first two; the rest are reachable from settings and the Tier-1 launcher.
pub enum ResidentMode {
    Autostart,          // "Start Agent Harbor automatically when this computer starts"
    AcceptRemoteTasks,  // "Let me start tasks on this computer from anywhere"
    QuickLaunchShortcuts,
    AlwaysOnVoice,
}

pub struct ResidentModes {
    pub autostart: ModeStatus,
    pub accept_remote_tasks: ModeStatus,
    pub quick_launch_shortcuts: ModeStatus,
    pub always_on_voice: ModeStatus,
}

pub struct ModeStatus {
    pub enabled: bool,
    /// Why the mode cannot be switched right now, if it cannot. `None` means
    /// available. Rendered as the disabled-state explanation, never as a
    /// reason to hide the control.
    pub unavailable_reason: Option<ModeUnavailable>,
    /// For `Autostart`: the login registration the platform supervisor holds
    /// (LaunchAgent plist / systemd user unit / Run key). `None` otherwise.
    pub registration: Option<String>,
}

pub enum ModeUnavailable {
    /// No non-elevating per-user mechanism exists on this platform.
    UnsupportedPlatform,
    /// Requires a platform session that does not exist yet.
    NotSignedIn,
    /// Tenant policy withholds the capability (e.g. `executor.self_enroll`).
    PolicyDenied { detail: String },
}

pub struct DetectedBrowserProfile {
    pub browser_name: String,          // "Google Chrome", "Firefox"
    pub profile_name: String,          // "Default", "Profile 1"
    pub profile_path: PathBuf,         // Absolute path to profile dir
    pub services: Vec<ServiceCookieStatus>,  // AI services with cookies
}

pub struct ServiceCookieStatus {
    pub service: String,               // "ChatGPT", "Claude", "Gemini", "Grok"
    pub has_cookies: bool,             // Active session cookies found
}

pub struct BrowserMigrationResult {
    pub source: String,                // Source profile display name
    pub cookies_written: usize,        // Cookies successfully migrated
    pub cookies_skipped: usize,        // Cookies already present
    pub warnings: Vec<String>,         // Any warnings during migration
}
```

### REST API Endpoints

Exposed by `ah-rest-server` at `/api/onboard/*`:

#### Initialization Endpoint

**Single call to get all system state needed to initialize the wizard:**

| Method | Endpoint              | Description                                          |
| ------ | --------------------- | ---------------------------------------------------- |
| GET    | `/api/onboard/status` | Comprehensive system state for wizard initialization |

**Response:**

```json
{
  "onboarding_completed": false,
  "platform": "darwin",

  // macOS-specific system setup status
  "daemon": {
    "installed": false,
    "running": false,
    "plist_path": "/Library/LaunchDaemons/com.agentharbor.daemon.plist",
    "socket_path": "/var/run/agent-harbor/ah-fs-snapshots-daemon"
  },
  "cli_symlink": {
    "exists": false,
    "path": "/usr/local/bin/ah",
    "target": null
  },
  "fskit_extension": {
    "activated": false,
    "bundle_id": "com.agentharbor.AgentHarborFSKitExtension"
  },

  // Detected tools
  "multiplexers": [
    { "name": "tmux", "path": "/usr/local/bin/tmux", "version": "3.3a" },
    { "name": "zellij", "path": "/opt/homebrew/bin/zellij", "version": "0.39.2" }
  ],
  "agents": [
    {
      "name": "codex",
      "installed": true,
      "authenticated": true,
      "config_path": "/Users/alice/.codex/auth.json"
    },
    {
      "name": "claude-code",
      "installed": true,
      "authenticated": false,
      "config_path": null
    }
  ],

  // Current configuration
  "current_config": {
    "multiplexer": "tmux", // null if not set
    "agents": ["codex"] // empty if none selected
  }
}
```

#### Action Endpoints

**Apply user selections/actions at each wizard step:**

| Method | Endpoint                          | Description                                         |
| ------ | --------------------------------- | --------------------------------------------------- |
| POST   | `/api/onboard/system-setup`       | Install daemon and/or create CLI symlink (macOS)    |
| POST   | `/api/onboard/select-tools`       | Persist multiplexer and agent selections            |
| POST   | `/api/onboard/import-credentials` | Import credentials from system locations            |
| POST   | `/api/onboard/reauth-provider`    | Start provider web re-auth for a credential         |
| GET    | `/api/onboard/browser-profiles`   | Discover browser profiles with AI service cookies   |
| POST   | `/api/onboard/migrate-cookies`    | Migrate browser cookies to agent profile            |
| POST   | `/api/onboard/sign-in`            | Start a platform login (device or browser flow)     |
| GET    | `/api/onboard/sign-in/status`     | Poll the in-flight login + resulting enrollment     |
| POST   | `/api/onboard/modes`              | Activate/deactivate resident modes (never elevates) |
| POST   | `/api/onboard/complete`           | Mark onboarding as completed                        |

```json
// POST /api/onboard/sign-in
// Request:
{
  "server": "https://agent-harbor.com",   // optional; defaults to the hosted platform
  "mode": "browser",                       // "browser" | "device-code"
  "device_name": "alice-mbp"               // optional; defaults to the hostname
}
// Response (device-code mode returns the user code to display):
{
  "flow_id": "01JB…",
  "mode": "device-code",
  "verification_uri": "https://agent-harbor.com/activate",
  "user_code": "WXYZ-1234",
  "expires_in": 900
}

// GET /api/onboard/sign-in/status?flow_id=01JB…
// Response:
{
  "signed_in": true,
  "account": "alice@example.com",
  "enrollment": {
    "state": "connected",
    "executor_id": "byo-9f2c…-alice-mbp",
    "fleet_size": 4
  }
}

// POST /api/onboard/modes
// Request (omitted modes are left unchanged):
{ "autostart": true, "accept_remote_tasks": true }
// Response — the resolved state of every mode, not an echo of the request:
{
  "autostart": {
    "enabled": true,
    "unavailable_reason": null,
    "registration": "/Users/alice/Library/LaunchAgents/com.agent-harbor.background.plist"
  },
  "accept_remote_tasks": { "enabled": true, "unavailable_reason": null },
  "quick_launch_shortcuts": { "enabled": true, "unavailable_reason": null },
  "always_on_voice": { "enabled": false, "unavailable_reason": null }
}
```

`POST /api/onboard/sign-in` does **not** carry an enrollment step of its own.
Signing in is sufficient: the daemon's fleet reconciliation notices the new
platform session and enrolls the host, and `sign-in/status` simply reports what
that reconciliation produced. There is no onboarding endpoint that mints or
redeems a bootstrap token, because onboarding never needs one.

**Request/Response Examples:**

```json
// POST /api/onboard/system-setup
// Request:
{
  "install_daemon": true,      // Install if true and not already installed
  "create_cli_symlink": true   // Create if true and not already exists
}
// Response:
{
  "daemon_installed": true,
  "cli_symlink_created": true,
  "errors": []
}

// POST /api/onboard/select-tools
// Request:
{
  "multiplexer": "tmux",  // null for GUI-only users
  "agents": ["codex", "claude-code"]
}
// Response:
{
  "success": true,
  "config_path": "~/.config/agent-harbor/config.toml"
}

// POST /api/onboard/import-credentials
// Request:
{
  "agent": "codex",
  "account_name": "blocksense"
}
// Response:
{
  "success": true,
  "imported_from": "/Users/alice/.codex/auth.json"
}

// POST /api/onboard/reauth-provider
// Request:
{
  "agent": "codex",
  "account_name": "blocksense",
  "browser_profile": "blocksense-chatgpt",
  "timeout_seconds": 1800
}
// Response:
{
  "success": true,
  "method": "web",
  "browser_profile": "blocksense-chatgpt"
}

// GET /api/onboard/browser-profiles
// Response:
{
  "profiles": [
    {
      "browser_name": "Google Chrome",
      "profile_name": "Default",
      "profile_path": "/home/alice/.config/google-chrome/Default",
      "services": [
        { "service": "ChatGPT", "has_cookies": true },
        { "service": "Claude", "has_cookies": true },
        { "service": "Gemini", "has_cookies": false },
        { "service": "Grok", "has_cookies": false }
      ]
    }
  ]
}

// POST /api/onboard/migrate-cookies
// Request:
{
  "profile_paths": ["/home/alice/.config/google-chrome/Default"]
}
// Response:
{
  "results": [
    {
      "source": "Default",
      "cookies_written": 12,
      "cookies_skipped": 0,
      "warnings": []
    }
  ]
}

// POST /api/onboard/complete
// Response:
{
  "success": true,
  "onboarding_completed_at": "2026-03-11T10:35:00Z"
}
```

---

## TUI Onboarding (`ah onboard`)

### Command Specification

```bash
ah onboard
```

**Purpose:** Configure Agent Harbor for first-time use via interactive terminal wizard.

**Requirements:**

- Terminal with UTF-8 support
- At least one terminal multiplexer installed (tmux, zellij, screen)
- At least one AI coding agent installed (claude-code, codex, copilot, gemini, opencode)

### Wizard Implementation

**Technology Stack:**

- `ratatui` Rust crate for terminal UI
- Charm-style bordered modal with rounded corners
- Icon + label format for each field
- Muted colors for values, default colors for labels

**Detection Rules:**

- Reuses `ah health` detection routines
- Operates offline (no network access required for `ah` itself)
- All diagnostic logs routed to log file (no DEBUG/INFO/WARN in wizard UI)

### Wizard Flow

#### Header (Displayed Before TUI)

The onboarding wizard displays an ASCII logo and version information on stdout before entering the ratatui alternate screen:

```text
    ⬤
  ⬤ ⬤ ⬤    agent
⬤ ⬤   ⬤ ⬤  harbor
  ⬤ ⬤ ⬤
    ⬤

  v0.1.0 (abc1234)
```

**Header Requirements:**

- Simple ASCII art using Unicode circle characters (⬤)
- Displays version from `CARGO_PKG_VERSION`
- Shows git commit SHA (short) if embedded at build time via `GIT_SHA` env var
- Printed to stdout before terminal UI takes over
- No network access triggered

**Implementation:** `crates/ah-cli/src/onboard/mod.rs` - `print_header()` function

#### Step 1: Terminal Multiplexer Selection (Mandatory)

**Display:**

The wizard opens in a centered modal with rounded borders. Title shows current step and requirement.

```text
┌─ Onboarding — Step 1/3 (required) ──────────────────┐
│                                                      │
│  Choose a terminal multiplexer                       │
│                                                      │
│  Select the multiplexer to use with Agent Harbor.   │
│                                                      │
│                                                      │
│  ❯ ○ tmux (v3.3a)                                    │
│    ◉ Zellij (v0.39.2)                                │
│    ○ GNU Screen (v4.9.0)                             │
│                                                      │
│                                                      │
│  ↑/↓ navigate  Enter select  Esc cancel              │
└──────────────────────────────────────────────────────┘
```

**Visual Elements:**

- **Cursor:** ❯ indicates current selection (Cyan, bold)
- **Radio buttons:** ○ (unselected), ◉ (selected)
- **Installed items:** White text when available
- **Not installed:** Gray text with "(not installed)" suffix
- **Version:** Displayed in DarkGray when available

**Behavior:**

- Detect installed multiplexers via `detect_multiplexers()` (reuses `ah health` logic)
- Only installed multiplexers are navigable
- Radio selection (exactly one required)
- Cursor wraps through available items only
- Enter/Space advances to Step 2
- If none installed: Fails before wizard with actionable guidance

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs` - `render_mux_step()` function

**Error Case (No Multiplexers):**

If no multiplexer is detected, the command fails before the wizard launches:

```text
Error: No supported terminal multiplexer found.

Agent Harbor requires one of: tmux, zellij, or GNU Screen.
Please install at least one and re-run `ah onboard`.

Install guides:
 • tmux:   https://github.com/tmux/tmux/wiki/Installing
 • zellij: https://zellij.dev/documentation/installation
 • screen: available via your system package manager (e.g. apt install screen)
```

**Implementation:** `crates/ah-cli/src/onboard/mod.rs:56-67` - Precondition check

**Config Persistence:**

Saves to `~/.config/agent-harbor/config.toml`:

```toml
[general]
multiplexer = "zellij"
```

#### Step 2: Agent Selection (Mandatory)

**Display:**

```text
┌─ Onboarding — Step 2/3 (required) ──────────────────┐
│                                                      │
│  Set up your coding agents                           │
│                                                      │
│  Select one or more agents to use with Agent Harbor.│
│                                                      │
│                                                      │
│  ❯ ☑ Claude Code (v1.0) ✓ authenticated             │
│    ☐ Codex ✓ authenticated                          │
│    ☐ Copilot (v1.2.3) ✓ authenticated               │
│      Gemini ✗ not authenticated                      │
│                                                      │
│                                                      │
│  ↑/↓ navigate  Space toggle  Enter confirm  Backspace back │
└──────────────────────────────────────────────────────┘
```

**Visual Elements:**

- **Cursor:** ❯ indicates current selection (Cyan, bold)
- **Checkboxes:** ☐ (unselected), ☑ (selected)
- **Selected agents:** Green text, bold
- **Cursor on unselected:** Cyan text, bold
- **Not cursor, not selected:** White text
- **Authenticated:** " ✓ authenticated" suffix in Green
- **Not authenticated:** " ✗ not authenticated" suffix in Yellow, not selectable
- **Not installed:** Gray text with "(not installed)" suffix, not selectable
- **Version:** Displayed in DarkGray when available

**Behavior:**

- Detect agents via `detect_agents()` (checks both installation and authentication)
- Authenticated agents are selectable immediately
- Installed but not authenticated agents are selectable only after a successful import or
  provider re-auth action in this step
- Multi-select with Space bar (checkboxes)
- At least one agent must be selected to proceed
- Enter with no selection shows error: "Please select at least one agent (use Space to toggle)"
- Backspace returns to Step 1
- Cursor navigation skips not-installed agents; unauthenticated installed agents remain reachable so
  the user can import or authenticate credentials

**Authentication Workflow:**

Onboarding must no longer require users to pre-authenticate agents outside Agent Harbor. If no
authenticated agents are found, the wizard lists installed unauthenticated agents and offers:

1. Import from the user's system credential locations.
2. Re-authenticate through the provider web flow.
3. Skip the agent for now.

If no authenticated agents remain after the user skips or fails all authentication options, the
command fails with:

```text
Error: No authenticated coding agent found.

The following agents are installed but not authenticated:
  • Codex
  • Gemini

Use Import or Authenticate in the onboarding wizard, or run:
  ah credentials reauth <account> --method web
```

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs` - `render_agent_step()`, `is_agent_selectable()`

**Config Persistence:**

```toml
[general]
agents = ["codex", "claude-code"]
```

#### Step 3: Browser Credential Migration (Optional)

**Display:**

This step is shown only when browser profiles with active AI service sessions
are discovered. The step counter adjusts dynamically: when no browser profiles
are found, Steps 1 and 2 show "1/2" and "2/2" instead of "1/3" and "2/3".

```text
┌─ Onboarding — Step 3/3 (optional) ─────────────────┐
│                                                      │
│  Import browser credentials                          │
│                                                      │
│  Select browser profiles to migrate AI service       │
│  cookies from.                                       │
│                                                      │
│                                                      │
│  ❯ ☑ Google Chrome / Default  [ChatGPT, Claude]      │
│    ☐ Firefox / default-release  [Gemini]             │
│                                                      │
│                                                      │
│  ↑/↓ navigate  Space toggle  Enter confirm/skip      │
│  Backspace back                                      │
└──────────────────────────────────────────────────────┘
```

**Visual Elements:**

- **Cursor:** ❯ indicates current selection (Cyan, bold)
- **Checkboxes:** ☐ (unselected), ☑ (selected, Green + bold)
- **Browser/Profile name:** White text (Cyan+bold when cursor is on it)
- **Service tags:** DarkGray text in brackets showing which AI services have active cookies
- All profiles are selectable (no disabled state)

**Behavior:**

- Scans installed browsers via `discover_browsers()` from `browser-credentials-migration`
- For each profile, reads cookies using `CookieReader` to detect active AI sessions
- Checks four AI service domain groups:
  - **ChatGPT**: `.chatgpt.com`, `.openai.com`
  - **Claude**: `.claude.ai`
  - **Gemini**: `.google.com`
  - **Grok**: `.x.com`, `.twitter.com`, `.grok.com`
- Only profiles with at least one active service are shown
- Multi-select with Space bar (checkboxes)
- Enter with no selection skips migration (step is optional)
- Enter with selections performs migration and advances to Completion
- Backspace returns to Step 2
- Migration target is always the default agent browser profile at
  `~/.local/share/agent-browser-profiles/default/browsers/chromium/Default/`

**Migration Process:**

When the user confirms selected profiles:

1. For each selected profile, determine the source browser family (Chromium or Firefox)
2. Create a `CookieReader` for the source profile
3. Create a `ChromiumCookieWriter` for the agent browser profile
4. Call `migrate_cookies()` with AI service domains
5. Collect `MigrationReport` results (cookies written, skipped, warnings)
6. Display results on the Completion screen

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs` - `render_browser_step()`, `handle_browser_key()`

**Shared Backend:** `crates/ah-core/src/onboard/detection.rs` - `detect_browser_profiles()`, `migrate_browser_cookies()`

#### Step 4: Connect to Agent Harbor (Optional, Strongly Suggested)

**Display:**

```text
┌─ Onboarding — Step 4/5 (recommended) ───────────────┐
│                                                      │
│  Connect to Agent Harbor                             │
│                                                      │
│  Sign in to control every agent you run — on this    │
│  machine and on every other machine you use — from   │
│  one web dashboard. You can attach to any running    │
│  session from any terminal.                          │
│                                                      │
│  ❯ Sign in / create an account                       │
│    Use a different server…                           │
│    Skip — stay local-only                            │
│                                                      │
│  ↑/↓ navigate  Enter select  Backspace back          │
└──────────────────────────────────────────────────────┘
```

**Behavior:**

- Defaults to the hosted control plane at `https://agent-harbor.com`.
  "Use a different server…" prompts for a URL and is how self-hosted and
  enterprise users point at their own deployment.
- "Sign in / create an account" runs the same `ah login` flow the CLI command
  runs — browser + PKCE when a browser and TTY are available, device code
  otherwise. In device-code mode the wizard displays the verification URL and
  user code and polls until approval or timeout, with Esc to cancel.
  Account **creation** is not a separate branch: the platform sign-in page
  offers it, so the wizard has one door.
- On success the wizard shows what the user just gained, with real numbers
  rather than a promise:

  ```text
  ✓ Signed in as alice@example.com
  ✓ This machine (alice-mbp) joined your fleet — 4 machines connected
  ```

- The enrollment is **not** a user action here. It is the automatic consequence
  of being signed in ([Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)),
  performed by the daemon in the background. The wizard only reports its state;
  it never asks the user to enroll, name, or tokenize anything.
- If enrollment is refused by tenant policy (`executor.self_enroll` not
  granted), the wizard says so plainly and continues — sign-in still succeeded
  and the user can still reach the fleet's other machines; they simply cannot
  contribute this one:

  ```text
  ✓ Signed in as alice@example.com
  ⚠ Your organization does not allow personal machines in the fleet.
    You can still view and attach to sessions on shared executors.
  ```

- "Skip" is always available and is not penalized: everything in Agent Harbor
  works local-only. The wizard records the skip so it does not nag on the next
  run, and the option remains reachable later via `ah login`.

**Config persistence:** none here. The platform session is written to the
credentials store (`{config-dir}/credentials/vault/session.json`, mode 0600) by
the shared login code, and `remote-server` is set in `config.toml` only if it
was previously unset.

#### Step 5: How Agent Harbor Runs on This Computer (Two Checkboxes, Both On)

**Display:**

```text
┌─ Onboarding — Step 5/5 ─────────────────────────────┐
│                                                      │
│  How should Agent Harbor run on this computer?       │
│                                                      │
│  ❯ ☑ Start Agent Harbor automatically when this      │
│      computer starts                                 │
│      Keeps your shortcuts, the menu-bar icon, and    │
│      your running sessions available without         │
│      opening a terminal first.                       │
│                                                      │
│    ☑ Let me start tasks on this computer from        │
│      anywhere                                        │
│      Adds this computer to your fleet on             │
│      agent-harbor.com. Only you can do this, until   │
│      you choose to share it with a team.             │
│                                                      │
│  Both can be changed later. ↑/↓ navigate             │
│  Space toggle  Enter confirm  Backspace back         │
└──────────────────────────────────────────────────────┘
```

**What these are, mechanically.** Neither checkbox installs software. The
service artifacts were laid down by the installer or the OS package, with the
privileges that step already had; these toggles activate _modes_ of
already-installed software — a per-user login registration and a data row
respectively. The full model, including the modes onboarding does **not** ask
about (quick-launch shortcuts, always-on voice), is in
[Auto-Daemonization.md](Auto-Daemonization.md) §_Resident modes_.

**Both are checked by default.** The first because a machine that silently stops
being available whenever the user closes a terminal is a worse default than one
that stays ready, and the cost is a background process the install already
spawns on demand. The second because a fleet the user just signed in to is not
much of a fleet if the machine they are sitting at contributes nothing to it.

**Behavior — "Start Agent Harbor automatically":**

- Confirming with the box checked calls `set_mode(Autostart, true)`, which
  writes the per-user login registration (LaunchAgent / `systemd --user` unit /
  `HKCU\…\Run` entry) through the same three backends
  `crates/ah-background/src/autostart.rs` already implements for the Tier-1 launcher.
- **No elevation, ever.** If a platform offers no non-elevating per-user
  registration, `detect_modes()` reports it `unsupported`, the checkbox is
  omitted, and the step counter adjusts. It is never degraded into a sudo
  prompt.
- On Linux, when user lingering is disabled, the step notes that Agent Harbor
  will start at **login** rather than at **boot**, and shows the
  `loginctl enable-linger` command as copyable text. It never runs it —
  lingering is a system-level policy change and not this wizard's to make.

**Behavior — "Let me start tasks on this computer from anywhere":**

- Confirming with the box checked calls `set_mode(AcceptRemoteTasks, true)`,
  which sets `daemon.accept-remote-tasks` and pokes the daemon to reconcile.
  The daemon then keeps an automatic enrollment live with the signed-in server
  ([Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)).
- When the user skipped sign-in (Step 4), the checkbox is shown **disabled**
  with "Sign in to enable" — not hidden. The capability stays discoverable and
  the reason it is unavailable stays visible.
- Turning it off does not reduce the machine to local-only: the platform
  session, credential sync, the fleet view, and attaching to sessions on other
  machines all keep working. The machine simply contributes no capacity.

**Wording requirements.** The second checkbox's string is a consent surface, so
its phrasing is normative rather than a copywriting detail:

- **The user is the actor.** "Allow Agent Harbor to control this computer"
  describes the same bytes and reads like spyware. The capability being granted
  is the user's own ability to reach their own machine, and the string must say
  so.
- **Name the scope in the same breath.** "Only you, until you share it with a
  team" is not reassurance; it is the actual authorization rule for an
  owner-scoped self-enrolled executor
  ([Executor-Enrollment.md §2.4.5](Executor-Enrollment.md#245-authorization-self-enrolling-your-own-machine-is-not-an-admin-action)),
  and stating it is what makes the checked-by-default choice defensible.
- **Do not name the mechanism.** No "executor", "enrollment", "SVID", or
  "QUIC". Those are real and specified, and they belong in `ah enroll status`
  and the fleet view — not in a consent checkbox.

**Failure handling:** a failed registration or a failed reconciliation is
non-fatal. The step reports it, leaves that box unchecked, and continues. With
both modes off every local feature still works through on-demand spawn, so
"off" is a supported configuration and the product must not nag about it.

**Config persistence:**

```toml
[daemon]
autostart = true
accept-remote-tasks = true
```

Both keys record the user's **intent**. For `autostart` the platform
supervisor's own registration is the source of truth for whether it is in
effect, reported by `ah server autostart status`; for `accept-remote-tasks` the
live enrollment state is, reported by `ah server remote-tasks status` and
`ah enroll status`.

#### Step Numbering

Steps 1 and 2 are always shown. Step 3 (browser credentials) is shown only when
profiles with AI-service cookies exist. Step 4 is shown unless a platform
session already exists (a re-run after signing in skips it). Step 5 is shown
unless **both** of its checkboxes would be unavailable — that is, autostart is
`unsupported` on this platform _and_ the user is not signed in. A single
unavailable checkbox is rendered in its disabled form with the reason rather
than silently dropped, because a hidden control is indistinguishable from a
missing feature. The counter is computed from the steps that will actually run,
so a Linux user with no browser profiles who skipped sign-in on a platform
without autostart support sees "1/2" and "2/2".

#### Completion Screen

After selections are confirmed, the wizard shows a completion screen:

```text
┌─ Onboarding — Complete ──────────────────────────────┐
│                                                      │
│                                                      │
│  You are all set! ✅                                 │
│                                                      │
│                                                      │
│     Multiplexer                                      │
│        tmux                                          │
│                                                      │
│     Agents                                           │
│        Claude Code                                   │
│        Codex                                         │
│                                                      │
│     Browser Credentials                              │
│        12 cookies migrated, 0 skipped                │
│                                                      │
│     Agent Harbor Account                             │
│        alice@example.com — 4 machines in your fleet  │
│                                                      │
│     This Computer                                    │
│        Starts automatically · accepts remote tasks   │
│                                                      │
│  Next steps:                                         │
│     Run `ah tui`                                     │
│     Open https://agent-harbor.com to see your fleet  │
│                                                      │
│                                                      │
│  Press any key to exit...                            │
└──────────────────────────────────────────────────────┘
```

**Post-Wizard Output:**

After exiting the wizard (pressing any key), the following is printed to stdout:

```text

Configuration saved to /Users/name/.config/agent-harbor/config.toml

You are all set! ✅
Next steps: Run `ah tui`
```

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs:673-762` - `render_complete()`

### Re-Running Behavior

Running `ah onboard` after initial configuration exists:

- Reads existing config and pre-selects previous choices
- Multiplexer: Pre-selected with ◉ indicator
- Agents: Previously selected agents have ☑ checkboxes
- User can change selections freely
- Updates config file on completion (overwrites previous)
- Shows same wizard flow with current selections highlighted

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs:58-94` - `WizardState::new()` with defaults

### Error Handling

| Error Condition                  | Behavior                                                                                                  |
| -------------------------------- | --------------------------------------------------------------------------------------------------------- |
| No multiplexer installed         | Fail before wizard with install guidance (tmux/zellij/screen) - `mod.rs:56-67`                            |
| No agents installed              | Fail before wizard with install guidance (list supported agents) - `mod.rs:69-82`                         |
| No authenticated agents          | Fail before wizard, list installed-but-not-authenticated agents - `mod.rs:84-101`                         |
| User selects zero agents         | Show error message in red: "Please select at least one agent (use Space to toggle)" - `wizard.rs:298-301` |
| User presses Esc/Ctrl-C          | Cancel wizard, print "Onboarding cancelled." and exit - `wizard.rs:196-202`, `mod.rs:116-119`             |
| User presses Backspace on Step 2 | Return to Step 1 (multiplexer selection) - `wizard.rs:307-310`                                            |
| Config write fails               | Show error with config path and manual edit instructions - `mod.rs:124-130`                               |
| Terminal too small               | Wizard still renders but may truncate (ratatui handles gracefully)                                        |
| Non-interactive terminal         | Wizard requires interactive TTY - will fail if stdin is not a terminal                                    |
| Config write failure             | Fail with actionable error (check permissions)                                                            |
| User presses Esc                 | Cancel wizard, exit with message "Setup cancelled"                                                        |

---

## GUI Onboarding (Electron Wizard)

### Overview

The Electron GUI wizard provides a graphical onboarding experience for users who install via DMG download or `brew install --cask`. It handles platform-specific setup (daemon, FSKit) in addition to agent configuration.

**Key Differences from TUI:**

- **No terminal multiplexer**: GUI doesn't use TUI dashboard
- **Platform-specific setup**: Daemon and FSKit extension (macOS only)
- **Visual design**: Graphical buttons, progress bars, native dialogs
- **Resumable**: State persisted across app restarts

### Wizard Module Structure

**Location:** `electron-app/src/main/onboarding-wizard/`

**Files:**

- `wizard-state.ts` - Step management, state persistence (electron-store)
- `wizard-window.ts` - Dedicated wizard window (separate from main window)
- `wizard-api-client.ts` - REST API client for backend calls
- **Renderer components (SolidJS):**
  - `welcome-screen.tsx`
  - `system-setup-screen.tsx` (macOS only - daemon + CLI symlink)
  - `fskit-activation-screen.tsx` (macOS only)
  - `agent-setup-screen.tsx`
  - `completion-screen.tsx`

### Wizard Flow

The wizard adapts based on platform and existing state:

| Step               | Platform | Condition                                      | Skippable                 |
| ------------------ | -------- | ---------------------------------------------- | ------------------------- |
| 1. Welcome         | All      | Always shown                                   | No                        |
| 2. System Setup    | macOS    | If daemon not installed OR CLI symlink missing | No                        |
| 3. FSKit Activate  | macOS    | If extension not activated                     | No                        |
| 4. Agent Setup     | All      | Always shown                                   | No                        |
| 5. Connect Account | All      | If no platform session exists                  | Yes (recommended)         |
| 6. Run Modes       | All      | If either resident-mode control is available   | Yes (both default **on**) |
| 7. Completion      | All      | Always shown                                   | No                        |

**Progress Indicator:**

Displays "Step X of Y" where Y is calculated dynamically based on platform and skip conditions.

Example:

- macOS (full flow): "Step 1 of 7", "Step 2 of 7", ..., "Step 7 of 7"
- macOS (daemon already installed): "Step 1 of 6", ..., "Step 6 of 6" (skips daemon)
- macOS (already signed in, both modes already on): "Step 1 of 5" (skips both new steps)
- Linux: "Step 1 of 5" (skips daemon and FSKit)

### Step-by-Step Details

#### Step 1: Welcome Screen

**Purpose:** Introduce Agent Harbor and explain setup process.

**UI Elements:**

- Agent Harbor logo (centered)
- Welcome message: "Welcome to Agent Harbor"
- Brief description: "Let's set up your AI coding environment. This wizard will guide you through:"
  - Platform setup (macOS only)
  - Agent configuration
  - Credential management
- "Get Started" button (primary action)
- "Exit" button (secondary action)

**Behavior:**

- No detection or configuration
- "Get Started" → Proceed to next step
- "Exit" → Close wizard window

#### Step 2: System Setup (macOS only)

**Purpose:** Install `ah-fs-snapshots-daemon` as a LaunchDaemon and create CLI symlink.

**Trigger Conditions:**

- Platform is macOS
- Daemon not installed OR CLI symlink missing (checked via REST API: `GET /api/onboard/daemon-status`)

**Detection:**

On step load, check:

1. Daemon status: plist exists and socket responsive
2. CLI symlink: `/usr/local/bin/ah` exists and points to bundled binary

**UI Elements:**

- **Title:** "System Setup Required"
- **Description:**

  > Agent Harbor requires system-level setup. This is a one-time configuration that requires your password.
  >
  > Setup includes:
  > • Daemon for sandboxed workspaces (runs in background, started automatically by macOS)
  > • CLI symlink (`/usr/local/bin/ah` → enables running `ah` from terminal)
  >
  > You'll be asked for your password.

- **Buttons:**
  - "Install" (primary action)
  - "Learn More" (opens documentation URL)
  - "Not Now" (skip and mark as declined)

**Installation Flow:**

1. User clicks "Install"
2. Show progress indicator: "Installing system components..."
3. Build elevated command based on what's needed:

   ```bash
   # If daemon not installed:
   "<app_path>/Contents/Resources/cli/ah-fs-snapshots-daemon-{arch}" install

   # If CLI symlink missing:
   ln -sf "<app_path>/Contents/Resources/cli/ah-{arch}" /usr/local/bin/ah

   # Combine into single command if both needed
   ```

4. Spawn `osascript` to request admin privileges for combined operations:
   ```bash
   osascript -e 'do shell script "<combined_command>" with administrator privileges'
   ```
5. macOS shows native authentication dialog (system prompt for password)
6. If daemon was installed: Wait for daemon socket to appear (30-second timeout with 500ms polling)
7. If CLI symlink was created: Verify `/usr/local/bin/ah` exists
8. On success:
   - Show success message with what was completed:
     - "Daemon installed ✅" (if daemon was installed)
     - "CLI available at /usr/local/bin/ah ✅" (if symlink was created)
   - Proceed to next step
9. On failure:
   - Show error dialog with troubleshooting steps
   - Offer "Retry" and "Skip for Now" options

**Error Handling:**

| Error Condition              | User Message                                            |
| ---------------------------- | ------------------------------------------------------- |
| User cancels password prompt | Silent (wizard stays on same step, allows retry)        |
| Installation command fails   | "Installation failed. Check logs at /Library/Logs/..."  |
| Socket timeout (30s)         | "Daemon installed but not running. Try restarting Mac." |
| Daemon binary not found      | "Missing daemon binary. Reinstall Agent Harbor."        |

**State Persistence:**

Stored in electron-store:

```json
{
  "onboarding": {
    "daemonInstallAttempted": true,
    "daemonInstallSucceeded": true,
    "lastCheckTime": "2026-03-11T10:30:00Z"
  }
}
```

#### Step 3: FSKit Extension Activation (macOS only)

**Purpose:** Guide user through FSKit system extension activation.

**Trigger Conditions:**

- Platform is macOS 15.4+
- FSKit extension not activated (checked via REST API: `GET /api/onboard/fskit-status`)

**UI Elements:**

- **Title:** "Filesystem Extension Required"
- **Description:**

  > Agent Harbor uses a filesystem extension to provide isolated workspaces.
  >
  > macOS requires manual approval for system extensions. We'll guide you through the activation process.

- **Instructions (Step-by-step):**
  1. Click "Activate Extension" below
  2. macOS will show a notification or redirect to System Settings
  3. In **System Settings → Privacy & Security**:
     - Scroll to the "Security" section
     - Click "Allow" next to "System software from Schelling Point Labs Inc"
  4. Return to this wizard once approved

- **Buttons:**
  - "Activate Extension" (primary action, spawns activation utility)
  - "Learn More" (opens documentation)
  - "I've Already Activated" (re-checks activation status)

**Activation Flow:**

1. User clicks "Activate Extension"
2. Spawn activation utility: `<app-bundle>/Contents/MacOS/activate-system-extension`
3. Show polling UI: "Waiting for extension activation..."
4. Poll activation status every 2 seconds (up to 5 minutes timeout)
5. Display visual feedback:
   - Animated spinner
   - Instruction reminder: "Check System Settings → Privacy & Security"
6. On success:
   - Show success message: "Extension activated ✅"
   - Proceed to next step
7. On timeout:
   - Offer "Continue Checking" or "Skip for Now"

**Why Manual Activation?**

macOS security model prevents programmatic activation of system extensions. Even with `sudo`, user must manually approve in System Settings. This is by design (Apple security requirement).

**State Persistence:**

```json
{
  "onboarding": {
    "fskitActivationAttempted": true,
    "fskitActivated": true
  }
}
```

#### Step 4: Agent Setup

**Purpose:** Detect and configure AI coding agents.

**UI Elements:**

- **Title:** "Set Up AI Coding Agents"
- **Description:**

  > Select the AI coding agents you want to use with Agent Harbor.
  > At least one agent is required.

- **Agent List (Multiselect Checkboxes):**

  For each detected agent:

  ```
  ☑ Codex                           [Authenticated ✓]
  ☐ Claude Code                     [Not authenticated] [Import Credentials]
  ☐ GitHub Copilot                  [Not installed]
  ☐ Gemini Code Assist              [Not authenticated] [Authenticate]
  ```

  **Status Indicators:**
  - **Authenticated ✓** (green): Agent installed and credentials available
  - **Not authenticated**: Agent installed but no credentials
  - **Not installed** (gray): Agent binary not found on system

- **Action Buttons (Per Agent):**
  - **Import Credentials**: Shows if agent not authenticated and credentials exist in system
    - Codex: Check `~/.codex/auth.json` or `$CODEX_HOME`
    - Claude: Check macOS Keychain or `~/.config/claude/`
    - Cursor: Check application database
    - Gemini: Check `~/.gemini/google_accounts.json`, `~/.gemini/oauth_creds.json`, and
      `~/.gemini/settings.json`
  - **Authenticate**: Shows if agent not authenticated and no system credentials
    - Starts `ah credentials reauth <account> --method web --browser-profile <profile>` through
      `POST /api/onboard/reauth-provider`
    - Shows a provider-auth browser window when the user is not logged in or a 2FA/CAPTCHA/account
      selection step is required

- **Bottom Bar:**
  - Selected count: "2 agents selected"
  - "Continue" button (disabled if zero agents selected)
  - "Back" button

**Behavior:**

1. On load: Call `GET /api/onboard/agents` to populate list
2. Pre-select agents that are already authenticated
3. User toggles checkboxes to select agents
4. For unauthenticated agents:
   - **Import Credentials** button: Calls `POST /api/onboard/import-credentials`
     - Success: Updates checkbox to show "Authenticated ✓"
     - Failure: Shows error dialog with manual auth instructions
   - **Authenticate** button: Opens agent's authentication flow
     - Runs the agent's native login command in an isolated acquisition HOME
     - Routes provider browser pages through the selected Agent Harbor browser profile
     - On return: Re-query `GET /api/onboard/agents` to check if now authenticated
5. User clicks "Continue": Validate at least one agent selected
6. Call `POST /api/onboard/select` with selected agent list
7. Proceed to completion screen

**Credential Import Details:**

| Agent  | Import Source                                                            | Command Equivalent             |
| ------ | ------------------------------------------------------------------------ | ------------------------------ |
| Codex  | `$CODEX_HOME/auth.json` or `~/.codex/auth.json`                          | `ah credentials import codex`  |
| Claude | macOS Keychain or `~/.claude/.credentials.json`                          | `ah credentials import claude` |
| Cursor | Application SQLite database                                              | `ah credentials import cursor` |
| Gemini | `~/.gemini/google_accounts.json`, `~/.gemini/oauth_creds.json`, settings | `ah credentials import gemini` |

**Validation:**

| Condition            | Error Message                                    |
| -------------------- | ------------------------------------------------ |
| Zero agents selected | "Please select at least one agent to continue."  |
| No agents installed  | "No AI coding agents found. Please install one." |

#### Provider Auth Windows and Browser Profiles

The GUI onboarding flow must own provider login windows instead of delegating to the user's default
browser. The backend web re-auth command already exposes the same contract through
`ah credentials reauth --method web`: run the native agent login in an isolated HOME, set `BROWSER`
to an AH wrapper, and open the provider URL in a selected Agent Browser Profile.

Electron support for this is sufficient, but the right primitive is a dedicated provider-auth
`BrowserWindow`, not a generic embedded webview:

- `BrowserWindow` can be created with a `webPreferences.session` or `webPreferences.partition`;
  persistent `persist:` partitions share cookies across windows using the same partition.
- `session.fromPath(<absolute-path>)` can create an Electron session rooted in a specific storage
  path, which matches AH's need to bind provider auth to an Agent Browser Profile directory.
- `<webview partition="persist:name">` can also use a persistent partition, but the partition must
  be set before first navigation and webviews add extra embedding risk. Use webviews only for
  renderer-local previews, not as the primary credential surface.

For multiple alternative credentials, onboarding should either ask the user which account/profile
pair is being authenticated or create a new profile per account. A profile must not be silently
shared between unrelated provider accounts, because cookies can make the provider issue tokens for
the wrong subscription account.

When the selected profile is already logged in, the provider-auth window may remain hidden and
close automatically after the native login callback succeeds. When the provider requires password,
SSO, 2FA, CAPTCHA, account selection, or consent, the same window is shown to the user and remains
interactive until the native login command exits or the timeout elapses.

**State Persistence:**

```json
{
  "onboarding": {
    "selectedAgents": ["codex", "claude-code"],
    "agentSetupComplete": true
  }
}
```

#### Step 5: Connect Account

**Purpose:** Sign the user in to Agent Harbor so this machine joins their fleet
and every session they run becomes reachable from the central WebUI.

**Trigger Condition:** No platform session exists
(`GET /api/onboard/status` → `platform.signed_in == false`).

**UI Elements:**

- **Title:** "Control every agent from one place"
- **Description:**

  > Sign in to Agent Harbor to reach every agent you run — on this machine and
  > on every other machine you use — from one web dashboard. You can start a
  > task from your phone, watch it from your laptop, and attach to its terminal
  > from anywhere.
  >
  > This machine joins your fleet automatically once you sign in. There is
  > nothing to configure.

- **Server selector:** collapsed by default, showing `agent-harbor.com`.
  Expanding it reveals a URL field for self-hosted and enterprise deployments.
- **Buttons:**
  - "Sign in or create an account" (primary)
  - "Not now" (secondary — proceeds local-only)

**Flow:**

1. User clicks the primary button.
2. Renderer calls `POST /api/onboard/sign-in`. In `browser` mode the main
   process opens a dedicated provider-auth `BrowserWindow` on the platform
   sign-in page (the same primitive and profile rules as
   §_Provider Auth Windows and Browser Profiles_); in `device-code` mode the
   wizard displays the verification URL and user code with a copy button.
3. Renderer polls `GET /api/onboard/sign-in/status` until `signed_in` or the
   flow expires, showing a spinner and a "Cancel" affordance.
4. On success, the step swaps to a confirmation panel reporting the account and
   the fleet state the daemon's reconciliation produced:
   `Signed in as <account> — this machine joined your fleet (N machines connected).`
5. If `enrollment.state` is `denied`, show the policy explanation
   (see the TUI step above) and continue; sign-in still succeeded.
6. If `enrollment.state` is `connecting` after ~10 s, continue anyway and let
   the main window's connection indicator carry the rest. Onboarding must not
   block on a background network operation.

**Anti-requirement:** the GUI MUST NOT display an executor id, a bootstrap
token, a QUIC URL, or an "enroll this machine" button anywhere in this flow.
Those are implementation details of
[Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)
and surfacing them reintroduces exactly the ceremony this design removes. The
fleet view in the main window is where machines are managed after the fact.

**State Persistence:**

```json
{
  "onboarding": {
    "signInAttempted": true,
    "signedIn": true,
    "signInSkipped": false
  }
}
```

#### Step 6: How Agent Harbor Runs on This Computer

**Purpose:** Present the two resident-mode choices — whether Agent Harbor starts
with the computer, and whether work can be sent to this computer — on one
screen, both on by default.

**Trigger Condition:** at least one of the two controls is available. That is,
`autostart.supported == true` **or** a platform session exists. Neither control
is silently omitted when merely unavailable; see the disabled states below.

**UI Elements:**

- **Title:** "How should Agent Harbor run on this computer?"
- **Toggle 1 — on by default:** "Start Agent Harbor automatically when this
  computer starts"
  - Helper: "Keeps your shortcuts, the menu-bar icon, and your running sessions
    available without opening a terminal first."
  - Disabled state (`autostart.supported == false`): shown greyed with "Not
    available on this system."
- **Toggle 2 — on by default:** "Let me start tasks on this computer from
  anywhere"
  - Helper: "Adds this computer to your fleet on agent-harbor.com, so you can
    start and attach to agent sessions here from the web dashboard or from
    another machine. Only you can do this, until you choose to share the
    computer with a team."
  - Disabled state (not signed in): shown greyed with "Sign in to enable", plus
    a link back to Step 5.
- **Footer note:** "You can change both of these later in Settings."
- **Buttons:** "Continue" (primary), "Back" (secondary)

**Behavior:**

1. "Continue" posts the resolved mode set once to `POST /api/onboard/modes`.
2. **No elevation.** Neither toggle triggers an admin prompt. The privileged
   work — system services, the snapshot daemon, the FSKit extension — already
   happened during install or in Steps 2–3. A platform that would require
   elevation for a per-user login registration reports `supported: false` and
   the first toggle renders disabled rather than escalating.
3. On Linux with lingering disabled, an inline note explains that Agent Harbor
   will start at login rather than at boot, and shows `loginctl enable-linger`
   as copyable text. The wizard does not run it.
4. A failure on either mode is surfaced, leaves that toggle off, and still
   allows "Continue". On-demand spawn keeps every local feature working, so
   both-off is a supported configuration and no later screen may nag about it.

**Anti-requirement:** this step MUST NOT describe the second toggle in terms of
remote control of the machine, and MUST NOT surface the enrollment mechanism
(executor id, bootstrap token, QUIC gateway, SVID). The rationale is the same
one that governs the TUI wording — see §_Wording requirements_ under TUI Step 5.

**State Persistence:**

```json
{
  "onboarding": {
    "autostartEnabled": true,
    "acceptRemoteTasksEnabled": true
  }
}
```

#### Step 7: Completion Screen

**Purpose:** Confirm setup complete and suggest next actions.

**UI Elements:**

- **Icon:** Large checkmark ✅
- **Message:** "You're all set!"
- **Summary:**

  > Agent Harbor has been configured successfully.
  >
  > Configuration saved to:
  > `~/.config/agent-harbor/config.toml`
  >
  > Selected agents:
  > • Codex (authenticated)
  > • Claude Code (authenticated)

- **Next Steps:**

  > Get started with:
  > • Create a new workspace
  > • Launch an agent session
  > • Explore the documentation

- **Buttons:**
  - "Launch Agent Harbor" (primary action, opens main window)
  - "Close" (secondary action, closes wizard window)

**Behavior:**

- Mark onboarding as complete in electron-store
- "Launch Agent Harbor" → Close wizard, open main window
- "Close" → Close wizard window only

**State Persistence:**

```json
{
  "onboarding": {
    "completed": true,
    "completedAt": "2026-03-11T10:35:00Z"
  }
}
```

### Design Principles

1. **Smart Skipping**: Already-completed steps are automatically skipped
   - Daemon installed → Skip daemon step
   - FSKit activated → Skip FSKit step
   - Config exists → Pre-populate selections

2. **Platform-Aware**: macOS-only steps hidden on Linux/Windows
   - Daemon installation: macOS only
   - FSKit activation: macOS 15.4+ only

3. **Resumable**: Wizard state persisted in electron-store
   - User can close wizard and resume later
   - Progress preserved across app restarts
   - "Resume Setup" option in Settings

4. **Manual Trigger**: Wizard can be re-launched
   - Settings → Help → "Run Setup Wizard"
   - Re-runs wizard with current config as defaults
   - Allows changing selections

5. **Progress Indication**: Clear "Step X of Y" display
   - Dynamic step count based on platform and skip conditions
   - Visual progress bar optional

6. **Error Recovery**: Graceful handling of failures
   - Non-fatal errors allow retry or skip
   - Fatal errors provide troubleshooting guidance
   - Logs written to app data directory

### Trigger Conditions

The wizard launches automatically when:

1. **First Launch**: App launched from `/Applications/` with no user config
   - Check: `~/.config/agent-harbor/config.toml` does not exist
   - Check: Onboarding not marked complete in electron-store

2. **Manual Trigger**: User clicks "Run Setup Wizard" in Settings
   - Always launches regardless of completion status
   - Allows reconfiguration

3. **Version Upgrade** (future): Major version requires reconfiguration
   - Check: Config version mismatch
   - Prompt user: "Agent Harbor has been updated. Re-run setup?"

### State Management

**Wizard State** (stored in electron-store):

```typescript
interface WizardState {
  currentStep: number;
  totalSteps: number;
  completed: boolean;
  completedAt?: string;
  daemonInstallAttempted: boolean;
  daemonInstallSucceeded: boolean;
  fskitActivationAttempted: boolean;
  fskitActivated: boolean;
  selectedAgents: string[];
  agentSetupComplete: boolean;
  signInAttempted: boolean;
  signedIn: boolean;
  signInSkipped: boolean;
  autostartEnabled: boolean;
  acceptRemoteTasksEnabled: boolean;
  lastCheckTime?: string;
}
```

**Persistence:**

- Stored in electron-store (JSON file in app data directory)
- Survives app restarts
- Cleared on successful completion (optional retention for debugging)

---

## Install Script Automation

### Purpose

Users who install via `curl | bash` already provide `sudo` access. The install script leverages this to install the daemon automatically, avoiding redundant privilege prompts later.

### Linux: Systemd Service

**Function:** `setup_snapshot_daemon_systemd_unit_for_nix_profile()`

**Location:** `install/lib/common.sh`

**Behavior:**

1. Detect OS (early return if not Linux)
2. Locate daemon binary (`$store_path/bin/ah-fs-snapshots-daemon` or `which ah-fs-snapshots-daemon`)
3. Generate systemd unit file
4. Copy to `/etc/systemd/system/ah-fs-snapshots-daemon.service`
5. Run `systemctl daemon-reload`
6. Print instructions: `systemctl enable --now ah-fs-snapshots-daemon`

**Result:** Daemon ready for use, user can enable/start with systemctl.

### macOS: LaunchDaemon

**Function:** `setup_snapshot_daemon_launchd_for_macos()`

**Location:** `install/lib/common.sh`

**Behavior:**

1. Detect OS (early return if not macOS)
2. Locate daemon binary (`$store_path/bin/ah-fs-snapshots-daemon` or `which ah-fs-snapshots-daemon`)
3. Run `sudo "$daemon_bin" install` (delegates to daemon's built-in install subcommand)
4. Wait for socket verification (handled by daemon install command)
5. On success: Print "✓ Daemon installed successfully"
6. On failure: Print warning with manual install instructions

**Result:** Daemon installed and running immediately after install script completes.

### Integration with GUI

The Electron GUI wizard checks daemon status on first launch:

```typescript
const daemonStatus = await fetch('/api/onboard/daemon-status').then(r => r.json());

if (daemonStatus.installed && daemonStatus.running) {
  // Skip daemon installation step
  // Show brief notification: "✓ Daemon configured by install script"
} else {
  // Show daemon installation step
}
```

**User Experience:**

- **Install script user**: Single `sudo` prompt during installation → Daemon ready → GUI skips daemon step
- **Manual DMG user**: No install script → GUI prompts for daemon installation

---

## Credential Management Integration

### Overview

Onboarding integrates with Agent Harbor's credential management system (see [Credentials-Management.md](Credentials-Management.md)) to:

1. Import existing credentials from system locations
2. Avoid re-authentication when credentials already exist
3. Provide seamless onboarding for users switching from standalone agents

### Import Sources

| Agent       | System Location                                     | Command                        |
| ----------- | --------------------------------------------------- | ------------------------------ |
| Codex       | `$CODEX_HOME/auth.json` or `~/.codex/auth.json`     | `ah credentials import codex`  |
| Claude Code | macOS Keychain (`claude.ai`) or `~/.config/claude/` | `ah credentials import claude` |
| Cursor      | Application SQLite database in app data directory   | `ah credentials import cursor` |
| Gemini CLI  | `~/.gemini/google_accounts.json` and OAuth files    | `ah credentials import gemini` |

### Onboarding Workflow

#### TUI Onboarding

After agent selection, for each unauthenticated agent:

```text
╭─ Agent: claude-code ─────────────────────────────────╮
│                                                      │
│  Claude Code requires authentication.               │
│                                                      │
│  Options:                                            │
│    1. Import existing credentials from system       │
│    2. Authenticate now (opens browser)              │
│    3. Skip for now (configure later)                │
│                                                      │
│  Enter choice [1-3]: _                               │
╰──────────────────────────────────────────────────────╯
```

**Option 1 behavior:**

```bash
# Internally runs:
ah credentials import claude-code default

# On success: Marks agent as authenticated, proceeds
# On failure: Offers option 2 or 3
```

**Option 2 behavior:**

```bash
# Internally runs:
ah credentials reauth claude-code-default --method web --browser-profile default

# On success: Extracts native subscription credentials, imports them into AH storage, proceeds
# On timeout/failure: Keeps the agent unauthenticated and offers retry or skip
```

Provider web re-auth is required during onboarding because subscription-limit recovery depends on
the native subscription credential path. API keys can be imported or added later, but onboarding
must not steer users toward metered API-key setup when they intend to use Codex ChatGPT, Claude.ai,
Cursor, or Gemini subscription entitlements.

#### GUI Onboarding

In Agent Setup step, each unauthenticated agent shows:

- **Import Credentials** button (if system credentials detected)
- **Authenticate** button (if no system credentials)

**Import flow:**

1. User clicks "Import Credentials"
2. Call `POST /api/onboard/import-credentials` with `{ "agent": "claude-code", "account_name": "default" }`
3. Backend delegates to `ah credentials import claude-code default`
4. On success:
   - Update UI: Show "Authenticated ✓"
   - Mark agent as authenticated in state
5. On failure:
   - Show error dialog: "Could not import credentials. Authenticate manually?"
   - Offer "Authenticate Now" or "Skip"

**Authenticate flow:**

1. User clicks "Authenticate".
2. UI chooses or creates an Agent Browser Profile for the account being authenticated.
3. Call `POST /api/onboard/reauth-provider` with `{ "agent": "...", "account_name": "...",
"browser_profile": "...", "timeout_seconds": 1800 }`.
4. Backend delegates to `ah credentials reauth <account> --method web --browser-profile
<profile>`.
5. Electron opens a provider-auth `BrowserWindow` bound to the requested profile/session if user
   interaction is required.
6. On success, re-query `GET /api/onboard/agents` and mark the agent authenticated.

### Benefits

- **Zero-friction onboarding**: Users with existing agent installs don't re-authenticate
- **Unified credential storage**: All credentials in Agent Harbor's registry
- **Cross-platform**: Works on macOS (Keychain) and Linux (config files)

---

## Testing Strategy

### TUI Onboarding Tests

**Unit Tests** (`crates/ah-core/src/onboard.rs`):

- `test_detect_multiplexers_returns_expected_format`
- `test_detect_agents_with_authentication_check`
- `test_persist_selections_writes_config_file`
- `test_config_roundtrip_idempotent`

**Integration Tests** (`tests/integration/cli_onboard_test.rs`):

- `test_onboard_wizard_completes_without_crash`
- `test_onboard_with_no_multiplexers_fails_gracefully`
- `test_onboard_with_no_agents_fails_gracefully`
- `test_onboard_config_persistence`
- `e2e_onboard_sign_in_enrolls_machine` — drives the wizard against a **real**
  `ah server` and a real daemon (only the LLM is mocked), completes the device
  flow, and asserts the machine appears in `GET /api/v1/executors` without any
  `ah enroll` invocation anywhere in the test
- `e2e_onboard_default_modes_take_effect` — asserts that after a default-path
  run the login registration exists and points at the current binary, that the
  machine accepts remote tasks (it appears in `GET /api/v1/executors`), and
  that no step requested elevation
- `e2e_onboard_skip_sign_in_stays_local` — asserts a skipped sign-in leaves a
  fully working local install with no enrollment rows and no network calls, and
  that the "start tasks from anywhere" checkbox renders disabled with
  "Sign in to enable" rather than being hidden
- `e2e_onboard_both_modes_off_still_works` — asserts that declining both
  checkboxes leaves every local feature working through on-demand spawn

**Manual Testing:**

1. Fresh install on Linux/macOS
2. Run `ah onboard`
3. Verify wizard completes
4. Check `~/.config/agent-harbor/config.toml` written correctly
5. Re-run `ah onboard` → Verify defaults pre-selected

### GUI Onboarding Tests

**Unit Tests** (TypeScript):

- `wizard-state.test.ts` - State transitions, persistence
- `wizard-api-client.test.ts` - API client calls, error handling

**Integration Tests** (Playwright E2E):

- `test_wizard_flow_macos_fresh_install`
  - Launch app → Wizard opens automatically
  - Navigate through all steps
  - Verify daemon installation dialog
  - Verify FSKit activation polling
  - Complete agent setup
  - Check config file written
- `test_wizard_skip_completed_steps`
  - Pre-install daemon manually
  - Launch wizard → Daemon step skipped
  - Verify step numbering adjusted
- `test_wizard_resume_after_restart`
  - Start wizard, complete daemon step
  - Close app
  - Reopen → Wizard resumes at FSKit step

**Mock Backend Tests:**

- Mock REST API responses (`/api/onboard/*`)
- Test UI rendering for various agent states (installed, authenticated, missing)
- Test error handling (network failure, timeout, invalid response)

**Manual Testing:**

1. Fresh install via DMG on macOS
2. Complete wizard → Verify daemon + FSKit + agents configured
3. Re-run wizard from Settings → Verify current config pre-populated
4. Test "Not Now" on daemon step → Verify wizard doesn't prompt again

### Install Script Tests

**Automated Tests** (`scripts/test-install-nix.sh`):

- `test_install_creates_daemon_unit_linux`
  - Run install script on Linux container
  - Verify systemd unit created at `/etc/systemd/system/ah-fs-snapshots-daemon.service`
- `test_install_invokes_daemon_install_macos`
  - Run install script on macOS (with mock sudo)
  - Verify `ah-fs-snapshots-daemon install` called
- `test_daemon_running_after_install`
  - Run install script
  - Check daemon process running
  - Verify socket exists

**Manual Testing:**

1. Fresh macOS VM
2. Run `curl -fsSL https://install.agent-harbor.com | bash`
3. Verify daemon installed during script execution
4. Launch Electron app → Verify wizard skips daemon step

---

## Configuration File Format

Onboarding persists selections to `~/.config/agent-harbor/config.toml`:

```toml
[general]
# Terminal multiplexer (TUI only, null for GUI users)
multiplexer = "tmux"

# Selected AI coding agents
agents = ["codex", "claude-code", "copilot"]

# Central control plane this machine connects to. Set by onboarding / `ah login`
# only when it was previously unset; never silently overwritten.
remote-server = "https://agent-harbor.com"

[daemon]
# "Start Agent Harbor automatically when this computer starts." Records the
# user's intent; the platform supervisor's own login registration is the source
# of truth for whether it is in effect (`ah server autostart status`).
autostart = true

# "Let me start tasks on this computer from anywhere." When true and a platform
# session exists, the daemon keeps an automatic executor enrollment live so work
# can be placed here (`ah server remote-tasks status`).
accept-remote-tasks = true

[onboarding]
# Metadata for tracking onboarding completion
completed = true
completed_at = "2026-03-11T10:35:00Z"
version = "0.1.0"
```

**Field Descriptions:**

- `multiplexer`: String (`"tmux"`, `"zellij"`, `"screen"`) or null for GUI users
- `agents`: Array of agent names (strings)
- `remote-server`: String — central control plane URL; see [Configuration.md](Configuration.md)
- `daemon.autostart`: Boolean — whether Agent Harbor starts with the computer
- `daemon.accept-remote-tasks`: Boolean — whether work may be placed on this computer
- `onboarding.completed`: Boolean flag (prevents re-prompting)
- `onboarding.completed_at`: ISO 8601 timestamp
- `onboarding.version`: Config schema version (for future migrations)

---

## UX Design Principles

### 1. **Progressive Disclosure**

Don't overwhelm users with all options at once:

- TUI: Two clear steps (multiplexer, agents)
- GUI: Guided flow with distinct screens for each concern

### 2. **Smart Defaults**

Reduce cognitive load:

- Pre-select authenticated agents
- Pre-select most popular multiplexer if multiple installed
- Re-running wizard: Use current config as defaults

### 3. **Actionable Errors**

Every error provides next steps:

```text
❌ No multiplexer found
→ Install tmux: brew install tmux
→ Then run: ah onboard
```

### 4. **Platform Awareness**

Respect platform conventions:

- macOS: Use native authentication dialogs (osascript)
- Linux: Use systemd for daemon management
- Terminology: "LaunchDaemon" on macOS, "systemd service" on Linux

### 5. **Resumability**

Respect user's time:

- Save progress automatically
- Allow wizard to be closed and resumed
- Don't force re-completion if interrupted

### 6. **Skippability**

Don't block progress unnecessarily:

- Daemon installation: Can skip on first launch (prompt again later)
- FSKit activation: Can skip (limits functionality but doesn't block)
- Authentication: Can skip per agent (configure later)

### 7. **Consistency**

Same backend logic, different presentation:

- TUI and GUI use identical detection routines
- Same configuration file format
- Same credential import mechanism

---

## Future Enhancements

### Planned Improvements

1. **Web-Based Onboarding** (remote sessions)
   - Browser-based wizard for cloud deployments
   - Uses same REST API backend
   - No Electron dependency

2. **Organization Presets**
   - Pre-configured agent selections for teams
   - Downloadable JSON preset files
   - `ah onboard --preset=company.json`

3. **Automatic Agent Detection Improvements**
   - Detect more agents (Tabnine, Codeium, Amazon Q)
   - Detect agent versions
   - Warn about outdated agents

4. **Credential Sync**
   - Sync credentials across machines (encrypted cloud storage)
   - Team credential sharing (with access control)

5. **Telemetry** (opt-in)
   - Track onboarding completion rates
   - Identify common failure points
   - Improve wizard based on data

### Open Questions

- Should wizard offer to install missing agents? (e.g., `brew install codex`)
- Should daemon installation be mandatory or optional?
- Should wizard support offline mode (no REST API calls)?

---

## References

- [CLI.md](CLI.md) - `ah onboard` command specification
- [Credentials-Management.md](Credentials-Management.md) - Credential import details
- [Packaging.md](Packaging.md) - Installation methods and packaging
- [Packaging.plan.org](../milestones/Packaging.plan.org) - Implementation milestones (M27-M30)
