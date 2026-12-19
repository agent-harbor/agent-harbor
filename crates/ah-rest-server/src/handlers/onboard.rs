// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Onboarding endpoints for GUI wizard
//!
//! These endpoints expose the shared onboarding logic from ah-core via REST API,
//! allowing the Electron GUI to use the same backend as the CLI wizard.

use crate::{ServerError, ServerResult, config::DeploymentMode, state::AppState};
use ah_core::onboard::{CredentialSource, DetectedBrowserProfile, OnboardingState, UserSelections};
use axum::extract::{Json, State};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use utoipa::ToSchema;

/// Response for GET /api/onboard/status
///
/// Returns comprehensive system state needed to initialize the onboarding wizard.
#[derive(Serialize, ToSchema)]
pub struct OnboardStatusResponse {
    /// Whether this machine is signed in, and what fleet it connects to
    /// (Fleet-Connect M6). Absent when this server has no onboarding backend.
    ///
    /// Spelled camelCase, unlike its snake_case neighbours: the fields around
    /// it predate this surface, and the M6 contract the GUI reads — including
    /// every field inside these two blocks — is camelCase throughout. Renaming
    /// the older keys would break existing callers for tidiness alone.
    #[serde(rename = "platformConnection", skip_serializing_if = "Option::is_none")]
    pub platform_connection: Option<PlatformConnectionBody>,
    /// Every resident mode's resolved state (Fleet-Connect M6).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modes: Option<ResidentModesBody>,
    /// Whether onboarding has been completed
    pub onboarding_completed: bool,
    /// Platform (darwin, linux, windows)
    pub platform: String,
    /// macOS daemon status
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon: Option<DaemonStatus>,
    /// CLI symlink status (macOS)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_symlink: Option<CliSymlinkStatus>,
    /// FSKit extension status (macOS)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fskit_extension: Option<FskitStatus>,
    /// Detected terminal multiplexers
    pub multiplexers: Vec<MultiplexerInfo>,
    /// Detected AI coding agents
    pub agents: Vec<AgentInfo>,
    /// Current configuration from config.toml
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_config: Option<CurrentConfig>,
    /// Third-party session import catalog and saved preference (Advanced settings)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_import: Option<OnboardingSessionImportStatus>,
}

/// One supported third-party agent in the onboarding session-import tree.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SessionImportAgentInfo {
    /// Canonical `SessionFileAgent` identifier (e.g. `"claude-code"`, `"codex"`).
    pub id: String,
    /// Human-readable display label (e.g. `"Claude Code"`, `"Codex"`).
    pub display_name: String,
}

/// Third-party session import state reported by `GET /api/onboard/status`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OnboardingSessionImportStatus {
    /// Whether importing existing third-party sessions on completion is enabled (default: `true`).
    pub enabled: bool,
    /// Selected canonical agent IDs (defaults to all supported agents).
    pub agents: Vec<String>,
    /// All third-party agents supported for native session import.
    pub supported_agents: Vec<SessionImportAgentInfo>,
}

/// Daemon installation status (macOS only)
#[derive(Serialize, ToSchema)]
pub struct DaemonStatus {
    /// Whether the daemon is installed
    pub installed: bool,
    /// Whether the daemon is running
    pub running: bool,
    /// Path to LaunchDaemon plist
    pub plist_path: String,
    /// Path to daemon socket
    pub socket_path: String,
}

