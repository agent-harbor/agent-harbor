// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI (agy) agent implementation.

use crate::credential_acquisition::CredentialAcquirer;
use crate::os_keyring::{
    KeyringEntry, KeyringLookup, KeyringReader, SystemKeyring, decode_go_keyring_value,
};
use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use async_trait::async_trait;
use regex::Regex;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tracing::{debug, info};

/// Root of everything `agy` persists, relative to a home directory.
///
/// `agy` shares Gemini's home: it stores nothing under `~/.antigravity`
/// (that directory does not exist in any installation). See
/// `docs/research/AntiGravity-Session-File-Format.md`.
pub const AGY_STATE_SUBDIR: &str = ".gemini/antigravity-cli";

/// The OS keyring entry `agy` stores its login in.
///
/// `agy` uses [zalando/go-keyring](https://github.com/zalando/go-keyring)
/// with service `gemini` and user `antigravity`. That is a Keychain generic
/// password on macOS, and a Secret Service item with attributes
/// `{service: "gemini", username: "antigravity"}` on Linux. The value is the
/// same `StoredToken` JSON that the fallback files hold.
pub const AGY_KEYRING_ENTRY: KeyringEntry = KeyringEntry {
    service: "gemini",
    account: Some("antigravity"),
};

/// The CLI stack's token file, relative to `agy`'s state directory
/// (`<GEMINI_DIR or ~/.gemini>/antigravity-cli`). Older `agy` releases wrote
/// the login here. Current releases write it only when the keyring fails.
pub const AGY_CLI_TOKEN_FILE_NAME: &str = "antigravity-oauth-token";

/// The login / language-server stack's token file, relative to the home
/// directory. That stack ignores `GEMINI_DIR`. Like the CLI file, it is only
/// written when the keyring cannot be used.
pub const AGY_JETSKI_TOKEN_RELATIVE_PATH: &str = ".gemini/jetski-standalone-oauth-token";

/// Credential paths relative to `AgentLaunchConfig::home_dir`.
///
/// The two token files are `agy`'s file fallbacks (see
/// [`AgyCredentialLocations`]). Each holds a JSON object of the form
/// `{"auth_method":"consumer","token":{"access_token":"...",...}}` (the other
/// observed method is `gcp`). A login that lives only in the OS keyring has no
/// path here. `config/config.json` carries the user settings that keep a
/// projected home from re-running onboarding.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from(AGY_STATE_SUBDIR).join(AGY_CLI_TOKEN_FILE_NAME),
        PathBuf::from(AGY_JETSKI_TOKEN_RELATIVE_PATH),
        PathBuf::from(".gemini/config/config.json"),
    ]
}

/// Where an `agy` login was found, or was looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyCredentialLocation {
    /// The OS keyring entry [`AGY_KEYRING_ENTRY`].
    Keyring,
    /// The CLI stack's `antigravity-oauth-token` file.
    CliTokenFile(PathBuf),
    /// The login stack's `jetski-standalone-oauth-token` file.
    JetskiTokenFile(PathBuf),
}

impl fmt::Display for AgyCredentialLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keyring => write!(f, "OS keyring ({AGY_KEYRING_ENTRY})"),
            Self::CliTokenFile(path) | Self::JetskiTokenFile(path) => {
                write!(f, "{}", path.display())
            }
        }
    }
}

/// The two token files an `agy` login may be stored in, as absolute paths.
///
/// `None` means the home directory the path hangs off could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCredentialLocations {
    /// `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`.
    pub cli_token_file: Option<PathBuf>,
    /// `~/.gemini/jetski-standalone-oauth-token`.
    pub jetski_token_file: Option<PathBuf>,
}

impl AgyCredentialLocations {
    /// The host's locations. `GEMINI_DIR` relocates the CLI file only, and
    /// otherwise the real user home is used. `GEMINI_DIR` is the only
    /// relocation knob `agy` reads: there is no `ANTIGRAVITY_HOME` (a
    /// `strings` sweep of the binary finds no such name). The login stack
    /// ignores it.
    pub fn from_process_env() -> Self {
        let real_home = ah_core::resolve_real_user_home();
        let cli_state_dir = std::env::var("GEMINI_DIR")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|gemini_dir| PathBuf::from(gemini_dir).join("antigravity-cli"))
            .or_else(|| real_home.as_ref().map(|home| home.join(AGY_STATE_SUBDIR)));
        Self {
            cli_token_file: cli_state_dir.map(|dir| dir.join(AGY_CLI_TOKEN_FILE_NAME)),
            jetski_token_file: real_home.map(|home| home.join(AGY_JETSKI_TOKEN_RELATIVE_PATH)),
        }
    }

    /// The locations inside an explicit home directory, such as the temporary
    /// `HOME` of a credential acquisition run.
    pub fn under_home(home: &Path) -> Self {
        Self {
            cli_token_file: Some(home.join(AGY_STATE_SUBDIR).join(AGY_CLI_TOKEN_FILE_NAME)),
            jetski_token_file: Some(home.join(AGY_JETSKI_TOKEN_RELATIVE_PATH)),
        }
    }
}

/// A usable `agy` login and where it came from.
#[derive(Clone)]
pub struct ResolvedAgyCredential {
    /// Where the login was read from.
    pub location: AgyCredentialLocation,
    /// The validated `StoredToken` JSON.
    pub credential: serde_json::Value,
}

impl fmt::Debug for ResolvedAgyCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedAgyCredential")
            .field("location", &self.location)
            .field("credential", &"<redacted>")
            .finish()
    }
}

/// No location held a usable `agy` login.
///
/// Holds one secret-free line per location, in the order checked. Each line
/// says why that location was not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCredentialsNotFound {
    /// `(location, reason)` pairs in resolution order.
    pub checked: Vec<(String, String)>,
}

