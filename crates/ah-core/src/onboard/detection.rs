// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System detection routines for onboarding.
//!
//! Detects installed terminal multiplexers and coding agents to populate
//! the onboarding wizard choices. Reuses multiplexer detection from ah-mux
//! and implements agent detection based on binary availability and credential
//! presence.

use super::types::{
    BrowserMigrationResult, CredentialSource, DetectedAgent, DetectedBrowserProfile,
    DetectedMultiplexer, ServiceCookieStatus,
};
use ah_domain_types::AgentSoftware;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

// ---------------------------------------------------------------------------
// Multiplexer detection
// ---------------------------------------------------------------------------

/// Detect all supported terminal multiplexers and their availability.
///
/// Delegates to ah-mux for multiplexer detection, reusing the same logic
/// as `ah health`.
pub fn detect_multiplexers() -> Vec<DetectedMultiplexer> {
    debug!("Detecting installed terminal multiplexers for onboarding");
    let status_map = get_multiplexer_status();

    // Maintain a stable presentation order.
    let ordered_ids = ["tmux", "zellij", "screen"];

    ordered_ids
        .iter()
        .map(|&id| {
            let raw_status = status_map.get(id).cloned().unwrap_or_default();
            let (available, version) = parse_multiplexer_status(&raw_status);
            DetectedMultiplexer {
                id: id.to_string(),
                display_name: display_name_for_multiplexer(id),
                version,
                available,
            }
        })
        .collect()
}

/// Get multiplexer status (moved from ah-cli health module).
fn get_multiplexer_status() -> HashMap<String, String> {
    debug!("Checking terminal multiplexer availability");
    let mut multiplexers = HashMap::new();

    multiplexers.insert("tmux".to_string(), get_tmux_status());
    multiplexers.insert("zellij".to_string(), get_zellij_status());
    multiplexers.insert("screen".to_string(), get_screen_status());

    debug!(multiplexers = ?multiplexers, "Multiplexer status check completed");
    multiplexers
}

fn binary_version_status(binary: &str, version_args: &[&str]) -> String {
    if which::which(binary).is_err() {
        return "not_available".to_string();
    }
    match bounded_version_output(binary, version_args) {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let trimmed = stdout.trim();
            if trimmed.is_empty() {
                "available".to_string()
            } else {
                format!("available:{}", trimmed)
            }
        }
        _ => "available".to_string(),
    }
}

fn get_tmux_status() -> String {
    binary_version_status("tmux", &["-V"])
}

fn get_zellij_status() -> String {
    binary_version_status("zellij", &["--version"])
}

fn get_screen_status() -> String {
    binary_version_status("screen", &["--version"])
}

/// Parse multiplexer status string.
fn parse_multiplexer_status(raw: &str) -> (bool, Option<String>) {
    if let Some(version) = raw.strip_prefix("available:") {
        (true, Some(version.to_string()))
    } else if raw == "available" {
        (true, None)
    } else {
        (false, None)
    }
}

/// Map multiplexer ID to display name.
fn display_name_for_multiplexer(id: &str) -> String {
    match id {
        "tmux" => "tmux".to_string(),
        "zellij" => "Zellij".to_string(),
        "screen" => "GNU Screen".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Agent detection
// ---------------------------------------------------------------------------

/// Detect all supported agents and their availability/auth status.
///
/// Checks for agent binaries in PATH and attempts to determine authentication
/// status. The Agent Harbor credential registry is consulted before the raw
/// system files, so an agent Agent Harbor already holds is reported as
/// satisfied and onboarding does not offer to import it again. Full health
/// checks remain in ah-cli.
///
/// The registry and the vault are the ones the configuration names
/// ([`onboarding_credentials_config`]): a `[credentials] storage-path` moves
/// them, and the sign-in sync and imports write there. A caller that holds
/// its own resolution passes it to [`detect_agents_in`] instead.
///
/// Resolving the configuration reads and parses the system and user files,
/// so it runs on the blocking pool, not on the caller's runtime thread.
pub async fn detect_agents() -> Vec<DetectedAgent> {
    let credentials = run_blocking(onboarding_credentials_config).await.unwrap_or_else(|err| {
        warn!(error = %err, "configuration resolution did not run; credentials are looked for in the default location");
        ah_credentials::CredentialsConfig::default()
    });
    detect_agents_in(&credentials).await
}

/// The onboarding agents: `(id, binary names, display name)`, in the order
/// detection reports them.
const ONBOARD_AGENT_DEFS: &[(&str, &[&str], &str)] = &[
    ("claude-code", &["claude-code"], "Claude Code"),
    ("codex", &["codex"], "Codex"),
    ("copilot", &["github-copilot-cli"], "Copilot"),
    ("gemini", &["gemini"], "Gemini"),
    ("amp", &["amp"], "Amp Code"),
    ("opencode", &["opencode"], "OpenCode"),
];

/// Run synchronous detection work (file reads, `PATH` lookups, `stat`s) on
/// Tokio's blocking pool, so a slow or network filesystem never holds the
/// caller's runtime thread. `get_agent_version` does the same for the version
/// probe.
///
/// A panic in `work` is resumed on the caller, as it would have surfaced had
/// the work run inline. The error is the one other outcome: the runtime shut
/// down before the task ran, which each caller answers with the same
/// fallback it uses for an unreadable store.
async fn run_blocking<T, F>(work: F) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        result => result,
    }
}