/// CLI symlink status (macOS only)
#[derive(Serialize, ToSchema)]
pub struct CliSymlinkStatus {
    /// Whether the symlink exists
    pub exists: bool,
    /// Path to the symlink
    pub path: String,
    /// Target of the symlink (if exists)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// FSKit extension status (macOS only)
#[derive(Serialize, ToSchema)]
pub struct FskitStatus {
    /// Whether the extension is activated
    pub activated: bool,
    /// Bundle ID of the extension
    pub bundle_id: String,
}

/// Terminal multiplexer information
#[derive(Serialize, ToSchema)]
pub struct MultiplexerInfo {
    /// Identifier (tmux, zellij, screen)
    pub name: String,
    /// Full path to the binary
    pub path: String,
    /// Version string
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// AI coding agent information
#[derive(Serialize, ToSchema)]
pub struct AgentInfo {
    /// Agent identifier (codex, claude-code, etc.)
    pub name: String,
    /// Whether the agent is installed
    pub installed: bool,
    /// Whether the agent is authenticated
    pub authenticated: bool,
    /// Whether the credential is already held by Agent Harbor (vault or registry)
    pub already_synced: bool,
    /// Provenance of the agent credential
    #[schema(value_type = String)]
    pub credential_source: CredentialSource,
    /// Path to agent config (if available)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
}

/// Current configuration from config.toml
#[derive(Serialize, ToSchema)]
pub struct CurrentConfig {
    /// Selected multiplexer (null if not set)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiplexer: Option<String>,
    /// Selected agents
    pub agents: Vec<String>,
}

/// Request for POST /api/onboard/system-setup
#[derive(Deserialize, ToSchema)]
pub struct SystemSetupRequest {
    /// Whether to install the daemon
    pub install_daemon: bool,
    /// Whether to create the CLI symlink
    pub create_cli_symlink: bool,
}

/// Response for POST /api/onboard/system-setup
#[derive(Serialize, ToSchema)]
pub struct SystemSetupResponse {
    /// Whether the daemon was installed
    pub daemon_installed: bool,
    /// Whether the CLI symlink was created
    pub cli_symlink_created: bool,
    /// Any errors that occurred
    pub errors: Vec<String>,
}

/// Request for POST /api/onboard/select-tools
#[derive(Deserialize, ToSchema)]
pub struct SelectToolsRequest {
    /// Selected multiplexer (null for GUI-only users)
    #[serde(default)]
    pub multiplexer: Option<String>,
    /// Selected agents
    pub agents: Vec<String>,
}

/// Response for POST /api/onboard/select-tools
#[derive(Serialize, ToSchema)]
pub struct SelectToolsResponse {
    /// Whether the operation succeeded
    pub success: bool,
    /// Path to the config file
    pub config_path: String,
}

/// Request for POST /api/onboard/import-credentials
#[derive(Deserialize, ToSchema)]
pub struct ImportCredentialsRequest {
    /// Agent identifier (codex, claude-code, etc.)
    pub agent: String,
    /// Account name for the credentials
    pub account_name: String,
}

/// Response for POST /api/onboard/import-credentials
#[derive(Serialize, ToSchema)]
pub struct ImportCredentialsResponse {
    /// Whether the operation succeeded
    pub success: bool,
    /// Path from which credentials were imported
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
    /// Why the import did not happen, in the user's terms
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request for POST /api/onboard/reauth-provider
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReauthProviderRequest {
    /// Agent identifier (codex, claude-code, etc.)
    pub agent: String,
    /// Account name whose credential is re-authenticated
    pub account_name: String,
    /// Managed browser profile the provider login runs in
    #[serde(default)]
    pub browser_profile: Option<String>,
    /// The longest wait for the login, in seconds
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

/// Response for POST /api/onboard/reauth-provider
#[derive(Serialize, ToSchema)]
pub struct ReauthProviderResponse {
    pub success: bool,
    /// Always `web` for this endpoint
    pub method: String,
    pub browser_profile: String,
    /// Why the re-authentication did not happen, in the user's terms
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Browser profile with AI service cookie status
#[derive(Serialize, ToSchema)]
pub struct BrowserProfileInfo {
    /// Browser name (e.g. "Google Chrome", "Firefox")
    pub browser_name: String,
    /// Profile name within the browser (e.g. "Default", "Profile 1")
    pub profile_name: String,
    /// Path to the profile data directory
    pub profile_path: String,
    /// AI services with active cookies in this profile
    pub services: Vec<ServiceInfo>,
}

/// Cookie presence status for one AI service
#[derive(Serialize, ToSchema)]
pub struct ServiceInfo {
    /// Service name (e.g. "ChatGPT", "Claude")
    pub service: String,
    /// Whether active session cookies were found
    pub has_cookies: bool,
    /// Whether Agent Harbor's managed browser profile already holds a session
    /// for this service (for example, materialized by the post-sign-in vault
    /// pull). The GUI migrates, and offers to migrate, only services where
    /// this is `false` (User-Onboarding.md, GUI Step 7).
    pub already_synced: bool,
}

/// Response for GET /api/onboard/browser-profiles
#[derive(Serialize, ToSchema)]
pub struct BrowserProfilesResponse {
    /// Browser profiles with at least one active AI service session
    pub profiles: Vec<BrowserProfileInfo>,
}

/// Request for POST /api/onboard/migrate-cookies
#[derive(Deserialize, ToSchema)]
pub struct MigrateCookiesRequest {
    /// Paths to source browser profiles to migrate cookies from
    pub profile_paths: Vec<String>,
}

/// Result of migrating cookies from one profile
#[derive(Serialize, ToSchema)]
pub struct MigrationResultInfo {
    /// Source profile display name
    pub source: String,
    /// Number of cookies written
    pub cookies_written: usize,
    /// Number of cookies skipped
    pub cookies_skipped: usize,
    /// Warning messages
    pub warnings: Vec<String>,
}

/// Response for POST /api/onboard/migrate-cookies
#[derive(Serialize, ToSchema)]
pub struct MigrateCookiesResponse {
    /// Migration results for each requested profile
    pub results: Vec<MigrationResultInfo>,
}

fn default_true() -> bool {
    true
}

/// Third-party session import settings sent to `POST /api/onboard/complete`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CompleteSessionImportRequest {
    /// Whether to import existing sessions from third-party agents (default: `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Canonical third-party agent IDs to import (e.g. `["claude-code", "codex"]`).
    /// When omitted and `enabled` is `true`, imports all supported agents.
    #[serde(default)]
    pub agents: Option<Vec<String>>,
}

/// Optional request body for `POST /api/onboard/complete`.
///
/// An empty body or omitted `session_import` defaults to importing all
/// supported third-party agents (`"Import all"`).
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct CompleteRequest {
    #[serde(default)]
    pub session_import: Option<CompleteSessionImportRequest>,
}

/// Summary of third-party session import triggered by `POST /api/onboard/complete`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompleteSessionImportSummary {
    /// Whether third-party session import was enabled in the resolved settings.
    pub enabled: bool,
    /// Whether an import run was actually triggered on the local server.
    pub triggered: bool,
    /// True when the import is still continuing in the background.
    pub in_progress: bool,
    /// Sessions newly imported/updated during the completion window.
    pub imported: u64,
    /// Sessions skipped (unchanged, excluded, or empty).
    pub skipped: u64,
    /// Sessions that failed to import.
    pub failed: u64,
    /// Canonical agent IDs selected for import.
    pub agents: Vec<String>,
    /// Non-fatal error if the import could not be started or failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response for POST /api/onboard/complete
#[derive(Serialize, ToSchema)]
pub struct CompleteResponse {
    /// Whether the operation succeeded
    pub success: bool,
    /// Timestamp when onboarding was completed
    pub onboarding_completed_at: String,
    /// Third-party session import outcome on completion
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_import: Option<CompleteSessionImportSummary>,
}

/// Response for POST /api/onboard/enable-fskit
#[derive(Serialize, ToSchema)]
pub struct EnableFskitResponse {
    /// Whether the operation succeeded
    pub success: bool,
    /// Whether the extension was newly enabled (false if already enabled)
    pub newly_enabled: bool,
    /// Whether the extension is now active
    pub activated: bool,
    /// Error message if the operation failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn ensure_local_browser_profile_onboarding(state: &AppState) -> ServerResult<()> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return Err(ServerError::Forbidden(
            "server-local browser profile onboarding is only available in single-user mode"
                .to_string(),
        ));
    }