impl fmt::Display for AgyCredentialsNotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no usable AntiGravity (agy) login was found; checked, in order:"
        )?;
        for (location, reason) in &self.checked {
            write!(f, "\n  - {location}: {reason}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AgyCredentialsNotFound {}

impl From<AgyCredentialsNotFound> for AgentError {
    fn from(error: AgyCredentialsNotFound) -> Self {
        AgentError::CredentialCopyFailed(error.to_string())
    }
}

/// Finds `agy`'s login the way `agy` itself does.
///
/// # Resolution order
///
/// 1. The OS keyring entry [`AGY_KEYRING_ENTRY`]. `agy` reads it first and
///    writes its login there whenever the keyring works.
/// 2. `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`.
///    This is the CLI stack's fallback, and the only location older `agy`
///    releases used.
/// 3. `~/.gemini/jetski-standalone-oauth-token`. This is the login stack's
///    fallback, and that stack ignores `GEMINI_DIR`.
///
/// Every candidate goes through the same validator. A candidate that is
/// missing, unreadable, invalid, or (for the keyring) unavailable is recorded
/// and the next one is tried. A keyring failure therefore never hides a usable
/// file. When nothing is usable, [`AgyCredentialsNotFound`] lists every
/// location with its reason, and never includes token content.
pub struct AgyCredentialResolver<'a> {
    keyring: Option<&'a dyn KeyringReader>,
    locations: AgyCredentialLocations,
}

impl<'a> AgyCredentialResolver<'a> {
    /// A resolver over `locations`. With `keyring: None` the keyring step is
    /// skipped entirely. That is right for an explicit temporary home, which
    /// the global keyring does not belong to.
    pub fn new(keyring: Option<&'a dyn KeyringReader>, locations: AgyCredentialLocations) -> Self {
        Self { keyring, locations }
    }

    /// The host resolver: the real OS keyring (see [`SystemKeyring`] for the
    /// `AH_DISABLE_KEYCHAIN_FALLBACK` switch) and the host's token files.
    pub fn system() -> AgyCredentialResolver<'static> {
        AgyCredentialResolver::new(
            Some(&SystemKeyring),
            AgyCredentialLocations::from_process_env(),
        )
    }

    /// Read and validate the first usable login, in resolution order.
    pub async fn resolve(&self) -> Result<ResolvedAgyCredential, AgyCredentialsNotFound> {
        let mut checked = Vec::new();
        if let Some(keyring) = self.keyring {
            match keyring.read_secret(&AGY_KEYRING_ENTRY).await {
                KeyringLookup::Found(secret) => {
                    match decode_go_keyring_value(secret.expose())
                        .and_then(|value| validate_stored_token(&value))
                    {
                        Ok(credential) => {
                            return Ok(ResolvedAgyCredential {
                                location: AgyCredentialLocation::Keyring,
                                credential,
                            });
                        }
                        Err(reason) => checked.push((
                            AgyCredentialLocation::Keyring.to_string(),
                            format!("invalid: {reason}"),
                        )),
                    }
                }
                lookup => checked.push((
                    AgyCredentialLocation::Keyring.to_string(),
                    keyring_miss_reason(lookup),
                )),
            }
        }
        for (location, missing_label) in self.file_candidates() {
            let Some(location) = location else {
                checked.push((
                    missing_label.to_string(),
                    "home directory unknown".to_string(),
                ));
                continue;
            };
            let path = match &location {
                AgyCredentialLocation::CliTokenFile(path)
                | AgyCredentialLocation::JetskiTokenFile(path) => path,
                AgyCredentialLocation::Keyring => continue,
            };
            match read_token_file(path).await {
                Ok(credential) => {
                    return Ok(ResolvedAgyCredential {
                        location,
                        credential,
                    });
                }
                Err(reason) => checked.push((location.to_string(), reason)),
            }
        }
        Err(AgyCredentialsNotFound { checked })
    }

    /// Where a login is, without reading the keyring secret.
    ///
    /// Diagnostics use this. A keyring entry counts as present without being
    /// read or validated, because reading it may show a macOS access dialog.
    /// Files are read and validated as [`Self::resolve`] does.
    pub async fn locate(&self) -> Result<AgyCredentialLocation, AgyCredentialsNotFound> {
        let mut checked = Vec::new();
        if let Some(keyring) = self.keyring {
            match keyring.contains(&AGY_KEYRING_ENTRY).await {
                KeyringLookup::Found(()) => return Ok(AgyCredentialLocation::Keyring),
                KeyringLookup::NotFound => checked.push((
                    AgyCredentialLocation::Keyring.to_string(),
                    "not found".to_string(),
                )),
                KeyringLookup::Unavailable(reason) => checked.push((
                    AgyCredentialLocation::Keyring.to_string(),
                    format!("keyring unavailable: {reason}"),
                )),
            }
        }
        // Reuse `resolve` for the files: skipping the keyring step leaves
        // exactly the file candidates in order.
        let files_only = AgyCredentialResolver::new(None, self.locations.clone());
        match files_only.resolve().await {
            Ok(resolved) => Ok(resolved.location),
            Err(mut files) => {
                checked.append(&mut files.checked);
                Err(AgyCredentialsNotFound { checked })
            }
        }
    }

    /// The file candidates in resolution order, each with the label used when
    /// its home directory is unknown.
    fn file_candidates(&self) -> [(Option<AgyCredentialLocation>, &'static str); 2] {
        [
            (
                self.locations.cli_token_file.clone().map(AgyCredentialLocation::CliTokenFile),
                "<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token",
            ),
            (
                self.locations
                    .jetski_token_file
                    .clone()
                    .map(AgyCredentialLocation::JetskiTokenFile),
                "~/.gemini/jetski-standalone-oauth-token",
            ),
        ]
    }
}

/// The user-facing reason a keyring lookup that found nothing usable gives.
fn keyring_miss_reason<T>(lookup: KeyringLookup<T>) -> String {
    match lookup {
        KeyringLookup::Found(_) => "found".to_string(),
        KeyringLookup::NotFound => "not found".to_string(),
        KeyringLookup::Unavailable(reason) => format!("keyring unavailable: {reason}"),
    }
}

/// Validate `agy`'s `StoredToken` JSON, from the keyring or a token file.
///
/// The value must carry a recognized `auth_method` and an OAuth `token` object
/// with a non-empty `access_token`. Fields `agy` adds beyond those
/// (`refresh_token`, `expiry`, `id_token`, ...) are kept as they are. A value
/// that parses as JSON but carries no usable access token is rejected here,
/// rather than being stored as a credential that silently fails at launch.
///
/// The error is secret-free. A parse error from `serde_json` names a position,
/// never input text, because parsing into a `Value` cannot fail with a type
/// mismatch that would quote it.
fn validate_stored_token(content: &str) -> Result<serde_json::Value, String> {
    let value: serde_json::Value =
        serde_json::from_str(content).map_err(|e| format!("not valid JSON ({e})"))?;
    if AntiGravityAgent::oauth_access_token(&value).is_none() {
        return Err(
            "it must use auth_method `consumer` or `gcp` and contain a non-empty \
                    `token.access_token`; run `agy` once and sign in to populate it"
                .to_string(),
        );
    }
    Ok(value)
}

/// Read and validate one token file. The error is the per-location reason:
/// `not found`, `unreadable: …` or `invalid: …`.
async fn read_token_file(path: &Path) -> Result<serde_json::Value, String> {
    let content = match tokio::fs::read_to_string(path).await {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("not found".to_string());
        }
        Err(error) => return Err(format!("unreadable: {error}")),
    };
    validate_stored_token(&content).map_err(|reason| format!("invalid: {reason}"))
}