/// Whether an agent's binary is on `PATH`, and whether a raw credential file
/// of its own is on disk.
#[derive(Debug, Clone, Copy)]
struct AgentPresence {
    available: bool,
    system_authenticated: bool,
}

/// The `which` and `exists` checks of every agent in [`ONBOARD_AGENT_DEFS`],
/// in its order. Synchronous: run it through [`run_blocking`]. A system file
/// is looked for only when the agent is installed, as detection reports no
/// credential for an agent that is not.
fn agent_presence() -> Vec<AgentPresence> {
    ONBOARD_AGENT_DEFS
        .iter()
        .map(|(id, binaries, _)| {
            let available = binaries.iter().any(|bin| which::which(bin).is_ok());
            AgentPresence {
                available,
                system_authenticated: available && check_agent_authenticated(id),
            }
        })
        .collect()
}

/// [`detect_agents`] against the credential registry and vault of
/// `credentials`, the configuration the caller's imports and vault sync use.
pub async fn detect_agents_in(
    credentials: &ah_credentials::CredentialsConfig,
) -> Vec<DetectedAgent> {
    debug!("Detecting installed agents for onboarding");

    // Read the registry and the sync ledger once for all agents, not per agent.
    let stored = stored_credentials(credentials).await;

    // One trip to the blocking pool for all six agents' PATH and file checks.
    let presence = run_blocking(agent_presence).await.unwrap_or_else(|err| {
        warn!(error = %err, "agent PATH checks did not run; no agent is treated as installed");
        vec![
            AgentPresence {
                available: false,
                system_authenticated: false,
            };
            ONBOARD_AGENT_DEFS.len()
        ]
    });

    let mut detected = Vec::new();

    for (&(id, binaries, display_name), presence) in ONBOARD_AGENT_DEFS.iter().zip(presence) {
        let available = presence.available;

        // Credential provenance, strongest first: a credential the vault sync
        // ledger records as synced, then a registry account, then a raw system
        // file (importable, not yet held).
        let (authenticated, credential_source) = if !available {
            (false, CredentialSource::None)
        } else if let Some(source) = stored.source_for(id) {
            (true, source)
        } else if presence.system_authenticated {
            (true, CredentialSource::SystemImportable)
        } else {
            (false, CredentialSource::None)
        };
        let already_synced = matches!(
            credential_source,
            CredentialSource::VaultSynced | CredentialSource::LocalRegistry
        );

        // Get version if available
        let version = if available {
            get_agent_version(binaries[0]).await
        } else {
            None
        };

        detected.push(DetectedAgent {
            id: id.to_string(),
            display_name: display_name.to_string(),
            version,
            available,
            authenticated,
            already_synced,
            credential_source,
        });
    }

    debug!(count = detected.len(), "Agent detection completed");
    detected
}

/// The onboarding agent ids and the software kind each one stands for.
const ONBOARD_AGENT_SOFTWARE: &[(&str, AgentSoftware)] = &[
    ("claude-code", AgentSoftware::Claude),
    ("codex", AgentSoftware::Codex),
    ("copilot", AgentSoftware::Copilot),
    ("gemini", AgentSoftware::Gemini),
    ("amp", AgentSoftware::Amp),
    ("opencode", AgentSoftware::Opencode),
];

/// The software kind of an onboarding agent id, or `None` for an id Agent
/// Harbor has no software kind for.
pub fn software_for(agent_id: &str) -> Option<AgentSoftware> {
    ONBOARD_AGENT_SOFTWARE
        .iter()
        .find(|(id, _)| *id == agent_id)
        .map(|(_, software)| *software)
}

/// The onboarding agent id of a software kind, or `None` when onboarding does
/// not offer that kind. The inverse of [`software_for`].
pub fn onboard_agent_id(software: AgentSoftware) -> Option<&'static str> {
    ONBOARD_AGENT_SOFTWARE
        .iter()
        .find(|(_, kind)| *kind == software)
        .map(|(id, _)| *id)
}

/// What Agent Harbor already holds: the credential registry's accounts and the
/// vault objects that `vault/sync-state.toml` lists as synced.
struct StoredCredentials {
    /// `(software, account name)` for every account in the registry.
    accounts: Vec<(AgentSoftware, String)>,
    /// Object ids recorded in the vault sync-state ledger.
    synced_objects: std::collections::BTreeSet<String>,
}

impl StoredCredentials {
    /// The source of the agent's credential, when Agent Harbor holds one.
    ///
    /// `VaultSynced` needs both halves of the spec's rule: the account's object
    /// id is in the sync ledger, and the account is in the registry. An account
    /// the ledger does not list is `LocalRegistry`.
    fn source_for(&self, agent_id: &str) -> Option<CredentialSource> {
        let software = software_for(agent_id)?;
        let mut in_registry = false;
        for (account_software, name) in &self.accounts {
            if *account_software != software {
                continue;
            }
            if self.synced_objects.contains(&ah_vault::object_id(name, software.cli_arg())) {
                return Some(CredentialSource::VaultSynced);
            }
            in_registry = true;
        }
        in_registry.then_some(CredentialSource::LocalRegistry)
    }
}