    Ok(())
}

fn authorize_migration_profile_path(
    requested: &str,
    detected_profiles: &[DetectedBrowserProfile],
) -> Result<PathBuf, String> {
    let requested_path = PathBuf::from(requested);
    if !requested_path.is_absolute() {
        return Err("browser profile path must be absolute".to_string());
    }

    let requested_path = canonicalize_profile_path(&requested_path).map_err(|err| {
        format!("browser profile path must resolve to a discovered local profile: {err}")
    })?;

    let is_allowed = detected_profiles.iter().any(|profile| {
        canonicalize_profile_path(&profile.profile_path)
            .map(|allowed_path| allowed_path == requested_path)
            .unwrap_or(false)
    });

    if !is_allowed {
        return Err(
            "browser profile path must match a currently discovered local browser profile"
                .to_string(),
        );
    }

    Ok(requested_path)
}

fn canonicalize_profile_path(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize()
}

// ---------------------------------------------------------------------------
// Fleet-Connect M6: the two onboarding decisions, over REST
// ---------------------------------------------------------------------------

/// The wire form of [`ah_core::onboard::connection::PlatformConnectionStatus`].
///
/// A deliberate re-declaration rather than a re-export: this is the GUI's
/// contract, and the anti-requirement that no executor id, bootstrap token or
/// QUIC URL reaches the wizard is enforced by what this struct does NOT carry.
/// Widening it is then a visible change to a type whose doc says why.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlatformConnectionBody {
    pub signed_in: bool,
    pub server: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub device_name: String,
    /// `connected | connecting | offline | denied | none`.
    pub enrollment_state: String,
    /// Machines in the user's fleet, when the server reported it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_size: Option<u32>,
    /// Why the enrollment is `denied` or `offline`, in the user's terms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The one sentence the success panel shows, or absent when there is
    /// nothing truthful to say yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// What the post-sign-in vault pull brought onto this machine, or absent
    /// when no pull has run in this server's process.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_sync: Option<VaultSyncBody>,
}

/// The post-sign-in vault pull, as the wizard reads it. camelCase like the
/// connection block that carries it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct VaultSyncBody {
    /// The pull and the materialization both ran.
    pub synced: bool,
    /// Onboarding agent ids whose credential the pull materialized.
    pub synced_agents: Vec<String>,
    /// Managed browser profiles the pull materialized.
    pub synced_browser_profiles: Vec<String>,
    /// AI services with a session in a materialized browser profile.
    pub synced_services: Vec<String>,
    /// Why the sync was incomplete. Never fatal: sign-in still succeeded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<&ah_core::onboard::connection::VaultSyncSummary> for VaultSyncBody {
    fn from(summary: &ah_core::onboard::connection::VaultSyncSummary) -> Self {
        Self {
            synced: summary.synced,
            synced_agents: summary.synced_agents.clone(),
            synced_browser_profiles: summary.synced_browser_profiles.clone(),
            synced_services: summary.synced_services.clone(),
            error: summary.error.clone(),
        }
    }
}

impl From<&ah_core::onboard::connection::PlatformConnectionStatus> for PlatformConnectionBody {
    fn from(status: &ah_core::onboard::connection::PlatformConnectionStatus) -> Self {
        Self {
            signed_in: status.signed_in,
            server: status.server.clone(),
            account: status.account.clone(),
            device_name: status.device_name.clone(),
            enrollment_state: serde_json::to_value(status.enrollment.state)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "none".to_owned()),
            fleet_size: status.enrollment.fleet_size,
            reason: status.enrollment.error.clone(),
            summary: status.fleet_summary(),
            vault_sync: status.vault_sync.as_ref().map(Into::into),
        }
    }
}

/// One mode's resolved state, as the GUI renders it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModeStatusBody {
    pub enabled: bool,
    /// False when the toggle must render disabled.
    pub available: bool,
    /// Why it is disabled, already phrased for a human.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl From<&ah_core::resident::ModeStatus> for ModeStatusBody {
    fn from(status: &ah_core::resident::ModeStatus) -> Self {
        Self {
            enabled: status.enabled,
            available: status.available(),
            reason: status.unavailable_reason.as_ref().map(|r| r.message()),
        }
    }
}

/// Every mode's resolved state.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResidentModesBody {
    pub autostart: ModeStatusBody,
    pub accept_remote_tasks: ModeStatusBody,
    pub quick_launch_shortcuts: ModeStatusBody,
    pub always_on_voice: ModeStatusBody,
}