/// Unified executor for AntiGravity CLI (agy).
pub struct AntiGravityAgent {
    binary_path: String,
}

impl AntiGravityAgent {
    pub fn new() -> Self {
        let env_val = std::env::var("AH_ANTIGRAVITY_BINARY").ok();
        let which_val = which::which("agy").ok().and_then(|p| p.to_str().map(ToOwned::to_owned));
        let binary_path = env_val.or(which_val).unwrap_or_else(|| "agy".to_string());
        Self { binary_path }
    }

    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        let version_regex = Regex::new(r"(\d+\.\d+\.\d+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {e}"))
        })?;

        if let Some(caps) = version_regex.captures(output) {
            Ok(AgentVersion {
                version: caps[1].to_string(),
                commit: None,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {output}"
            )))
        }
    }

    fn antigravity_home(config: &AgentLaunchConfig) -> PathBuf {
        config.home_dir.join(AGY_STATE_SUBDIR)
    }

    fn session_log_file(config: &AgentLaunchConfig) -> PathBuf {
        let session_id = config
            .env_vars
            .iter()
            .rev()
            .find(|(key, _)| key == "AH_SESSION_ID")
            .and_then(|(_, value)| uuid::Uuid::parse_str(value.trim()).ok())
            .filter(|id| id.get_version() == Some(uuid::Version::Random));
        let file_name = session_id
            .map(|id| format!("agy-{id}.log"))
            .unwrap_or_else(|| "agy.log".to_owned());
        Self::antigravity_home(config).join(file_name)
    }

    fn oauth_access_token(value: &serde_json::Value) -> Option<&str> {
        let auth_method = value.get("auth_method")?.as_str()?;
        if !matches!(auth_method, "consumer" | "gcp") {
            return None;
        }

        value
            .get("token")?
            .get("access_token")?
            .as_str()
            .filter(|token| !token.trim().is_empty())
    }

    async fn prepare_session_home(&self, config: &AgentLaunchConfig) -> AgentResult<()> {
        let agy_home = Self::antigravity_home(config);
        tokio::fs::create_dir_all(&agy_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create AntiGravity home {:?}: {e}",
                agy_home
            ))
        })?;

        let gemini_dir = config.home_dir.join(".gemini");
        let gemini_cache_dir = gemini_dir.join("antigravity-cli/cache");
        if let Err(e) = tokio::fs::create_dir_all(&gemini_cache_dir).await {
            debug!("Failed to create gemini cache dir: {e}");
        } else {
            let onboarding_json = r#"{
  "consumerOnboardingComplete": true,
  "enterpriseOnboardingComplete": false,
  "onboardingComplete": true
}"#;
            if let Err(e) =
                tokio::fs::write(gemini_cache_dir.join("onboarding.json"), onboarding_json).await
            {
                debug!("Failed to write onboarding.json: {e}");
            }
        }

        let gemini_cli_dir = gemini_dir.join("antigravity-cli");
        if let Err(e) = tokio::fs::create_dir_all(&gemini_cli_dir).await {
            debug!("Failed to create gemini cli settings dir: {e}");
        } else {
            // Persist the non-interactive policy in the task-scoped home so a
            // headless tool call cannot remain waiting for an approval prompt
            // that has no reader. Agent Harbor owns the process sandbox for the
            // complete agent tree, so AntiGravity's additional terminal policy
            // stays disabled rather than creating a second, conflicting policy
            // boundary around commands.
            let settings = serde_json::json!({
                "enableTelemetry": false,
                "enableTerminalSandbox": false,
                "model": config.model.clone().or_else(|| {
                    std::fs::read(gemini_cli_dir.join("settings.json")).ok()
                        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                        .and_then(|settings| settings["model"].as_str().map(str::to_owned))
                }).unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("antigravity")),
                "toolPermission": "always-proceed",
                "trustedWorkspaces": [config.working_dir.to_string_lossy()],
            });
            if let Err(e) = tokio::fs::write(
                gemini_cli_dir.join("settings.json"),
                serde_json::to_vec_pretty(&settings)
                    .expect("serializing a static AntiGravity settings object cannot fail"),
            )
            .await
            {
                debug!("Failed to write settings.json: {e}");
            }
        }

        if config.copy_credentials {
            if let Some(system_home) = ah_core::resolve_real_user_home() {
                if system_home != config.home_dir {
                    if let Err(e) = crate::credentials::copy_files(
                        &self.credential_paths(),
                        &system_home,
                        &config.home_dir,
                    )
                    .await
                    {
                        debug!("Failed to copy AntiGravity credentials/config: {e}");
                    }
                }
            }
        }

        Ok(())
    }
}