/// The credentials configuration of the discovered system and user files,
/// for a caller with no configuration resolution of its own (the REST status
/// endpoint). It is the configuration `ah credentials` and the onboarding
/// backend resolve: `[credentials]` from the merged files, with the user
/// file's directory as the base, so `storage-path` and a moved user
/// configuration point detection at the registry they write. A configuration
/// that does not load is logged and the built-in locations are used.
pub fn onboarding_credentials_config() -> ah_credentials::CredentialsConfig {
    let paths = config_core::paths::discover_paths(None);
    let base_config_dir = paths.user.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let resolved = match config_core::load_all(&paths, None) {
        Ok(resolved) => resolved,
        Err(err) => {
            warn!(error = %format!("{err:#}"), "configuration unreadable; credentials are looked for in the default location");
            return ah_credentials::CredentialsConfig::default()
                .with_base_config_dir(base_config_dir);
        }
    };
    ah_credentials::CredentialsConfig::from_resolved_config(
        &resolved.json,
        &resolved.provenance,
        base_config_dir.clone(),
    )
        .unwrap_or_else(|err| {
            warn!(error = %err, "[credentials] unreadable; credentials are looked for in the default location");
            ah_credentials::CredentialsConfig::default().with_base_config_dir(base_config_dir)
        })
}

/// Read the credential registry and the vault sync ledger of `config`, for
/// every agent at once. Each store that cannot be read is logged and treated
/// as empty, so an unreadable store claims no credential; the agents then fall
/// back to system files, which only offer an import.
async fn stored_credentials(config: &ah_credentials::CredentialsConfig) -> StoredCredentials {
    let accounts = match ah_credentials::storage::load_registry(config).await {
        Ok(registry) => registry
            .accounts
            .iter()
            .map(|account| (account.agent, account.name.clone()))
            .collect(),
        Err(err) => {
            warn!(error = %err, "credential registry unreadable; no agent is treated as stored");
            Vec::new()
        }
    };

    // The ledger is read, never written, here: detection only reports state.
    // `read_sync_state` is a synchronous file read, so it runs on the blocking
    // pool.
    let config = config.clone();
    let synced_objects = run_blocking(move || match config.storage_dir() {
        Ok(dir) => match ah_vault::Vault::open(dir).read_sync_state() {
            Ok(state) => state.objects.into_keys().collect(),
            Err(err) => {
                warn!(error = %err, "vault sync ledger unreadable; no agent is treated as vault-synced");
                Default::default()
            }
        },
        Err(err) => {
            warn!(error = %err, "credentials directory unknown; no agent is treated as vault-synced");
            Default::default()
        }
    })
    .await
    .unwrap_or_else(|err| {
        warn!(error = %err, "vault sync ledger read did not run; no agent is treated as vault-synced");
        Default::default()
    });

    StoredCredentials {
        accounts,
        synced_objects,
    }
}

/// Check if an agent is authenticated.
///
/// This is a simplified check for onboarding purposes. Returns true if
/// credentials appear to exist for the agent. Synchronous (`Path::exists`):
/// detection calls it inside [`agent_presence`], on the blocking pool.
fn check_agent_authenticated(agent_id: &str) -> bool {
    match agent_id {
        "claude-code" => check_claude_auth(),
        "codex" => check_codex_auth(),
        "copilot" => check_copilot_auth(),
        "gemini" => check_gemini_auth(),
        "amp" => check_amp_auth(),
        "opencode" => false, // OpenCode doesn't require auth
        _ => false,
    }
}

/// How long each version probe in this module may take. A native binary
/// answers in milliseconds and a Node-based CLI in a second or two on a cold
/// cache; past this the probe is killed, with its process group.
const VERSION_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run `binary args…` bounded by [`VERSION_PROBE_TIMEOUT`]
/// ([`ah_proc_contain::bounded_output::output_within`]). A probe that does not
/// answer is killed and logged with the binary's name.
fn bounded_version_output(
    binary: &str,
    args: &[&str],
) -> Result<std::process::Output, ah_proc_contain::bounded_output::BoundedOutputError> {
    use ah_proc_contain::bounded_output::{BoundedOutputError, output_within};

    let mut command = std::process::Command::new(binary);
    command.args(args);
    let result = output_within(command, VERSION_PROBE_TIMEOUT);
    if let Err(BoundedOutputError::TimedOut(limit)) = &result {
        tracing::warn!(
            binary,
            ?args,
            timeout_secs = limit.as_secs_f64(),
            "`{binary} {}` did not answer within {}s and was killed; its version is unknown",
            args.join(" "),
            limit.as_secs_f64()
        );
    }
    result
}