impl From<&ah_core::resident::ResidentModes> for ResidentModesBody {
    fn from(modes: &ah_core::resident::ResidentModes) -> Self {
        Self {
            autostart: (&modes.autostart).into(),
            accept_remote_tasks: (&modes.accept_remote_tasks).into(),
            quick_launch_shortcuts: (&modes.quick_launch_shortcuts).into(),
            always_on_voice: (&modes.always_on_voice).into(),
        }
    }
}

/// `POST /api/onboard/sign-in` — optionally naming a different server.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SignInRequest {
    #[serde(default)]
    pub server: Option<String>,
}

/// What the wizard shows while a sign-in is pending.
///
/// The call returns as soon as there is something to display; it never waits
/// for the human to finish, because onboarding must not block on someone
/// walking to another device. The caller polls
/// `GET /api/onboard/sign-in/status` for the outcome.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SignInPromptBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
}

/// `POST /api/onboard/modes` — switch one mode.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetModeRequest {
    /// `autostart` or `accept-remote-tasks`.
    pub mode: String,
    pub enabled: bool,
}

/// GET /api/onboard/status - Get comprehensive onboarding status
///
/// Returns all information needed to initialize the onboarding wizard, including
/// detected tools, system status, and current configuration.
#[utoipa::path(
    get,
    path = "/api/onboard/status",
    responses(
        (status = 200, description = "Onboarding status", body = OnboardStatusResponse)
    ),
    tag = "onboarding"
)]
pub async fn get_status(
    axum::extract::State(app): axum::extract::State<crate::state::AppState>,
) -> ServerResult<Json<OnboardStatusResponse>> {
    let state = OnboardingState::detect().await?;

    // Fleet-Connect M6. Both blocks are absent rather than defaulted when this
    // server has no onboarding backend: a wizard that read `signedIn: false`
    // from a server that cannot tell would show a sign-in step for a machine
    // that may already be signed in.
    let (platform_connection, modes) = match app.onboarding.as_ref() {
        Some(backend) => (
            backend.detect_platform_connection().await.ok().as_ref().map(Into::into),
            backend.detect_modes().await.ok().as_ref().map(Into::into),
        ),
        None => (None, None),
    };

    // Determine platform
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "unknown"
    }
    .to_string();

    // Convert multiplexers
    let multiplexers = state
        .multiplexers
        .iter()
        .filter(|m| m.available)
        .map(|m| MultiplexerInfo {
            name: m.id.clone(),
            path: format!("/usr/bin/{}", m.id), // Placeholder - TODO: store actual path
            version: m.version.clone(),
        })
        .collect();

    // Convert agents
    let agents = state
        .agents
        .iter()
        .map(|a| AgentInfo {
            name: a.id.clone(),
            installed: a.available,
            authenticated: a.authenticated,
            already_synced: a.already_synced,
            credential_source: a.credential_source,
            config_path: None, // TODO: Add config_path to DetectedAgent
        })
        .collect();

    // Convert current config
    let current_config = state.current_selections.as_ref().map(|sel| CurrentConfig {
        multiplexer: if sel.multiplexer.is_empty() {
            None
        } else {
            Some(sel.multiplexer.clone())
        },
        agents: sel.agents.clone(),
    });

    // macOS-specific status (placeholders for now)
    let (daemon, cli_symlink, fskit_extension) = if cfg!(target_os = "macos") {
        (
            Some(DaemonStatus {
                installed: state.daemon_installed,
                running: false, // TODO: Check if daemon is running
                plist_path: "/Library/LaunchDaemons/com.agentharbor.daemon.plist".to_string(),
                socket_path: "/var/run/agent-harbor/ah-fs-snapshots-daemon".to_string(),
            }),
            Some(CliSymlinkStatus {
                exists: state.cli_symlink_exists,
                path: "/usr/local/bin/ah".to_string(),
                target: None, // TODO: Read symlink target
            }),
            Some(FskitStatus {
                activated: state.fskit_activated,
                bundle_id: "com.agentharbor.AgentHarborFSKitExtension".to_string(),
            }),
        )
    } else {
        (None, None, None)
    };

    // The `[onboarding].completed` record in the user config, with the
    // upgrade rule for configs from before it existed (see `is_onboarding_completed`).
    let onboarding_completed = ah_core::onboard::is_onboarding_completed();
    let session_import_pref = ah_core::onboard::read_session_import_preference();
    let session_import = Some(OnboardingSessionImportStatus {
        enabled: session_import_pref.enabled,
        agents: session_import_pref.agents,
        supported_agents: ah_core::onboard::THIRD_PARTY_SESSION_IMPORT_AGENTS
            .iter()
            .map(|agent| SessionImportAgentInfo {
                id: agent.id.to_string(),
                display_name: agent.display_name.to_string(),
            })
            .collect(),
    });

    Ok(Json(OnboardStatusResponse {
        platform_connection,
        modes,
        onboarding_completed,
        platform,
        daemon,
        cli_symlink,
        fskit_extension,
        multiplexers,
        agents,
        current_config,
        session_import,
    }))
}

