<!-- cspell:ignore imlementation osascript fskit LaunchDaemon LaunchAgent zellij ratatui reauth utoipa -->

# User Onboarding

**Status:** Specification
**Audience:** Developers, Product
**Related Specs:** [CLI.md](CLI.md), [Credentials-Management.md](Credentials-Management.md), [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md), [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md), [Packaging.md](Packaging.md)
**Milestones:** [2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org](../milestones/2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org)

---

## Overview

On first use — when a user launches `ah` (or `ah tui` / `ah webui`) in an interactive terminal or opens the Agent Harbor Desktop App without a completed onboarding record (`[onboarding].completed = true` in `~/.config/agent-harbor/config.toml`) — Agent Harbor **automatically launches the onboarding wizard** before entering the main workspace interface.

User onboarding configures Agent Harbor for first-time use with a **login-first, vault-synced** flow:

1. **Connecting the machine to Agent Harbor (Sign In & Account Sync)** — signing in (or creating an
   account) as one of the very first options so this machine joins the user's fleet, becomes
   reachable from the central WebUI, and **immediately synchronizes the user's existing account data
   and E2E-encrypted credential vault** ([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md),
   [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md))
2. **Choosing how Agent Harbor runs on this computer** — two checkboxes, both
   on by default: whether it starts with the computer, and whether work can be
   sent to it from anywhere
3. **Detecting available tools and configuring platform-specific components** (terminal multiplexers
   in TUI; snapshot daemon and FSKit extension on macOS in GUI)
4. **Setting up agent authentication and credentials** — inspecting the freshly synced credential
   vault and local registry (`accounts.toml`) and **automatically skipping credential import** for
   any coding agent whose credentials were already imported and synced from the user's account
5. **Migrating browser credentials (AI service cookies) to the agent browser profile** — inspecting
   synced browser sessions (`BrowserProfileVaultPayload` / `SessionBundle`) and **automatically
   skipping** AI services or browser profiles whose cookies were already imported and synced (or
   skipping this step entirely when all detected local AI service sessions are already present in
   the synced vault)
6. **Persisting user preferences and completion metadata** (`[onboarding].completed = true`,
   `completed_at`, `version`) to the configuration file and sealing any newly imported local
   credentials into the vault