/// Get agent version if possible.
async fn get_agent_version(binary: &str) -> Option<String> {
    // Try common version flags
    for flag in ["--version", "-v", "version"] {
        let probe_binary = binary.to_string();
        let output =
            tokio::task::spawn_blocking(move || bounded_version_output(&probe_binary, &[flag]))
                .await;
        // A binary that hung on one flag is not asked again with the next.
        if let Ok(Err(ah_proc_contain::bounded_output::BoundedOutputError::TimedOut(_))) = output {
            return None;
        }
        if let Ok(Ok(output)) = output {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                if let Some(version) = extract_version_from_output(&version_str) {
                    return Some(version);
                }
            }
        }
    }
    None
}

/// Extract version number from command output.
fn extract_version_from_output(output: &str) -> Option<String> {
    // Look for patterns like "1.2.3" or "v1.2.3"
    let version_regex = regex::Regex::new(r"v?(\d+\.\d+(?:\.\d+)?)").ok()?;
    version_regex
        .captures(output)
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
}

// ---------------------------------------------------------------------------
// Browser profile detection
// ---------------------------------------------------------------------------

/// AI service domain groups used to probe browser profiles for active sessions.
const AI_SERVICE_DOMAINS: &[(&str, &[&str])] = &[
    ("ChatGPT", &[".chatgpt.com", ".openai.com"]),
    ("Claude", &[".claude.ai"]),
    ("Gemini", &[".google.com"]),
    ("Grok", &[".x.com", ".twitter.com", ".grok.com"]),
];

/// Agent Harbor's managed Chromium profile: where vault-synced browser cookies
/// are materialized, and where migrated cookies are written.
fn managed_chromium_profile_dir() -> anyhow::Result<PathBuf> {
    Ok(agent_browser_profiles::resolve_profile_dir(None)?
        .join("browsers")
        .join("chromium")
        .join("Default"))
}

/// The AI services whose sessions a set of cookie domains covers, in the order
/// [`AI_SERVICE_DOMAINS`] lists them. A domain must name a service's domain
/// exactly, so a cookie for an unrelated site never reports a service synced;
/// only the leading dot of a domain cookie (`.claude.ai` against the host-only
/// `claude.ai`) is ignored, as browsers store both forms.
pub fn services_for_cookie_domains<'a>(
    domains: impl IntoIterator<Item = &'a str> + Clone,
) -> Vec<&'static str> {
    let bare = |domain: &str| domain.trim_start_matches('.').to_ascii_lowercase();
    AI_SERVICE_DOMAINS
        .iter()
        .filter(|(_, service_domains)| {
            domains
                .clone()
                .into_iter()
                .any(|domain| service_domains.iter().any(|service| bare(service) == bare(domain)))
        })
        .map(|(service_name, _)| *service_name)
        .collect()
}

/// The AI services whose session cookies the managed profile at `managed_dir`
/// already holds. Empty when there is no managed profile, or it cannot be read,
/// so nothing is claimed as synced without evidence.
fn services_in_managed_profile(managed_dir: Option<&Path>) -> Vec<&'static str> {
    use browser_credentials_migration::{CookieReader, chromium::ChromiumCookieStore};

    let Some(dir) = managed_dir else {
        return Vec::new();
    };
    let store = ChromiumCookieStore::new(dir);
    AI_SERVICE_DOMAINS
        .iter()
        .filter(|(_, domains)| store.read_cookies(domains).map(|c| !c.is_empty()).unwrap_or(false))
        .map(|(service_name, _)| *service_name)
        .collect()
}

/// Discover installed browsers and check each profile for AI service cookies.
///
/// Returns a list of browser profiles that have at least one active AI service
/// session, suitable for offering cookie migration during onboarding. Each
/// service also records whether the managed agent browser profile already
/// holds its cookies (`already_synced`), so migration can skip it.
pub fn detect_browser_profiles() -> Vec<DetectedBrowserProfile> {
    use browser_credentials_migration::{
        CookieReader, chromium::ChromiumCookieStore, firefox::FirefoxCookieStore,
    };

    debug!("Detecting browser profiles with AI service cookies for onboarding");

    let managed_dir = match managed_chromium_profile_dir() {
        Ok(dir) => Some(dir),
        Err(err) => {
            warn!(error = %err, "managed agent browser profile unresolvable; no service is treated as synced");
            None
        }
    };
    let synced_services = services_in_managed_profile(managed_dir.as_deref());

    let installations = browser_credentials_migration::discover_browsers();
    let mut profiles = Vec::new();

    for install in &installations {
        for profile_info in &install.profiles {
            let family = &install.family;

            // Check each AI service by trying to read cookies from this profile
            let services: Vec<ServiceCookieStatus> = AI_SERVICE_DOMAINS
                .iter()
                .map(|(service_name, domains)| {
                    let has_cookies = match *family {
                        browser_credentials_migration::BrowserFamily::Chromium => {
                            let store = ChromiumCookieStore::new(&profile_info.path);
                            store.read_cookies(domains).map(|c| !c.is_empty()).unwrap_or(false)
                        }
                        browser_credentials_migration::BrowserFamily::Firefox => {
                            let store = FirefoxCookieStore::new(&profile_info.path);
                            store.read_cookies(domains).map(|c| !c.is_empty()).unwrap_or(false)
                        }
                        browser_credentials_migration::BrowserFamily::Safari => false,
                    };
                    ServiceCookieStatus {
                        service: service_name.to_string(),
                        has_cookies,
                        already_synced: synced_services.contains(service_name),
                    }
                })
                .collect();

            // Only include profiles that have at least one active service
            if services.iter().any(|s| s.has_cookies) {
                profiles.push(DetectedBrowserProfile {
                    browser_name: install.name.clone(),
                    profile_name: profile_info.name.clone(),
                    profile_path: profile_info.path.clone(),
                    services,
                });
            }
        }
    }

    debug!(
        count = profiles.len(),
        "Browser profile detection completed"
    );
    profiles
}