/// POST /api/onboard/sign-in — start the device grant for this machine.
///
/// Returns as soon as the grant is issued, carrying the code the GUI must
/// show. Onboarding never blocks on the human finishing: the wizard polls
/// `GET /api/onboard/sign-in/status` and is free to move on while it is
/// `connecting`.
#[utoipa::path(
    post,
    path = "/api/onboard/sign-in",
    responses((status = 200, description = "What to show while signing in", body = SignInPromptBody)),
    tag = "onboarding"
)]
pub async fn sign_in(
    axum::extract::State(app): axum::extract::State<crate::state::AppState>,
    body: Option<Json<SignInRequest>>,
) -> ServerResult<Json<SignInPromptBody>> {
    let backend = onboarding_backend(&app)?;
    let server = body.and_then(|Json(req)| req.server);
    let prompt = backend
        .start_sign_in(server.as_deref())
        .await
        .map_err(|e| crate::ServerError::Internal(format!("start signing in: {e}")))?;
    Ok(Json(SignInPromptBody {
        verification_uri: prompt.verification_uri,
        verification_uri_complete: prompt.verification_uri_complete,
        user_code: prompt.user_code,
    }))
}

/// GET /api/onboard/sign-in/status — what the daemon's reconciliation produced.
#[utoipa::path(
    get,
    path = "/api/onboard/sign-in/status",
    responses((status = 200, description = "Sign-in status", body = PlatformConnectionBody)),
    tag = "onboarding"
)]
pub async fn sign_in_status(
    axum::extract::State(app): axum::extract::State<crate::state::AppState>,
) -> ServerResult<Json<PlatformConnectionBody>> {
    let backend = onboarding_backend(&app)?;
    let status = backend.detect_platform_connection().await.map_err(|e| {
        crate::ServerError::Internal(format!("resolve the platform connection: {e}"))
    })?;
    Ok(Json((&status).into()))
}

/// POST /api/onboard/modes — switch one resident mode.
///
/// Answers with the resolved state of EVERY mode rather than echoing the
/// request, so a change that could not be applied is visible as still-disabled
/// with a reason instead of being assumed to have worked.
#[utoipa::path(
    post,
    path = "/api/onboard/modes",
    request_body = SetModeRequest,
    responses((status = 200, description = "Every mode's resolved state", body = ResidentModesBody)),
    tag = "onboarding"
)]
pub async fn set_mode(
    axum::extract::State(app): axum::extract::State<crate::state::AppState>,
    Json(req): Json<SetModeRequest>,
) -> ServerResult<Json<ResidentModesBody>> {
    use ah_core::resident::ResidentMode;

    let backend = onboarding_backend(&app)?;
    let mode = match req.mode.as_str() {
        "autostart" => ResidentMode::Autostart,
        "accept-remote-tasks" | "acceptRemoteTasks" => ResidentMode::AcceptRemoteTasks,
        other => {
            return Err(crate::ServerError::BadRequest(format!(
                "unknown resident mode '{other}'"
            )));
        }
    };

    // A mode the platform refuses is not a server error: the answer is the
    // resolved state, which will show it still disabled with the reason.
    match backend.set_mode(mode, req.enabled).await {
        Ok(modes) => Ok(Json((&modes).into())),
        Err(_) => {
            let modes = backend.detect_modes().await.map_err(|e| {
                crate::ServerError::Internal(format!("resolve the resident modes: {e}"))
            })?;
            Ok(Json((&modes).into()))
        }
    }
}

/// The injected backend, or a plain refusal when this server has none.
fn onboarding_backend(
    app: &crate::state::AppState,
) -> ServerResult<&std::sync::Arc<dyn ah_core::onboard::connection::OnboardingBackend>> {
    app.onboarding.as_ref().ok_or_else(|| {
        crate::ServerError::NotImplemented(
            "this server was built without an onboarding backend".to_string(),
        )
    })
}

/// POST /api/onboard/system-setup - Install daemon and/or create CLI symlink
///
/// Performs macOS-specific system setup operations. This endpoint is only relevant
/// on macOS platforms.
#[utoipa::path(
    post,
    path = "/api/onboard/system-setup",
    request_body = SystemSetupRequest,
    responses(
        (status = 200, description = "System setup completed", body = SystemSetupResponse),
        (status = 501, description = "Not implemented on this platform")
    ),
    tag = "onboarding"
)]
pub async fn system_setup(
    Json(_req): Json<SystemSetupRequest>,
) -> ServerResult<Json<SystemSetupResponse>> {
    // TODO: Implement daemon installation and CLI symlink creation
    // For now, return unimplemented on all platforms
    if !cfg!(target_os = "macos") {
        return Err(crate::ServerError::NotImplemented(
            "System setup is only available on macOS".to_string(),
        ));
    }

    // Placeholder implementation
    Ok(Json(SystemSetupResponse {
        daemon_installed: false,
        cli_symlink_created: false,
        errors: vec!["System setup not yet implemented".to_string()],
    }))
}