impl Default for AntiGravityAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for AntiGravityAgent {
    fn name(&self) -> &'static str {
        "agy"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        let output = Command::new(&self.binary_path)
            .arg("--version")
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    AgentError::AgentNotFound(self.binary_path.clone())
                } else {
                    AgentError::VersionDetectionFailed(format!(
                        "Failed to execute version command: {e}"
                    ))
                }
            })?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let version_output = if !stdout.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        Self::parse_version(&version_output)
    }

    async fn prepare_launch(&self, config: AgentLaunchConfig) -> AgentResult<Command> {
        info!(
            "Preparing AntiGravity launch with prompt: {:?}",
            config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>())
        );

        self.prepare_session_home(&config).await?;

        let non_interactive = config.output_config.non_interactive || !config.interactive;

        // `agy` has no ACP mode. Its subcommand set is
        // {agent, agents, changelog, help, install, models, plugin, plugins,
        // update} — `agy acp` silently falls through to the interactive TUI,
        // which then blocks trying to open a TTY. Refuse explicitly rather than
        // hanging a caller that assumed ACP support.
        if config.acp_stdio_command.is_some() || config.acp_binary.is_some() {
            return Err(AgentError::ConfigurationError(
                "AntiGravity CLI (agy) does not implement ACP; launch it in headless \
                 (--print) or native TUI mode instead"
                    .to_string(),
            ));
        }

        let mut cmd = Command::new(&self.binary_path);
        cmd.arg("--dangerously-skip-permissions");
        // AH already confines this entire process tree according to the selected
        // sandbox profile. Disable AntiGravity's optional terminal containment
        // so there is one policy owner. Its internal command transport may still
        // use an exebox helper even when this vendor policy is disabled.
        cmd.arg("--sandbox=false");

        // The CLI otherwise prints only a generic termination message for
        // bootstrap and tool failures. Keep its detailed native log in the
        // task-scoped managed home so operators can diagnose a failed session
        // without exposing or mutating the user's global AntiGravity state.
        // Recorded launches use a session-specific name, preventing concurrent
        // workspaces in one projected home from interleaving ownership records.
        cmd.arg("--log-file").arg(Self::session_log_file(&config));

        cmd.env("HOME", &config.home_dir);
        cmd.env("USERPROFILE", &config.home_dir);
        // GEMINI_DIR is the real relocation knob; agy reads all of its state
        // (credentials, conversations, transcripts, project registry) beneath
        // it. There is no ANTIGRAVITY_HOME / AGY_* env surface.
        cmd.env("GEMINI_DIR", config.home_dir.join(".gemini"));
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        // The OS cwd AND `$PWD`: `agy` is an Electron/Node application. The
        // `--new-project` binding below is what actually selects the project, so
        // this is defence in depth rather than a live defect — but leaving the
        // two disagreeing is exactly the shape that bit OpenCode. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);
        // `agy` does not infer an active project or workspace from the process
        // cwd. `--new-project` binds this isolated session to a fresh project and
        // `--add-dir` registers its only workspace root. Without both, command
        // tools reject every Cwd and leave headless tool calls waiting forever.
        cmd.arg("--new-project").arg("--add-dir").arg(&config.working_dir);

        // Model selection is a flag, not an env var.
        if let Some(model) = config.model.as_deref().filter(|m| !m.trim().is_empty()) {
            cmd.arg("--model").arg(model);
        }

        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // The operator's arguments after `--`, verbatim. The prompt below
        // travels as an option value, so their relative order is immaterial.
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        if non_interactive {
            let prompt = config.prompt.clone().unwrap_or_default();
            if !prompt.trim().is_empty() {
                cmd.arg("--print").arg(prompt);
            }
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        } else {
            // `--prompt-interactive` seeds the TUI with an opening prompt and
            // then hands the session to the user, which is what a native-TUI
            // launch wants; a bare positional prompt is not accepted.
            if let Some(prompt) = &config.prompt {
                if !prompt.trim().is_empty() {
                    cmd.arg("--prompt-interactive").arg(prompt);
                }
            }
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }

        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::AntiGravity,
                &mut cmd,
            )
            .await?;
        Ok(cmd)
    }

    async fn launch(&self, config: AgentLaunchConfig) -> AgentResult<Child> {
        let mut cmd = self.prepare_launch(config).await?;
        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })?;
        Ok(child)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }

    /// `agy` authenticates through a stored OAuth token, not an API key.
    ///
    /// The binary exposes no `AGY_API_KEY` (the only `AGY_*` name it contains
    /// is `AGY_BUSINESS_PAYGO_TIER`), so the stored login, resolved by
    /// [`AgyCredentialResolver::system`], is the single source.
    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        match AgyCredentialResolver::system().resolve().await {
            Ok(resolved) => Ok(Self::oauth_access_token(&resolved.credential).map(str::to_string)),
            Err(error) => {
                debug!("No AntiGravity login available: {error}");
                Ok(None)
            }
        }
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("antigravity-session.tar.gz");
        export_directory(&data_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        import_directory(session_archive, &self.state_dir(home_dir)).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();
        for line in output.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                events.push(AgentEvent::Output {
                    content: trimmed.to_string(),
                });
            }
        }
        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".gemini").join("config")
    }

    /// Everything `agy` persists lives under `~/.gemini/antigravity-cli`:
    /// the OAuth token, `conversations/*.db`, `brain/<id>/…/transcript.jsonl`,
    /// and `history.jsonl`. Exporting the whole subtree keeps a session
    /// self-contained.
    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(AGY_STATE_SUBDIR)
    }
}