/// Migrate cookies from a browser profile to the agent browser profile.
///
/// Reads cookies for AI service domains from the source profile and writes
/// them to the agent's Chromium profile at the default profile location.
pub fn migrate_browser_cookies(
    source_profile_path: &std::path::Path,
) -> anyhow::Result<BrowserMigrationResult> {
    use browser_credentials_migration::{
        BrowserFamily, chromium::ChromiumCookieStore, firefox::FirefoxCookieStore, migrate_cookies,
    };

    debug!(
        ?source_profile_path,
        "Migrating browser cookies for onboarding"
    );

    // Determine source browser family from the profile path structure
    let source_family = detect_browser_family(source_profile_path);

    // Resolve the agent browser profile target directory
    let target_cookie_dir = managed_chromium_profile_dir()?;
    std::fs::create_dir_all(&target_cookie_dir)?;

    // Domains to migrate: every AI service the managed profile does not
    // already hold. A synced session is neither re-written nor re-imported.
    let synced_services = services_in_managed_profile(Some(&target_cookie_dir));
    let domains: Vec<&str> = AI_SERVICE_DOMAINS
        .iter()
        .filter(|(service, _)| !synced_services.contains(service))
        .flat_map(|(_, domains)| domains.iter().copied())
        .collect();

    let target = ChromiumCookieStore::new(&target_cookie_dir);

    let report = match source_family {
        BrowserFamily::Chromium => {
            let reader = ChromiumCookieStore::new(source_profile_path);
            migrate_cookies(&reader, &target, &domains)?
        }
        BrowserFamily::Firefox => {
            let reader = FirefoxCookieStore::new(source_profile_path);
            migrate_cookies(&reader, &target, &domains)?
        }
        BrowserFamily::Safari => {
            anyhow::bail!("Safari cookie migration is not yet supported");
        }
    };

    let source_display = source_profile_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    Ok(BrowserMigrationResult {
        source: source_display,
        cookies_written: report.cookies_written,
        cookies_skipped: report.cookies_skipped,
        warnings: report.warnings,
    })
}

/// Detect browser family from a profile path by looking for characteristic files.
fn detect_browser_family(
    profile_path: &std::path::Path,
) -> browser_credentials_migration::BrowserFamily {
    // Firefox profiles contain places.sqlite; Chromium profiles contain History
    if profile_path.join("places.sqlite").exists() {
        browser_credentials_migration::BrowserFamily::Firefox
    } else if profile_path.join("History").exists() || profile_path.join("Cookies").exists() {
        browser_credentials_migration::BrowserFamily::Chromium
    } else {
        // Default to Chromium — the writer is always Chromium anyway
        browser_credentials_migration::BrowserFamily::Chromium
    }
}

// Agent-specific auth checks
// These are simplified versions - full credential validation is in ah-credentials.
// They `stat` files, so they are synchronous and run on the blocking pool
// (through `agent_presence`), never on the runtime thread.

fn check_claude_auth() -> bool {
    // Check for Claude config file
    if let Some(home) = dirs::home_dir() {
        let config_path = home.join(".config").join("claude").join("config.json");
        config_path.exists()
    } else {
        false
    }
}

fn check_codex_auth() -> bool {
    // Check for Codex auth file
    if let Some(home) = dirs::home_dir() {
        let auth_path = home.join(".codex").join("auth.json");
        auth_path.exists()
    } else {
        false
    }
}

fn check_copilot_auth() -> bool {
    // Check for GitHub Copilot config
    if let Some(home) = dirs::home_dir() {
        let config_path = home.join(".config").join("github-copilot").join("hosts.json");
        config_path.exists()
    } else {
        false
    }
}

fn check_gemini_auth() -> bool {
    // Check for Gemini API key
    std::env::var("GEMINI_API_KEY").is_ok()
}