/// POST /api/onboard/select-tools - Persist multiplexer and agent selections
///
/// Saves user selections to the configuration file.
#[utoipa::path(
    post,
    path = "/api/onboard/select-tools",
    request_body = SelectToolsRequest,
    responses(
        (status = 200, description = "Selections saved", body = SelectToolsResponse),
        (status = 400, description = "Invalid request")
    ),
    tag = "onboarding"
)]
pub async fn select_tools(
    Json(req): Json<SelectToolsRequest>,
) -> ServerResult<Json<SelectToolsResponse>> {
    // Validate request
    if req.agents.is_empty() {
        return Err(crate::ServerError::BadRequest(
            "At least one agent must be selected".to_string(),
        ));
    }

    // Create UserSelections
    let selections = UserSelections {
        multiplexer: req.multiplexer.unwrap_or_default(),
        agents: req.agents,
    };

    // A selection an administrator pinned below the user scope (a system pin
    // on `multiplexer`, say) is refused with 409 naming the key, the pinning
    // scope and the pinned path, before anything is written: this response
    // cannot report a partial save, and `success: true` for a value the merge
    // discards is the failure `specs/Configuration.md` §"Admin-enforced values"
    // forbids. (Kept out of the doc comment, which is the OpenAPI description.)
    let pins = ah_core::onboard::user_scope_pins()?;
    select_tools_refusal(&pins)?;

    // Persist selections. Completion is not recorded here: the wizard may still
    // be abandoned, and only POST /api/onboard/complete marks the run done.
    let config_path = ah_core::onboard::user_config_path();
    ah_core::onboard::persist_selections_at(&config_path, &selections, &pins, false)?;
    let config_path = config_path.to_string_lossy().to_string();

    Ok(Json(SelectToolsResponse {
        success: true,
        config_path,
    }))
}

/// `409 Conflict` naming every onboarding selection a pin keeps out of the user
/// scope, or `Ok` when none is pinned.
fn select_tools_refusal(pins: &config_core::provenance::Provenance) -> ServerResult<()> {
    let enforced = ah_core::onboard::enforced_selection_keys(pins);
    if enforced.is_empty() {
        return Ok(());
    }
    let reasons: Vec<String> = enforced.iter().map(ToString::to_string).collect();
    Err(crate::ServerError::Conflict(format!(
        "{}; nothing was saved, and the admin-enforced value is in effect",
        reasons.join("; ")
    )))
}

/// POST /api/onboard/import-credentials - Import credentials from system locations
///
/// Attempts to import credentials for the specified agent from known system locations.
#[utoipa::path(
    post,
    path = "/api/onboard/import-credentials",
    request_body = ImportCredentialsRequest,
    responses(
        (status = 200, description = "Credentials imported", body = ImportCredentialsResponse),
        (status = 404, description = "No credentials found"),
        (status = 400, description = "Invalid request")
    ),
    tag = "onboarding"
)]
pub async fn import_credentials(
    axum::extract::State(app): axum::extract::State<crate::state::AppState>,
    Json(req): Json<ImportCredentialsRequest>,
) -> ServerResult<Json<ImportCredentialsResponse>> {
    // The backend imports into the registry and seals the credential into the
    // vault, so the user's other machines receive it. A refusal is an answer
    // the wizard shows, not a server error.
    let result = match app.onboarding.as_ref() {
        Some(backend) => backend.import_credentials(&req.agent, &req.account_name).await,
        None => Err(anyhow::anyhow!(
            "this server was built without an onboarding backend"
        )),
    };
    Ok(Json(match result {
        Ok(()) => ImportCredentialsResponse {
            success: true,
            imported_from: None,
            error: None,
        },
        Err(error) => ImportCredentialsResponse {
            success: false,
            imported_from: None,
            error: Some(format!("{error:#}")),
        },
    }))
}

/// POST /api/onboard/reauth-provider - Re-authenticate an account through the
/// provider's web login, in a managed browser profile.
///
/// Blocks until the login completes or `timeout_seconds` (default 1800) runs
/// out, because the human completes it in a browser window the wizard opens.
#[utoipa::path(
    post,
    path = "/api/onboard/reauth-provider",
    request_body = ReauthProviderRequest,
    responses(
        (status = 200, description = "Re-authentication result", body = ReauthProviderResponse)
    ),
    tag = "onboarding"
)]
pub async fn reauth_provider(
    axum::extract::State(app): axum::extract::State<crate::state::AppState>,
    Json(req): Json<ReauthProviderRequest>,
) -> ServerResult<Json<ReauthProviderResponse>> {
    let browser_profile = req.browser_profile.unwrap_or_else(|| "default".to_owned());
    let timeout_seconds = req.timeout_seconds.unwrap_or(1800);
    let result = match app.onboarding.as_ref() {
        Some(backend) => {
            backend
                .reauth_provider(
                    &req.agent,
                    &req.account_name,
                    &browser_profile,
                    timeout_seconds,
                )
                .await
        }
        None => Err(anyhow::anyhow!(
            "this server was built without an onboarding backend"
        )),
    };
    Ok(Json(match result {
        Ok(()) => ReauthProviderResponse {
            success: true,
            method: "web".to_owned(),
            browser_profile,
            error: None,
        },
        Err(error) => ReauthProviderResponse {
            success: false,
            method: "web".to_owned(),
            browser_profile,
            error: Some(format!("{error:#}")),
        },
    }))
}

/// GET /api/onboard/browser-profiles - Discover browser profiles with AI service cookies
///
/// Scans installed browsers for profiles that contain active AI service sessions
/// (ChatGPT, Claude, Gemini, Grok). Only profiles with at least one active
/// service are returned.
#[utoipa::path(
    get,
    path = "/api/onboard/browser-profiles",
    responses(
        (status = 200, description = "Browser profiles discovered", body = BrowserProfilesResponse)
    ),
    tag = "onboarding"
)]
pub async fn get_browser_profiles(
    State(state): State<AppState>,
) -> ServerResult<Json<BrowserProfilesResponse>> {
    ensure_local_browser_profile_onboarding(&state)?;
    let detected = ah_core::onboard::detect_browser_profiles();

    let profiles = detected
        .into_iter()
        .map(|p| BrowserProfileInfo {
            browser_name: p.browser_name,
            profile_name: p.profile_name,
            profile_path: p.profile_path.to_string_lossy().to_string(),
            services: p
                .services
                .into_iter()
                .map(|s| ServiceInfo {
                    service: s.service,
                    has_cookies: s.has_cookies,
                    already_synced: s.already_synced,
                })
                .collect(),
        })
        .collect();

    Ok(Json(BrowserProfilesResponse { profiles }))
}