The GUI wizard, and the hosted app's shorter first run, also ask for the
**theme** right after sign-in, once per account: the choice is an account
preference that every surface then shows
([Themes.md THM-8, THM-9](Design-System/Themes.md#thm-8-the-theme-is-an-account-preference)).
The TUI wizard has no theme step (THM-8j).

☐ Planned (approved 2026-11-03 by Zahary Karadjov): a required step before the
completion metadata is written names the Manager, then optionally sets up voice
(the say-it check, voice enrollment and the always-on offer). See
[Manager Name and Voice Setup](#manager-name-and-voice-setup).

Steps 1 and 2 replace what used to be an explicit executor-enrollment ceremony, and placing them
**before** tool and credential setup ensures that signing in on a second workstation (or after a
reinstall) immediately pulls the user's existing coding-agent credentials and browser sessions from
the E2E-encrypted vault. There is no "enroll this machine" step in onboarding and no bootstrap token
to paste: once the user is signed in, the running daemon enrolls the host automatically and the
onboarding wizard materializes the user's synced credentials into the local registry.

Note what step 2 is **not**: it does not install anything. Service artifacts are
laid down by the installer and the OS package with the privileges that step
already has ([Packaging.md](Packaging.md)); the wizard activates _modes_ of
already-installed software, which is why neither checkbox costs a password
prompt. See
[Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)
and [Auto-Daemonization.md](Auto-Daemonization.md) §_Automatic fleet
enrollment_ and §_Resident modes_.

Agent Harbor provides two onboarding experiences:

- **TUI Onboarding** (`ah onboard`, or automatic on first interactive `ah` / `ah tui` run): Terminal-based interactive wizard for CLI users
- **GUI Onboarding**: Graphical multi-step wizard for Electron Desktop App and local WebUI users, launched automatically on first run

Both experiences share the same backend logic in `ah-core` and differ only in presentation and platform-specific requirements.

---

## Automatic First-Use Trigger (CLI & Desktop App)

### First-Use Detection Rule

Onboarding completion is tracked in the resolved user configuration file
(`~/.config/agent-harbor/config.toml`, honoring `user-config-location` per
[Configuration.md](Configuration.md)):

```toml
[onboarding]
completed = true
completed_at = "2026-10-22T10:35:00Z"
version = "0.1.0"
```

`ah_core::onboard::is_onboarding_completed()` returns `true` when `[onboarding].completed == true`
in the user configuration file. For backwards compatibility with configurations written before the
`[onboarding]` table was persisted, if `[general].agents` is non-empty and `[onboarding].completed`
is absent, the configuration is treated as already onboarded unless the user explicitly invokes
`ah onboard`.

Only the wizard's final save (`ah onboard` completing, which persists the selections together with
the record) and `POST /api/onboard/complete` record completion. `POST /api/onboard/select-tools`
saves selections mid-wizard without recording completion, so a wizard abandoned after that save is
offered again on the next launch. Such a save writes `[onboarding].completed = false` when the file
has no completion record and was not already onboarded: otherwise the backwards-compatibility rule
above would read the agents it just wrote as a finished run. A save never changes a record that is
already present.

### Automatic CLI Trigger

When a user invokes `ah` with an interactive user-facing entrypoint:

- `ah` (no subcommand — default `tui` or `webui` entrypoint),
- `ah tui` (without a subcommand), or
- `ah webui`,

and **all** of the following hold:

1. `is_onboarding_completed()` is `false`,
2. `stdin` and `stdout` are interactive terminals (`std::io::IsTerminal`),
3. `--non-interactive` and `--json` are **not** passed, and
4. `AH_SKIP_ONBOARDING` is not set to a truthy value (`1` or `true`),

`ah` **automatically runs the onboarding wizard** (`OnboardArgs.run(&config_result).await`) before
starting the TUI or WebUI. Once the wizard completes and persists the new configuration, `ah`
reloads `ConfigResult` from disk and seamlessly enters the requested TUI or WebUI session without
requiring the user to re-run `ah`. If the user cancels the onboarding wizard (`Esc` / `Ctrl-C`),
`ah` exits cleanly without launching an unconfigured TUI.

> **Non-interactive and automation safety:** Direct subcommands (`ah agent start`, `ah task`,
> `ah server`, `ah daemon`, `ah config`, `ah lint`, `ah credentials`, etc.) and any invocation with
> `--non-interactive`, `--json`, or non-TTY stdio **never** auto-trigger the interactive onboarding
> wizard, ensuring scripts, CI harnesses, and remote daemon spawns never hang waiting for terminal
> input. The `ah tui` subcommands (`ah tui dashboard`, `ah tui acp-client`) are direct subcommands
> too: Agent Harbor runs them inside multiplexer panes (an agent launch spawns `ah tui acp-client`),
> where a wizard would stand in front of the dashboard or agent the user started.

### Automatic Desktop App & WebUI Trigger

When the Electron Desktop App launches (or the local WebUI initializes), it queries
`GET /api/onboard/status`. When `onboarding_completed` is `false`, the app automatically presents
the GUI onboarding wizard before opening the main workspace view.

The WebUI's part of first-run onboarding is the theme step, the page
`/welcome` (`webui/app/src/routes/welcome.tsx`,
[Themes.md THM-9](Design-System/Themes.md#thm-9-the-theme-step-of-first-run-onboarding)):
`OnboardingThemeStep` with one "Continue" that writes the choice to the
account and goes to `?next=` (a path of this app; `/` otherwise). It goes
straight to `next` when the account already has a theme (THM-9d).

- **Hosted app (agent-harbor.com).** Its first run is the subset of onboarding
  that needs no machine: sign-up and email verification (the platform's
  auth pages), the organization wizard at `/onboarding` (Create
  Organization, Choose Plan, Invite Team), then the theme step: the
  organization wizard finishes at `/welcome?next=/portal`
  (`ONBOARDING_SUCCESS_PATH`). None of the machine steps (Run Modes, System
  Setup, FSKit, Agent Setup, Browser Migration, Manager voice) is offered
  on the web; they belong to the Desktop App or `ah onboard` on the machine.
  A user who first chose a theme in the Desktop App is not asked again
  (THM-9d).
- **Local WebUI (`ah webui`).** ☐ Planned: on an interactive first run `ah webui`
  runs the TUI wizard before it starts the WebUI (§_Automatic CLI Trigger_),
  and that wizard has no theme step; when it completes, `ah webui` opens the
  browser at `/welcome?next=/` instead of `/` (`crates/ah-cli`, not built).
  Until then a local user picks the theme from the menu or Settings, and
  the choice is shared with the Desktop App on the same machine through the
  local hub's preferences (THM-8a).

---

## Architecture: Shared Backend

### Design Principle

Onboarding logic is centralized in `ah-core` and exposed via:

1. **Public Rust API**: Direct function calls for CLI (in-process)
2. **REST API**: HTTP endpoints for Electron GUI (out-of-process)

This architecture provides:

- **Consistency**: Same detection logic, same vault-sync materialization, same configuration format
- **Testability**: Test backend once, not each frontend
- **Maintainability**: Single source of truth for tool detection, credential skip detection, and config persistence
- **Reusability**: Future frontends (web UI, mobile) use same backend

### Shared Components

Located in `crates/ah-core/src/onboard.rs`:

#### Detection & Sync Functions

```rust
/// Check whether onboarding has already been completed in the user configuration
pub fn is_onboarding_completed() -> bool;

/// Detect installed terminal multiplexers (tmux, zellij, screen)
pub fn detect_multiplexers() -> Result<Vec<MultiplexerInfo>>;

/// Detect installed AI coding agents with authentication and vault-sync status,
/// checking both the Agent Harbor credential registry (`accounts.toml` + `keys/`)
/// and system credential locations
pub fn detect_agents() -> Result<Vec<AgentInfo>>;

/// Discover browser profiles with active AI service sessions, marking services
/// whose cookies are already present in synced Agent Harbor browser profiles
pub fn detect_browser_profiles() -> Vec<DetectedBrowserProfile>;

/// Migrate cookies from a browser profile to the agent browser profile, skipping
/// services already satisfied by vault-synced browser profiles unless forced
pub fn migrate_browser_cookies(source: &Path) -> Result<BrowserMigrationResult>;

/// Check macOS LaunchDaemon installation status (macOS only)
pub fn detect_daemon_status() -> Result<DaemonStatus>;

/// Report whether a platform session exists, what fleet it connects to, and
/// what credentials/browser sessions were synchronized from the user's vault
pub fn detect_platform_connection() -> Result<PlatformConnectionStatus>;

/// Synchronize the user's E2E-encrypted credential vault immediately after login,
/// materializing synced agent credentials into `accounts.toml` and synced browser
/// sessions into managed browser profiles, then returning a summary of synced items
pub async fn sync_account_vault_after_sign_in() -> Result<VaultSyncSummary>;

/// Report the state and availability of every user-facing resident mode
pub fn detect_modes() -> Result<ResidentModes>;

/// Activate or deactivate one resident mode (never elevates)
pub fn set_mode(mode: ResidentMode, enabled: bool) -> Result<ResidentModes>;

/// Check FSKit extension activation status (macOS only)
pub fn detect_fskit_extension() -> Result<FskitStatus>;
```

#### Configuration Functions

```rust
/// Persist user selections and `[onboarding].completed = true` metadata to config file
pub fn persist_selections(config: OnboardingConfig) -> Result<()>;

/// Mark onboarding as completed in the user configuration file
pub fn mark_onboarding_completed() -> Result<String>;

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

/// How an agent's authentication state was satisfied or can be satisfied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialSource {
    /// Credential was already imported and synced from the user's E2E vault (`accounts.toml`).
    /// Onboarding automatically pre-selects the agent and skips importing local credentials.
    VaultSynced,
    /// Credential is already present in the local Agent Harbor registry (`accounts.toml`).
    /// Onboarding automatically pre-selects the agent and skips importing local credentials.
    LocalRegistry,
    /// Not yet in Agent Harbor's registry, but importable from a local system path
    /// (e.g. `~/.codex/auth.json`, `~/.claude/.credentials.json`).
    SystemImportable,
    /// No credential found locally or in the vault; requires provider web re-auth or import.
    None,
}

pub struct AgentInfo {
    pub name: String,                        // "codex", "claude-code", etc.
    pub installed: bool,                     // Binary found on system
    pub authenticated: bool,                 // Valid credentials available (vault, registry, or system)
    pub already_synced: bool,                // True when satisfied by VaultSynced / LocalRegistry
    pub credential_source: CredentialSource, // Provenance of credentials for smart-skipping
    pub config_path: Option<PathBuf>,        // Where system/registry credentials are stored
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
    pub completed: bool,              // Marks `[onboarding].completed = true`
}

pub struct PlatformConnectionStatus {
    pub signed_in: bool,              // A platform session exists
    pub server: String,               // Resolved server URL (default: agent-harbor.com)
    pub account: Option<String>,      // Display name / email of the signed-in user
    pub device_name: String,          // Human-readable name this machine advertises
    pub enrollment: EnrollmentSummary,
    pub vault_sync: Option<VaultSyncSummary>, // Populated after login vault synchronization
}

pub struct VaultSyncSummary {
    pub synced: bool,                        // Whether vault pull + materialization succeeded
    pub synced_agents: Vec<String>,          // Agent IDs materialized from vault (e.g. ["claude-code", "codex"])
    pub synced_browser_profiles: Vec<String>,// Managed browser profile names materialized from vault
    pub synced_services: Vec<String>,        // AI services with active cookies in synced browser profiles
    pub error: Option<String>,               // Non-fatal warning if vault is locked or unreachable
}

pub struct EnrollmentSummary {
    pub state: String,                // "connected" | "connecting" | "offline" | "denied" | "none"
    pub executor_id: Option<String>,  // Assigned by the server once enrolled
    pub fleet_size: Option<u32>,      // Machines currently in the user's fleet
    pub error: Option<String>,        // Populated when state is "denied" / "offline"
}

/// The modes a user may switch on this computer. Onboarding asks about the
/// first two in the run-modes step and about `AlwaysOnVoice` in the Manager
/// name and voice step; `QuickLaunchShortcuts` is reachable from settings and
/// the Tier-1 launcher.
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
    /// `AlwaysOnVoice` only: this computer has no background process to host
    /// the microphone listener. Rendered "Needs the Agent Harbor desktop app".
    ListenerNotInstalled,
    /// `AlwaysOnVoice` only: no workspace has a Manager name yet
    /// (`voice.desktop.leader` resolves to nothing), so there is no name to
    /// listen for. Rendered "Name your Manager first". Choosing the disabled
    /// control opens the Manager name step instead of switching the mode
    /// (MN-Q14, decided 2026-11-04 by Zahary Karadjov).
    NoManagerName,
}

pub struct DetectedBrowserProfile {
    pub browser_name: String,          // "Google Chrome", "Firefox"
    pub profile_name: String,          // "Default", "Profile 1"
    pub profile_path: PathBuf,         // Absolute path to profile dir
    pub services: Vec<ServiceCookieStatus>,  // AI services with cookies
}

pub struct ServiceCookieStatus {
    pub service: String,               // "ChatGPT", "Claude", "Gemini", "Grok"
    pub has_cookies: bool,             // Active session cookies found in local browser
    pub already_synced: bool,          // True if already present in synced AH browser profile
}

pub struct BrowserMigrationResult {
    pub source: String,                // Source profile display name
    pub cookies_written: usize,        // Cookies successfully migrated
    pub cookies_skipped: usize,        // Cookies already present (including vault-synced)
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
  "platformConnection": {
    "signedIn": true,
    "server": "https://agent-harbor.com",
    "account": "alice@example.com",
    "deviceName": "alice-mbp",
    "enrollment": {
      "state": "connected",
      "executorId": "byo-9f2c…-alice-mbp",
      "fleetSize": 4
    },
    "vaultSync": {
      "synced": true,
      "syncedAgents": ["codex"],
      "syncedBrowserProfiles": ["default"],
      "syncedServices": ["ChatGPT", "Claude"]
    }
  },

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
      "already_synced": true,
      "credential_source": "vault-synced",
      "config_path": "/Users/alice/.config/agent-harbor/credentials/keys/default/codex.json"
    },
    {
      "name": "claude-code",
      "installed": true,
      "authenticated": false,
      "already_synced": false,
      "credential_source": "system-importable",
      "config_path": "/Users/alice/.claude/.credentials.json"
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

| Method | Endpoint                          | Description                                                       |
| ------ | --------------------------------- | ----------------------------------------------------------------- |
| POST   | `/api/onboard/sign-in`            | Start a platform login (device or browser flow)                   |
| GET    | `/api/onboard/sign-in/status`     | Poll the in-flight login + resulting enrollment + vault sync      |
| POST   | `/api/onboard/modes`              | Activate/deactivate resident modes (never elevates)               |
| POST   | `/api/onboard/system-setup`       | Install daemon and/or create CLI symlink (macOS)                  |
| POST   | `/api/onboard/select-tools`       | Persist multiplexer and agent selections                          |
| POST   | `/api/onboard/import-credentials` | Import credentials from system locations (and seal into vault)    |
| POST   | `/api/onboard/reauth-provider`    | Start provider web re-auth for a credential (and seal into vault) |
| GET    | `/api/onboard/browser-profiles`   | Discover browser profiles with unsynced AI service cookies        |
| POST   | `/api/onboard/migrate-cookies`    | Migrate browser cookies to agent profile (and seal into vault)    |
| POST   | `/api/onboard/complete`           | Mark onboarding as completed in `config.toml`                     |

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
// Response (once sign-in completes, immediately pulls vault + refreshes detection).
// The same camelCase connection block as `platformConnection` in GET /api/onboard/status:
{
  "signedIn": true,
  "account": "alice@example.com",
  "enrollment": {
    "state": "connected",
    "executorId": "byo-9f2c…-alice-mbp",
    "fleetSize": 4
  },
  "vaultSync": {
    "synced": true,
    "syncedAgents": ["codex", "claude-code"],
    "syncedBrowserProfiles": ["default"],
    "syncedServices": ["ChatGPT", "Claude"]
    // "error": "…" — present when the pull was incomplete (vault locked,
    // relay unreachable, awaiting approval on another device); never fatal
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

`POST /api/onboard/sign-in` does **not** carry a manual enrollment ceremony of its own.
Signing in is sufficient: the daemon's fleet reconciliation notices the new
platform session and enrolls the host, and the onboarding backend immediately
executes a vault pull (`VaultSyncClient::sync_once(..., SyncDirection::Pull)`) and
materializes synced credentials (`vault_bridge::materialize_into_registry`) and
synced browser profiles (`vault_bridge::materialize_browser_profiles_from_vault`).
`sign-in/status` reports both the fleet enrollment state and the `vaultSync`
summary (`VaultSyncSummary`, absent until the pull after sign-in has finished)
so subsequent onboarding steps skip importing credentials that were already
synced from the user's account.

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
        { "service": "ChatGPT", "has_cookies": true, "already_synced": true },
        { "service": "Claude", "has_cookies": true, "already_synced": true },
        { "service": "Gemini", "has_cookies": true, "already_synced": false },
        { "service": "Grok", "has_cookies": false, "already_synced": false }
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
      "cookies_written": 4,
      "cookies_skipped": 8,
      "warnings": []
    }
  ]
}

// POST /api/onboard/complete
// Request (optional; omitting body or `session_import` defaults to "Import all"):
{
  "session_import": {
    "enabled": true,
    "agents": ["claude-code", "codex", "cursor", "opencode", "antigravity", "gemini", "copilot", "copilot-chat", "windsurf", "zed", "goose", "grok", "qwen", "muse", "zcode", "minimax-code"]
  }
}
// Response:
{
  "success": true,
  "onboarding_completed_at": "2026-10-22T10:35:00Z",
  "session_import": {
    "enabled": true,
    "triggered": true,
    "in_progress": false,
    "imported": 12,
    "skipped": 0,
    "failed": 0,
    "agents": ["claude-code", "codex", "cursor", "opencode", "antigravity", "gemini", "copilot", "copilot-chat", "windsurf", "zed", "goose", "grok", "qwen", "muse", "zcode", "minimax-code"]
  }
}
```

---

## TUI Onboarding (`ah onboard`)

### Command Specification

```bash
ah onboard
```

**Purpose:** Configure Agent Harbor for first-time use (or reconfiguration) via interactive
terminal wizard. Also invoked automatically on first interactive launch of `ah`, `ah tui`, or
`ah webui` when `[onboarding].completed` is not yet set in `config.toml`.

**Requirements:**

- Terminal with UTF-8 support
- At least one terminal multiplexer installed (`tmux`, `zellij`, `screen`)
- At least one AI coding agent installed (`claude-code`, `codex`, `copilot`, `gemini`, `amp`, `opencode`).
  **Note:** Agents do **not** need to be pre-authenticated before `ah onboard` starts, because Step 1
  (Sign In & Vault Sync) pulls the user's existing credentials from their vault and Step 4 (Agent
  Selection) supports importing or authenticating credentials inside the wizard.

### Wizard Implementation

**Technology Stack:**

- `ratatui` Rust crate for terminal UI
- Charm-style bordered modal with rounded corners
- Icon + label format for each field
- Muted colors for values, default colors for labels

**Detection Rules:**

- Reuses `ah health` and `ah-credentials` detection routines
- Re-runs credential and browser-profile detection immediately after Step 1 login + vault sync so
  freshly pulled vault credentials and browser sessions are reflected in Steps 4 and 5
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

#### Step 1: Connect to Agent Harbor & Sync Account Data (Recommended, First Step)

**Display:**

```text
┌─ Onboarding — Step 1/5 (recommended) ───────────────┐
│                                                      │
│  Connect to Agent Harbor                             │
│                                                      │
│  Sign in first to sync your existing account data,   │
│  coding-agent credentials, and browser sessions,     │
│  and to reach this machine from one web dashboard.   │
│                                                      │
│  ❯ Sign in / create an account                       │
│    Use a different server…                           │
│    Skip — stay local-only                            │
│                                                      │
│  ↑/↓ navigate  Enter select  Esc cancel              │
└──────────────────────────────────────────────────────┘
```

**Why Connect is Step 1:**

Placing login as the first step ensures that an existing user setting up a new workstation (or
running `ah` for the first time on an additional fleet host) immediately pulls their existing
account data and E2E-encrypted credential vault (`ah-vault-sync-client`) **before** the wizard asks
about coding-agent credentials or browser cookies. Any credentials or browser sessions already
imported into the user's account are materialized locally right after sign-in and automatically
skipped in Steps 4 and 5.

**Behavior:**

- Defaults to the hosted control plane at `https://agent-harbor.com` (or the configured
  `remote-server` if one is already set). "Use a different server…" prompts for a URL or
  `[servers.<name>]` catalog entry and is how self-hosted and enterprise users point at their own
  deployment.
- "Sign in / create an account" runs the shared `ah login` flow (`crate::login::sign_in`). In the
  TUI alternate screen it uses the OAuth 2.0 Device Authorization Grant (displaying the verification
  URL and user code and polling until approval or timeout, with `Esc` to cancel) or API-key session
  exchange when targeting an OSS single-user server with a configured API key. Account **creation**
  is offered on the platform sign-in page, so the wizard has one door.
- **Immediate Account Data & Vault Sync on Sign-In:**
  Immediately after the platform session is established:
  1. The daemon is poked (`ReconcileFleet`, spawning if absent) so this machine self-enrolls into
     the user's fleet ([Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)).
  2. If a vault exists for the account and is unlocked (via OS keystore, passkey, or passphrase),
     onboarding runs an immediate pull sync (`VaultSyncClient::sync_once(&mut vault, SyncDirection::Pull)`)
     and materializes:
     - Synced CLI coding-agent credentials (`vault_bridge::materialize_into_registry`) into
       `accounts.toml` and `keys/{account}/{agent}.json`.
     - Synced browser profiles and AI service session cookies
       (`vault_bridge::materialize_browser_profiles_from_vault`) into
       `~/.local/share/agent-browser-profiles/`.
  3. Onboarding **re-runs** `detect_agents()` and `detect_browser_profiles()` against the freshly
     materialized state, re-derives the resident modes (the run-modes step was probed while the
     machine was signed out, and `not-signed-in` is the one unavailability reason a sign-in clears,
     so that reason is cleared; platform support, management and policy do not change with a
     sign-in), and recomputes `StepPlan` so Steps 2, 4 and 5 reflect the synced vault. Newly synced
     agents are pre-selected; an agent the user had already deselected stays deselected. The
     connect step keeps its place as Step 1 in the recomputed plan, and is not revisited by
     Backspace once its sign-in has succeeded.
  4. While the pull and the re-detection run, the step shows "✓ Signed in" and "Syncing your
     account's credentials and browser sessions…" rather than the device-grant prompt.
- On success the wizard shows what the user just gained, including synced credentials:

  ```text
  ✓ Signed in as alice@example.com
  ✓ This machine (alice-mbp) joined your fleet — 4 machines connected
  ✓ Synced 2 agent credentials (Claude Code, Codex) and 1 browser profile from your vault
  ```

- If enrollment is refused by tenant policy (`executor.self_enroll` not
  granted), the wizard says so plainly and continues — sign-in and vault sync still succeeded
  and the user can still reach the fleet's other machines; they simply cannot
  contribute this one:

  ```text
  ✓ Signed in as alice@example.com
  ⚠ Your organization does not allow personal machines in the fleet.
    You can still view and attach to sessions on shared executors.
  ✓ Synced 2 agent credentials (Claude Code, Codex) from your vault
  ```

- "Skip — stay local-only" is always available and is not penalized: everything in Agent Harbor
  works local-only. The wizard records the skip (`general.sign-in-skipped = true`) so it does not
  nag on the next run, and the option remains reachable later via `ah login`.

**Config persistence:** The platform session is written to the
credentials store (`{config-dir}/credentials/vault/session.json`, mode 0600) by
the shared login code, and `remote-server` is set in `config.toml` only if it
was previously unset.

#### Step 2: How Agent Harbor Runs on This Computer (Two Checkboxes, Both On)

**Display:**

```text
┌─ Onboarding — Step 2/5 ─────────────────────────────┐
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
privileges that step already had, including the per-user startup service; these
toggles activate _modes_ of already-installed software — the run-at-startup
setting and a data row respectively. The full model, including the mode
onboarding does **not** ask about (quick-launch shortcuts) and always-on voice,
which the [Manager name and voice step](#manager-name-and-voice-setup) offers,
is in
[Auto-Daemonization.md](Auto-Daemonization.md) §_Resident modes_.

**Both are checked by default.** The first because a machine that silently stops
being available whenever the user closes a terminal is a worse default than one
that stays ready, and the cost is a background process the install already
spawns on demand. The second because a fleet the user just signed in to is not
much of a fleet if the machine they are sitting at contributes nothing to it.

**Behavior — "Start Agent Harbor automatically":**

- Confirming with the box checked calls `set_mode(Autostart, true)`
  (`ah server autostart enable`), which sets `daemon.autostart = true`; with
  it unchecked, `set_mode(Autostart, false)` (`ah server autostart disable`)
  sets it to `false`. Either answer leaves the per-user startup service
  (LaunchAgent / `systemd --user` unit / `HKCU\…\Run` entry) registered,
  registering it first through the backends
  `crates/ah-background/src/autostart.rs` already implements where the
  installer did not. The setting decides whether that service starts a daemon
  at login (product-owner decision of 2026-11-04,
  [Auto-Daemonization.md](Auto-Daemonization.md) §_Toggling afterwards_).
  Signing in during Step 1 does not change it.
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
- When the user skipped sign-in (Step 1), the checkbox is shown **disabled**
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
  "QUIC". Those are real and specified, and they belong in `ah login status`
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

Both keys record the user's choice. `autostart` is the run-at-startup setting
the startup service reads at login; `ah server autostart status` reports it
together with the registration the platform supervisor holds. For
`accept-remote-tasks` the live enrollment state is reported by
`ah server remote-tasks status` and `ah login status`.

#### Step 3: Terminal Multiplexer Selection (Mandatory)

**Display:**

The wizard shows available terminal multiplexers in a centered modal with rounded borders.

```text
┌─ Onboarding — Step 3/5 (required) ──────────────────┐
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
│  ↑/↓ navigate  Enter select  Backspace back          │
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
- Enter/Space advances to Step 4
- Backspace returns to Step 2 (or Step 1 if Step 2 was skipped)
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

**Implementation:** `crates/ah-cli/src/onboard/mod.rs` - Precondition check

**Config Persistence:**

Saves to `~/.config/agent-harbor/config.toml`:

```toml
[general]
multiplexer = "zellij"
```

#### Step 4: Agent Selection & Credential Setup (Mandatory, Skips Already-Synced Credentials)

**Display:**

```text
┌─ Onboarding — Step 4/5 (required) ──────────────────┐
│                                                      │
│  Set up your coding agents                           │
│                                                      │
│  Select one or more agents to use with Agent Harbor.│
│  Credentials synced from your vault are ready.       │
│                                                      │
│  ❯ ☑ Claude Code ✓ synced from vault                 │
│    ☑ Codex ✓ synced from vault                       │
│    ☐ Copilot ✓ authenticated (local)                 │
│    ☐ Gemini ✗ not authenticated [i: import / a: auth]│
│                                                      │
│  ↑/↓ navigate  Space toggle  Enter confirm           │
│  Backspace back                                      │
└──────────────────────────────────────────────────────┘
```

**Visual Elements:**

- **Cursor:** ❯ indicates current selection (Cyan, bold)
- **Checkboxes:** ☐ (unselected), ☑ (selected)
- **Selected agents:** Green text, bold
- **Cursor on unselected:** Cyan text, bold
- **Not cursor, not selected:** White text
- **Synced from vault (`CredentialSource::VaultSynced`):** `" ✓ synced from vault"` suffix in Green, **pre-selected by default**
- **Already in local registry (`CredentialSource::LocalRegistry`):** `" ✓ authenticated"` suffix in Green, **pre-selected by default**
- **System credential available (`CredentialSource::SystemImportable`):** `" • local credentials found (press i to import)"` in Cyan/Yellow
- **Not authenticated (`CredentialSource::None`):** `" ✗ not authenticated (press a to authenticate)"` suffix in Yellow, not selectable until authenticated
- **Not installed:** Gray text with `"(not installed)"` suffix, not selectable
- **Version:** Not shown. `detect_agents()` looks for each agent's executable and starts none of them (proposed, approval pending)

**Smart-Skip Behavior for Already-Synced Credentials:**

1. `detect_agents()` checks the Agent Harbor credential registry (`accounts.toml` + `keys/`) first,
   which Step 1's post-login vault sync just populated via `vault_bridge::materialize_into_registry`.
   It reads the registry and the vault sync ledger (`vault/sync-state.toml`) in the credentials
   directory the configuration names (`[credentials] storage-path`, else `$AH_HOME/credentials`,
   else the user configuration directory's `credentials/`; [Configuration.md](Configuration.md)),
   the same directory the sign-in sync and the imports write. `ah onboard` passes its own
   resolution (`detect_agents_in`); the REST status endpoint resolves the discovered system and
   user files.
2. Any installed agent that already has a valid credential in the synced vault (`VaultSynced`) or
   local registry (`LocalRegistry`) is marked `authenticated = true`, `already_synced = true`, and
   **automatically pre-selected**.
3. **No redundant import prompt:** For agents where `already_synced == true`, onboarding **skips**
   importing from `~/.codex/auth.json`, `~/.claude/.credentials.json`, etc., even if those files
   also exist on disk — avoiding duplicate account entries or unnecessary OS Keychain prompts for
   credentials that were already imported and synced.
4. For installed agents that are **not** yet in the synced vault (`already_synced == false`):
   - If local system credentials exist (`CredentialSource::SystemImportable`), the user can import
     them (`i`) or auto-import on toggle; the imported credential is also sealed into the vault
     (`vault_bridge::seal_account_after_store`) so it syncs to the user's other machines.
   - If no local system credentials exist (`CredentialSource::None`), the user can authenticate via
     the provider web flow (`a`) or skip that agent.
5. Multi-select with Space bar (checkboxes); at least one authenticated agent must be selected to
   proceed. The cursor rests on every installed agent, including one that is not authenticated yet
   (so `a` can reach it), and skips agents that are not installed; Space toggles only selectable
   agents.
6. Backspace returns to Step 3.
7. `i` and `a` act on the agent under the cursor, with the account name `default`. Pressing either
   on an agent with `already_synced == true` starts nothing and says the agent is already synced
   (or already held); `i` on an agent without local system credentials says so and points at `a`.
   While an import or provider authentication runs, the wizard **releases the terminal** (leaves
   the alternate screen and raw mode) and takes it back afterwards: both run the `ah credentials`
   code, which may print its report, ask for the vault passphrase when the vault cannot be unlocked
   without one, or explain the browser window it opened, and none of that can happen inside the
   raw-mode alternate screen. On return the agents are re-detected, an agent that is now selectable
   is selected, and the step shows the outcome (or the error) under the list.

**Authentication Workflow (for Unsynced Agents Only):**

Onboarding never requires users to pre-authenticate agents outside Agent Harbor before running
`ah onboard`. When an installed agent is not already satisfied by Step 1's vault sync, the user can
configure it directly in Step 4:

1. Import from the user's system credential locations (only offered when `already_synced == false`
   and system credentials exist).
2. Re-authenticate through the provider web flow.
3. Skip the agent for now.

If no authenticated agents remain selected after the user skips or fails all authentication options,
confirming Step 4 shows an inline error or, if the user exits without any authenticated agent:

```text
Error: No authenticated coding agent selected.

The following agents are installed but not authenticated:
  • Codex
  • Gemini

Sign in during Step 1 to sync your existing vault credentials, use Import / Authenticate in Step 4, or run:
  ah credentials reauth <account> --method web
```

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs` - `render_agent_step()`, `is_agent_selectable()`

**Config Persistence:**

```toml
[general]
agents = ["codex", "claude-code"]
```

#### Step 5: Browser Credential Migration (Optional, Skips Already-Synced Sessions)

**Display:**

This step is shown **only** when local browser profiles contain active AI service sessions that
have **not** already been imported and synced via the user's vault.

- When Step 1's vault sync materializes managed browser profiles (`default/browser-profile` or
  account-specific profiles) that already hold active cookies for all AI services discovered in
  local browsers, **Step 5 is automatically skipped** and the step counter adjusts dynamically
  (e.g., Steps 1–4 show `1/4`..`4/4`).
- When a local browser profile has a mix of already-synced services and newly discovered unsynced
  services, already-synced services are annotated `(synced ✓)` and skipped during cookie migration,
  while unsynced services remain selectable:

```text
┌─ Onboarding — Step 5/5 (optional) ─────────────────┐
│                                                      │
│  Import browser credentials                          │
│                                                      │
│  Select browser profiles to migrate new AI service   │
│  cookies from (already-synced services are skipped). │
│                                                      │
│  ❯ ☑ Google Chrome / Default  [Gemini]               │
│      (ChatGPT, Claude already synced from vault ✓)   │
│    ☐ Firefox / default-release  [Grok]               │
│                                                      │
│  ↑/↓ navigate  Space toggle  Enter confirm/skip      │
│  Backspace back                                      │
└──────────────────────────────────────────────────────┘
```

**Visual Elements:**

- **Cursor:** ❯ indicates current selection (Cyan, bold)
- **Checkboxes:** ☐ (unselected), ☑ (selected, Green + bold)
- **Browser/Profile name:** White text (Cyan+bold when cursor is on it)
- **Unsynced service tags:** Cyan/White text in brackets showing AI services with new local cookies not yet in the synced vault
- **Already-synced note:** DarkGray/Green note listing services skipped because they are already present in the synced agent browser profile

**Smart-Skip Behavior for Browser Credentials:**

- Scans installed browsers via `discover_browsers()` from `browser-credentials-migration`
- For each profile, reads cookies using `CookieReader` to detect active AI sessions across four AI
  service domain groups:
  - **ChatGPT**: `.chatgpt.com`, `.openai.com`
  - **Claude**: `.claude.ai`
  - **Gemini**: `.google.com`
  - **Grok**: `.x.com`, `.twitter.com`, `.grok.com`
- Compares discovered service domains against the cookies already present in Agent Harbor's managed
  browser profiles (`~/.local/share/agent-browser-profiles/`) materialized by Step 1's vault sync:
  - Any service that already has valid session cookies in the synced agent browser profile sets
    `ServiceCookieStatus { service, has_cookies: true, already_synced: true }`.
  - Only profiles with at least one service where `has_cookies && !already_synced` are shown in
    Step 5.
  - If zero profiles have unsynced services, Step 5 is omitted from `StepPlan` altogether.
- Multi-select with Space bar (checkboxes)
- Enter with no selection skips migration (step is optional)
- Enter with selections migrates only unsynced service cookies to
  `~/.local/share/agent-browser-profiles/default/browsers/chromium/Default/`, seals the updated
  browser profile into the vault (`vault_bridge::seal_browser_profile`), and advances to Completion
- Backspace returns to Step 4

**Migration Process:**

When the user confirms selected profiles:

1. For each selected profile, determine the source browser family (Chromium or Firefox)
2. Create a `CookieReader` for the source profile
3. Create a `ChromiumCookieWriter` for the agent browser profile
4. Call `migrate_cookies()` with the unsynced AI service domains
5. If the user is signed in with an unlocked vault, seal and push the updated browser profile into
   the vault so other machines receive the newly imported cookies too
6. Collect `MigrationReport` results (cookies written, skipped, warnings)
7. Display results on the Completion screen

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs` - `render_browser_step()`, `handle_browser_key()`

**Shared Backend:** `crates/ah-core/src/onboard/detection.rs` - `detect_browser_profiles()`, `migrate_browser_cookies()`

#### Step Numbering

The step plan (`StepPlan`) is computed in the following canonical order and dynamically re-evaluated
after Step 1 (Connect & Vault Sync) completes:

1. **Step 1 (Connect to Agent Harbor & Sync Vault):** Shown unless a platform session already
   exists (or the user previously skipped sign-in on an earlier run).
2. **Step 2 (How Agent Harbor Runs on This Computer):** Shown unless **both** of its checkboxes
   would be unavailable (i.e. autostart is `unsupported` on this platform _and_ the user is not
   signed in). A single unavailable checkbox is rendered in its disabled form with the reason rather
   than silently dropped.
3. **Step 3 (Terminal Multiplexer Selection):** Always shown in TUI onboarding.
4. **Step 4 (Agent Selection & Credential Setup):** Always shown in TUI onboarding (with
   vault-synced agents pre-selected and their local credential import skipped).
5. **Step 5 (Browser Credential Migration):** Shown only when local browser profiles have AI
   service cookies that are **not** already present in the synced agent browser profile.
6. **Step 6 (Manager Name and Voice Setup):** Always shown in TUI onboarding; naming the Manager is
   required ([Manager Name and Voice Setup](#manager-name-and-voice-setup)).

Because Step 1's vault sync can materialize browser profiles that cover all local browser cookies,
`StepPlan` recomputes the remaining step count immediately after Step 1 settles.

#### Completion Screen

After selections are confirmed, the wizard shows a completion screen:

```text
┌─ Onboarding — Complete ──────────────────────────────┐
│                                                      │
│                                                      │
│  You are all set! ✅                                 │
│                                                      │
│                                                      │
│     Agent Harbor Account                             │
│        alice@example.com                             │
│        2 agent credentials & 1 browser profile       │
│        synced from your vault                        │
│                                                      │
│     This Computer                                    │
│        Starts automatically · accepts remote tasks   │
│                                                      │
│     Multiplexer                                      │
│        tmux                                          │
│                                                      │
│     Agents                                           │
│        Claude Code (synced from vault)               │
│        Codex (synced from vault)                     │
│                                                      │
│     Browser Credentials                              │
│        Already synced from vault: ChatGPT, Claude    │
│        No local cookies migrated                     │
│                                                      │
│  Next steps:                                         │
│     Run `ah tui`                                     │
│     Open https://agent-harbor.com to see your fleet  │
│                                                      │
│                                                      │
│  Press any key to exit...                            │
└──────────────────────────────────────────────────────┘
```

The account section appears only on a signed-in machine. When the vault pull after sign-in (or
before the wizard, on a re-run) did not complete, it adds `Vault not fully synced: <reason>`
instead of claiming a sync. The browser section lists the AI services local browsers hold that
the vault already synced, then what was migrated (`N cookies migrated, M skipped`, and any
warnings), or `No local cookies migrated`.

**Post-Wizard Output:**

After exiting the wizard (pressing any key), the following is printed to stdout:

```text

Configuration saved to /Users/name/.config/agent-harbor/config.toml

You are all set! ✅
Next steps: Run `ah tui`
```

When onboarding was triggered automatically on first use of `ah`, `ah tui`, or `ah webui`, exiting
the completion screen immediately launches the requested TUI or WebUI session.

#### Admin-enforced (pinned) values

An administrator may pin a key onboarding writes — `multiplexer`, `agents`,
`daemon.autostart`, `sign-in-skipped` (all under `[general]` or their own
table) or `remote-server` — in a scope below the user's (the system file, a
database org or team layer; [Configuration → Admin-enforced
values](Configuration.md#admin-enforced-values)). The merge would discard a
user value for such a key, so onboarding checks every write against the pins
of the configuration `ah` loads and **does not write** a pinned one. After the
wizard it says so for each, and claims success only for what was saved:

```text

Configuration saved to /Users/name/.config/agent-harbor/config.toml
Not saved: Cannot save 'multiplexer' in user scope: it is enforced by the system scope's pin on 'multiplexer', which a user value cannot override. The admin-enforced value is in effect.

Onboarding is finished, but the settings listed as not saved above were not changed.
Next steps: Run `ah tui`
```

`Configuration saved to …` is printed only for a file that was written (none,
when every answer was pinned), and a write that failed is listed the same way
(`Not saved: could not record …`). `POST /api/onboard/select-tools` refuses a
pinned selection with `409 Conflict` carrying the same message and writes
nothing, since its response cannot report a partial save.

Known gap: the wizard still offers the choice for a pinned key; it does not
yet show the enforced value in its place.

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs` - `render_complete()`

### Re-Running Behavior

Running `ah onboard` after initial configuration exists:

- Reads existing config and pre-selects previous choices
- If already signed in, runs a best-effort vault pull with the stored platform session before
  detection and before entering the wizard, so any credentials added on other machines are
  reflected immediately, and skips Step 1 (Connect). The pull never fails onboarding: a locked
  vault, an unreachable relay, or a pull that does not finish within 30 seconds is recorded in the
  connection's `vault_sync.error`, shown on the completion screen, and the wizard falls back to
  local detection
- Multiplexer: Pre-selected with ◉ indicator
- Agents: Previously selected and vault-synced agents have ☑ checkboxes
- User can change selections freely
- Updates config file and `[onboarding]` completion timestamp on completion

**Implementation:** `crates/ah-cli/src/onboard/wizard.rs` - `WizardState::new()` with defaults

### Error Handling

| Error Condition                            | Behavior                                                                                                      |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------- |
| No multiplexer installed                   | Fail before wizard with install guidance (tmux/zellij/screen) - `mod.rs`                                      |
| No agents installed                        | Fail before wizard with install guidance (list supported agents) - `mod.rs`                                   |
| Zero agents authenticated before Step 1    | **Allowed** — wizard starts at Step 1 (Connect & Vault Sync) so vault sync or Step 4 in-wizard auth can run   |
| Vault sync fails or vault locked on Step 1 | Non-fatal warning shown; sign-in still succeeds and Steps 4–5 fall back to local credential detection/import  |
| User selects zero agents in Step 4         | Show error message in red: "Please select at least one agent (use Space to toggle)"                           |
| User presses Esc/Ctrl-C                    | Cancel wizard, print "Onboarding cancelled." and exit without setting `[onboarding].completed`                |
| User presses Backspace                     | Return to the previous active step in `StepPlan`                                                              |
| Config write fails                         | Show error with config path and manual edit instructions                                                      |
| Terminal too small                         | Wizard still renders but may truncate (ratatui handles gracefully)                                            |
| Non-interactive terminal                   | `ah onboard` requires interactive TTY; automatic first-use trigger is bypassed when stdin/stdout is not a TTY |

---

## GUI Onboarding (Electron Wizard)

### Overview

The Electron GUI wizard provides a graphical onboarding experience for users who install via DMG download or `brew install --cask`. On first launch (`onboarding_completed == false`), it opens automatically and guides the user through signing in and syncing their vault first, configuring resident modes and platform components (daemon, FSKit on macOS), and setting up any remaining unsynced agent or browser credentials.

**Key Differences from TUI:**

- **No terminal multiplexer**: GUI doesn't use TUI dashboard
- **Platform-specific setup**: Daemon and FSKit extension (macOS only)
- **Visual design**: Graphical buttons, progress bars, native dialogs
- **Resumable**: State persisted across app restarts

### Wizard Module Structure

**Location:** `electron-app/src/main/onboarding-wizard/` (main process) and
`electron-app/src/renderer/onboarding/` (renderer). The WebUI's own
`onboarding` route is a different wizard — the commercial organization sign-up
flow — and does not implement this section.

**Files:**

- `wizard-state.ts` - Step management, state persistence (electron-store)
- `step-plan.ts` - The login-first step plan, navigation and "Step X of Y"; the
  one source both the main process and the renderer's header read
- `fleet-steps.ts` - The connect and run-modes decisions
- `vault-sync-steps.ts` - Vault-sync wording, sign-in polling, agent badges and
  pre-selection, browser-session offers
- `wizard-window.ts` - Dedicated wizard window (separate from main window)
- `wizard-api-client.ts` - REST API client for backend calls
- **Renderer components (SolidJS):**
  - `welcome-screen.tsx`
  - `connect-account-screen.tsx` (Sign In + immediate Vault Sync)
  - `theme-screen.tsx` (the WebUI's `OnboardingThemeStep`, [Themes.md THM-9](Design-System/Themes.md#thm-9-the-theme-step-of-first-run-onboarding))
  - `run-modes-screen.tsx` (Autostart + Accept Remote Tasks)
  - `system-setup-screen.tsx` (macOS only - daemon + CLI symlink)
  - `fskit-activation-screen.tsx` (macOS only)
  - `agent-setup-screen.tsx` (skips importing credentials already synced from vault)
  - `browser-migration-screen.tsx` (skips cookies/profiles already synced from vault)
  - `completion-screen.tsx`

### Wizard Flow

The wizard adapts based on platform, login/vault-sync state, and existing configuration:

| Step                        | Platform | Condition                                                                    | Skippable                     |
| --------------------------- | -------- | ---------------------------------------------------------------------------- | ----------------------------- |
| 1. Welcome                  | All      | Always shown                                                                 | No                            |
| 2. Connect Account & Sync   | All      | If no platform session exists and no skip is recorded (see below)            | Yes (recommended)             |
| 3. Theme                    | All      | If the account has no theme yet ([Step 3: Theme](#step-3-theme))             | No (one click keeps `system`) |
| 4. Run Modes                | All      | If either resident-mode control is available                                 | Yes (both default **on**)     |
| 5. System Setup             | macOS    | If daemon not installed OR CLI symlink missing                               | No                            |
| 6. FSKit Activate           | macOS    | If extension not activated                                                   | No                            |
| 7. Agent Setup              | All      | Always shown (pre-selects vault-synced agents, skips their import)           | No                            |
| 8. Browser Cookie Migration | All      | If local browser profiles have AI cookies not yet in synced vault            | Yes (optional)                |
| 9. Manager Name & Voice     | All      | Always shown ([Manager Name and Voice Setup](#manager-name-and-voice-setup)) | No (voice parts optional)     |
| 10. Completion              | All      | Always shown                                                                 | No                            |

Step 9 is not in the wizard yet: [Manager Name and Voice Setup](#manager-name-and-voice-setup)
is planned, and until it is implemented the wizard goes from Step 8 (or the
last step before it that runs) to Completion, and every count below is one
lower.

The connect step is not offered when `GET /api/onboard/status` carries no
`platformConnection` block. The server leaves the block out when it has no
onboarding backend (its sign-in endpoints then refuse) or could not resolve
the connection, rather than report `signedIn: false` for a machine that may
already be signed in; the wizard does not ask what the server cannot tell.

**Progress Indicator:**

Displays "Step X of Y" where Y is calculated dynamically based on platform and skip conditions (and updated after Step 2's vault sync if synced browser sessions make Step 8 unnecessary).

The plan is the wizard's one record of which steps run. Whether Step 2 is asked
is decided once per run, so Step 2 keeps its number after its own sign-in.
When the wizard re-reads the status (after the sign-in, an import or a
migration), only steps still ahead of the current one are re-decided: a step
the user is on or has passed keeps its number. "Back" passes over a Step 2
whose sign-in succeeded, as Backspace does in the TUI.

Example:

- macOS (fresh install, local browser has unsynced cookies): "Step 1 of 10", ..., "Step 10 of 10"
- macOS (user signs in at Step 2 and vault sync already covers all browser cookies, daemon installed by pkg): skips Daemon and Browser Migration → "Step 1 of 8", ..., "Step 8 of 8" (and one fewer when the account already has a theme)
- Linux (user signs in at Step 2, vault sync covers browser cookies): skips macOS steps and Browser Migration → "Step 1 of 7", ..., "Step 7 of 7"

### Advanced Settings (Per-Page, Non-Mandatory)

Every page/step of the graphical onboarding wizard — both the WebUI onboarding
page (`webui/app/src/pages/onboarding/OnboardingPageView.tsx`) and the Electron
Desktop App onboarding wizard (`electron-app/src/renderer/onboarding/app.tsx`) —
exposes a subtle, unobtrusive **"Advanced settings"** button in the top-right
area of the wizard chrome.

- **ONB-ADV-1 (Per-page, non-mandatory trigger — Requested by ZK 2026-12-17):**
  Every page/step of the onboarding wizard renders a subtle, non-mandatory
  **"Advanced settings"** trigger button in the wizard chrome without cluttering
  the primary step flow. Users can step through and complete the entire
  onboarding wizard from start to finish without ever clicking
  **"Advanced settings"**.
- **ONB-ADV-2 (Advanced Settings Dialog & Third-Party Session Import Tree — Requested by ZK 2026-12-17):**
  Clicking **"Advanced settings"** opens a modal dialog containing a
  **tree-organized setting** for importing existing third-party agent sessions:
  - **Root node:** A parent checkbox with an expand/collapse disclosure control
    (`aria-expanded`, `aria-controls`) controlling whether Agent Harbor imports
    existing local sessions from third-party agents, displaying proper tri-state
    (`checked`, `indeterminate` + `aria-checked="mixed"`, `unchecked`) and a
    right-aligned summary badge (`"Import all"`, `"N of M"`, or `"Off"`).
  - **Expandable children:** Expanding the root reveals one child checkbox per
    supported third-party agent discovered/supported by Agent Harbor's real
    session importer (`crates/ah-cli/src/session_import.rs`, `SessionFileAgent`:
    `claude-code`, `codex`, `cursor`, `opencode`, `antigravity`, `gemini`,
    `copilot`, `copilot-chat`, `windsurf`, `zed`, `goose`, `grok`, `qwen`,
    `muse`, `zcode`, `minimax-code`).
  - ☐ Proposed 2026-12-21 (design detail): The dialog renders vertically
    centered on the shared Design System `Modal` frame (`max-h-[85vh]` with
    internal body scrolling on compact viewports), and when
    `GET /api/onboard/status` returns `session_import.supported_agents`, the
    tree hydrates directly from that server-reported catalog.
- **ONB-ADV-3 (Default `"Import all"` state — Requested by ZK 2026-12-17):** The
  default selection is **"Import all"** — root checkbox checked (not
  indeterminate) and every supported third-party agent child checkbox checked.
  ☐ Proposed 2026-12-21 (design detail): the tree starts collapsed.
- **ONB-ADV-4 (Cross-step state persistence — ☐ Proposed 2026-12-21):** Changes
  made inside the Advanced Settings dialog (toggling the root checkbox, toggling
  individual child agents, or clicking **"Reset to Import all"**) persist across
  dialog close/reopen and across all wizard step transitions. A subtle indicator
  dot on the **"Advanced settings"** trigger reflects non-default customization.
- **ONB-ADV-5 (End-to-end import on wizard completion — Requested by ZK 2026-12-17):**
  When onboarding finishes (whether or not Advanced settings was ever opened),
  the wizard posts `{ session_import: { enabled, agents } }` to
  `POST /api/onboard/complete` (omitting the body or `session_import` defaults
  to `"Import all"` on the backend for backwards compatibility). The backend
  persists `[onboarding.session_import]` to `config.toml` and, when enabled with
  a non-empty agent set on a single-user local server, runs the real
  `session_import_upload` pipeline filtered strictly to the selected agents (or
  skips import when disabled or empty), publishing session lifecycle creation
  events so imported third-party sessions appear immediately in
  `WorkspaceSidebar`. **Disclosure:** Imported sessions are copied as-is (only
  git remote URLs are redacted), so tool outputs and environment dumps carrying
  secrets ARE imported.
- **ONB-ADV-6 (Design System & WCAG AA compliance — ☐ Proposed 2026-12-21):** The
  trigger button, modal dialog, badges, and tree controls use Design System
  tokens from `specs/Design-System/`, maintain >= 4.5:1 text contrast in both
  Dark and Light themes, avoid `nested-interactive` ARIA violations, and render
  with zero clipped or overflowing elements.

### Step-by-Step Details

#### Step 1: Welcome Screen

**Purpose:** Introduce Agent Harbor and explain the setup process.

**UI Elements:**

- Agent Harbor logo (centered)
- Welcome message: "Welcome to Agent Harbor"
- Brief description: "Let's set up your AI coding environment. This wizard will guide you through:"
  - Connecting your Agent Harbor account and syncing your credential vault
  - Choosing a theme
  - Choosing how Agent Harbor runs on this computer
  - Platform setup (macOS only)
  - Coding agent & browser credential setup (automatically skipping credentials already in your vault)
- "Get Started" button (primary action)
- "Exit" button (secondary action)

**Behavior:**

- No blocking detection or configuration
- "Get Started" → Proceed to Step 2 (Connect Account & Sync)
- "Exit" → Close wizard window

#### Step 2: Connect Account & Sync Vault

**Purpose:** Sign the user in to Agent Harbor as the very first configuration action so this machine
joins their fleet, becomes reachable from the central WebUI, and **immediately synchronizes their
existing account data and E2E-encrypted credential vault** before agent or browser setup runs.

**Trigger Condition:** No platform session exists
(`GET /api/onboard/status` → `platformConnection.signedIn == false`). If a platform session already
exists when the wizard starts, the backend triggers a background vault pull on initialization and
skips directly to Step 3 (Theme), or to the next step that runs.

**UI Elements:**

- **Title:** "Connect your Agent Harbor account"
- **Description:**

  > Sign in to sync your existing coding-agent credentials and browser sessions from your
  > end-to-end encrypted vault, and to control every agent you run — on this machine and on every
  > other machine you use — from one web dashboard.
  >
  > This machine joins your fleet automatically once you sign in, and any credentials already in
  > your account will be configured automatically.

- **Server selector:** collapsed by default, showing `agent-harbor.com`.
  Expanding it reveals a URL field for self-hosted and enterprise deployments.
- **Buttons:**
  - "Sign in or create an account" (primary)
  - "Not now — set up locally" (secondary — proceeds local-only)

**Flow:**

1. User clicks the primary button.
2. Renderer calls `POST /api/onboard/sign-in`. In `browser` mode the main
   process opens a dedicated provider-auth `BrowserWindow` on the platform
   sign-in page (the same primitive and profile rules as
   §_Provider Auth Windows and Browser Profiles_); in `device-code` mode the
   wizard displays the verification URL and user code with a copy button.
3. Renderer polls `GET /api/onboard/sign-in/status` (once a second) until
   `signedIn` or the flow expires, showing a spinner and a "Cancel"
   affordance. The prompt carries no expiry, so the wizard bounds the wait at
   10 minutes, the life of the device codes the platform issues. `signedIn`
   alone does not end the wait: `vaultSync` is absent until the post-sign-in
   pull finishes, and meanwhile the step shows "✓ Signed in" and "Syncing your
   account's credentials and browser sessions…", as the TUI's Step 1 does. A
   pull that has not reported after 30 seconds (the TUI's pre-wizard pull
   bound) no longer holds the step; the wizard re-reads the status and moves
   on.
4. As soon as sign-in completes, the backend unlocks the vault (using OS keystore / passkey /
   passphrase) and executes `sync_account_vault_after_sign_in()`, pulling and materializing all
   synced agent credentials (`accounts.toml` + `keys/`) and browser session bundles (`default` and
   named Agent Browser Profiles).
5. On success, the wizard re-reads `GET /api/onboard/status` and
   `GET /api/onboard/browser-profiles`, recomputing the plan, and the step
   swaps to a confirmation panel with a "Continue" button reporting the
   account, the fleet state, and the vault sync summary:
   - `Signed in as <account> — this machine joined your fleet (N machines connected).`
   - `Synced M agent credentials (Codex, Claude Code) and K browser profiles from your vault.`
     K counts browser profiles, as the TUI's line and the completion screen
     do. A `vaultSync.error` is shown as a warning beside it, never as a
     failed sign-in: the later steps still offer the local imports.
6. If `enrollment.state` is `denied`, show the policy explanation
   (see the TUI step above) and continue; sign-in and vault sync still succeeded.
7. If `enrollment.state` is `connecting` after ~10 s, continue anyway and let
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
    "signInSkipped": false,
    "vaultSynced": true
  }
}
```

#### Step 3: Theme

**Purpose:** Let the user pick how Agent Harbor looks, once, for every surface
of their account ([Themes.md THM-8, THM-9](Design-System/Themes.md#thm-9-the-theme-step-of-first-run-onboarding)).

> The operator, 2026-11-25: "I think we should ask the user to pick the theme
> during the onboarding experience (see the spec and the imlementation in
> Electron). [...] A theme choice is one surface is remembered for the
> account and automatically chosen in the other surfaces."

**Trigger Condition:** the account has no theme yet: `GET /api/v1/user/preferences`
(on the hub the wizard talks to) answers without a `theme` this release
knows, or does not answer at all (no endpoint, not signed in). The step sits
after Connect Account so that a user who just signed in is not asked what
their account already says: the decision is one of the steps ahead that
the plan re-decides after the sign-in (see _Progress Indicator_). When the
account has a theme, the wizard takes it on (THM-8b) and leaves the step
out of the plan.

**UI Elements:** the WebUI's `OnboardingThemeStep` (THM-9a), not a chooser of
the wizard's own: the heading "Choose a theme", the description ("We'll use
it everywhere you sign in to Agent Harbor." when signed in, "Saved on this
computer." otherwise), the `ThemeList` grid of live preview cards with
"System (dark/light)" first and the current choice checked (on a fresh
device `system`, which is Graphite on a dark OS and Figma Clean on a light
one: [Themes.md THM-5a](Design-System/Themes.md#thm-5-choosing-a-theme);
the operator, 2026-11-25: the default before a user picks, or when they
skip the step, is Graphite, not Neon Cyan), and the line
"You can change it any time from the menu or in Settings.". The footer is the
wizard's: "Back" and "Continue".

**Behavior:**

- A click (or an arrow key) on a card applies that theme to the wizard at
  once: the wizard is drawn on the WebUI's design tokens
  (`webui/app/src/app.css`, the theme on the wizard document's root), so the
  whole window is the preview.
- "Continue" calls `wizard:set-theme` with the selection, then goes to the
  next step. The main process saves it in the wizard state (`themeSetting`)
  and writes `{ "theme": <value> }` with `PUT /api/v1/user/preferences`.
  The write is best-effort (THM-8f): a failure is logged, never shown, and
  never holds the wizard. The main window's WebUI then reads the same
  preference when it opens (THM-8c), so it opens in the chosen theme.
- The wizard document applies `themeSetting` (or the account's theme, or
  `system`, i.e. Graphite on a dark OS) before it renders any step, so every later step, and a resumed
  wizard, is drawn in it.

**State Persistence:**

```json
{
  "onboarding": {
    "themeSetting": "fjord"
  }
}
```

#### Step 4: How Agent Harbor Runs on This Computer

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
    a link back to Step 2.
- **Footer note:** "You can change both of these later in Settings."
- **Buttons:** "Continue" (primary), "Back" (secondary)

**Behavior:**

1. "Continue" posts the resolved mode set once to `POST /api/onboard/modes`.
2. **No elevation.** Neither toggle triggers an admin prompt. A platform that would require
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
one that governs the TUI wording — see §_Wording requirements_ under TUI Step 2.

**State Persistence:**

```json
{
  "onboarding": {
    "autostartEnabled": true,
    "acceptRemoteTasksEnabled": true
  }
}
```

#### Step 5: System Setup (macOS only)

**Purpose:** Install `ah-fs-snapshots-daemon` as a LaunchDaemon and create CLI symlink.

**Trigger Conditions:**

- Platform is macOS
- Daemon not installed OR CLI symlink missing (checked via REST API: `GET /api/onboard/status`)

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
    "lastCheckTime": "2026-10-22T10:30:00Z"
  }
}
```

#### Step 6: FSKit Extension Activation (macOS only)

**Purpose:** Guide user through FSKit system extension activation.

**Trigger Conditions:**

- Platform is macOS 15.4+
- FSKit extension not activated (checked via REST API: `GET /api/onboard/status`)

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
  - "Activate Extension" (primary action, calls `POST /api/onboard/enable-fskit` or spawns activation utility)
  - "Learn More" (opens documentation)
  - "I've Already Activated" (re-checks activation status)

**Activation Flow:**

1. User clicks "Activate Extension"
2. Call `POST /api/onboard/enable-fskit` (or spawn activation utility)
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

**State Persistence:**

```json
{
  "onboarding": {
    "fskitActivationAttempted": true,
    "fskitActivated": true
  }
}
```

#### Step 7: Agent Setup (Skips Already-Synced Credentials)

**Purpose:** Detect and configure AI coding agents, automatically pre-selecting agents whose
credentials were already synced from the user's vault in Step 2 and skipping redundant local
credential imports.

**UI Elements:**

- **Title:** "Set Up AI Coding Agents"
- **Description:**

  > Select the AI coding agents you want to use with Agent Harbor.
  > Agents whose credentials were synced from your vault are already authenticated and selected.

- **Agent List (Multiselect Checkboxes):**

  For each detected agent:

  ```text
  ☑ Codex                           [Synced from Vault ✓]
  ☑ Claude Code                     [Synced from Vault ✓]
  ☐ GitHub Copilot                  [Not installed]
  ☐ Gemini Code Assist              [Not authenticated] [Import Credentials] [Authenticate]
  ```

  **Status Indicators:**
  - **Synced from Vault ✓** (`credential_source == "vault-synced"`, green): Agent installed and credentials already synchronized from the user's vault; **Import Credentials** is hidden/skipped automatically
  - **Authenticated ✓** (`credential_source == "local-registry"`, green): Agent installed and credentials already present in local AH registry; **Import Credentials** is hidden/skipped automatically
  - **Not authenticated**: Agent installed but not yet in Agent Harbor's credential registry. A
    `system-importable` agent is reported `authenticated` (its own login works), so it can be
    selected, but it is not pre-selected; importing it is what makes it Agent Harbor's.
  - **Not installed** (gray): Agent binary not found on system

- **Action Buttons (Per Unsynced Agent Only):**
  - **Import Credentials**: Shown **only** when `already_synced == false` and credentials exist in
    local system locations (`credential_source == "system-importable"`):
    - Codex: Check `~/.codex/auth.json` or `$CODEX_HOME`
    - Claude: Check macOS Keychain or `~/.config/claude/` / `~/.claude/.credentials.json`
    - Cursor: Check application database
    - Gemini: Check `~/.gemini/google_accounts.json`, `~/.gemini/oauth_creds.json`, and
      `~/.gemini/settings.json`
  - **Authenticate**: Shown when `already_synced == false` (or as secondary "Add another account"
    action):
    - Starts `ah credentials reauth <account> --method web --browser-profile <profile>` through
      `POST /api/onboard/reauth-provider`; the wizard uses the account name `default` and the
      `default` browser profile, as the TUI's `a` does
    - Shows a provider-auth browser window when the user is not logged in or a 2FA/CAPTCHA/account
      selection step is required

- **Bottom Bar:**
  - Selected count: "2 agents selected"
  - "Continue" button (disabled if zero agents selected)
  - "Back" button

**Behavior:**

1. On load: Call `GET /api/onboard/status` to populate the agent list (which reflects any
   credentials materialized during Step 2's vault sync)
2. Pre-select agents that are already authenticated (`already_synced == true`), plus the agents the
   saved configuration selected
3. User toggles checkboxes to select agents. When the list is re-read (after an import or an
   authentication), the user's choices stand: only an agent that became synced in that re-read is
   newly ticked, and one the user unticked stays unticked
4. For agents not yet synced (`already_synced == false`):
   - **Import Credentials** button: Calls `POST /api/onboard/import-credentials`, which imports the
     local credential into `accounts.toml` and seals it into the vault (`seal_account_after_store`)
     so it syncs to the user's other machines
     - Success: Updates badge to show "Authenticated ✓"
     - Failure: Shows error dialog with manual auth instructions
   - **Authenticate** button: Opens agent's authentication flow via `POST /api/onboard/reauth-provider`
5. User clicks "Continue": Validate at least one agent selected
6. Call `POST /api/onboard/select-tools` with selected agent list
7. Proceed to Step 8 (if unsynced browser cookies exist) or Step 9 (Manager Name & Voice)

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

When the selected profile is already logged in (for example, because Step 2's vault sync
materialized the user's `SessionBundle` / browser profile cookies), the provider-auth window may
remain hidden and close automatically after the native login callback succeeds. When the provider
requires password, SSO, 2FA, CAPTCHA, account selection, or consent, the same window is shown to the
user and remains interactive until the native login command exits or the timeout elapses.

**State Persistence:**

```json
{
  "onboarding": {
    "selectedAgents": ["codex", "claude-code"],
    "agentSetupComplete": true
  }
}
```

#### Step 8: Browser Credential Migration (Optional, Skips Already-Synced Sessions)

**Purpose:** Migrate AI service cookies (`ChatGPT`, `Claude`, `Gemini`, `Grok`) from local browsers
into the Agent Harbor browser profile, **automatically skipping** any services or profiles whose
sessions were already imported and synced from the user's vault in Step 2.

**Trigger Condition:** `GET /api/onboard/browser-profiles` returns at least one profile with an AI
service where `has_cookies == true && already_synced == false`. If all discovered local browser
cookies are already covered by synced vault browser profiles, **this step is skipped automatically**.

**Flow:**

1. Displays discovered browser profiles and highlights only unsynced AI services (while noting any
   services already synced from the vault).
2. No profile is chosen up front. "Migrate selected" calls `POST /api/onboard/migrate-cookies`
   for the chosen profiles, which migrates only unsynced service cookies and seals the updated
   browser profile into the vault. A profile whose every session is already synced is never sent.
   The step reports the cookies written and any warnings, then offers "Continue".
3. "Skip" advances directly to Step 9 (Manager Name & Voice), or to Completion while Step 9 is not
   implemented.

#### Step 9: Manager Name & Voice

The GUI form of [Manager Name and Voice Setup](#manager-name-and-voice-setup):
the Category and Name dropdowns on one screen, with the default selection and
"Let me choose my own name" as the Name list's last entry (MN-Q18), where to
save the name, then the optional say-it check, voice enrollment and always-on
offer. "Next" confirms the selected name; the step has no "Skip" button.

#### Step 10: Completion Screen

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
  > Account & Vault:
  > • `alice@example.com` (2 agent credentials & 1 browser profile synced)
  >
  > Selected agents:
  > • Codex (synced from vault)
  > • Claude Code (synced from vault)

- **Next Steps:**

  > Get started with:
  > • Create a new workspace
  > • Launch an agent session
  > • Explore the documentation

- **Buttons:**
  - "Launch Agent Harbor" (primary action, calls `POST /api/onboard/complete` and opens main window)
  - "Close" (secondary action, calls `POST /api/onboard/complete` and closes wizard window)

The account line reads `<account> (M agent credentials & K browser profiles synced)`, followed by
`Vault not fully synced: <error>` when the pull reported one; a machine that is not signed in has no
account section. A selected agent is marked `(synced from vault)` when the vault provided its
credential and `(authenticated)` otherwise. If `POST /api/onboard/complete` fails, the wizard stays
open with the reason rather than closing: closing would bring it back on the next launch with no
explanation.

**Behavior:**

- Calls `POST /api/onboard/complete`, which writes `[onboarding].completed = true`, `completed_at`,
  and `version` to `~/.config/agent-harbor/config.toml`
- Marks onboarding as complete in electron-store
- "Launch Agent Harbor" → Close wizard, open main window
- "Close" → Close wizard window only

**State Persistence:**

```json
{
  "onboarding": {
    "completed": true,
    "completedAt": "2026-10-22T10:35:00Z"
  }
}
```

### Design Principles

1. **Login & Vault Sync First**: Sign in at the start of onboarding so existing account data,
   coding-agent credentials, and browser sessions are synchronized before local credential import steps run
2. **Smart Skipping**: Already-completed steps and already-synced credentials are automatically skipped
   - Already signed in → Skip Connect step (still runs background vault pull)
   - Credentials already in synced vault → Pre-select agents and skip local credential import
   - Browser cookies already in synced vault → Skip those services (and skip Browser Migration step if all services are covered)
   - Daemon installed → Skip daemon step
   - FSKit activated → Skip FSKit step
   - Config exists → Pre-populate selections

3. **Platform-Aware**: macOS-only steps hidden on Linux/Windows
   - Daemon installation: macOS only
   - FSKit activation: macOS 15.4+ only

4. **Resumable**: Wizard state persisted in electron-store
   - User can close wizard and resume later
   - Progress preserved across app restarts
   - "Resume Setup" option in Settings

5. **Manual Trigger**: Wizard can be re-launched
   - Settings → Help → "Run Setup Wizard" (or `ah onboard` in CLI)
   - Re-runs wizard with current config as defaults
   - Allows changing selections

6. **Progress Indication**: Clear "Step X of Y" display
   - Dynamic step count based on platform and vault-sync skip conditions
   - Visual progress bar optional

7. **Error Recovery**: Graceful handling of failures
   - Non-fatal errors allow retry or skip
   - Fatal errors provide troubleshooting guidance
   - Logs written to app data directory

### Trigger Conditions

The wizard launches automatically when:

1. **First Use (CLI or Desktop App)**:
   - CLI: `ah`, `ah tui`, or `ah webui` launched interactively when `[onboarding].completed` is not `true` in `config.toml`
   - Desktop App: App launched with `GET /api/onboard/status` reporting `onboarding_completed == false`

2. **Manual Trigger**: User runs `ah onboard` or clicks "Run Setup Wizard" in Settings
   - Always launches regardless of completion status
   - Allows reconfiguration

3. **Version Upgrade** (future): Major version requires reconfiguration
   - Check: Config version mismatch
   - Prompt user: "Agent Harbor has been updated. Re-run setup?"

### State Management

**Wizard State** (stored in electron-store):

```typescript
interface WizardState {
  currentStep: WizardStep; // 'welcome' | 'connect-account' | 'run-modes' | ... | 'completion'
  steps: WizardStep[]; // the plan "Step X of Y" is read from
  totalSteps: number; // steps.length
  askConnect: boolean; // decided once per run
  completed: boolean;
  completedAt?: string;
  signInAttempted: boolean;
  signedIn: boolean;
  signInSkipped: boolean;
  vaultSynced: boolean;
  syncedAgents: string[];
  syncedServices: string[];
  autostartEnabled: boolean;
  acceptRemoteTasksEnabled: boolean;
  themeSetting?: string; // the Theme step's choice (`system` or a theme id)
  daemonInstallAttempted: boolean;
  daemonInstallSucceeded: boolean;
  fskitActivationAttempted: boolean;
  fskitActivated: boolean;
  selectedAgents: string[];
  agentSetupComplete: boolean;
  sessionImport?: { enabled: boolean; agents: string[] }; // Advanced settings (default: "Import all")
  lastCheckTime?: string;
}
```

**Persistence:**

- Canonical completion marker stored in `~/.config/agent-harbor/config.toml` (`[onboarding].completed = true`)
- Transient GUI step state stored in electron-store (JSON file in app data directory) and survives app restarts

---

<a id="manager-name-and-voice-setup"></a>

## Manager Name and Voice Setup (☐ planned, approved 2026-11-03 by Zahary Karadjov)

<!-- cspell:words Vega Onyx Bonny Wiggles -->

_Status:_ ☐ planned, not implemented. The operator, Zahary Karadjov, approved
this section on 2026-11-03 with the answers recorded under
[Decisions for this step](#manager-name-onboarding-decisions) (drafted for
VMP-M9 of
[2026-11-02-Voice-Mode-Prototypes](../milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org)).
The scope choice in step 1 was written on 2026-11-04 to carry out the answer
to MN-Q8 and was approved 2026-11-15 by Zahary Karadjov. Suggesting all the
admitted names now was decided 2026-11-04 by Zahary Karadjov (MN-Q17); there were 20 then,
and 17 since MN-Q19 (decided 2026-11-12 by Zahary Karadjov) removed Hermes,
Onyx and Marbles. How step 1 offers them, the Category and Name dropdowns
with a default selection the user confirms, is MN-Q18 (decided 2026-11-03 and 2026-11-06 by Zahary Karadjov);
it replaced the 2026-11-04 wording, which showed the pool as a grid grouped by
style with nothing preselected. MN-Q18 supersedes no earlier decision: MN-Q10
still holds, because the default selection is not a configuration default.
The default name itself, Vega, was confirmed 2026-11-12 by Zahary Karadjov.
The questions raised while writing it (MN-Q14 to MN-Q17) were decided
2026-11-04 by Zahary Karadjov; [Onboarding without a person to answer](#manager-name-non-interactive)
carries out MN-Q15.

This step asks the user to name their Manager and to set up voice. The rules
it applies are in
[Voice-Activation.md → Manager Name, Wake Detection and Voice Enrollment](Voice-Activation.md#manager-name-and-voice-enrollment):
what the name is used for, the vetting rules, the suggestion pool, the say-it
check, voice enrollment and several Manager names. This section defines only
the flow. The decisions referred to as `MN-Q1` to `MN-Q9`, `MN-Q12`, `MN-Q14`,
`MN-Q16` and `MN-Q17` are recorded there, and `MN-Q10`, `MN-Q11`, `MN-Q13`,
`MN-Q15` and `MN-Q18` [below](#manager-name-onboarding-decisions).

### Place in the wizards

The step comes after Browser Credential Migration and before the Completion
Screen: TUI step 6 ([Step Numbering](#step-numbering)) and GUI step 8
([GUI Wizard Flow](#wizard-flow-1)). `StepPlan` and the GUI's "Step X of Y" count it.
Naming the Manager is required and cannot be skipped (MN-Q10); its later parts
(the say-it check, voice enrollment and the always-on offer) are optional. As
with every other step, the logic is in the shared `ah-core` backend and the GUI
reaches it through the onboarding REST API
([Architecture: Shared Backend](#architecture-shared-backend)).

### Flow

1. **Choose a name** (required). One screen holds two dropdown menus
   (MN-Q18):
   - **Category** lists the styles of the suggestion pool
     ([Voice-Activation.md → The suggestion pool](Voice-Activation.md#the-suggestion-pool)):
     Classical and stars, Pets and playful, Helpers and scientists, Maritime.
   - **Name** lists the admitted names of the selected category in
     alphabetical order, leaving out names the user already gives another
     Manager. Its last entry, **"Let me choose my own name"**, opens a text
     field. A typed name is checked against the vetting rules; when it fails
     one, the step says which rule and why, and the user may keep it anyway or
     pick another (MN-Q4).

   When the step opens, **Classical and stars → Vega** is selected (MN-Q18;
   the default name was confirmed 2026-11-12 by Zahary Karadjov, see the
   decision). If the default name is not available, because it left the pool
   or the user already gives it to another Manager, the first name of the
   default category is selected instead. Changing the category selects that
   category's first name. The selection is only a starting point: nothing is
   saved until the user confirms the step, and the step cannot be skipped
   (MN-Q10). `voice.desktop.leader` still has no configuration default, and a
   run with nobody to confirm the step never writes the preselected name
   ([Onboarding without a person to answer](#manager-name-non-interactive)).
   The step never offers "Harbor".

   ```text
   ┌─ Onboarding — Step 6/6 — Name your Manager ──────────┐
   │                                                      │
   │  You address your Manager by name, for example       │
   │  "Vega, run the tests". Pick a name that is easy to  │
   │  say and rare in conversation.                       │
   │                                                      │
   │  Category  [ Classical and stars           ▾ ]       │
   │  Name      [ Vega                          ▾ ]       │
   │                                                      │
   │  Save for: ◉ every workspace  ◯ this workspace       │
   │                                                      │
   │  ↑/↓ move · Space open list · Enter confirm          │
   │  Backspace back                                      │
   └──────────────────────────────────────────────────────┘
   ```

   **Where the name is saved** is the user's choice (MN-Q8): "every workspace"
   writes `voice.desktop.leader` in the user scope; "this workspace" writes it
   in the current workspace root's repo-user scope (personal) or, when the user
   chooses to share it with the repository's other users, its repo scope
   ([Configuration.md](Configuration.md#configuration-layers-and-precedence)).
   Outside a repository only the user scope is offered. A name that another
   workspace already uses is refused
   ([Voice-Activation.md → How the listener learns every name](Voice-Activation.md#how-the-listener-learns-every-name)).

2. **Say it five times** (optional). The user says `{name}, <short request>`
   five times and sees, for each take, whether the name was caught and what was
   heard instead. The check passes when 4 of the 5 takes pass (MN-Q5). A name
   that fails is shown with what was heard ("heard as 'hardware' in 2 of 5"),
   and the user is offered another name or may keep this one. When this
   computer has no microphone, or the permission is denied (the check then
   hears digital silence), the step says so, explains how to grant the
   permission on this platform, and moves on to step 4 without recording.

3. **Voice enrollment** (optional). The user reads three short passages (about
   30 s of speech) so that only their voice wakes the Manager. The step says
   that the profile is biometric data, that it is sealed into the user's vault
   and synced to their devices like a credential (or kept on this computer when
   the user is not signed in; MN-Q7), and that enrollment can be redone or
   deleted later.

4. **The always-on offer** (optional). The step offers "Listen for
   '{name}, …' on this computer", unchecked: always-on mode stays off by
   default
   ([Voice-Activation.md → Desktop Global Audio Entry](Voice-Activation.md#desktop-global-audio-entry)).
   The offer states what turning it on means: the microphone listener runs
   while the computer is on, the tray shows it, and it can be turned off from
   the tray at any time (MN-Q13).
   - **It is the existing mode.** The offer is the `ResidentMode::AlwaysOnVoice`
     mode of [Data Structures](#data-structures). Its state comes from
     `detect_modes()`, and the answer is applied with
     `set_mode(AlwaysOnVoice, enabled)` in the TUI, or with
     `{ "always_on_voice": … }` in `POST /api/onboard/modes` in the GUI, as the
     run-modes step applies its two modes. The step does not write the
     configuration key itself, so pins, the response's resolved state and
     failures are handled as they are for the other modes: a failure is
     shown, leaves the checkbox off, and does not block the step.
   - **It is never hidden.** When `always_on_voice.unavailable_reason` is set,
     the checkbox is shown disabled with that reason, as `ModeStatus` requires
     and as the run-modes step does ("Neither control is silently omitted when
     merely unavailable"). A computer without the background process that hosts
     the listener reports `ListenerNotInstalled`, rendered as "Needs the Agent
     Harbor desktop app". The pin that makes the tray item "managed" is shown
     the same way.
   - **It needs a checked name.** The offer is shown disabled, with the reason
     "Say the name five times first", when the say-it check failed or was
     skipped (MN-Q5).

<a id="manager-name-redoing-it"></a>

### Redoing it and reaching it directly

- **No skip.** The step has no skip action. Steps 2 and 3 each have their own
  skip, and step 4 is a checkbox that is off unless the user checks it.
  Cancelling the wizard (Esc/Ctrl-C) leaves onboarding incomplete, as for any
  other step ([Error Handling](#error-handling)).
- **Completed once.** The step records that it was completed, so later
  automatic runs do not ask again, as
  [Resumability & Skippability](#6-resumability--skippability) requires.
- **Redoing it.** Re-running onboarding (`ah onboard`, Settings → Help → "Run
  Setup Wizard") shows the step with the current name selected, as
  [Re-Running Behavior](#re-running-behavior) does for the other steps. From
  there the user can rename the Manager, which runs the say-it check again for
  the new name; enroll again, which replaces the profile; delete the profile;
  or change the always-on choice.
- **Reaching it directly** (MN-Q11). `ah onboard --step manager-name`
  ([CLI/onboard.md](CLI/onboard.md)) runs this step alone in the terminal, and
  **Settings → Voice** in the desktop app runs it in the GUI. Run inside a
  workspace, either one offers "this workspace" as the place to save the name.
- **Offered once to earlier users** (MN-Q11). A user whose onboarding
  completed without this step (`[onboarding].completed = true` with no
  `[onboarding].voice`), because it ran before the step existed or ran
  [without a person to answer](#manager-name-non-interactive) and without a
  name (MN-Q15), is offered the step once, at the next automatic
  onboarding check, alone and not as the whole wizard. Declining that offer
  is recorded (`[onboarding].voice = "offered"`) and is not asked again;
  the user can still reach the step directly. Until the user names the
  Manager, always-on listening does not run
  ([Voice-Activation.md → Before a name is chosen](Voice-Activation.md#before-a-name-is-chosen)).

<a id="manager-name-non-interactive"></a>

### Onboarding without a person to answer

_Decided 2026-11-04 by Zahary Karadjov (MN-Q15): a run without a person to
answer finishes every other step and leaves naming to the next interactive run
(the MN-Q11 offer), a script that knows a name passes `--manager-name <NAME>`,
and always-on voice stays unavailable until a name is chosen. The rest of this
section was written 2026-11-05 to carry out that answer and was approved
2026-11-15 by Zahary Karadjov: that the option is accepted only with `--non-interactive`
or `--defaults`, the user scope it saves to, the warning on stderr, the exit
codes, the pinned value, the `[onboarding].voice` record, and that a scripted
name counts as a skipped say-it check._

`ah onboard --non-interactive` and `ah onboard --defaults` have nobody to
choose a name or to confirm the step's default selection, which is not a
configuration default (MN-Q18), so they never choose a name themselves:

- **Without `--manager-name`**, the run finishes every other step and leaves
  this one undone. It writes `[onboarding].completed` as usual but not
  `[onboarding].voice`, so the next interactive run makes the one-time offer of
  [Redoing it and reaching it directly](#manager-name-redoing-it) (MN-Q11). The
  run's summary says that the Manager has no name yet and names
  `ah onboard --step manager-name`. It exits `0`: an unnamed Manager is the
  specified state, not a failure.
- **With `--manager-name <NAME>`** ([CLI/onboard.md](CLI/onboard.md)), for a
  script that knows the name, the name is the script's choice, taken as a name
  the user typed. The option is accepted only with `--non-interactive` or
  `--defaults`; an interactive run asks for the name. It is checked against
  vetting rules 1 to 5; a rule it fails is printed as the same warning the
  interactive step shows, on stderr, and the name is accepted (MN-Q4). It is not ranked on synthetic voices (MN-Q16). It
  is written in the user scope, the "every workspace" choice of step 1; a
  workspace's own name is set by running the step in that workspace. A name
  another workspace already uses is refused as in step 1: the run fails
  (exit `1`) before any step runs, and nothing is written. A pinned
  `voice.desktop.leader` is not overwritten and is reported like any other
  pinned value. The step's record is written as
  `[onboarding].voice = "completed"`.
- **The voice parts are not run.** The say-it check and voice enrollment need
  the user's voice, so neither runs, and always-on is not switched on. Without
  a name `AlwaysOnVoice` reports `NoManagerName`, so always-on voice stays
  unavailable until a name is chosen
  ([Voice-Activation.md → Before a name is chosen](Voice-Activation.md#before-a-name-is-chosen)).
  With a scripted name the say-it check counts as skipped, so always-on is not
  enabled until the user runs the check through
  `ah onboard --step manager-name` or Settings → Voice (MN-Q5).

### Per-workspace Manager names

A name saved for every workspace applies in each workspace that does not set
its own. A workspace's own name is set by the same step, run in that workspace
with "this workspace" chosen. Its suggestions leave out the user's other
Manager names, and a typed name is checked against them (vetting rule 5). The
rules for several names, how the one desktop listener learns them and why
duplicates are refused are in
[Voice-Activation.md → Several Manager names](Voice-Activation.md#several-manager-names).

### Completion screen and saved settings

The Completion Screen adds a **Manager** line: the name, whether the say-it
check passed, whether a voice profile is enrolled, and whether always-on is
on. For example: `Vega · checked with your voice · voice enrolled · always-on
off`.

The step writes `voice.desktop.leader` in the scope the user chose in step 1,
and its own completion record in the user scope:

```toml
[voice.desktop]
leader = "Vega"            # example: the name this user chose, in the scope they chose

[onboarding]
voice = "completed"        # "offered" when an earlier user declined the one-time offer
```

The always-on answer is not written here: `set_mode` records it in the
resident-mode key the background process reads
(`background.always-on-voice`). The two keys above join the list in
[Admin-enforced (pinned) values](#admin-enforced-pinned-values): a pinned one
is not written and is reported the same way. When `voice.desktop.leader` is
pinned, the step shows the pinned name in place of the choice. The voice
profile is a sealed vault object, not a configuration value
([Voice-Activation.md → Voice enrollment](Voice-Activation.md#voice-enrollment)).

<a id="manager-name-changes-to-approved-text"></a>

### Changes to approved text

Approving MN-Q13 changed three statements outside this section on 2026-11-04.
Each is edited in place; the earlier wording is quoted here.

1. This spec, [Data Structures](#data-structures), the `ResidentMode` doc
   comment, was "Onboarding asks about the first two; the rest are reachable
   from settings and the Tier-1 launcher." It now says that onboarding asks
   about the first two in the run-modes step and about `AlwaysOnVoice` in the
   Manager name and voice step.
2. This spec, TUI Step 2, "What these are, mechanically", listed "the modes
   onboarding does **not** ask about (quick-launch shortcuts, always-on
   voice)". Always-on voice has left that list.
3. [Auto-Daemonization.md](Auto-Daemonization.md), "The two choices onboarding
   presents", said "Onboarding does not enumerate the matrix. It asks two
   questions". It now adds that the later Manager name and voice step offers
   always-on voice, unchecked.

The same `Data Structures` block gains the `ModeUnavailable` variant
`ListenerNotInstalled`, for a computer without the listener's background
process, and, by MN-Q14 (decided 2026-11-04 by Zahary Karadjov), the variant
`NoManagerName`, for a computer where no workspace has a Manager name.

<a id="manager-name-onboarding-decisions"></a>

### Decisions for this step

MN-Q10, MN-Q11 and MN-Q13 were approved 2026-11-03 by Zahary Karadjov,
MN-Q15 was decided 2026-11-04 by Zahary Karadjov, and MN-Q18 was decided
2026-11-03 and 2026-11-06 by Zahary Karadjov.

- **MN-Q10:** naming the Manager is not skippable. There is no skip path and no
  fallback to "Harbor"; "Harbor" is never suggested and never a default.
- **MN-Q11:** the step is reached directly from Settings → Voice and with
  `ah onboard --step manager-name`. It is offered once to users who completed
  onboarding before it existed.
- **MN-Q13:** onboarding offers always-on voice. The three approved statements
  listed in [Changes to approved text](#manager-name-changes-to-approved-text)
  are changed, and the `ListenerNotInstalled` unavailable reason is added.
- **MN-Q15:** onboarding without a person to answer finishes every other step
  and leaves naming to the next interactive run (the MN-Q11 offer). A script
  that knows a name passes `ah onboard --manager-name <NAME>`. Always-on voice
  stays unavailable until a name is chosen
  ([Onboarding without a person to answer](#manager-name-non-interactive)).
- **MN-Q18** (decided 2026-11-03 and 2026-11-06 by Zahary Karadjov): the user
  chooses the name with two dropdown menus on one screen, a category and a
  name from that category's list, with a default selection already made. The
  operator chose Classical → Lyra on 2026-11-03. Lyra then failed its second
  ranking run on 2026-11-04 (12/24 detected, 13/16 heard, transcribed as
  "Lara") and left the pool, so this spec proposed **Vega**, the only
  classical name then measured twice and admitted both times. The default
  selection is **Classical and stars → Vega**, confirmed 2026-11-12 by Zahary
  Karadjov, replacing the earlier Lyra choice; the user must still confirm
  it. The default selection is not a configuration default: MN-Q10 holds, the step still has to be confirmed, and nothing is
  saved without that confirmation.

The other questions raised while carrying these out, MN-Q14, MN-Q16 and
MN-Q17 (decided 2026-11-04 by Zahary Karadjov), are recorded in
[Voice-Activation.md → Decisions](Voice-Activation.md#manager-name-decisions).

---

## Install Script Automation

### Purpose

Users who install via `curl | bash` already provide `sudo` access. The install script leverages this to install the daemon automatically, avoiding redundant privilege prompts later.

### Linux: Systemd Service

The native packages install the socket-activated `ah-fs-snapshots-daemon` units and create the
`agent-harbor` group; on NixOS the fork's `services.agent-harbor` module does
([Packaging.md § NixOS and Hosts with Nix](Packaging.md#nixos-and-hosts-with-nix)). The install
script writes no unit. Its completion message tells the user to join the group and enable
`ah-fs-snapshots-daemon.socket`.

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
const status = await fetch('/api/onboard/status').then(r => r.json());

if (status.daemon?.installed && status.daemon?.running) {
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

## Credential Management & Vault Sync Integration

### Overview

Onboarding integrates with Agent Harbor's E2E-encrypted credential vault
([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md),
[Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)) and local credential registry
([Credentials-Management.md](Credentials-Management.md)) to:

1. **Pull and materialize existing credentials first:** Immediately after the user signs in during
   Step 1 (TUI) or Step 2 (GUI), onboarding pulls the user's vault objects and materializes both
   CLI agent credentials (`accounts.toml` + `keys/`) and managed browser profiles
   (`~/.local/share/agent-browser-profiles/`).
2. **Skip importing credentials that were already imported:** Any agent or browser service whose
   credentials were already imported and synced via the vault is marked `already_synced = true` and
   skipped during local import steps.
3. **Import and seal new local credentials:** For agents or browser profiles that are _not_ yet in
   the vault, onboarding imports them from local system locations (or runs provider web re-auth) and
   seals the newly imported credentials into the vault so subsequent machines skip them too.

### Import Sources (Used Only When Not Already Synced from Vault)

| Agent       | System Location                                     | Command                        |
| ----------- | --------------------------------------------------- | ------------------------------ |
| Codex       | `$CODEX_HOME/auth.json` or `~/.codex/auth.json`     | `ah credentials import codex`  |
| Claude Code | macOS Keychain (`claude.ai`) or `~/.config/claude/` | `ah credentials import claude` |
| Cursor      | Application SQLite database in app data directory   | `ah credentials import cursor` |
| Gemini CLI  | `~/.gemini/google_accounts.json` and OAuth files    | `ah credentials import gemini` |

### Onboarding Workflow

#### TUI Onboarding

In Step 4 (Agent Selection), agents with `already_synced == true` (`✓ synced from vault` or
`✓ authenticated`) are pre-selected and require no import action. For an unauthenticated agent that
was **not** satisfied by vault sync:

```text
╭─ Agent: gemini ──────────────────────────────────────╮
│                                                      │
│  Gemini is not in your synced vault yet.             │
│                                                      │
│  Options:                                            │
│    1. Import existing credentials from system        │
│    2. Authenticate now (opens browser)               │
│    3. Skip for now (configure later)                 │
│                                                      │
│  Enter choice [1-3]: _                               │
╰──────────────────────────────────────────────────────╯
```

**Option 1 behavior:**

```bash
# Internally runs:
ah credentials import gemini default
# And if signed in with an unlocked vault, seals and pushes the object to the vault

# On success: Marks agent as authenticated, proceeds
# On failure: Offers option 2 or 3
```

**Option 2 behavior:**

```bash
# Internally runs:
ah credentials reauth gemini-default --method web --browser-profile default

# On success: Extracts native subscription credentials, imports them into AH storage,
# seals them into the vault, and proceeds
# On timeout/failure: Keeps the agent unauthenticated and offers retry or skip
```

Provider web re-auth is used during onboarding because subscription-limit recovery depends on
the native subscription credential path. API keys can be imported or added later, but onboarding
must not steer users toward metered API-key setup when they intend to use Codex ChatGPT, Claude.ai,
Cursor, or Gemini subscription entitlements.

#### GUI Onboarding

In Step 6 (Agent Setup):

- Agents with `already_synced == true` display **Synced from Vault ✓** (or **Authenticated ✓**), are
  pre-selected, and **do not** show an "Import Credentials" button.
- Unauthenticated agents (`already_synced == false`) show:
  - **Import Credentials** button (if local system credentials are detected)
  - **Authenticate** button (if no system credentials, or to sign in via browser)

**Import flow:**

1. User clicks "Import Credentials"
2. Call `POST /api/onboard/import-credentials` with `{ "agent": "gemini", "account_name": "default" }`
3. Backend delegates to `ah credentials import gemini default` and seals the credential into the vault
4. On success:
   - Update UI: Show "Authenticated ✓"
   - Mark agent as authenticated in state
5. On failure:
   - Show error dialog: "Could not import credentials. Authenticate manually?"
   - Offer "Authenticate Now" or "Skip"

**Authenticate flow:**

1. User clicks "Authenticate".
2. UI chooses or creates an Agent Browser Profile for the account being authenticated (reusing a
   vault-synced browser profile when one matches).
3. Call `POST /api/onboard/reauth-provider` with `{ "agent": "...", "account_name": "...",
"browser_profile": "...", "timeout_seconds": 1800 }`.
4. Backend delegates to `ah credentials reauth <account> --method web --browser-profile <profile>`
   and seals the resulting credential into the vault.
5. Electron opens a provider-auth `BrowserWindow` bound to the requested profile/session if user
   interaction is required.
6. On success, re-query `GET /api/onboard/status` and mark the agent authenticated.

### Benefits

- **Single sign-in across machines**: Signing in on a second machine immediately brings down synced
  agent credentials and browser sessions without re-importing or re-authenticating
- **Zero-friction local onboarding**: First-time users with existing local agent installs import once,
  seal into the vault, and never repeat the ceremony on future hosts
- **Unified credential storage**: All credentials live in Agent Harbor's registry and E2E vault
- **Cross-platform**: Works on macOS (Keychain), Linux (config files / Secret Service), and Windows

---

## Testing Strategy

### TUI Onboarding Tests

**Unit Tests** (`crates/ah-core/src/onboard.rs`, `crates/ah-cli/src/onboard/wizard.rs`):

- `test_detect_multiplexers_returns_expected_format`
- `test_detect_agents_checks_registry_and_marks_vault_synced`
- `test_detect_browser_profiles_marks_already_synced_services`
- `test_step_plan_puts_connect_and_modes_first_and_skips_synced_browser_step`
- `test_persist_selections_writes_config_file_and_onboarding_completed_metadata`
- `test_config_roundtrip_idempotent`

**Integration Tests** (`crates/ah-cli/tests/onboard_wizard_e2e.rs`):

- `test_first_use_auto_triggers_onboarding_wizard` — launching `ah` / `ah tui` interactively when
  `[onboarding].completed` is unset automatically runs the onboarding wizard first
- `test_onboard_wizard_completes_without_crash`
- `test_onboard_with_no_multiplexers_fails_gracefully`
- `test_onboard_with_no_agents_fails_gracefully`
- `test_onboard_allows_unauthenticated_agents_before_login_step`
- `e2e_onboard_login_syncs_vault_and_skips_already_imported_credentials` — drives Step 1 sign-in
  against a server holding sealed agent credentials and browser profile cookies, verifies that vault
  sync materializes them into `accounts.toml` and `agent-browser-profiles`, and asserts that Step 4
  pre-selects the synced agents without prompting for local import and Step 5 skips the already-synced
  browser cookies
- `e2e_onboard_sign_in_enrolls_machine` — drives the wizard against a **real**
  `ah server` and a real daemon (only the LLM is mocked), completes the device
  flow, and asserts the machine appears in `GET /api/v1/executors` without any
  operator enrollment (no unattended `ah login`) anywhere in the test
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
2. Run `ah` (verify onboarding launches automatically on first use)
3. Sign in at Step 1 → Verify existing vault credentials and browser sessions sync immediately
4. Verify Step 4 pre-selects synced agents and Step 5 skips already-synced browser cookies
5. Check `~/.config/agent-harbor/config.toml` has `[onboarding].completed = true`
6. Run `ah` again → Verify it goes straight to TUI without re-prompting

### GUI Onboarding Tests

**Unit Tests** (TypeScript, the `unit` Playwright project):

- `electron-app/src/main/onboarding-wizard/__tests__/login-first-wizard.test.ts` - Login-first step
  ordering and numbering, dynamic skip after vault sync, sign-in polling, agent badges and
  pre-selection, browser-session offers (`onboarding wizard runs connect and vault sync before agent
and browser setup`)
- `electron-app/src/main/onboarding-wizard/__tests__/fleet-steps.test.ts` - Connect and run-modes
  decisions
- `electron-app/src/main/onboarding-wizard/__tests__/theme-step.test.ts` - the Theme step runs
  only while the account has no theme it knows, sits after Connect, is re-decided after a sign-in
  that brought one, and the wizard's starting theme (`themeSetting`, then the account's, then
  `system`)
- `webui/app/src/lib/__tests__/theme-account-sync.test.ts` - the account sync rules of
  [Themes.md THM-8](Design-System/Themes.md#thm-8-the-theme-is-an-account-preference)

**Integration Tests** (Playwright E2E, the `electron` project):

- `electron-app/tests/e2e/onboarding-login-first.spec.ts` -
  `e2e onboarding flow auto-launches on first use and skips vault-synced credentials`: against a
  real `ah server`, the wizard opens on first use, signs in on Step 2, waits for the vault pull,
  pre-selects the synced agent without an import (offering one only for the agent with a local
  login), offers only the local browser session the vault does not hold and migrates it without
  overwriting the synced one, and the completion persists (`config.toml`, and no wizard on the next
  launch)

- `test_wizard_flow_macos_fresh_install`
  - Launch app → Wizard opens automatically
  - Step 2 Sign In syncs vault credentials
  - Step 3 Theme: a card re-themes the wizard; Continue writes the account's `theme`
  - Step 4 Run Modes configures autostart and remote tasks
  - Verify daemon installation and FSKit activation steps
  - Verify Agent Setup pre-selects vault-synced agents and hides redundant Import buttons
  - Check config file written with `[onboarding].completed = true`
- `test_wizard_skip_completed_steps`
  - Pre-install daemon manually and pre-populate synced browser cookies
  - Launch wizard → Daemon step and Browser Migration step skipped
  - Verify step numbering adjusted
- `test_wizard_resume_after_restart`
  - Start wizard, complete Connect and Run Modes steps
  - Close app
  - Reopen → Wizard resumes at next incomplete step

**Mock Backend Tests:**

- Mock REST API responses (`/api/onboard/*`)
- Test UI rendering for `vault-synced`, `local-registry`, `system-importable`, and unauthenticated agent states
- Test error handling (network failure, timeout, invalid response)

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
# "Start Agent Harbor automatically when this computer starts." The run-at-startup
# setting: the always-registered startup service starts a daemon at login only
# when this is true (`ah server autostart status`).
autostart = true

# "Let me start tasks on this computer from anywhere." When true and a platform
# session exists, the daemon keeps an automatic executor enrollment live so work
# can be placed here (`ah server remote-tasks status`).
accept-remote-tasks = true

[onboarding]
# Metadata for tracking onboarding completion (prevents re-prompting on `ah` launch)
completed = true
completed_at = "2026-10-22T10:35:00Z"
version = "0.1.0"

[onboarding.session_import]
# Third-party session import preference from onboarding Advanced settings (default: "Import all")
enabled = true
agents = ["claude-code", "codex", "cursor", "opencode", "antigravity", "gemini", "copilot", "copilot-chat", "windsurf", "zed", "goose", "grok", "qwen", "muse", "zcode", "minimax-code"]
```

**Field Descriptions:**

- `multiplexer`: String (`"tmux"`, `"zellij"`, `"screen"`) or null for GUI users
- `agents`: Array of agent names (strings)
- `remote-server`: String — central control plane URL; see [Configuration.md](Configuration.md)
- `daemon.autostart`: Boolean — whether Agent Harbor starts with the computer
- `daemon.accept-remote-tasks`: Boolean — whether work may be placed on this computer
- `onboarding.completed`: Boolean flag (triggers automatic first-use onboarding when `false` or absent)
- `onboarding.completed_at`: ISO 8601 timestamp
- `onboarding.version`: Config schema version (for future migrations)
- `onboarding.session_import.enabled`: Boolean — whether third-party session import ran on onboarding completion (defaults to `true`)
- `onboarding.session_import.agents`: Array of canonical third-party agent IDs selected for import (defaults to all supported agents)

---

## UX Design Principles

### 1. **Login & Vault Sync First**

Ask the user to sign in at the beginning of onboarding so existing account data, E2E-encrypted
agent credentials, and browser sessions are pulled immediately — turning multi-machine setup into a
single sign-in rather than a repeated per-agent import ceremony.

### 2. **Smart Defaults & Smart Skipping**

Reduce cognitive load:

- Pre-select agents whose credentials were synced from the vault or already exist locally
- Automatically skip importing agent credentials or browser cookies that were already imported and synced
- Pre-select most popular multiplexer if multiple installed
- Re-running wizard: Use current config as defaults

### 3. **Progressive Disclosure**

Don't overwhelm users with all options at once:

- TUI: Focused modal steps with dynamic step count
- GUI: Guided flow with distinct screens for each concern

### 4. **Actionable Errors**

Every error provides next steps:

```text
❌ No multiplexer found
→ Install tmux: brew install tmux
→ Then run: ah onboard
```

### 5. **Platform Awareness**

Respect platform conventions:

- macOS: Use native authentication dialogs (osascript)
- Linux: Use systemd for daemon management
- Terminology: "LaunchDaemon" on macOS, "systemd service" on Linux

### 6. **Resumability & Skippability**

Respect user's time and don't block progress unnecessarily:

- Save progress automatically
- Sign-in: Can skip to stay local-only
- Daemon installation & FSKit activation: Can skip on first launch
- Per-agent authentication: Can skip individual agents (configure later)
- Manager name: Cannot be skipped; its say-it check, voice enrollment and always-on offer can

### 7. **Consistency**

Same backend logic, different presentation:

- TUI and GUI use identical detection, vault-sync, and smart-skip routines
- Same configuration file format (`[onboarding].completed = true`)
- Same credential import and vault-sealing mechanism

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

4. **Telemetry** (opt-in)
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
- [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md) - `ah login` and E2E credential vault sync
- [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md) - Registry & browser session vault sealing and materialization
- [Credentials-Management.md](Credentials-Management.md) - Credential import details
- [Packaging.md](Packaging.md) - Installation methods and packaging
- [2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org](../milestones/2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org) - Login-first onboarding and vault sync milestones
- [Packaging.plan.org](../milestones/Packaging.plan.org) - Packaging implementation milestones (M27-M30)