fn check_amp_auth() -> bool {
    // Check for Amp credentials
    if let Some(home) = dirs::home_dir() {
        let config_path = home.join(".amp").join("config.json");
        config_path.exists()
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_multiplexer_status_with_version() {
        let (avail, ver) = parse_multiplexer_status("available:3.4a");
        assert!(avail);
        assert_eq!(ver.as_deref(), Some("3.4a"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_multiplexer_status_without_version() {
        let (avail, ver) = parse_multiplexer_status("available");
        assert!(avail);
        assert!(ver.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_multiplexer_status_not_available() {
        let (avail, _) = parse_multiplexer_status("not_available");
        assert!(!avail);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_display_name_for_multiplexer() {
        assert_eq!(display_name_for_multiplexer("tmux"), "tmux");
        assert_eq!(display_name_for_multiplexer("zellij"), "Zellij");
        assert_eq!(display_name_for_multiplexer("screen"), "GNU Screen");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_version_from_output() {
        assert_eq!(
            extract_version_from_output("tmux 3.3a"),
            Some("3.3".to_string())
        );
        assert_eq!(
            extract_version_from_output("v1.2.3"),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            extract_version_from_output("version 2.0.1"),
            Some("2.0.1".to_string())
        );
        assert_eq!(extract_version_from_output("no version here"), None);
    }

    // The browser-profile test below uses real Chromium cookie databases in
    // temp directories, found through a temp `HOME`, and the real managed
    // profile resolved through `AGENT_BROWSER_PROFILES_DIR`. No mocks or fakes.
    // It sets process environment variables, so it is serialised with the
    // other `env` tests and restores the variables it changes.

    /// Restores the environment variables a test changed, whatever it asserts.
    #[cfg(unix)]
    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

    #[cfg(unix)]
    impl EnvGuard {
        fn set(pairs: &[(&'static str, &std::path::Path)]) -> Self {
            let saved = pairs.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
            for (key, value) in pairs {
                std::env::set_var(key, value);
            }
            EnvGuard(saved)
        }
    }

    #[cfg(unix)]
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// A persistent session cookie for `domain`, valid far into the future.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn session_cookie(domain: &str, name: &str) -> browser_credentials_migration::Cookie {
        use browser_credentials_migration::{Cookie, CookieExpiry, CookieValue, SameSite};
        Cookie {
            domain: domain.to_string(),
            name: name.to_string(),
            path: "/".to_string(),
            value: CookieValue::Plaintext("session-token".to_string()),
            expires: CookieExpiry::AtUnixSeconds(4_102_444_800),
            secure: true,
            http_only: true,
            same_site: SameSite::Unspecified,
            created: 1,
            last_accessed: 1,
        }
    }

    // Seeded only where Linux and macOS keep Chrome: Windows resolves it
    // through `BaseDir::LocalAppData`, which `EnvGuard` does not override, so
    // that location is unverified here rather than guessed at.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_browser_profiles_marks_services_already_in_managed_profile() {
        use browser_credentials_migration::{
            CookieReader, CookieWriter, chromium::ChromiumCookieStore,
        };

        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let xdg_config = home.join(".config");
        let managed_base = root.path().join("agent-profiles");
        let _env = EnvGuard::set(&[
            ("HOME", home.as_path()),
            ("XDG_CONFIG_HOME", xdg_config.as_path()),
            ("AGENT_BROWSER_PROFILES_DIR", managed_base.as_path()),
        ]);

        // A local Chrome profile with ChatGPT, Claude and Gemini sessions.
        //
        // Seeded where *this* platform's registry says Chrome lives, not where
        // Linux's does: `chromium.rs` lists `(BaseDir::XdgConfig,
        // "google-chrome")` under `#[cfg(target_os = "linux")]` and
        // `(BaseDir::AppSupport, "Google/Chrome")` under
        // `#[cfg(target_os = "macos")]`. Seeding only the XDG path made this
        // test, and `test_post_login_vault_sync_refreshes_wizard_state_and_
        // skips_synced_steps` downstream of it, fail on macOS while passing on
        // Linux -- the detector looked under the overridden HOME's
        // `Library/Application Support` and correctly found nothing there.
        #[cfg(target_os = "linux")]
        let source_dir = xdg_config.join("google-chrome").join("Default");
        #[cfg(target_os = "macos")]
        let source_dir = home
            .join("Library")
            .join("Application Support")
            .join("Google")
            .join("Chrome")
            .join("Default");
        ChromiumCookieStore::new(&source_dir)
            .write_cookies(&[
                session_cookie(".chatgpt.com", "__Secure-next-auth.session-token"),
                session_cookie(".claude.ai", "sessionKey"),
                session_cookie(".google.com", "SID"),
            ])
            .unwrap();

        // The managed profile already holds ChatGPT and Claude, as a vault
        // sync leaves it. Gemini is not there yet.
        let managed_dir = managed_chromium_profile_dir().unwrap();
        ChromiumCookieStore::new(&managed_dir)
            .write_cookies(&[
                session_cookie(".chatgpt.com", "__Secure-next-auth.session-token"),
                session_cookie(".claude.ai", "sessionKey"),
            ])
            .unwrap();

        let profiles = detect_browser_profiles();
        let chrome = profiles
            .iter()
            .find(|p| p.browser_name == "Google Chrome" && p.profile_name == "Default")
            .expect("the seeded Chrome profile is detected");
        let status = |service: &str| {
            chrome
                .services
                .iter()
                .find(|s| s.service == service)
                .unwrap_or_else(|| panic!("{service} is reported"))
        };

        let chatgpt = status("ChatGPT");
        assert!(chatgpt.has_cookies && chatgpt.already_synced);
        let claude = status("Claude");
        assert!(claude.has_cookies && claude.already_synced);
        let gemini = status("Gemini");
        assert!(gemini.has_cookies && !gemini.already_synced);
        let grok = status("Grok");
        assert!(!grok.has_cookies && !grok.already_synced);
        assert!(
            chrome.has_unsynced_services(),
            "Gemini still has to be migrated"
        );

        // Migration writes only the unsynced Gemini cookie. Had ChatGPT or
        // Claude been migrated too, the count would be three.
        let result = migrate_browser_cookies(&source_dir).unwrap();
        assert_eq!(
            result.cookies_written, 1,
            "only the Gemini cookie is migrated"
        );
        let managed = ChromiumCookieStore::new(&managed_dir);
        assert_eq!(managed.read_cookies(&[".chatgpt.com"]).unwrap().len(), 1);
        assert_eq!(managed.read_cookies(&[".claude.ai"]).unwrap().len(), 1);
        assert_eq!(managed.read_cookies(&[".google.com"]).unwrap().len(), 1);
    }

    /// An executable that answers `--version`, which is all detection asks of
    /// an installed agent.
    #[cfg(unix)]
    fn write_agent_shim(path: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, "#!/bin/sh\necho 'shim 1.0.0'\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Real files throughout: an `accounts.toml` written by the registry's own
    // writer, a `vault/sync-state.toml` written by the vault's own serializer,
    // a home directory with one raw credential file, and shim binaries on PATH.
    // Nothing is mocked.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_agents_identifies_vault_synced_and_local_registry_credentials() {
        use ah_credentials::CredentialsConfig;
        use ah_credentials::storage::save_registry;
        use ah_credentials::types::{Account, AccountRegistry};
        use ah_vault::Vault;
        use ah_vault::object::{ObjectState, SyncState};

        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let bin = root.path().join("bin");
        let ah_home = root.path().join("ah-home");
        for dir in [&home, &bin, &ah_home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // claude-code, codex and amp are installed; copilot, gemini and opencode are not.
        for name in ["claude-code", "codex", "amp"] {
            write_agent_shim(&bin.join(name));
        }
        // Amp has only a raw credential file on disk, nothing in the registry.
        std::fs::create_dir_all(home.join(".amp")).unwrap();
        std::fs::write(home.join(".amp").join("config.json"), "{}").unwrap();

        // PATH is the shim directory alone, so no real agent is found.
        let _env = EnvGuard::set(&[
            ("HOME", home.as_path()),
            ("AH_HOME", ah_home.as_path()),
            ("PATH", bin.as_path()),
        ]);

        // The registry holds a Claude account and a Codex account.
        let config = CredentialsConfig::default();
        let mut registry = AccountRegistry::new();
        registry.accounts.push(Account::new("work".into(), AgentSoftware::Claude));
        registry.accounts.push(Account::new("personal".into(), AgentSoftware::Codex));
        save_registry(&config, &registry).await.unwrap();

        // The sync ledger lists the Claude account as synced. It also lists a
        // Codex account the registry does not hold, which must not count.
        let storage = config.storage_dir().unwrap();
        let mut ledger = SyncState::default();
        for (name, agent) in [
            ("work", AgentSoftware::Claude),
            ("old", AgentSoftware::Codex),
        ] {
            ledger.objects.insert(
                ah_vault::object_id(name, agent.cli_arg()),
                ObjectState {
                    version: 1,
                    epoch: 1,
                    synced_version: None,
                },
            );
        }
        Vault::open(&storage).write_sync_state_public(&ledger).unwrap();
        assert!(storage.join("vault").join("sync-state.toml").is_file());

        let agents = detect_agents().await;
        let agent = |id: &str| {
            agents.iter().find(|a| a.id == id).unwrap_or_else(|| panic!("{id} is reported"))
        };

        // In the registry and listed by the ledger: vault-synced.
        let claude = agent("claude-code");
        assert_eq!(claude.credential_source, CredentialSource::VaultSynced);
        assert!(claude.authenticated && claude.already_synced);

        // In the registry, not listed by the ledger: local registry.
        let codex = agent("codex");
        assert_eq!(codex.credential_source, CredentialSource::LocalRegistry);
        assert!(codex.authenticated && codex.already_synced);

        // Only a raw file on disk: importable, not already held.
        let amp = agent("amp");
        assert_eq!(amp.credential_source, CredentialSource::SystemImportable);
        assert!(amp.authenticated && !amp.already_synced);

        // Not installed, so no credential source at all.
        let copilot = agent("copilot");
        assert!(!copilot.available);
        assert_eq!(copilot.credential_source, CredentialSource::None);
        assert!(!copilot.already_synced);
    }

    // A user config.toml that moves the registry with `[credentials]
    // storage-path`, a registry and ledger written there by their own
    // writers, and a shim binary on PATH. Nothing is mocked.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_detect_agents_reads_the_registry_a_configured_storage_path_names() {
        use ah_credentials::CredentialsConfig;
        use ah_credentials::storage::save_registry;
        use ah_credentials::types::{Account, AccountRegistry};
        use ah_vault::Vault;
        use ah_vault::object::{ObjectState, SyncState};

        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let bin = root.path().join("bin");
        let ah_home = root.path().join("ah-home");
        let storage = root.path().join("elsewhere").join("credentials");
        for dir in [&home, &bin, &ah_home, &storage] {
            std::fs::create_dir_all(dir).unwrap();
        }
        write_agent_shim(&bin.join("claude-code"));
        let _env = EnvGuard::set(&[
            ("HOME", home.as_path()),
            ("AH_HOME", ah_home.as_path()),
            ("PATH", bin.as_path()),
        ]);
        std::fs::write(
            ah_home.join("config.toml"),
            format!(
                "[credentials]\nstorage-path = {:?}\n",
                storage.to_str().unwrap()
            ),
        )
        .unwrap();

        // The registry and the ledger the sign-in sync would write, in the
        // configured directory. `$AH_HOME/credentials` holds nothing.
        let config = CredentialsConfig {
            storage_path: Some(storage.clone()),
            ..CredentialsConfig::default()
        };
        let mut registry = AccountRegistry::new();
        registry.accounts.push(Account::new("work".into(), AgentSoftware::Claude));
        save_registry(&config, &registry).await.unwrap();
        let mut ledger = SyncState::default();
        ledger.objects.insert(
            ah_vault::object_id("work", AgentSoftware::Claude.cli_arg()),
            ObjectState {
                version: 1,
                epoch: 1,
                synced_version: None,
            },
        );
        Vault::open(&storage).write_sync_state_public(&ledger).unwrap();
        assert!(storage.join("accounts.toml").is_file());
        assert!(!ah_home.join("credentials").join("accounts.toml").exists());

        assert_eq!(
            onboarding_credentials_config().storage_dir().unwrap(),
            storage,
            "the configured storage path is the one detection reads"
        );
        let agents = detect_agents().await;
        let claude = agents.iter().find(|a| a.id == "claude-code").expect("claude-code");
        assert_eq!(claude.credential_source, CredentialSource::VaultSynced);
        assert!(claude.authenticated && claude.already_synced);
    }

    // Regression test for the issue "Onboarding agent detection does blocking
    // file and PATH I/O on the async runtime" (recorded 2026-11-16, closed by
    // the fix that moved that I/O to the blocking pool): detection's
    // synchronous file and PATH I/O must not hold the runtime thread. The user `config.toml` is a FIFO, so reading it blocks until a
    // writer opens it -- a stand-in for a configuration on a slow or network
    // filesystem. On a current-thread runtime a second future can only run
    // while detection is parked off the runtime; the writer opens the FIFO
    // only once that future has run, or gives up after a bounded wait and
    // releases the reader so the test always ends.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_agents_does_not_block_the_runtime_while_the_configuration_is_read() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        /// How long the writer waits for the runtime to make progress before
        /// it concludes the runtime thread is blocked in the FIFO's open().
        const RUNTIME_PROGRESS_WAIT: Duration = Duration::from_secs(10);

        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let bin = root.path().join("bin");
        let ah_home = root.path().join("ah-home");
        for dir in [&home, &bin, &ah_home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // No agent is installed: an empty PATH directory keeps the run free
        // of version probes, so only configuration and credential I/O remain.
        let _env = EnvGuard::set(&[
            ("HOME", home.as_path()),
            ("AH_HOME", ah_home.as_path()),
            ("PATH", bin.as_path()),
        ]);
        let fifo = ah_home.join("config.toml");
        let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path that outlives the call.
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());

        let runtime_progressed = Arc::new(AtomicBool::new(false));
        let detection_done = Arc::new(AtomicBool::new(false));
        let writer = {
            let runtime_progressed = Arc::clone(&runtime_progressed);
            let detection_done = Arc::clone(&detection_done);
            let fifo = fifo.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + RUNTIME_PROGRESS_WAIT;
                while !runtime_progressed.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let progressed_in_time = runtime_progressed.load(Ordering::SeqCst);
                // From here on every reader of the FIFO is released with an
                // empty configuration: a non-blocking open for writing pairs
                // with a reader waiting in open(), and closing it at once
                // gives that reader end-of-file.
                while !detection_done.load(Ordering::SeqCst) {
                    if let Ok(file) = std::fs::OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(&fifo)
                    {
                        drop(file);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                progressed_in_time
            })
        };

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let agents = runtime.block_on(async {
            let (agents, ()) = tokio::join!(detect_agents(), async {
                // Yield once so this future cannot finish before detection
                // has been polled: the flag then proves detection let go of
                // the runtime thread.
                tokio::task::yield_now().await;
                runtime_progressed.store(true, Ordering::SeqCst);
            });
            agents
        });
        detection_done.store(true, Ordering::SeqCst);
        let progressed_in_time = writer.join().unwrap();

        assert!(
            progressed_in_time,
            "the runtime made no progress within {RUNTIME_PROGRESS_WAIT:?} while detection \
             waited for config.toml: detection blocked the runtime thread"
        );
        assert_eq!(agents.len(), 6, "every onboarding agent is still reported");
        assert!(agents.iter().all(|agent| !agent.available));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn services_for_cookie_domains_names_only_the_services_the_domains_cover() {
        assert_eq!(
            services_for_cookie_domains([".claude.ai", "chatgpt.com"]),
            vec!["ChatGPT", "Claude"],
            "listed in service order, host-only and domain cookies alike"
        );
        assert!(
            services_for_cookie_domains(["evil-claude.ai", ".example.com"]).is_empty(),
            "a domain that only resembles a service's covers nothing"
        );
    }
}