/// POST /api/onboard/migrate-cookies - Migrate browser cookies to agent profile
///
/// Copies AI service session cookies from the specified browser profiles into
/// the agent browser profile for use by coding agents.
#[utoipa::path(
    post,
    path = "/api/onboard/migrate-cookies",
    request_body = MigrateCookiesRequest,
    responses(
        (status = 200, description = "Migration completed", body = MigrateCookiesResponse),
        (status = 400, description = "Invalid request")
    ),
    tag = "onboarding"
)]
pub async fn migrate_cookies(
    State(state): State<AppState>,
    Json(req): Json<MigrateCookiesRequest>,
) -> ServerResult<Json<MigrateCookiesResponse>> {
    ensure_local_browser_profile_onboarding(&state)?;
    let mut results = Vec::new();
    let detected_profiles = ah_core::onboard::detect_browser_profiles();

    for path_str in &req.profile_paths {
        let path = match authorize_migration_profile_path(path_str, &detected_profiles) {
            Ok(path) => path,
            Err(err) => {
                results.push(MigrationResultInfo {
                    source: path_str.clone(),
                    cookies_written: 0,
                    cookies_skipped: 0,
                    warnings: vec![format!("Migration failed: {err}")],
                });
                continue;
            }
        };
        // With a backend the copy is also sealed into the vault; without one
        // the copy is all that can happen here.
        let migrated = match state.onboarding.as_ref() {
            Some(backend) => backend.migrate_browser_cookies(&path).await,
            None => ah_core::onboard::migrate_browser_cookies(&path),
        };
        match migrated {
            Ok(result) => results.push(MigrationResultInfo {
                source: result.source,
                cookies_written: result.cookies_written,
                cookies_skipped: result.cookies_skipped,
                warnings: result.warnings,
            }),
            Err(e) => results.push(MigrationResultInfo {
                source: path_str.clone(),
                cookies_written: 0,
                cookies_skipped: 0,
                warnings: vec![format!("Migration failed: {e}")],
            }),
        }
    }

    Ok(Json(MigrateCookiesResponse { results }))
}

/// POST /api/onboard/complete - Mark onboarding as completed
///
/// Records that the onboarding process has been completed successfully,
/// persists the user's third-party session import preference (defaulting to
/// importing all supported third-party agents), and triggers the local
/// third-party session import when enabled so existing sessions appear in the
/// workspace sidebar immediately.
#[utoipa::path(
    post,
    path = "/api/onboard/complete",
    request_body(content = Option<CompleteRequest>, description = "Optional completion settings including third-party session import preferences"),
    responses(
        (status = 200, description = "Onboarding marked complete", body = CompleteResponse),
        (status = 400, description = "Invalid third-party session import agent")
    ),
    tag = "onboarding"
)]
pub async fn complete(
    State(app): State<AppState>,
    body: axum::body::Bytes,
) -> ServerResult<Json<CompleteResponse>> {
    let request: CompleteRequest = if body.iter().all(u8::is_ascii_whitespace) {
        CompleteRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|err| {
            crate::ServerError::BadRequest(format!("invalid completion payload: {err}"))
        })?
    };

    let resolved_import = match request.session_import {
        Some(req) => {
            ah_core::onboard::OnboardingSessionImportConfig::resolve(req.enabled, req.agents)
                .map_err(crate::ServerError::BadRequest)?
        }
        None => ah_core::onboard::OnboardingSessionImportConfig::import_all(),
    };

    // Writes `[onboarding].completed = true` (with its time and version) and
    // `[onboarding.session_import]` to the user config in one atomic CAS edit.
    let onboarding_completed_at =
        ah_core::onboard::mark_onboarding_completed_with_session_import(&resolved_import)?;

    let session_import_summary = if resolved_import.enabled
        && !resolved_import.agents.is_empty()
        && !matches!(app.config.deployment_mode, DeploymentMode::MultiTenant)
    {
        if let Some(backend) = app.onboarding.as_ref() {
            let local_url = (app.config.bind_addr.port() != 0).then(|| {
                let ip = if app.config.bind_addr.ip().is_unspecified() {
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                } else {
                    app.config.bind_addr.ip()
                };
                format!("http://{ip}:{}", app.config.bind_addr.port())
            });
            match backend
                .import_third_party_sessions(&resolved_import.agents, local_url.as_deref())
                .await
            {
                Ok(summary) => Some(CompleteSessionImportSummary {
                    enabled: true,
                    triggered: summary.triggered,
                    in_progress: summary.in_progress,
                    imported: summary.imported,
                    skipped: summary.skipped,
                    failed: summary.failed,
                    agents: if summary.agents.is_empty() {
                        resolved_import.agents.clone()
                    } else {
                        summary.agents
                    },
                    error: summary.error,
                }),
                Err(err) => {
                    tracing::warn!(
                        error = %format!("{err:#}"),
                        "third-party session import after onboarding completion failed"
                    );
                    Some(CompleteSessionImportSummary {
                        enabled: true,
                        triggered: false,
                        in_progress: false,
                        imported: 0,
                        skipped: 0,
                        failed: 0,
                        agents: resolved_import.agents.clone(),
                        error: Some(format!("{err:#}")),
                    })
                }
            }
        } else {
            Some(CompleteSessionImportSummary {
                enabled: true,
                triggered: false,
                in_progress: false,
                imported: 0,
                skipped: 0,
                failed: 0,
                agents: resolved_import.agents.clone(),
                error: None,
            })
        }
    } else {
        Some(CompleteSessionImportSummary {
            enabled: resolved_import.enabled,
            triggered: false,
            in_progress: false,
            imported: 0,
            skipped: 0,
            failed: 0,
            agents: resolved_import.agents.clone(),
            error: None,
        })
    };

    Ok(Json(CompleteResponse {
        success: true,
        onboarding_completed_at,
        session_import: session_import_summary,
    }))
}