#[async_trait::async_trait]
impl CredentialAcquirer for AntiGravityAgent {
    fn agent_kind(&self) -> &'static str {
        "agy"
    }

    async fn launch_for_login(&self, _home_dir: &Path) -> AgentResult<Child> {
        Err(AgentError::ConfigurationError(
            "AntiGravity interactive login not supported".to_string(),
        ))
    }

    /// The login under an explicit `home_dir`: its two token files only. The
    /// OS keyring belongs to the host session, not to that home.
    async fn extract_credentials(&self, home_dir: &Path) -> AgentResult<serde_json::Value> {
        let resolver =
            AgyCredentialResolver::new(None, AgyCredentialLocations::under_home(home_dir));
        Ok(resolver.resolve().await?.credential)
    }

    /// The host login, in [`AgyCredentialResolver`]'s resolution order:
    /// keyring, then the CLI token file, then the login-stack token file.
    async fn read_system_credentials(&self) -> AgentResult<serde_json::Value> {
        let resolved = AgyCredentialResolver::system().resolve().await?;
        debug!(location = %resolved.location, "Read the AntiGravity login");
        Ok(resolved.credential)
    }
}

impl AntiGravityAgent {
    /// Where the host's `agy` login is, without reading a keyring secret (see
    /// [`AgyCredentialResolver::locate`]). `ah health` reports this.
    pub async fn locate_system_credentials() -> Result<AgyCredentialLocation, AgyCredentialsNotFound>
    {
        AgyCredentialResolver::system().locate().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_antigravity_agent_name() {
        let agent = AntiGravityAgent::new();
        assert_eq!(agent.name(), "agy");
    }

    /// M5: the executor's identity and its state layout must agree with the
    /// agent registry, or `agent_by_name` resolves an executor that writes
    /// somewhere the watcher never looks.
    #[test]
    fn test_antigravity_executor_name() {
        let agent = AntiGravityAgent::new();
        assert_eq!(agent.name(), "agy");

        let home = PathBuf::from("/tmp/agy-home");
        assert_eq!(
            agent.state_dir(&home),
            home.join(".gemini").join("antigravity-cli"),
            "state must live under agy's real home, not ~/.antigravity"
        );
    }

    /// `agy` shares Gemini's home; it never creates `~/.antigravity`.
    #[test]
    fn test_antigravity_config_dir() {
        let agent = AntiGravityAgent::new();
        let home = PathBuf::from("/tmp/session-home");
        assert_eq!(
            agent.config_dir(&home),
            PathBuf::from("/tmp/session-home/.gemini/config")
        );
        assert_eq!(
            agent.state_dir(&home),
            PathBuf::from("/tmp/session-home/.gemini/antigravity-cli")
        );
    }

    #[test]
    fn test_antigravity_parse_version() {
        let version = AntiGravityAgent::parse_version("agy 1.2.3").unwrap();
        assert_eq!(version.version, "1.2.3");
    }

    /// Verifies credential discovery targets the OAuth token agy actually
    /// writes, not the `auth.json` an earlier revision assumed.
    #[test]
    fn test_agy_credential_paths() {
        let paths = credential_paths();
        assert_eq!(paths.len(), 3);
        assert_eq!(
            paths[0],
            PathBuf::from(".gemini/antigravity-cli/antigravity-oauth-token")
        );
        assert_eq!(
            paths[1],
            PathBuf::from(".gemini/jetski-standalone-oauth-token")
        );
        assert_eq!(paths[2], PathBuf::from(".gemini/config/config.json"));
    }

    /// A token file must match the structured credential schema written by agy;
    /// accepting the older invented string shape would provision a credential
    /// that the real binary rejects at launch time.
    #[tokio::test]
    async fn test_agy_validates_structured_oauth_token() {
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/antigravity");
        std::fs::create_dir_all(&log_dir).unwrap();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let log_path = log_dir.join(format!(
            "oauth-token-validation-{}-{nonce}.log",
            std::process::id()
        ));
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("antigravity-oauth-token");
        let invalid_cases = [
            (
                "missing-auth-method",
                r#"{"token":{"access_token":"token"}}"#,
            ),
            (
                "unknown-auth-method",
                r#"{"auth_method":"oauth","token":{"access_token":"token"}}"#,
            ),
            ("missing-token", r#"{"auth_method":"consumer"}"#),
            (
                "string-token",
                r#"{"auth_method":"consumer","token":"token"}"#,
            ),
            (
                "missing-access-token",
                r#"{"auth_method":"consumer","token":{"refresh_token":"refresh"}}"#,
            ),
            (
                "empty-access-token",
                r#"{"auth_method":"consumer","token":{"access_token":"  \t"}}"#,
            ),
        ];
        let mut diagnostics = String::new();
        let mut outcomes = Vec::new();

        for (name, content) in invalid_cases {
            tokio::fs::write(&path, content).await.unwrap();
            let result = read_token_file(&path).await;
            diagnostics.push_str(&format!("case={name} result={result:?}\n"));
            outcomes.push((name, result));
        }

        tokio::fs::write(
            &path,
            r#"{"auth_method":"consumer","token":{"access_token":" valid-token ","token_type":"Bearer","refresh_token":"refresh","expiry":"2099-01-01T00:00:00Z"}}"#,
        )
        .await
        .unwrap();
        let valid = read_token_file(&path).await;
        diagnostics.push_str(&format!("case=valid result={valid:?}\n"));
        std::fs::write(&log_path, diagnostics).unwrap();

        for (name, outcome) in outcomes {
            let err = outcome.expect_err("invalid token must be rejected");
            assert!(
                err.to_string().contains("non-empty `token.access_token`"),
                "unexpected error for {name}: {err}; log={} size={} bytes",
                log_path.display(),
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
        }
        assert!(
            valid.is_ok(),
            "agy's structured token must be accepted; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            valid.as_ref().ok().and_then(AntiGravityAgent::oauth_access_token),
            Some(" valid-token "),
            "validated credential must expose its OAuth access token"
        );

        let gcp = serde_json::json!({
            "auth_method": "gcp",
            "token": { "access_token": "gcp-token" }
        });
        assert_eq!(
            AntiGravityAgent::oauth_access_token(&gcp),
            Some("gcp-token")
        );
    }

    // ---------------------------------------------------------------------
    // Credential resolution: keyring -> CLI token file -> jetski token file.
    //
    // These use `FakeKeyring` (justified in `os_keyring::test_support`): the
    // host keyring is global to the login session and must never be read by
    // a test. Token files live in a temp directory passed explicitly through
    // `AgyCredentialLocations`, so neither HOME nor GEMINI_DIR is consulted.
    // ---------------------------------------------------------------------

    use crate::os_keyring::test_support::FakeKeyring;

    /// A fixture `StoredToken` whose access token is `access`. Every value is
    /// an obviously fake fixture string.
    fn stored_token(access: &str) -> String {
        serde_json::json!({
            "token": {
                "access_token": access,
                "token_type": "Bearer",
                "refresh_token": "fixture-refresh-token",
                "expiry": "2099-01-01T00:00:00Z"
            },
            "auth_method": "consumer",
            "id_token": "fixture-id-token",
            "fixture_extra_field": {"tolerated": true}
        })
        .to_string()
    }

    struct ResolverFixture {
        _dir: tempfile::TempDir,
        locations: AgyCredentialLocations,
        log_path: PathBuf,
    }

    impl ResolverFixture {
        fn new(test: &str) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let locations = AgyCredentialLocations::under_home(dir.path());
            let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-agents/antigravity");
            std::fs::create_dir_all(&log_dir).expect("create log dir");
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let log_path = log_dir.join(format!("{test}-{}-{nonce}.log", std::process::id()));
            std::fs::write(&log_path, format!("{test}\n")).expect("write log");
            Self {
                _dir: dir,
                locations,
                log_path,
            }
        }

        fn write_cli(&self, content: &str) {
            write_file(
                self.locations.cli_token_file.as_ref().expect("cli path"),
                content,
            );
        }

        fn write_jetski(&self, content: &str) {
            write_file(
                self.locations.jetski_token_file.as_ref().expect("jetski path"),
                content,
            );
        }

        /// Resolve with `keyring`, logging only the outcome's location or
        /// error (both secret-free by construction).
        async fn resolve(
            &self,
            keyring: &FakeKeyring,
        ) -> Result<ResolvedAgyCredential, AgyCredentialsNotFound> {
            let result = AgyCredentialResolver::new(Some(keyring), self.locations.clone())
                .resolve()
                .await;
            let line = match &result {
                Ok(resolved) => format!("resolved from {}\n", resolved.location),
                Err(error) => format!("{error}\n"),
            };
            let mut log = std::fs::read_to_string(&self.log_path).unwrap_or_default();
            log.push_str(&line);
            std::fs::write(&self.log_path, log).expect("append log");
            result
        }

        fn context(&self) -> String {
            format!(
                "log={} size={} bytes",
                self.log_path.display(),
                std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
            )
        }
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write token file");
    }

    fn access_token(resolved: &ResolvedAgyCredential) -> &str {
        AntiGravityAgent::oauth_access_token(&resolved.credential).expect("access token")
    }

    #[tokio::test]
    async fn antigravity_resolver_reads_keyring_only_login() {
        let fx = ResolverFixture::new("resolver-keyring-only");
        let resolved = fx
            .resolve(&FakeKeyring::holding(&stored_token(
                "fixture-keyring-access",
            )))
            .await
            .unwrap_or_else(|e| panic!("keyring login must resolve: {e}; {}", fx.context()));
        assert_eq!(resolved.location, AgyCredentialLocation::Keyring);
        assert_eq!(access_token(&resolved), "fixture-keyring-access");
        assert_eq!(
            resolved.credential["fixture_extra_field"]["tolerated"], true,
            "extra StoredToken fields are kept"
        );
    }

    #[tokio::test]
    async fn antigravity_resolver_reads_legacy_cli_file_only_login() {
        let fx = ResolverFixture::new("resolver-cli-file-only");
        fx.write_cli(&stored_token("fixture-cli-access"));
        let resolved = fx
            .resolve(&FakeKeyring::empty())
            .await
            .unwrap_or_else(|e| panic!("CLI file must resolve: {e}; {}", fx.context()));
        assert_eq!(
            resolved.location,
            AgyCredentialLocation::CliTokenFile(fx.locations.cli_token_file.clone().unwrap())
        );
        assert_eq!(access_token(&resolved), "fixture-cli-access");
    }

    #[tokio::test]
    async fn antigravity_resolver_reads_jetski_file_only_login() {
        let fx = ResolverFixture::new("resolver-jetski-only");
        fx.write_jetski(&stored_token("fixture-jetski-access"));
        let resolved = fx
            .resolve(&FakeKeyring::unavailable("fixture: no session bus"))
            .await
            .unwrap_or_else(|e| panic!("jetski file must resolve: {e}; {}", fx.context()));
        assert_eq!(
            resolved.location,
            AgyCredentialLocation::JetskiTokenFile(fx.locations.jetski_token_file.clone().unwrap())
        );
        assert_eq!(access_token(&resolved), "fixture-jetski-access");
    }

    /// agy reads the keyring first, so a stale fallback file must not win
    /// over the live keyring login, and the CLI file precedes the jetski file.
    #[tokio::test]
    async fn antigravity_resolver_prefers_keyring_then_cli_file() {
        let fx = ResolverFixture::new("resolver-precedence");
        fx.write_cli(&stored_token("fixture-cli-access"));
        fx.write_jetski(&stored_token("fixture-jetski-access"));

        let resolved = fx
            .resolve(&FakeKeyring::holding(&stored_token(
                "fixture-keyring-access",
            )))
            .await
            .unwrap_or_else(|e| panic!("{e}; {}", fx.context()));
        assert_eq!(
            resolved.location,
            AgyCredentialLocation::Keyring,
            "{}",
            fx.context()
        );
        assert_eq!(access_token(&resolved), "fixture-keyring-access");

        let resolved = fx
            .resolve(&FakeKeyring::empty())
            .await
            .unwrap_or_else(|e| panic!("{e}; {}", fx.context()));
        assert_eq!(
            access_token(&resolved),
            "fixture-cli-access",
            "{}",
            fx.context()
        );
    }

    /// With nothing usable, the error names all three locations, in order,
    /// each with its reason, and carries no token content.
    #[tokio::test]
    async fn antigravity_resolver_error_lists_every_location() {
        let fx = ResolverFixture::new("resolver-nothing");
        // The CLI file exists but holds no access token; its refresh token is
        // a recognisable fixture that must not leak into the message.
        fx.write_cli(
            r#"{"auth_method":"consumer","token":{"refresh_token":"fixture-leak-canary"}}"#,
        );
        let error = fx
            .resolve(&FakeKeyring::unavailable("fixture: no session bus"))
            .await
            .expect_err("nothing usable must be an error");
        let message = error.to_string();
        let cli = fx.locations.cli_token_file.clone().unwrap();
        let jetski = fx.locations.jetski_token_file.clone().unwrap();
        assert_eq!(
            error.checked,
            vec![
                (
                    "OS keyring (service \"gemini\", account \"antigravity\")".to_string(),
                    "keyring unavailable: fixture: no session bus".to_string()
                ),
                (
                    cli.display().to_string(),
                    "invalid: it must use auth_method `consumer` or `gcp` and contain a \
                     non-empty `token.access_token`; run `agy` once and sign in to populate it"
                        .to_string()
                ),
                (jetski.display().to_string(), "not found".to_string()),
            ],
            "{}",
            fx.context()
        );
        assert!(!message.contains("fixture-leak-canary"), "{message}");

        let error = fx.resolve(&FakeKeyring::empty()).await.expect_err("still nothing usable");
        assert_eq!(error.checked[0].1, "not found", "{}", fx.context());
    }

    /// go-keyring stores a macOS Keychain value base64-encoded (or, in older
    /// releases, hex-encoded) behind a prefix. The resolver must decode both.
    #[tokio::test]
    async fn antigravity_resolver_decodes_go_keyring_prefixes() {
        use base64::Engine as _;
        let fx = ResolverFixture::new("resolver-go-keyring-prefixes");
        let token = stored_token("fixture-encoded-access");
        for value in [
            format!(
                "{}{}",
                crate::os_keyring::GO_KEYRING_BASE64_PREFIX,
                base64::engine::general_purpose::STANDARD.encode(&token)
            ),
            format!(
                "{}{}",
                crate::os_keyring::GO_KEYRING_HEX_PREFIX,
                hex::encode(&token)
            ),
        ] {
            let resolved = fx.resolve(&FakeKeyring::holding(&value)).await.unwrap_or_else(|e| {
                panic!("encoded keyring value must decode: {e}; {}", fx.context())
            });
            assert_eq!(access_token(&resolved), "fixture-encoded-access");
        }
    }

    /// An unusable keyring value must not stop the import while a valid file
    /// exists, and when no file exists the keyring's reason is reported.
    #[tokio::test]
    async fn antigravity_resolver_invalid_keyring_value_falls_through() {
        let fx = ResolverFixture::new("resolver-invalid-keyring");
        let invalid =
            FakeKeyring::holding(r#"{"auth_method":"consumer","token":"fixture-leak-canary"}"#);

        let error = fx.resolve(&invalid).await.expect_err("no file yet");
        assert!(
            error.checked[0].1.starts_with("invalid: "),
            "{:?}; {}",
            error.checked,
            fx.context()
        );
        assert!(!error.to_string().contains("fixture-leak-canary"));

        let not_json = FakeKeyring::holding("fixture-leak-canary not json");
        let error = fx.resolve(&not_json).await.expect_err("no file yet");
        assert!(
            error.checked[0].1.starts_with("invalid: not valid JSON"),
            "{:?}",
            error.checked
        );
        assert!(!error.to_string().contains("fixture-leak-canary"));

        fx.write_jetski(&stored_token("fixture-jetski-access"));
        let resolved = fx
            .resolve(&invalid)
            .await
            .unwrap_or_else(|e| panic!("file must be used: {e}; {}", fx.context()));
        assert_eq!(access_token(&resolved), "fixture-jetski-access");
    }

    /// `locate` reports a keyring entry without reading it, and otherwise
    /// falls back to the validated files with the same reasons as `resolve`.
    #[tokio::test]
    async fn antigravity_resolver_locate_does_not_need_the_secret() {
        let fx = ResolverFixture::new("resolver-locate");
        // An entry whose value would not validate still counts as present:
        // `locate` must not read (and so cannot validate) the secret.
        let keyring = FakeKeyring::holding("fixture-unread-value");
        let found = AgyCredentialResolver::new(Some(&keyring), fx.locations.clone())
            .locate()
            .await
            .expect("keyring entry present");
        assert_eq!(found, AgyCredentialLocation::Keyring);

        let empty = FakeKeyring::empty();
        let error = AgyCredentialResolver::new(Some(&empty), fx.locations.clone())
            .locate()
            .await
            .expect_err("nothing present");
        assert_eq!(error.checked.len(), 3, "{error}");

        fx.write_cli(&stored_token("fixture-cli-access"));
        let found = AgyCredentialResolver::new(Some(&empty), fx.locations.clone())
            .locate()
            .await
            .expect("CLI file present");
        assert!(matches!(found, AgyCredentialLocation::CliTokenFile(_)));
    }

    /// `extract_credentials` reads an explicit home and never the keyring.
    #[tokio::test]
    async fn antigravity_extract_credentials_reads_both_files_under_home() {
        let home = tempfile::tempdir().expect("tempdir");
        let agent = AntiGravityAgent::new();
        let error = agent.extract_credentials(home.path()).await.expect_err("empty home");
        let message = error.to_string();
        assert!(!message.contains("OS keyring"), "{message}");
        assert!(
            message.contains("jetski-standalone-oauth-token: not found"),
            "{message}"
        );

        write_file(
            &home.path().join(AGY_JETSKI_TOKEN_RELATIVE_PATH),
            &stored_token("fixture-jetski-access"),
        );
        let credential = agent.extract_credentials(home.path()).await.expect("jetski file");
        assert_eq!(
            AntiGravityAgent::oauth_access_token(&credential),
            Some("fixture-jetski-access")
        );
    }

    /// agy has no ACP mode, so an ACP launch must fail fast instead of falling
    /// through to the interactive TUI and blocking on /dev/tty.
    #[tokio::test]
    async fn test_agy_rejects_acp_launch() {
        let agent = AntiGravityAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path())
            .prompt("hello")
            .acp_binary(PathBuf::from("agy"));

        let err = agent.prepare_launch(config).await.unwrap_err();
        assert!(
            err.to_string().contains("does not implement ACP"),
            "unexpected error: {err}"
        );
    }

    /// Headless launches must use agy's real flag (`--print`), register the
    /// session workspace, point GEMINI_DIR at the projected home, and carry no
    /// invented AGY_* environment.
    #[tokio::test]
    async fn test_agy_prepare_launch_noninteractive() {
        let agent = AntiGravityAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let workspace_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path())
            .working_dir(workspace_dir.path())
            .prompt("hello world")
            .model("gemini-3.6-flash-medium".to_string())
            .env("AH_SESSION_ID", "550e8400-e29b-41d4-a716-446655440000");

        let cmd = agent.prepare_launch(config).await.expect("prepare_launch");
        let std_cmd = cmd.as_std();

        let settings_path = temp_dir.path().join(AGY_STATE_SUBDIR).join("settings.json");
        let settings: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&settings_path).expect("read task-scoped AntiGravity settings"),
        )
        .expect("parse task-scoped AntiGravity settings");