/// POST /api/onboard/enable-fskit - Enable the FSKit extension
///
/// Enables the AgentHarborFS FSKit extension by writing to the enabledModules
/// plist and signaling fskit_agent. This replaces the broken
/// OSSystemExtensionManager approach. No admin privileges required.
#[utoipa::path(
    post,
    path = "/api/onboard/enable-fskit",
    responses(
        (status = 200, description = "FSKit enablement result", body = EnableFskitResponse)
    ),
    tag = "onboarding"
)]
pub async fn enable_fskit() -> ServerResult<Json<EnableFskitResponse>> {
    match agentharborfs::modes::enable_fskit_extension() {
        Ok(newly_enabled) => Ok(Json(EnableFskitResponse {
            success: true,
            newly_enabled,
            activated: agentharborfs::modes::is_fskit_extension_active(),
            error: None,
        })),
        Err(e) => Ok(Json(EnableFskitResponse {
            success: false,
            newly_enabled: false,
            activated: false,
            error: Some(e.to_string()),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::onboard::ServiceCookieStatus;

    fn detected_profile(path: &Path) -> DetectedBrowserProfile {
        DetectedBrowserProfile {
            browser_name: "Firefox".to_string(),
            profile_name: "default-release".to_string(),
            profile_path: path.to_path_buf(),
            services: vec![ServiceCookieStatus {
                service: "ChatGPT".to_string(),
                has_cookies: true,
                already_synced: false,
            }],
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn authorize_migration_profile_path_accepts_discovered_canonical_alias() {
        let root = tempfile::tempdir().expect("create temp root");
        let profile = root.path().join("abc123.default-release");
        std::fs::create_dir_all(&profile).expect("create profile");
        let detected = vec![detected_profile(&profile)];
        let requested = profile.join(".").to_string_lossy().to_string();

        let authorized = authorize_migration_profile_path(&requested, &detected)
            .expect("canonical alias for discovered profile should be allowed");

        assert_eq!(
            authorized,
            profile.canonicalize().expect("canonical profile")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn authorize_migration_profile_path_rejects_relative_path() {
        let root = tempfile::tempdir().expect("create temp root");
        let profile = root.path().join("abc123.default-release");
        std::fs::create_dir_all(&profile).expect("create profile");
        let detected = vec![detected_profile(&profile)];

        let err = authorize_migration_profile_path("abc123.default-release", &detected)
            .expect_err("relative profile paths must be rejected");

        assert!(
            err.contains("must be absolute"),
            "unexpected validation error: {err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn authorize_migration_profile_path_rejects_undiscovered_absolute_path() {
        let root = tempfile::tempdir().expect("create temp root");
        let allowed = root.path().join("abc123.default-release");
        let outside = root.path().join("outside.default-release");
        std::fs::create_dir_all(&allowed).expect("create allowed profile");
        std::fs::create_dir_all(&outside).expect("create outside profile");
        let detected = vec![detected_profile(&allowed)];

        let err = authorize_migration_profile_path(&outside.to_string_lossy(), &detected)
            .expect_err("undiscovered absolute profile paths must be rejected");

        assert!(
            err.contains("discovered local browser profile"),
            "unexpected validation error: {err}"
        );
    }

    /// `POST /api/onboard/select-tools` refuses a selection a system pin
    /// covers with 409, naming the key, the pinning scope and the pinned path,
    /// and accepts the same request when nothing is pinned. Before, the
    /// endpoint wrote the pinned key and answered `success: true` for a value
    /// the merge discarded.
    #[test]
    fn select_tools_refuses_a_pinned_selection_with_conflict() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pins = |system: &str| {
            let paths = config_core::paths::Paths {
                system: dir.path().join("system.toml"),
                user: dir.path().join("user.toml"),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            std::fs::write(&paths.system, system).expect("write system");
            config_core::load_all(&paths, None).expect("resolve").provenance
        };

        let refused = select_tools_refusal(&pins("enforced = [\"multiplexer\"]\n"))
            .expect_err("a pinned multiplexer must be refused");
        match refused {
            crate::ServerError::Conflict(message) => assert_eq!(
                message,
                "Cannot save 'multiplexer' in user scope: it is enforced by the system scope's \
                 pin on 'multiplexer', which a user value cannot override; nothing was saved, \
                 and the admin-enforced value is in effect"
            ),
            other => panic!("expected Conflict, got {other:?}"),
        }
        assert!(
            select_tools_refusal(&pins("")).is_ok(),
            "with no pin the selection is accepted"
        );
    }
}