        let args: Vec<String> =
            std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let envs: std::collections::HashMap<String, Option<String>> = std_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/antigravity");
        std::fs::create_dir_all(&log_dir).expect("create AntiGravity launch test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "headless-launch-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            format!("args={args:#?}\nenvs={envs:#?}\nsettings={settings:#?}\n"),
        )
        .expect("write AntiGravity launch test log");
        let log_context = format!("log={}", log_path.display());

        assert!(args.contains(&"--print".to_string()), "{log_context}");
        assert!(
            args.contains(&"--sandbox=false".to_string()),
            "AH must remain the sole process-sandbox owner; {log_context}"
        );
        assert!(args.contains(&"hello world".to_string()), "{log_context}");
        assert!(args.contains(&"--model".to_string()), "{log_context}");
        assert!(
            args.contains(&"gemini-3.6-flash-medium".to_string()),
            "{log_context}"
        );
        assert!(
            args.contains(&"--new-project".to_string()),
            "the isolated session must be bound to a project; {log_context}"
        );
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--add-dir" && Path::new(&pair[1]) == workspace_dir.path()
            }),
            "the session workspace must be registered explicitly; {log_context}"
        );
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--log-file"
                    && Path::new(&pair[1])
                        == temp_dir
                            .path()
                            .join(AGY_STATE_SUBDIR)
                            .join("agy-550e8400-e29b-41d4-a716-446655440000.log")
            }),
            "native diagnostics must stay in the task-scoped home; {log_context}"
        );
        assert_eq!(
            envs.get("GEMINI_DIR").cloned().flatten(),
            Some(temp_dir.path().join(".gemini").to_string_lossy().into_owned()),
            "{log_context}"
        );
        assert_eq!(
            settings["toolPermission"], "always-proceed",
            "headless agy must not wait for an unreadable approval prompt; {log_context}"
        );
        assert_eq!(
            settings["enableTerminalSandbox"], false,
            "AH must disable AntiGravity's nested terminal sandbox; {log_context}"
        );
        assert_eq!(
            settings["trustedWorkspaces"],
            serde_json::json!([workspace_dir.path().to_string_lossy()]),
            "the trusted workspace must match the task workspace exactly; {log_context}"
        );
        for invented in ["AGY_API_KEY", "AGY_API_BASE_URL", "ANTIGRAVITY_HOME"] {
            assert!(
                !envs.contains_key(invented),
                "{invented} is not part of agy's environment surface; {log_context}"
            );
        }
    }
}
