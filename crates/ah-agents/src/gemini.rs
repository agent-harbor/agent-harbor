// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::common::AgentStatus;
use crate::credential_acquisition::{CredentialAcquirer, apply_login_env_overrides};
use crate::session::{export_directory, import_directory};
use crate::traits::*;
use crate::{binary_resolver, binary_resolver::ResolvedBinarySource};
use ah_domain_types::OutputFormat;
use async_trait::async_trait;
use regex::Regex;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tracing::{debug, info, warn};

/// Spell a workspace exactly the way Gemini CLI keys its project registry and
/// its per-project `.project_root` ownership marker.
///
/// Re-exported, not reimplemented: the canonical definition lives in
/// [`ah_core::agent_paths::gemini_project_key`] because `ah-core`'s session
/// forker WRITES `projects.json` and the markers while this crate's recorder
/// ingest READS them back, and `ah-core` cannot depend on `ah-agents`. Two
/// spellings of the same key drifting apart is precisely the failure this
/// helper exists to prevent, so there is exactly one.
pub use ah_core::agent_paths::gemini_project_key;

pub struct GeminiAgent {
    binary_path: String,
}

impl GeminiAgent {
    pub fn new() -> Self {
        // Honor the AH_GEMINI_BINARY override first (the multi-version test
        // matrix pins a specific installed build this way, exactly like
        // claude/codex/opencode/goose/grok). Only when nothing is resolved do we
        // fall back to a plain `gemini` PATH lookup.
        let resolved =
            binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Gemini);
        let binary_path = match resolved.source {
            ResolvedBinarySource::Fallback => which::which("gemini")
                .ok()
                .and_then(|p| p.to_str().map(|s| s.to_string()))
                .unwrap_or(resolved.path),
            _ => resolved.path,
        };

        Self { binary_path }
    }

    /// Parse version from `gemini --version` output
    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        // The SemVer core is captured with any pre-release suffix
        // (`0.66.0-nightly.20261013.g204db94ae`, `0.64.0-preview.1`): dropping
        // it would report a pre-release as the release it precedes, and the
        // notification hook's version pin
        // (`notification_capability::VERIFIED_VERSIONS`) would then take an
        // unverified pre-release of a verified version for the verified one
        // (SemVer 2.0.0 §9, §11: <https://semver.org/#spec-item-11>).
        let version_regex =
            Regex::new(r"(\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?)").map_err(|e| {
                AgentError::VersionDetectionFailed(format!("Regex compilation failed: {}", e))
            })?;

        if let Some(caps) = version_regex.captures(output) {
            let version = caps[1].to_string();
            Ok(AgentVersion {
                version,
                commit: None,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {}",
                output
            )))
        }
    }

    /// Read authentication type from Gemini settings.json
    ///
    /// Checks the security.auth.selectedType field to determine which API key
    /// environment variable should be used:
    /// - "gemini-api-key" -> GEMINI_API_KEY
    /// - "vertex-ai" -> GOOGLE_API_KEY
    async fn get_auth_type(&self, home_dir: &Path) -> AgentResult<Option<String>> {
        let config_dir = self.config_dir(home_dir);
        let settings_path = config_dir.join("settings.json");

        if !settings_path.exists() {
            debug!("No settings.json found at {:?}", settings_path);
            return Ok(None);
        }

        let content = tokio::fs::read_to_string(&settings_path).await.map_err(|e| {
            AgentError::ConfigurationError(format!("Failed to read settings file: {}", e))
        })?;

        let settings: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
            AgentError::ConfigurationError(format!("Failed to parse settings.json: {}", e))
        })?;

        // Navigate to security.auth.selectedType
        let auth_type = settings
            .get("security")
            .and_then(|s| s.get("auth"))
            .and_then(|a| a.get("selectedType"))
            .and_then(|t| t.as_str())
            .map(|s| s.to_string());

        debug!(
            "Found authentication type in settings.json: {:?}",
            auth_type
        );
        Ok(auth_type)
    }

    /// Detect authentication method and source details synchronously
    ///
    /// Returns a tuple of (auth_method, auth_source) providing information about
    /// the authentication mechanism being used. This is a synchronous method
    /// to avoid hanging in status checks.
    fn detect_auth_details_sync(&self) -> (String, String) {
        let home_dir = if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home)
        } else {
            return ("Unknown".to_string(), "Unknown".to_string());
        };

        // Try to read authentication type from settings.json synchronously
        let config_dir = self.config_dir(&home_dir);
        let settings_path = config_dir.join("settings.json");

        let auth_type = if settings_path.exists() {
            match std::fs::read_to_string(&settings_path) {
                Ok(content) => match serde_json::from_str::<serde_json::Value>(&content) {
                    Ok(settings) => settings
                        .get("security")
                        .and_then(|s| s.get("auth"))
                        .and_then(|a| a.get("selectedType"))
                        .and_then(|t| t.as_str())
                        .map(|s| s.to_string()),
                    Err(_) => None,
                },
                Err(_) => None,
            }
        } else {
            None
        };

        // Check authentication based on configured type or fallback to env vars
        if let Some(auth_type) = auth_type {
            match auth_type.as_str() {
                "gemini-api-key" => {
                    if std::env::var("GEMINI_API_KEY").is_ok() {
                        return (auth_type, "GEMINI_API_KEY".to_string());
                    }
                }
                "vertex-ai" => {
                    if std::env::var("GOOGLE_API_KEY").is_ok() {
                        return (auth_type, "GOOGLE_API_KEY".to_string());
                    }
                }
                "oauth-personal" => {
                    let oauth_creds_path = config_dir.join("oauth_creds.json");
                    if oauth_creds_path.exists() {
                        return (auth_type, oauth_creds_path.to_string_lossy().to_string());
                    }
                }
                _ => {}
            }
            return (auth_type, "configured but invalid".to_string());
        }

        // Fall back to checking environment variables without configuration
        if std::env::var("GEMINI_API_KEY").is_ok() {
            return ("gemini-api-key".to_string(), "GEMINI_API_KEY".to_string());
        }
        if std::env::var("GOOGLE_API_KEY").is_ok() {
            return ("vertex-ai".to_string(), "GOOGLE_API_KEY".to_string());
        }

        // Check for OAuth credentials
        let oauth_creds_path = config_dir.join("oauth_creds.json");
        if oauth_creds_path.exists() {
            return (
                "oauth-personal".to_string(),
                oauth_creds_path.to_string_lossy().to_string(),
            );
        }

        ("Unknown".to_string(), "Unknown".to_string())
    }

    /// Set up Gemini configuration to skip onboarding prompts
    ///
    /// This modifies or creates the settings.json file to disable:
    /// - Auto-update checks
    /// - Update notifications
    /// - IDE integration nudges
    /// - UI tips
    ///
    /// This is useful for automated/unattended agent execution.
    async fn setup_onboarding_skip(
        &self,
        home_dir: &Path,
        _working_dir: &Path,
        default_auth_type: Option<&str>,
    ) -> AgentResult<()> {
        write_gemini_settings(&self.config_dir(home_dir), default_auth_type).await
    }

    /// Configure MCP servers in Gemini's settings.json
    ///
    /// This method appends new MCP servers to existing servers in settings.json and
    /// returns a list of newly added server names. These names can be used with
    /// the `--allowed-mcp-server-names` flag to activate only the new servers.
    ///
    /// Key behaviors:
    /// - Preserves existing MCP servers in settings.json
    /// - New servers are appended or update existing servers with the same name
    /// - HTTP servers use `httpUrl` field (Gemini-specific)
    /// - SSE servers use `url` field
    /// - Stdio servers use `command`, `args`, and `cwd` fields
    /// - Returns list of newly added/updated server names
    ///
    /// Only a session-private Gemini home is ever written. A non-interactive
    /// launch marks each server `"trust": true` (every tool call runs without
    /// confirmation), and Gemini CLI reads user-level MCP servers only from
    /// `~/.gemini/settings.json`, so a write into the caller's own home would
    /// leave trusted servers in every later Gemini session Agent Harbor did
    /// not launch, and nothing removes them. Such a home is refused here
    /// (Shared-Agent-Configuration README, "Delivery": no
    /// session-private location), whatever the caller checked before.
    async fn configure_mcp_servers(&self, config: &AgentLaunchConfig) -> AgentResult<Vec<String>> {
        if !config.uses_isolated_home() {
            return Err(Self::mcp_servers_need_isolated_home(config));
        }
        let gemini_config_dir = self.config_dir(&config.home_dir);
        tokio::fs::create_dir_all(&gemini_config_dir).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to create .gemini dir: {}", e))
        })?;

        let settings_path = gemini_config_dir.join("settings.json");

        // Load existing settings or create new
        let mut settings: serde_json::Value = if settings_path.exists() {
            let content = tokio::fs::read_to_string(&settings_path).await.map_err(|e| {
                AgentError::ConfigCreationFailed(format!("Failed to read Gemini settings: {}", e))
            })?;
            serde_json::from_str(&content).unwrap_or_else(|e| {
                warn!(
                    "Failed to parse existing settings.json: {}. Creating new settings.",
                    e
                );
                serde_json::json!({})
            })
        } else {
            serde_json::json!({})
        };

        // Get existing mcpServers (if any) and convert to a mutable map
        let mut mcp_servers_json = if let Some(existing_servers) =
            settings.get("mcpServers").and_then(|v| v.as_object())
        {
            existing_servers.clone()
        } else {
            serde_json::Map::new()
        };

        // Track newly added server names for --allowed-mcp-server-names
        let mut new_server_names: Vec<String> = Vec::new();

        // Append new servers from config.mcp_servers
        for server in &config.mcp_servers {
            let mut server_config = serde_json::Map::new();

            match server.transport_type {
                crate::mcp_config::McpTransportType::Stdio
                | crate::mcp_config::McpTransportType::Local => {
                    if let Some(cmd) = &server.command {
                        server_config.insert("command".to_string(), serde_json::json!(cmd));
                    }
                    if let Some(args) = &server.args {
                        server_config.insert("args".to_string(), serde_json::json!(args));
                    }
                    // Add working directory for stdio/local transport
                    server_config.insert(
                        "cwd".to_string(),
                        serde_json::json!(config.working_dir.to_string_lossy()),
                    );
                }
                crate::mcp_config::McpTransportType::Http => {
                    // Gemini uses "httpUrl" instead of "url" for HTTP servers
                    if let Some(url) = &server.url {
                        server_config.insert("httpUrl".to_string(), serde_json::json!(url));
                    }
                }
                crate::mcp_config::McpTransportType::Sse => {
                    // Gemini uses "url" for SSE servers
                    if let Some(url) = &server.url {
                        server_config.insert("url".to_string(), serde_json::json!(url));
                    }
                }
            }

            // Add environment variables if present
            if let Some(env) = &server.env {
                server_config.insert("env".to_string(), serde_json::json!(env));
            }

            // Add HTTP headers if present (for HTTP/SSE transports)
            if let Some(headers) = &server.headers {
                server_config.insert("headers".to_string(), serde_json::json!(headers));
            }

            // Add timeout (default: 600,000ms = 10 minutes per Gemini spec)
            let timeout = server.timeout.unwrap_or(600_000);
            server_config.insert("timeout".to_string(), serde_json::json!(timeout));

            // Add trust flag - set to true if running in non-interactive mode
            // When true, bypasses all tool call confirmations for this server
            let trust = !config.interactive;
            server_config.insert("trust".to_string(), serde_json::json!(trust));

            // Insert or update the server in the map
            mcp_servers_json.insert(
                server.name.clone(),
                serde_json::Value::Object(server_config),
            );

            // Track this as a newly added/updated server
            new_server_names.push(server.name.clone());

            debug!("Added MCP server '{}' to Gemini settings.json", server.name);
        }

        // Update settings with the merged mcpServers
        settings["mcpServers"] = serde_json::Value::Object(mcp_servers_json);

        // Write updated settings.json
        let settings_content = serde_json::to_string_pretty(&settings).map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to serialize Gemini settings: {}", e))
        })?;

        tokio::fs::write(&settings_path, settings_content).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to write Gemini settings: {}", e))
        })?;

        info!(
            "Gemini CLI: Added {} MCP servers to settings.json at {:?}",
            new_server_names.len(),
            settings_path
        );

        Ok(new_server_names)
    }

    /// The refusal of MCP servers on a launch that uses the caller's own home
    /// (see [`Self::configure_mcp_servers`]), naming the servers and the way
    /// out, in the words MiniMax Code and ZCode use for the same request.
    fn mcp_servers_need_isolated_home(config: &AgentLaunchConfig) -> AgentError {
        let names: Vec<&str> = config.mcp_servers.iter().map(|s| s.name.as_str()).collect();
        AgentError::ConfigurationError(format!(
            "Gemini CLI reads MCP servers only from ~/.gemini/settings.json, so a launch that \
             uses your own home cannot add MCP servers ({}): Agent Harbor does not write them \
             (or their trust flag) into your own Gemini settings; launch it with an isolated home",
            names.join(", ")
        ))
    }

    /// Get structured Gemini CLI status information
    ///
    /// This function returns comprehensive status information in a structured format
    /// that can be easily consumed by health checkers and other tools.
    ///
    /// Returns AgentStatus with detailed information about:
    /// - CLI availability and version
    /// - Authentication status and method
    /// - Authentication source information
    /// - Any errors encountered
    pub async fn get_gemini_status(&self) -> AgentStatus {
        // Check CLI availability by detecting version
        let (available, version, error) = match self.detect_version().await {
            Ok(version_info) => (true, Some(version_info.version), None),
            Err(AgentError::AgentNotFound(_)) => (
                false,
                None,
                Some("Gemini CLI not found in PATH".to_string()),
            ),
            Err(e) => (false, None, Some(e.to_string())),
        };

        if !available {
            return AgentStatus {
                available: false,
                version: None,
                authenticated: false,
                auth_method: None,
                auth_source: None,
                error,
            };
        }

        // Check authentication status using synchronous method to avoid hanging
        let (auth_method, auth_source) = self.detect_auth_details_sync();
        let authenticated = auth_method != "Unknown" && auth_source != "Unknown";

        AgentStatus {
            available,
            version,
            authenticated,
            auth_method: if authenticated {
                Some(auth_method)
            } else {
                None
            },
            auth_source: if authenticated {
                Some(auth_source)
            } else {
                None
            },
            error,
        }
    }
}

/// The auth method a Gemini CLI pinned at an API-key endpoint must select.
///
/// The CLI does not infer this from the environment. It reads
/// `security.auth.selectedType` out of `<home>/.gemini/settings.json`, and with
/// nothing there it exits 41 with "Invalid auth method selected" whatever
/// endpoint and key it was handed — there is no environment variable or command
/// line flag that substitutes. That is a property of a PROXIED gemini in
/// production, not of the test harness: any deployment that routes gemini
/// through its own LLM endpoint hands it a key and gets exit 41.
pub const PROXIED_AUTH_TYPE: &str = "gemini-api-key";

/// The `auth.selectedType` of Gemini CLI's "Sign in with Google" login
/// (`AuthType.LOGIN_WITH_GOOGLE` in `packages/core/src/core/contentGenerator.ts`).
pub const LOGIN_WITH_GOOGLE_AUTH_TYPE: &str = "oauth-personal";

/// The largest file [`gemini_google_oauth_client_from_install`] reads: the
/// npm release's single-file bundle is a few tens of megabytes.
const OAUTH_SCAN_FILE_LIMIT: u64 = 128 * 1024 * 1024;

/// How many directories above its entry script the scan looks for the
/// installed package's sources.
const OAUTH_SCAN_ANCESTORS: usize = 8;

/// Gemini CLI's Google OAuth client (its secret candidates) read from the
/// installed Gemini CLI (`AH_GEMINI_BINARY`, else `gemini` on `PATH`), with
/// the public client id
/// ([`ah_credentials::google_login::GEMINI_CLIENT_ID`]). `None` when no
/// installation is found or none of its sources embeds a secret beside that
/// client id.
///
/// Recorded alongside a Gemini CLI login when it is taken into custody on a
/// proxy store, so the remote proxy can refresh the Google access token
/// without a secret committed to this repository
/// (`specs/Remote-LLM-Proxy-Google-Logins.md` § Gemini CLI, decision Q48).
/// The secret is an installed-app secret Gemini CLI's open-source code
/// embeds; Agent Harbor reads it from the installation on the proxy host at
/// run time, as it does agy's.
pub fn gemini_google_oauth_client() -> Option<ah_credentials::google_login::GoogleOauthClient> {
    gemini_google_oauth_client_from_install(Path::new(&GeminiAgent::new().binary_path))
}

/// [`gemini_google_oauth_client`] for an explicit `gemini` executable (tests,
/// and the real-binary extraction under test).
///
/// Gemini CLI is a Node program, installed either as the npm release's
/// bundle (`gemini.js` with its `chunk-*.js` siblings, which hold every
/// module: under `bundle/` behind npm's `bin/gemini` link, or copied
/// whole behind a shell wrapper, as Nix packages 0.40) or as its unbundled
/// packages (the `dist/` of `@google/gemini-cli` and
/// `@google/gemini-cli-core`, as Nix packages 0.64, behind a wrapper that
/// `exec`s Node on `dist/index.js`). The scan reads the executable, the
/// scripts a wrapper names and their sibling scripts, and, from each of
/// their directories up to [`OAUTH_SCAN_ANCESTORS`] levels, the `bundle/`
/// scripts and the core package's `code_assist/oauth2.js`. Only a file that
/// also contains Gemini CLI's client id is used, so another library's client
/// in the same bundle is never recorded.
pub fn gemini_google_oauth_client_from_install(
    executable: &Path,
) -> Option<ah_credentials::google_login::GoogleOauthClient> {
    use ah_credentials::google_login::{GEMINI_CLIENT_ID, GoogleOauthClient};
    let mut secrets: Vec<String> = Vec::new();
    for file in gemini_oauth_source_files(executable) {
        let Some(bytes) = read_bounded(&file) else {
            continue;
        };
        if !bytes.windows(GEMINI_CLIENT_ID.len()).any(|w| w == GEMINI_CLIENT_ID.as_bytes()) {
            continue;
        }
        for secret in crate::antigravity::extract_google_oauth_secrets(&bytes) {
            if !secrets.contains(&secret) {
                secrets.push(secret);
            }
        }
    }
    GoogleOauthClient::new(None, GEMINI_CLIENT_ID, &serde_json::Value::from(secrets))
}

/// `path`'s contents when it is a regular file of at most
/// [`OAUTH_SCAN_FILE_LIMIT`] bytes.
fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::metadata(path).ok()?;
    (metadata.is_file() && metadata.len() <= OAUTH_SCAN_FILE_LIMIT)
        .then(|| std::fs::read(path).ok())
        .flatten()
}

/// The files [`gemini_google_oauth_client_from_install`] scans for
/// `executable`, deduplicated, in the order found.
fn gemini_oauth_source_files(executable: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = Vec::new();
    let resolved = which::which(executable).unwrap_or_else(|_| executable.to_path_buf());
    let resolved = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    entries.push(resolved.clone());
    // A wrapper script (Nix's `makeWrapper`, a shell shim) names the Node
    // entry script by absolute path.
    if let Some(text) = read_bounded(&resolved)
        .filter(|bytes| bytes.len() < 64 * 1024)
        .and_then(|bytes| String::from_utf8(bytes).ok())
    {
        for word in text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'')) {
            let candidate = Path::new(word);
            let is_script = candidate
                .extension()
                .is_some_and(|ext| ext == "js" || ext == "mjs" || ext == "cjs");
            if candidate.is_absolute() && is_script && candidate.is_file() {
                let script = std::fs::canonicalize(candidate).unwrap_or(candidate.to_path_buf());
                entries.push(script);
            }
        }
    }
    let mut files: Vec<PathBuf> = Vec::new();
    let push = |path: PathBuf, files: &mut Vec<PathBuf>| {
        if !files.contains(&path) {
            files.push(path);
        }
    };
    // The `.js` files directly in `dir`, sorted.
    let scripts_in = |dir: &Path| -> Vec<PathBuf> {
        let mut scripts: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "js"))
            .collect();
        scripts.sort();
        scripts
    };
    for entry in &entries {
        push(entry.clone(), &mut files);
        // A bundle's chunks sit beside its entry script.
        if entry.extension().is_some_and(|ext| ext == "js") {
            if let Some(dir) = entry.parent() {
                for script in scripts_in(dir) {
                    push(script, &mut files);
                }
            }
        }
        for dir in entry.ancestors().skip(1).take(OAUTH_SCAN_ANCESTORS) {
            for core in [
                dir.join("node_modules/@google/gemini-cli-core/dist/src/code_assist/oauth2.js"),
                dir.join("dist/src/code_assist/oauth2.js"),
            ] {
                if core.is_file() {
                    push(core, &mut files);
                }
            }
            let bundle = if dir.file_name().is_some_and(|name| name == "bundle") {
                dir.to_path_buf()
            } else {
                dir.join("bundle")
            };
            for script in scripts_in(&bundle) {
                push(script, &mut files);
            }
        }
    }
    files
}

/// Make `home_dir` a usable Gemini home for a run pinned at an API-key endpoint.
///
/// Writes `<home>/.gemini/settings.json` with the auth method selected and the
/// onboarding nags disabled. Idempotent, and it MERGES: an existing settings
/// file keeps everything it already had, and an explicitly chosen auth type
/// other than `oauth-personal` is left alone.
///
/// `home_dir` must be a home this caller owns. A session already gets an
/// isolated one; an `ah ask` dispatch has none, so it makes a throwaway
/// (`parallel_query::proxied_agent_home`) rather than writing into the
/// developer's real `~/.gemini/settings.json`.
pub async fn prepare_proxied_home(home_dir: &Path) -> AgentResult<()> {
    write_gemini_settings(&home_dir.join(".gemini"), Some(PROXIED_AUTH_TYPE)).await
}

/// The Node preload that stops the Gemini CLI aborting at exit on Windows.
///
/// `nodejs/node#56645`: on Windows, `process.exit()` called while a `fetch()`
/// socket is still tearing down trips libuv's
/// `Assertion failed: !(handle->flags & UV_HANDLE_CLOSING), file src\win\async.c,
/// line 76`, and the process dies with `STATUS_STACK_BUFFER_OVERRUN`
/// (`0xC0000409` = 3221226505) INSTEAD of the status it asked for.
///
/// This is Agent Harbor's OWN mitigation, not an upstream workaround —
/// nodejs/node#56645 proposes none. It turns a forced `process.exit(code)` into
/// "record the code, then let Node exit when its handles are gone", with an
/// UNREF'd timer as the bound. The deterministic half is that Node's natural
/// exit is what ends the process, so it ends the instant the socket teardown
/// that would have crashed it has finished — no fixed wait, no race. The timer
/// is the backstop, and it is a real one: the CLI calls `process.exit()`
/// precisely when something else is holding the loop open, and a mitigation
/// that only waited would hang instead of crashing.
const WINDOWS_EXIT_RACE_SHIM: &str = r#"// Written by Agent Harbor. Do not edit; it is rewritten on every launch.
//
// Mitigation for nodejs/node#56645, a Node defect on Windows: `process.exit()`
// called while a `fetch()` socket is still tearing down trips libuv's
//   Assertion failed: !(handle->flags & UV_HANDLE_CLOSING), file src\win\async.c
// and the process dies with STATUS_STACK_BUFFER_OVERRUN (0xC0000409) instead of
// the status it asked for. The Gemini CLI hits this on any turn that uses a
// tool: the file is written and the final message is printed, and only then does
// the interpreter abort — so the work is done and the exit status lies about it.
//
// This is OURS. The upstream issue documents no workaround, and this is not
// "letting the event loop turn once" either (that would be setImmediate). What
// it does is stop FORCING the exit:
//
//   * `process.exitCode` is set, so however the process ends it ends with the
//     status the CLI asked for;
//   * the timer is `unref`'d, so it does not itself keep the process alive.
//     When the only thing left holding the loop open is the socket teardown
//     that would have crashed us, Node exits by itself the moment that
//     teardown completes — which is the deterministic outcome, and usually far
//     sooner than the bound below;
//   * if something else IS holding the loop open — which is why the CLI called
//     `process.exit()` in the first place — the timer still fires and forces
//     the exit, so this can never turn a crash into a hang.
//
// The 250 ms bound is chosen empirically and is not a proof: a machine slow
// enough to still be tearing the socket down when the backstop fires can still
// lose the race. It only ever applies to the case where a natural exit was
// impossible anyway.
const originalExit = process.exit.bind(process);
let exiting = false;
process.exit = function (code) {
  if (exiting) {
    return originalExit(code);
  }
  exiting = true;
  if (code !== undefined) {
    process.exitCode = code;
  }
  const backstop = setTimeout(() => originalExit(process.exitCode ?? 0), 250);
  if (typeof backstop.unref === 'function') {
    backstop.unref();
  }
};
"#;

/// The file name [`windows_exit_race_node_options`] writes the preload to.
const WINDOWS_EXIT_RACE_SHIM_FILE: &str = "ah-windows-exit-race.cjs";

/// The `NODE_OPTIONS` value a Gemini launch out of `home_dir` needs, if any.
///
/// `None` off Windows, where the defect this guards against does not exist, and
/// `None` when the preload cannot be written — the workaround is worth having
/// but never worth failing a launch over.
///
/// The returned value already carries whatever `NODE_OPTIONS` the caller's own
/// environment holds, so it is assigned rather than appended to. The path is
/// quoted because `NODE_OPTIONS` is split on whitespace and a home directory may
/// contain spaces — and it is spelled with FORWARD slashes, because Node parses
/// a quoted `NODE_OPTIONS` value with backslash escaping: a native Windows path
/// arrives as `C:UserszaharyAppData…` and the launch dies with
/// `Cannot find module`. Node itself accepts forward slashes on Windows.
pub async fn windows_exit_race_node_options(home_dir: &Path) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let config_dir = home_dir.join(".gemini");
    if let Err(e) = tokio::fs::create_dir_all(&config_dir).await {
        warn!(error = %e, "could not create the gemini config directory for the exit-race preload");
        return None;
    }
    let shim_path = config_dir.join(WINDOWS_EXIT_RACE_SHIM_FILE);
    if let Err(e) = tokio::fs::write(&shim_path, WINDOWS_EXIT_RACE_SHIM).await {
        warn!(error = %e, "could not write the gemini exit-race preload");
        return None;
    }
    let mut options = format!(
        "--require \"{}\"",
        shim_path.display().to_string().replace('\\', "/")
    );
    if let Ok(existing) = std::env::var("NODE_OPTIONS") {
        if !existing.trim().is_empty() {
            options = format!("{existing} {options}");
        }
    }
    Some(options)
}

/// Merge the EP16 compaction observer hook into `config_dir/settings.json`,
/// keeping every setting and hook already there.
async fn install_gemini_compaction_hook(config_dir: &Path, observer_log: &Path) -> AgentResult<()> {
    merge_gemini_hook_settings(
        config_dir,
        &crate::agent_compaction::launch::gemini_hook_settings(observer_log),
        "compaction",
    )
    .await
}

/// Merge the M4 notification hook (`AfterTool`) into
/// `config_dir/settings.json`, keeping every setting and hook already there
/// (`specs/Agent-Notification-Channel.md`, `native-hook`;
/// [`crate::notification_capability::hook`]).
async fn install_gemini_notification_hook(
    config_dir: &Path,
    launch: &crate::notification_capability::NotificationHookLaunch,
) -> AgentResult<()> {
    merge_gemini_hook_settings(
        config_dir,
        &crate::notification_capability::hook::gemini_hook_settings(launch),
        "notification",
    )
    .await
}

/// Merge `overlay` (a `{"hooks": …}` settings fragment) into
/// `config_dir/settings.json`, appending to the hook arrays already there.
async fn merge_gemini_hook_settings(
    config_dir: &Path,
    overlay: &serde_json::Value,
    what: &str,
) -> AgentResult<()> {
    tokio::fs::create_dir_all(config_dir).await.map_err(|e| {
        AgentError::ConfigurationError(format!("Failed to create config directory: {}", e))
    })?;
    let settings_path = config_dir.join("settings.json");
    let mut settings = match tokio::fs::read_to_string(&settings_path).await {
        Ok(content) => serde_json::from_str(&content).map_err(|e| {
            AgentError::ConfigurationError(format!(
                "{} is not valid JSON, so the {what} hook cannot be merged into it: {}",
                settings_path.display(),
                e
            ))
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => {
            return Err(AgentError::ConfigurationError(format!(
                "Failed to read {}: {}",
                settings_path.display(),
                e
            )));
        }
    };
    crate::agent_compaction::launch::merge_settings(&mut settings, overlay);
    let json = serde_json::to_string_pretty(&settings).map_err(|e| {
        AgentError::ConfigurationError(format!("Failed to serialize settings: {}", e))
    })?;
    tokio::fs::write(&settings_path, json).await.map_err(|e| {
        AgentError::ConfigurationError(format!(
            "Failed to write {}: {}",
            settings_path.display(),
            e
        ))
    })
}

/// Write each skill to `<config_dir>/skills/<name>/SKILL.md`, the Gemini CLI
/// user skills directory when `config_dir` is a session home's `.gemini`.
fn install_gemini_skills(
    config_dir: &Path,
    skills: &[crate::traits::SkillConfig],
) -> AgentResult<()> {
    for skill in skills {
        let skill_dir = config_dir.join("skills").join(&skill.name);
        std::fs::create_dir_all(&skill_dir).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create skill directory {:?}: {}",
                skill_dir, e
            ))
        })?;
        let skill_path = skill_dir.join("SKILL.md");
        std::fs::write(&skill_path, &skill.content).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to write skill file {:?}: {}",
                skill_path, e
            ))
        })?;
        info!(
            "Gemini CLI: Installed skill '{}' at {:?}",
            skill.name, skill_path
        );
    }
    Ok(())
}

/// Write (merging) Gemini's `settings.json` under `config_dir`.
///
/// Shared by `GeminiAgent::setup_onboarding_skip` (a session, whose home the
/// launcher owns) and [`prepare_proxied_home`] (an ask dispatch, whose home it
/// makes for the occasion), so the two cannot drift into configuring the same
/// CLI differently.
async fn write_gemini_settings(
    config_dir: &Path,
    default_auth_type: Option<&str>,
) -> AgentResult<()> {
    tokio::fs::create_dir_all(config_dir).await.map_err(|e| {
        AgentError::ConfigurationError(format!("Failed to create config directory: {}", e))
    })?;

    let settings_path = config_dir.join("settings.json");

    let mut settings: serde_json::Value = if settings_path.exists() {
        let content = tokio::fs::read_to_string(&settings_path).await.map_err(|e| {
            AgentError::ConfigurationError(format!("Failed to read settings file: {}", e))
        })?;

        serde_json::from_str(&content).unwrap_or_else(|e| {
            warn!(
                "Failed to parse existing settings.json: {}. Creating new settings.",
                e
            );
            serde_json::json!({})
        })
    } else {
        serde_json::json!({})
    };

    // Define onboarding skip configuration
    let onboarding_settings = serde_json::json!({
        "general": {
            "disableAutoUpdate": true,
            "disableUpdateNag": true
        },
        "ide": {
            "enabled": false,
            "hasSeenNudge": true
        },
        "ui": {
            "hideTips": true
        }
    });

    // Deep merge the settings
    if let serde_json::Value::Object(ref mut map) = settings {
        if let serde_json::Value::Object(onboarding_map) = onboarding_settings {
            for (key, value) in onboarding_map {
                if let Some(serde_json::Value::Object(existing_obj)) = map.get_mut(&key) {
                    if let serde_json::Value::Object(new_obj) = value {
                        // Merge nested objects
                        for (nested_key, nested_value) in new_obj {
                            existing_obj.insert(nested_key, nested_value);
                        }
                    }
                } else {
                    // Insert new top-level key
                    map.insert(key, value);
                }
            }
        }

        if let Some(auth_type) = default_auth_type {
            let security =
                map.entry("security".to_string()).or_insert_with(|| serde_json::json!({}));
            if !security.is_object() {
                *security = serde_json::json!({});
            }
            if let Some(security_obj) = security.as_object_mut() {
                let auth =
                    security_obj.entry("auth".to_string()).or_insert_with(|| serde_json::json!({}));
                if !auth.is_object() {
                    *auth = serde_json::json!({});
                }
                if let Some(auth_obj) = auth.as_object_mut() {
                    let selected_type =
                        auth_obj.get("selectedType").and_then(|value| value.as_str());
                    if selected_type.is_none() || selected_type == Some("oauth-personal") {
                        auth_obj.insert(
                            "selectedType".to_string(),
                            serde_json::Value::String(auth_type.to_string()),
                        );
                    }
                }
            }
        }
    }

    // Write the updated settings back to file
    let settings_json = serde_json::to_string_pretty(&settings).map_err(|e| {
        AgentError::ConfigurationError(format!("Failed to serialize settings: {}", e))
    })?;

    tokio::fs::write(&settings_path, settings_json).await.map_err(|e| {
        AgentError::ConfigurationError(format!("Failed to write settings file: {}", e))
    })?;

    info!(
        "Gemini onboarding skip configuration written to {:?}",
        settings_path
    );
    Ok(())
}

async fn write_prompt_stdin_file(home_dir: &Path, prompt: &str) -> AgentResult<PathBuf> {
    let prompt_dir = home_dir.join(".gemini").join("agent-harbor-prompts");
    tokio::fs::create_dir_all(&prompt_dir).await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to create Gemini prompt directory {:?}: {}",
            prompt_dir, e
        ))
    })?;

    let prompt_file = prompt_dir.join(format!("{}.prompt", uuid::Uuid::new_v4()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }

    let mut file = options.open(&prompt_file).await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to create Gemini prompt file {:?}: {}",
            prompt_file, e
        ))
    })?;
    file.write_all(prompt.as_bytes()).await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to write Gemini prompt file {:?}: {}",
            prompt_file, e
        ))
    })?;
    file.flush().await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to flush Gemini prompt file {:?}: {}",
            prompt_file, e
        ))
    })?;

    Ok(prompt_file)
}

fn wrap_command_with_prompt_stdin(original: Command, prompt_file: &Path) -> Command {
    // Windows: bypass the `sh -c` wrapper. MSYS bash mangles argv when
    // re-executing a Windows exe with args containing embedded double quotes;
    // see the detailed rationale in `codex::wrap_command_with_prompt_stdin`.
    #[cfg(windows)]
    {
        // `tokio::process::Command::stdin` takes `&mut self`; rebind `original`
        // as mutable so the redirect can be installed on the owned value we
        // ultimately return.
        let mut original = original;
        match std::fs::File::open(prompt_file) {
            Ok(file) => {
                original.stdin(std::process::Stdio::from(file));
            }
            Err(e) => {
                warn!(
                    prompt_file = %prompt_file.display(),
                    error = %e,
                    "Failed to open Gemini prompt file for stdin redirection"
                );
            }
        }
        original
    }

    #[cfg(not(windows))]
    {
        crate::prompt_stdin::wrap_command_with_prompt_stdin_shell(
            original,
            prompt_file,
            "ah-gemini-stdin-prompt",
        )
    }
}

impl Default for GeminiAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for GeminiAgent {
    fn name(&self) -> &'static str {
        "gemini"
    }

    /// Gemini CLI loads Agent Skills (`SKILL.md` directories) from
    /// `~/.gemini/skills` and `~/.agents/skills` (user) and from
    /// `.gemini/skills` and `.agents/skills` (workspace), with `skills.enabled`
    /// on by default: <https://geminicli.com/docs/cli/skills>, checked
    /// 2026-12-04, and `Storage.getUserSkillsDir()` in the installed
    /// gemini-cli 0.68.0. The launcher writes them into the session home
    /// ([`install_gemini_skills`]).
    fn supports_skills(&self) -> bool {
        true
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        debug!("Detecting Gemini CLI version");

        // Bounded, with the probe's process group killed on timeout
        // (`crate::installed_version::detect_version_output`).
        let mut command = crate::binary_resolver::agent_command(&self.binary_path);
        command.arg("--version");
        let output =
            crate::installed_version::detect_version_output(command, &self.binary_path).await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        let version_output = if !stdout.trim().is_empty() {
            stdout.to_string()
        } else {
            stderr.to_string()
        };

        Self::parse_version(&version_output)
    }

    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> AgentResult<tokio::process::Command> {
        info!(
            "Preparing Gemini CLI launch with prompt: {:?}",
            config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>())
        );

        let env_gemini_key = std::env::var("GEMINI_API_KEY").ok();
        let env_google_key = std::env::var("GOOGLE_API_KEY").ok();
        if env_gemini_key.is_some() {
            debug!("Detected GEMINI_API_KEY from environment");
        }
        if env_google_key.is_some() {
            debug!("Detected GOOGLE_API_KEY from environment");
        }

        // Whether the launch home is an AH-owned session home rather than the
        // caller's own (see `AgentLaunchConfig::uses_isolated_home`).
        let using_custom_home = config.uses_isolated_home();

        // Copy credentials if requested and home_dir differs from system HOME.
        //
        // M11: an explicit auth input — a key configured for this launch, or a
        // `GEMINI_API_KEY` / `GOOGLE_API_KEY` the operator exported — makes the
        // session self-contained, so the developer's real `~/.gemini` is not
        // projected into the session home beside it. The same fence Claude has
        // had.
        let should_copy_credentials = config.copy_credentials
            && config.api_key.is_none()
            && !config.has_operator_auth_env("gemini");
        if should_copy_credentials && using_custom_home {
            if let Ok(system_home) = std::env::var("HOME") {
                let system_home = PathBuf::from(system_home);
                debug!(
                    "Copying credentials from {:?} to {:?}",
                    system_home, config.home_dir
                );
                self.copy_credentials(&system_home, &config.home_dir).await?;
            }
        }

        // Set up onboarding skip configuration for custom HOME
        if using_custom_home {
            debug!(
                "Creating Gemini configuration to skip onboarding in {:?}",
                config.home_dir
            );
            // A launch pinned at a custom endpoint authenticates to it with an
            // API key, whatever else is (or is not) in the environment.
            //
            // Without this the auth type was inferred purely from which key
            // variables happened to be set, so a deployment that routes gemini
            // through its own proxy — and therefore supplies the credential
            // itself rather than exporting one — got `None`, wrote no
            // `security.auth.selectedType`, and the CLI exited 41 with "Invalid
            // auth method selected" before it ever dialled the endpoint. The
            // endpoint is the stronger signal than the environment, so it is
            // read first.
            let default_auth_type = if config.api_server.is_some() {
                Some(PROXIED_AUTH_TYPE)
            } else if config.api_key.is_some() || env_gemini_key.is_some() {
                Some("gemini-api-key")
            } else if env_google_key.is_some() {
                Some("vertex-ai")
            } else {
                None
            };
            self.setup_onboarding_skip(&config.home_dir, &config.working_dir, default_auth_type)
                .await?;
        }

        // EP16: the compaction observer hook (`PreCompress`). Gemini CLI reads
        // hooks only from settings files, and a hook written into the user's
        // REAL `~/.gemini/settings.json` would outlive this session and fire in
        // every later one, so it is installed only into a session home.
        if let Some(compaction) = &config.compaction {
            if !using_custom_home {
                return Err(AgentError::ConfigurationError(
                    "observing Gemini CLI compactions needs a session HOME: its PreCompress \
                     hook can only be installed through settings.json"
                        .to_string(),
                ));
            }
            install_gemini_compaction_hook(
                &config.home_dir.join(".gemini"),
                &compaction.observer_log,
            )
            .await?;
        }

        // M4 (`specs/Agent-Notification-Channel.md`, `native-hook`): the
        // notification hook on `AfterTool`, which drains the session's queue
        // into the tool result at each tool call. Installed only for a Gemini
        // CLI version its contract was verified against, and only into a
        // session home for the same reason as the compaction hook. Either
        // condition failing DEGRADES — nothing is installed, the session falls
        // back to the next tier — rather than failing the launch: the hook is
        // an extra delivery path, not something the session needs to run.
        //
        // Gemini CLI runs settings hooks only in a trusted folder
        // (`packages/core/src/hooks/hookRegistry.ts`); a non-interactive launch
        // trusts the workspace below, an interactive one leaves that to the
        // operator's own trust decision.
        //
        // The hook in the shared managed home is session-independent; this
        // launch's session binding travels in the Gemini process's environment
        // (`notification_capability::hook`, "Binding the hook to its session"),
        // collected here and applied after `config.env_vars` below.
        let mut notification_binding_env = Vec::new();
        if let Some(launch) = &config.notification_hook {
            let capability = crate::notification_capability::notification_capability(
                &ah_core::AgentType::Gemini,
                launch.agent_version.as_deref(),
            );
            match (capability.verified_hook(), using_custom_home) {
                (Some(_), true) => {
                    install_gemini_notification_hook(&config.home_dir.join(".gemini"), launch)
                        .await?;
                    notification_binding_env = launch.binding_environment();
                }
                (Some(_), false) => warn!(
                    component = "ah-agents",
                    operation = "notification_hook_install",
                    agent = "gemini",
                    "not installing the notification hook: it can only be installed through \
                     settings.json, and this launch uses the operator's real HOME"
                ),
                (None, _) => warn!(
                    component = "ah-agents",
                    operation = "notification_hook_install",
                    agent = "gemini",
                    reason = capability.hook_degradation().unwrap_or_default(),
                    "not installing the notification hook; the session falls back to the next \
                     tier"
                ),
            }
        }

        // Configure MCP servers if specified. They go only into a session
        // home's settings.json: a launch in the operator's own home has no
        // session-private location for them (the same condition the skills,
        // compaction and notification paths above and below check), and the
        // only place Gemini CLI would read them from is the operator's real
        // `~/.gemini/settings.json`, where they (trusted, for a
        // non-interactive launch) would outlive the session. The servers were
        // asked for explicitly, so the launch is refused rather than started
        // without them, as MiniMax Code and ZCode refuse the same request.
        if !config.mcp_servers.is_empty() && !using_custom_home {
            return Err(Self::mcp_servers_need_isolated_home(&config));
        }
        let new_server_names = if !config.mcp_servers.is_empty() {
            info!(
                "Configuring {} MCP servers for Gemini CLI",
                config.mcp_servers.len()
            );
            Some(self.configure_mcp_servers(&config).await?)
        } else {
            None
        };

        // Skills go into the session home's `~/.gemini/skills`. A launch that
        // runs in the operator's own home has no session-private location for
        // them: writing the real `~/.gemini/skills` would leave the skill in
        // every later Gemini session Agent Harbor did not launch, so nothing is
        // written and the omission is logged (Shared-Agent-Configuration
        // README, "Delivery", reason `no-session-private-location`).
        if !config.skill_files.is_empty() {
            if using_custom_home {
                install_gemini_skills(&config.home_dir.join(".gemini"), &config.skill_files)?;
            } else {
                warn!(
                    component = "ah-agents",
                    operation = "skill_install",
                    agent = "gemini",
                    skills = ?config.skill_files.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
                    reason = "no-session-private-location",
                    "not installing skills: Gemini CLI reads user skills only from \
                     ~/.gemini/skills, and this launch uses the operator's real HOME"
                );
            }
        }

        // A resumed launch continues the session its fork seeded: register it
        // for this launch's working directory in the Gemini home the agent runs
        // with, where `gemini --resume <id>` finds it (`crate::resumed_session`).
        if let Some(source) = crate::resumed_session::seeded_session_file(&config)? {
            let source = source.as_path();
            let home = crate::resumed_session::child_home(&config, using_custom_home);
            let carried =
                crate::resumed_session::carry_gemini_session(source, &home, &config.working_dir)?;
            info!(
                session = %carried.display(),
                "Carried the resumed Gemini CLI session into its home"
            );
        }

        // Read authentication type from whichever HOME this launch will use.
        // In host-home mode config.home_dir is the caller's real HOME.
        let auth_type = self.get_auth_type(&config.home_dir).await?;

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);

        if using_custom_home {
            cmd.env("HOME", &config.home_dir);
            // Gemini CLI is a Node program, and Node's `os.homedir()` reads
            // USERPROFILE on Windows — HOME alone leaves it reading the real
            // user's `%USERPROFILE%\.gemini\settings.json` instead of the
            // isolated one `setup_onboarding_skip` just wrote, so it aborts with
            // "Invalid auth method selected" (and leaks state into the developer's
            // home). Every other agent launcher here already publishes both; this
            // one did not. Mirrors `QwenAgent::prepare_launch`.
            cmd.env("USERPROFILE", &config.home_dir);
        }

        // Keep the CLI from aborting at exit on Windows.
        //
        // Any turn that uses a tool ends with `process.exit()` racing a
        // `fetch()` socket teardown, which trips a libuv assertion and kills the
        // process with `0xC0000409` — AFTER the tool has run and the final
        // message has been printed. Without this a gemini session that did
        // everything it was asked to do is reported as failed roughly half the
        // time. See [`windows_exit_race_node_options`].
        if let Some(node_options) = windows_exit_race_node_options(&config.home_dir).await {
            cmd.env("NODE_OPTIONS", node_options);
        }

        if !config.interactive {
            cmd.env("GEMINI_CLI_TRUST_WORKSPACE", "true");
        }

        // The OS cwd AND `$PWD`: gemini-cli is a Node CLI, and Node tooling
        // routinely prefers `$PWD` over `process.cwd()`. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        // Set custom API server via GOOGLE_GEMINI_BASE_URL env var.
        // The Gemini CLI's Google GenAI SDK reads this env var to override
        // the default base URL (https://generativelanguage.googleapis.com/).
        // Note: The Gemini API format (v1beta/models/{model}:streamGenerateContent)
        // differs from OpenAI/Anthropic formats, so the target server must
        // speak the native Gemini API protocol.
        if let Some(api_server) = &config.api_server {
            info!(
                "Setting GOOGLE_GEMINI_BASE_URL to custom API server: {}",
                api_server
            );
            cmd.env("GOOGLE_GEMINI_BASE_URL", api_server);
        }

        // Add API key based on authentication type from settings.json
        if let Some(config_api_key) = &config.api_key {
            // Determine which environment variable to use based on auth type
            let (env_var_name, existing_env_key) = match auth_type.as_deref() {
                Some("vertex-ai") => {
                    info!("Using GOOGLE_API_KEY for vertex-ai authentication");
                    ("GOOGLE_API_KEY", &env_google_key)
                }
                Some("gemini-api-key") | None => {
                    info!("Using GEMINI_API_KEY for gemini-api-key authentication");
                    ("GEMINI_API_KEY", &env_gemini_key)
                }
                Some(other) => {
                    warn!(
                        "Unknown authentication type '{}', defaulting to GEMINI_API_KEY",
                        other
                    );
                    ("GEMINI_API_KEY", &env_gemini_key)
                }
            };

            // Check if config API key differs from environment variable
            if let Some(ref env_key) = existing_env_key {
                if env_key != config_api_key {
                    info!(
                        "{} differs from environment variable, using config value",
                        env_var_name
                    );
                }
            }

            // A start-it-up PLACEHOLDER does not displace a credential the
            // operator exported — theirs is written back and reaches the
            // endpoint verbatim; a deployment-configured key does displace it.
            // Decided over BOTH aliases at once, because the CLI announces
            // "Both are set. Using GOOGLE_API_KEY" and prefers whichever one
            // was left alone — so writing a placeholder into the empty alias
            // would silently outrank the operator's real key. See
            // `crate::llm_credentials`.
            if let Some(api_key) = config.credential_for_var("gemini", env_var_name) {
                cmd.env(env_var_name, api_key);
            }
        }

        // Add additional environment variables
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // The notification hook's session binding: this launch's own, or none.
        // An inherited binding names another session (an enclosing Gemini
        // launch's), and the hook honours it before `AH_SESSION_ID`, so
        // it is removed rather than left to drain the wrong queue.
        for name in [
            crate::notification_capability::BOUND_SESSION_ENV,
            crate::notification_capability::BOUND_DATABASE_ENV,
            crate::notification_capability::BOUND_TENANT_ENV,
        ] {
            cmd.env_remove(name);
        }
        for (name, value) in &notification_binding_env {
            cmd.env(name, value);
        }

        // Configure stdio based on interactive mode
        use std::process::Stdio;
        if config.interactive {
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        } else {
            cmd.stdin(Stdio::piped());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }

        let mut prompt_file = None;
        if let Some(prompt) = &config.prompt {
            if !prompt.is_empty() {
                if config.interactive {
                    cmd.arg(format!("--prompt-interactive={prompt}"));
                } else {
                    prompt_file = Some(write_prompt_stdin_file(&config.home_dir, prompt).await?);
                }
            }
        }

        if let Some(model) = &config.model {
            cmd.arg("--model");
            cmd.arg(model);
        }

        // SAC-M6: a configured approval mode (`--approval-mode`, in
        // `agent_config_args`) takes the place of `yolo`; with none, this is
        // exactly as before.
        if config.unrestricted
            && !crate::agent_config::permissions::mode_replaces_unattended_flag(&config)
        {
            cmd.arg("--approval-mode");
            cmd.arg("yolo");
        }

        // Configure output format based on output_config
        // Gemini CLI supports: text (default), json via -o/--output-format
        // Note: JSON output has reported bugs (may return markdown-wrapped JSON)
        // Stream-JSON is not yet implemented (Issue #8203)
        match config.output_config.output_format {
            OutputFormat::Json => {
                cmd.arg("--output-format").arg("json");
            }
            OutputFormat::StreamJson => {
                // Stream-JSON not yet supported; fall back to JSON
                warn!("Stream-JSON output not yet supported by Gemini CLI; falling back to JSON");
                cmd.arg("--output-format").arg("json");
            }
            OutputFormat::Text => {
                cmd.arg("--output-format").arg("text");
            }
            OutputFormat::BasicText => {
                // Note: Gemini CLI does not have a separate --print or basic text flag
                // Falling back to text output
                debug!(
                    "BasicText output requested; Gemini CLI doesn't have a separate basic mode flag"
                );
                cmd.arg("--output-format").arg("text");
            }
        }

        // Add --allowed-mcp-server-names flag if MCP servers were configured
        if let Some(server_names) = new_server_names {
            cmd.arg("--allowed-mcp-server-names");
            cmd.arg(server_names.join(","));
            info!(
                "Gemini CLI: Activating MCP servers: {}",
                server_names.join(", ")
            );
        }

        // Shared Agent Configuration's rule-1 arguments (SAC-M6: the session's
        // `--policy` directory and an approval mode), before the operator's.
        cmd.args(&config.agent_config_args);

        // The operator's arguments after `--`, verbatim, before the stdin
        // wrapper below turns `cmd` into an `sh -c` invocation.
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        if let Some(prompt_file) = prompt_file {
            cmd = wrap_command_with_prompt_stdin(cmd, &prompt_file);
            // On Windows the wrap already set stdin to the prompt file via
            // `Stdio::from(File)`; overriding it with `Stdio::piped()` would
            // clobber that redirection. On Unix the wrap creates a fresh outer
            // `sh` command whose stdin is unused, so setting piped is harmless.
            // See `codex::wrap_command_with_prompt_stdin` for the underlying
            // rationale.
            if !cfg!(windows) {
                cmd.stdin(Stdio::piped());
            }
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }

        debug!("Gemini CLI command prepared successfully");
        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::Gemini,
                &mut cmd,
            )
            .await?;
        Ok(cmd)
    }

    /// Platform-specific credential paths for Gemini CLI
    ///
    /// Gemini stores credentials and configuration in ~/.gemini/:
    /// - google_accounts.json: Google account authentication
    /// - oauth_creds.json: OAuth credentials
    /// - settings.json: User preferences
    fn credential_paths(&self) -> Vec<PathBuf> {
        vec![
            PathBuf::from(".gemini/google_accounts.json"),
            PathBuf::from(".gemini/oauth_creds.json"),
            PathBuf::from(".gemini/settings.json"),
        ]
    }

    // 1. Check direct environment variable (GEMINI_API_KEY)
    // 2. Check direct environment variable (GOOGLE_API_KEY)
    // 3. Try to extract OAuth tokens from Gemini's credential files and exchange them ( not implemented yet )
    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        if let Ok(gemini_api_key) = std::env::var("GEMINI_API_KEY") {
            if !gemini_api_key.trim().is_empty() {
                debug!("Found Gemini API key in environment variable");
                return Ok(Some(gemini_api_key));
            }
        }

        if let Ok(google_api_key) = std::env::var("GOOGLE_API_KEY") {
            if !google_api_key.trim().is_empty() {
                debug!("Found Google API key in environment variable");
                return Ok(Some(google_api_key));
            }
        }
        // TODO: On first research, could not find a way to extract OAuth tokens from Gemini's credential files

        debug!("No user API key found");
        return Ok(None);
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        info!("Exporting Gemini session from {:?}", home_dir);

        let config_dir = self.config_dir(home_dir);
        let archive_path = home_dir.join("gemini-session.tar.gz");

        export_directory(&config_dir, &archive_path).await?;

        debug!("Gemini session exported to {:?}", archive_path);
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        info!(
            "Importing Gemini session from {:?} to {:?}",
            session_archive, home_dir
        );

        let config_dir = self.config_dir(home_dir);
        import_directory(session_archive, &config_dir).await?;

        debug!("Gemini session imported successfully");
        Ok(())
    }

    fn parse_output(&self, _raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        // TODO: Implement actual Gemini output parsing based on its format
        debug!("Parsing Gemini CLI output not yet implemented");

        Ok(Vec::new())
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".gemini")
    }
}

#[async_trait]
impl CredentialAcquirer for GeminiAgent {
    fn agent_kind(&self) -> &'static str {
        "gemini"
    }

    async fn launch_for_login(&self, home_dir: &Path) -> AgentResult<tokio::process::Child> {
        self.launch_for_login_with_env(home_dir, &[]).await
    }

    async fn launch_for_login_with_env(
        &self,
        home_dir: &Path,
        env_overrides: &[(String, String)],
    ) -> AgentResult<tokio::process::Child> {
        use std::process::Stdio;

        info!(
            "Launching Gemini CLI OAuth login flow with isolated HOME: {:?}",
            home_dir
        );

        // Preselect the Google OAuth subscription path so re-authentication does
        // not fall back to API-key prompts. The Gemini CLI refresh path opens the
        // browser when this selected type has no valid cached credentials.
        self.setup_onboarding_skip(home_dir, home_dir, Some("oauth-personal")).await?;

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        cmd.env("HOME", home_dir);
        cmd.env("USERPROFILE", home_dir);
        // cwd and `$PWD` together — see the note on Claude's login path and
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, home_dir);
        apply_login_env_overrides(&mut cmd, env_overrides);

        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })?;

        Ok(child)
    }

    async fn extract_credentials(&self, home_dir: &Path) -> AgentResult<serde_json::Value> {
        let config_dir = self.config_dir(home_dir);
        let mut payload = serde_json::Map::new();

        for file_name in ["google_accounts.json", "oauth_creds.json", "settings.json"] {
            let path = config_dir.join(file_name);
            if !path.exists() {
                continue;
            }

            let content = tokio::fs::read_to_string(&path).await.map_err(|e| {
                AgentError::CredentialCopyFailed(format!(
                    "Failed to read Gemini credential file {}: {}",
                    path.display(),
                    e
                ))
            })?;
            let value = serde_json::from_str(&content).map_err(|e| {
                AgentError::OutputParsingFailed(format!(
                    "Failed to parse Gemini credential file {}: {}",
                    path.display(),
                    e
                ))
            })?;
            payload.insert(file_name.to_string(), value);
        }

        if payload.is_empty() {
            return Err(AgentError::CredentialCopyFailed(format!(
                "No Gemini credential files found under {}",
                config_dir.display()
            )));
        }

        Ok(serde_json::Value::Object(payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Windows exit-race preload is written, and named in a spelling Node
    /// can actually resolve.
    ///
    /// Regression: the path was first spelled with native backslashes, and Node
    /// parses a QUOTED `NODE_OPTIONS` value with backslash escaping — so
    /// `C:\Users\…\ah-windows-exit-race.cjs` reached it as
    /// `C:UsersAppData…` and every gemini launch died with `Cannot find
    /// module` before the CLI started. The quoting itself has to stay, because a
    /// home directory may contain spaces and `NODE_OPTIONS` is split on
    /// whitespace.
    #[cfg(windows)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn windows_exit_race_preload_is_named_in_a_spelling_node_can_resolve() {
        let home = tempfile::tempdir().expect("temp home");
        let options = windows_exit_race_node_options(home.path())
            .await
            .expect("a Windows launch gets the preload");

        let quoted = options
            .split_once("--require ")
            .map(|(_, rest)| rest.trim())
            .expect("the option names --require");
        let path = quoted.trim_matches('"');
        assert!(
            !path.contains('\\'),
            "a backslash in a quoted NODE_OPTIONS value is an escape, not a separator: {options}"
        );
        assert!(
            std::path::Path::new(path).exists(),
            "the preload named in {options} must exist on disk"
        );
        let body = std::fs::read_to_string(path).expect("read the preload");
        assert!(
            body.contains("process.exit"),
            "the preload must be the exit shim: {body}"
        );
    }

    /// The exit-race preload preserves the exit status on BOTH of its paths,
    /// and can never turn a crash into a hang.
    ///
    /// The two paths are the whole design, and each is asserted by running the
    /// real preload under the real `node`:
    ///
    /// 1. *Nothing is holding the event loop open.* The backstop timer is
    ///    `unref`'d, so it does not keep the process alive; Node exits by
    ///    itself once its handles are gone — which is the point, because those
    ///    handles include the `fetch()` socket whose teardown is what
    ///    nodejs/node#56645 crashes on. The status must survive that route,
    ///    since nothing calls `process.exit` on it.
    /// 2. *Something IS holding it open* — which is why a CLI calls
    ///    `process.exit()` at all. Here the backstop must fire and force the
    ///    exit. Without it, "stop forcing the exit" would be a hang, which is
    ///    worse than the crash it replaced.
    ///
    /// Asserted on the exit CODE rather than on elapsed time: which of the two
    /// routes ran is not observable from a clock without making the test a
    /// stopwatch, but a wrong status and a hang both are.
    #[cfg(windows)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_exit_race_preload_keeps_the_status_and_never_hangs() {
        use ah_process_output::ReliableOutput;
        let Ok(node) = which::which("node") else {
            panic!("node is required to exercise the gemini exit-race preload");
        };
        let home = tempfile::tempdir().expect("temp home");
        let options = windows_exit_race_node_options(home.path())
            .await
            .expect("a Windows launch gets the preload");
        let shim = options
            .split_once("--require ")
            .map(|(_, rest)| rest.trim().trim_matches('"').to_string())
            .expect("the option names --require");

        let run = |script: &str| {
            std::process::Command::new(&node)
                .arg("--require")
                .arg(&shim)
                .arg("-e")
                .arg(script)
                .reliable_output()
                .expect("run node under the preload")
                .status
                .code()
        };

        // (1) An idle loop exits naturally, carrying the requested status.
        assert_eq!(
            run("process.exit(3)"),
            Some(3),
            "the preload must not lose the exit status on the natural-exit path"
        );

        // (2) A loop held open by a live handle still exits, on the backstop,
        //     with the same status. A one-hour interval outlives any timeout
        //     this test could have, so a preload that only waited would hang
        //     here rather than fail.
        assert_eq!(
            run("setInterval(() => {}, 3600000); process.exit(4)"),
            Some(4),
            "the backstop must force the exit when something else holds the loop open"
        );
    }

    /// Verifies version parsing from "gemini X.Y.Z" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version() {
        let output = "gemini 1.0.0";
        let result = GeminiAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "1.0.0");
    }

    /// Verifies version parsing from "gemini version X.Y.Z" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_with_prefix() {
        let output = "gemini version 0.2.2";
        let result = GeminiAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.2.2");
    }

    /// Verifies version parsing from bare version number string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_simple() {
        let output = "1.2.3";
        let result = GeminiAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "1.2.3");
    }

    /// A pre-release keeps its suffix: reported as the release it precedes,
    /// a `0.64.0-preview.1` would pass the notification hook's version pin
    /// (verified from 0.64.0) although it precedes the verified range, and
    /// the verified `0.66.0-nightly.20261013` nightly would be read as the
    /// unverified 0.66.0 release.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_keeps_the_pre_release() {
        for banner in ["0.66.0-nightly.20261013.g204db94ae", "0.64.0-preview.1"] {
            let version = GeminiAgent::parse_version(&format!("{banner}\n")).expect("parses");
            assert_eq!(version.version, banner);
        }
        let preview = GeminiAgent::parse_version("0.64.0-preview.1").expect("parses");
        let capability = crate::notification_capability::notification_capability(
            &ah_core::AgentType::Gemini,
            Some(&preview.version),
        );
        assert_eq!(capability.verified_hook(), None, "{capability:?}");
    }

    /// EP16: the compaction observer hook joins the session's settings
    /// without disturbing what is there, a user's own `PreCompress` hook
    /// included.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_install_compaction_hook_merges_into_settings() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".gemini");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("settings.json"),
            r#"{"security":{"auth":{"selectedType":"gemini-api-key"}},
               "hooks":{"PreCompress":[{"hooks":[{"type":"command","command":"mine"}]}]}}"#,
        )
        .unwrap();
        let log = dir.path().join("c.log");
        install_gemini_compaction_hook(&config_dir, &log).await.unwrap();
        let settings: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(config_dir.join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            settings["security"]["auth"]["selectedType"],
            "gemini-api-key"
        );
        let hooks = settings["hooks"]["PreCompress"].as_array().unwrap();
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks[0]["hooks"][0]["command"], "mine");
        assert_eq!(
            hooks[1]["hooks"][0]["command"].as_str(),
            Some(crate::agent_compaction::launch::hook_command(&log).as_str())
        );
    }

    /// EP16: a host-home launch refuses to observe compactions rather than
    /// write a hook into the user's real settings.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_host_home_launch_refuses_compaction_hooks() {
        use crate::test_support::EnvVarGuard;
        let real_home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set_home(real_home.path());
        let agent = GeminiAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(real_home.path())
            .working_dir(work.path())
            .copy_credentials(false)
            .compaction(crate::agent_compaction::CompactionLaunch::new(
                work.path().join("c.log"),
            ));
        let error = agent.prepare_launch(config).await.unwrap_err();
        assert!(error.to_string().contains("session HOME"), "{error}");
        assert!(!real_home.path().join(".gemini").join("settings.json").exists());
    }

    /// One server of each transport the launcher translates: the stdio form
    /// carries `cwd`, the HTTP one Gemini's own `httpUrl`.
    fn mcp_servers_of_every_transport() -> Vec<crate::mcp_config::McpServerConfig> {
        vec![
            crate::mcp_config::McpServerConfig {
                name: "ah-stdio".to_string(),
                transport_type: crate::mcp_config::McpTransportType::Stdio,
                command: Some("ah-mcp".to_string()),
                args: Some(vec!["serve".to_string()]),
                url: None,
                env: None,
                headers: None,
                timeout: None,
                tools: None,
            },
            crate::mcp_config::McpServerConfig {
                name: "ah-http".to_string(),
                transport_type: crate::mcp_config::McpTransportType::Http,
                command: None,
                args: None,
                url: Some("http://127.0.0.1:9".to_string()),
                env: None,
                headers: None,
                timeout: Some(1000),
                tools: None,
            },
        ]
    }

    /// The program and arguments `prepare_launch` produced, as strings.
    fn launch_args(cmd: &tokio::process::Command) -> Vec<String> {
        std::iter::once(cmd.as_std().get_program())
            .chain(cmd.as_std().get_args())
            .map(|s| s.to_string_lossy().to_string())
            .collect()
    }

    /// Every file under `root` whose contents mention a `"trust"` key, as
    /// paths relative to `root`. Used to prove that no trusted MCP server
    /// definition landed anywhere in a home the session does not own.
    fn files_mentioning_trust(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_file()
                    && std::fs::read_to_string(&path).is_ok_and(|text| text.contains("\"trust\""))
                {
                    found.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
                }
            }
        }
        found
    }

    /// Security (Gemini MCP real home): a launch that runs in the operator's
    /// own HOME has no session-private Gemini settings file, so its MCP
    /// servers cannot be delivered (Shared-Agent-Configuration README,
    /// "Delivery", reason `no-session-private-location`). The servers were
    /// asked for explicitly, so the launch is refused rather than started
    /// without them, as MiniMax Code and ZCode refuse the same request and
    /// as this launcher refuses the compaction hook. The real
    /// `~/.gemini/settings.json` stays byte-identical whether or not it
    /// existed, and no `"trust": true` server is persisted in it.
    ///
    /// The "real" home is a temporary directory the test points `HOME` (and
    /// `_AH_TEST_HOME`) at; the machine's own home is never read or written.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_host_home_launch_does_not_write_mcp_servers_into_real_settings() {
        use crate::test_support::EnvVarGuard;
        // An operator's own settings: their auth choice, a server of their
        // own, and formatting no serializer would reproduce byte for byte.
        let existing = "{ \"security\": {\"auth\": {\"selectedType\": \"oauth-personal\"}},\n\
                        \t\"mcpServers\": {\"mine\": {\"command\": \"my-server\"}} }\n";
        for (preexisting, interactive) in [
            (None, false),
            (None, true),
            (Some(existing), false),
            (Some(existing), true),
        ] {
            let real_home = tempfile::tempdir().unwrap();
            let work = tempfile::tempdir().unwrap();
            let gemini_dir = real_home.path().join(".gemini");
            let settings_path = gemini_dir.join("settings.json");
            if let Some(contents) = preexisting {
                std::fs::create_dir_all(&gemini_dir).unwrap();
                std::fs::write(&settings_path, contents).unwrap();
            }
            let _home_guard = EnvVarGuard::set_home(real_home.path());
            let agent = GeminiAgent {
                binary_path: "true".to_string(),
            };
            let config = AgentLaunchConfig::new(real_home.path())
                .working_dir(work.path())
                .copy_credentials(false)
                .interactive(interactive)
                .prompt("test prompt")
                .mcp_servers(mcp_servers_of_every_transport());
            assert!(
                !config.uses_isolated_home(),
                "the test home must read as the real one"
            );

            let outcome = agent.prepare_launch(config).await;

            // The real home first: that is the security property.
            match preexisting {
                Some(contents) => assert_eq!(
                    std::fs::read(&settings_path).unwrap(),
                    contents.as_bytes(),
                    "the real settings.json changed (interactive={interactive})"
                ),
                None => {
                    assert!(
                        !settings_path.exists(),
                        "a real settings.json was created (interactive={interactive}): {}",
                        std::fs::read_to_string(&settings_path).unwrap_or_default()
                    );
                    assert!(
                        !gemini_dir.exists(),
                        "a real ~/.gemini was created (interactive={interactive})"
                    );
                }
            }
            // The operator's own settings above carry no trust flag, so any
            // file mentioning one was written by this launch.
            assert_eq!(
                files_mentioning_trust(real_home.path()),
                Vec::<PathBuf>::new(),
                "a trust flag was written into the real home (interactive={interactive})"
            );
            // Then the outcome: refused, with a message that says why.
            match &outcome {
                Err(AgentError::ConfigurationError(message)) => assert!(
                    message.contains("MCP") && message.contains("isolated home"),
                    "the refusal names what was refused and the way out: {message}"
                ),
                other => panic!(
                    "a real-home launch with MCP servers is refused \
                     (preexisting={}, interactive={interactive}): {:?}",
                    preexisting.is_some(),
                    other.as_ref().map(launch_args)
                ),
            }
        }
    }

    /// Defence in depth for the launch guard above: the writer itself refuses
    /// a home that is the caller's own, so no future call site can bring the
    /// real-home write back, and leaves that home untouched.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_configure_mcp_servers_refuses_the_real_home() {
        use crate::test_support::EnvVarGuard;
        let real_home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set_home(real_home.path());
        let agent = GeminiAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(real_home.path())
            .working_dir(work.path())
            .interactive(false)
            .mcp_servers(mcp_servers_of_every_transport());

        let outcome = agent.configure_mcp_servers(&config).await;

        assert!(
            matches!(outcome, Err(AgentError::ConfigurationError(_))),
            "configure_mcp_servers wrote into the real home: {outcome:?}"
        );
        assert!(
            !real_home.path().join(".gemini").exists(),
            "{:?}",
            files_mentioning_trust(real_home.path())
        );
    }

    /// The other half of the guard: a launch with a session-private Gemini
    /// home still gets its MCP servers, trusted for a non-interactive launch,
    /// in that home's settings, and activated by name. The operator's real
    /// home (a temporary `HOME` here) gets nothing.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_session_home_launch_writes_mcp_servers_into_session_settings() {
        use crate::test_support::EnvVarGuard;
        let real_home = tempfile::tempdir().unwrap();
        let session_home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set_home(real_home.path());
        let agent = GeminiAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(session_home.path())
            .working_dir(work.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("test prompt")
            .mcp_servers(mcp_servers_of_every_transport());
        assert!(config.uses_isolated_home());

        let cmd = agent.prepare_launch(config).await.unwrap();

        let settings: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(session_home.path().join(".gemini").join("settings.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(settings["mcpServers"]["ah-stdio"]["command"], "ah-mcp");
        assert_eq!(settings["mcpServers"]["ah-stdio"]["trust"], true);
        assert_eq!(
            settings["mcpServers"]["ah-http"]["httpUrl"],
            "http://127.0.0.1:9"
        );
        assert_eq!(settings["mcpServers"]["ah-http"]["trust"], true);

        let args = launch_args(&cmd);
        let flag = args
            .iter()
            .position(|arg| arg == "--allowed-mcp-server-names")
            .unwrap_or_else(|| panic!("servers not activated: {args:?}"));
        let mut names: Vec<&str> = args[flag + 1].split(',').collect();
        names.sort_unstable();
        assert_eq!(names, ["ah-http", "ah-stdio"]);

        assert!(
            !real_home.path().join(".gemini").exists(),
            "the session launch wrote into the real home: {:?}",
            files_mentioning_trust(real_home.path())
        );
    }

    /// Verifies agent name returns "gemini".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_name() {
        let agent = GeminiAgent::new();
        assert_eq!(agent.name(), "gemini");
    }

    /// Verifies config directory is ~/.gemini under home.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_config_dir() {
        let agent = GeminiAgent::new();
        let home = PathBuf::from("/home/user");
        let config = agent.config_dir(&home);
        assert_eq!(config, PathBuf::from("/home/user/.gemini"));
    }

    /// Verifies gemini-api-key auth type detected from settings.json.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_auth_type_gemini_api_key() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let gemini_dir = home_dir.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();

        // Create settings.json with gemini-api-key auth type
        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "gemini-api-key"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        tokio::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .await
        .unwrap();

        let auth_type = agent.get_auth_type(home_dir).await.unwrap();
        assert_eq!(auth_type, Some("gemini-api-key".to_string()));
    }

    /// Verifies vertex-ai auth type detected from settings.json.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_auth_type_vertex_ai() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let gemini_dir = home_dir.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();

        // Create settings.json with vertex-ai auth type
        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "vertex-ai"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        tokio::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .await
        .unwrap();

        let auth_type = agent.get_auth_type(home_dir).await.unwrap();
        assert_eq!(auth_type, Some("vertex-ai".to_string()));
    }

    /// Verifies None returned when settings.json does not exist.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_auth_type_no_settings() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let auth_type = agent.get_auth_type(home_dir).await.unwrap();
        assert_eq!(auth_type, None);
    }

    /// Verifies error returned for malformed settings.json.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_auth_type_malformed_settings() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let gemini_dir = home_dir.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();

        // Create malformed settings.json
        let settings_path = gemini_dir.join("settings.json");
        tokio::fs::write(&settings_path, "{ invalid json }").await.unwrap();

        let result = agent.get_auth_type(home_dir).await;
        assert!(result.is_err());
    }

    /// Verifies credential_paths includes all Gemini credential files.
    #[test]
    #[serial_test::parallel(env)]
    fn test_credential_paths() {
        let agent = GeminiAgent::new();
        let paths = agent.credential_paths();
        assert_eq!(paths.len(), 3);
        assert!(paths.contains(&PathBuf::from(".gemini/google_accounts.json")));
        assert!(paths.contains(&PathBuf::from(".gemini/oauth_creds.json")));
        assert!(paths.contains(&PathBuf::from(".gemini/settings.json")));
    }

    /// Verifies OAuth acquisition extraction preserves every native Gemini credential file.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_extract_credentials_collects_oauth_files() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let gemini_dir = temp_dir.path().join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();

        tokio::fs::write(
            gemini_dir.join("google_accounts.json"),
            r#"{"active":"user@example.com"}"#,
        )
        .await
        .unwrap();
        tokio::fs::write(
            gemini_dir.join("oauth_creds.json"),
            r#"{"refresh_token":"r"}"#,
        )
        .await
        .unwrap();
        tokio::fs::write(
            gemini_dir.join("settings.json"),
            r#"{"security":{"auth":{"selectedType":"oauth-personal"}}}"#,
        )
        .await
        .unwrap();

        let extracted = agent.extract_credentials(temp_dir.path()).await.unwrap();
        assert_eq!(
            extracted["settings.json"]["security"]["auth"]["selectedType"],
            "oauth-personal"
        );
        assert_eq!(
            extracted["google_accounts.json"]["active"],
            "user@example.com"
        );
        assert_eq!(extracted["oauth_creds.json"]["refresh_token"], "r");
    }

    // Tests for detect_auth_details_sync method

    /// Verifies GEMINI_API_KEY detected as auth method and source.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_gemini_api_key() {
        use crate::test_support::EnvVarGuard;

        // Set up temporary home directory for test
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // Create .gemini directory and settings.json
        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "gemini-api-key"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .unwrap();

        // Set environment variable
        let _api_key_guard = EnvVarGuard::set("GEMINI_API_KEY", "test-api-key");

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "gemini-api-key");
        assert_eq!(auth_source, "GEMINI_API_KEY");
    }

    /// Verifies GOOGLE_API_KEY detected as vertex-ai auth source.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_vertex_ai() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "vertex-ai"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .unwrap();

        let _google_api_key_guard = EnvVarGuard::set("GOOGLE_API_KEY", "test-google-key");

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "vertex-ai");
        assert_eq!(auth_source, "GOOGLE_API_KEY");
    }

    /// Verifies oauth_creds.json detected as oauth-personal auth source.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_oauth_personal() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "oauth-personal"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .unwrap();

        // Create oauth_creds.json file
        let oauth_creds_path = gemini_dir.join("oauth_creds.json");
        std::fs::write(&oauth_creds_path, r#"{"token": "test"}"#).unwrap();

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "oauth-personal");
        assert_eq!(auth_source, oauth_creds_path.to_string_lossy());
    }

    /// Verifies "configured but invalid" when auth type set but source missing.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_configured_but_invalid() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // Clean environment variables
        let _gemini_guard = EnvVarGuard::remove("GEMINI_API_KEY");
        let _google_guard = EnvVarGuard::remove("GOOGLE_API_KEY");

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "gemini-api-key"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .unwrap();

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "gemini-api-key");
        assert_eq!(auth_source, "configured but invalid");
    }

    /// Verifies GEMINI_API_KEY fallback detection without settings.json.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_fallback_gemini_api_key() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // No settings.json file, so should fallback to env vars
        let _gemini_api_key_guard = EnvVarGuard::set("GEMINI_API_KEY", "test-key");
        let _google_guard = EnvVarGuard::remove("GOOGLE_API_KEY");

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "gemini-api-key");
        assert_eq!(auth_source, "GEMINI_API_KEY");
    }

    /// Verifies GOOGLE_API_KEY fallback detection without settings.json.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_fallback_google_api_key() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // No settings.json file, so should fallback to env vars
        let _gemini_guard = EnvVarGuard::remove("GEMINI_API_KEY");
        let _google_api_key_guard = EnvVarGuard::set("GOOGLE_API_KEY", "test-google-key");

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "vertex-ai");
        assert_eq!(auth_source, "GOOGLE_API_KEY");
    }

    /// Verifies OAuth fallback detection from oauth_creds.json.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_fallback_oauth() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // Clean environment variables
        let _gemini_guard = EnvVarGuard::remove("GEMINI_API_KEY");
        let _google_guard = EnvVarGuard::remove("GOOGLE_API_KEY");

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        // Create oauth_creds.json file without settings.json
        let oauth_creds_path = gemini_dir.join("oauth_creds.json");
        std::fs::write(&oauth_creds_path, r#"{"token": "test"}"#).unwrap();

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "oauth-personal");
        assert_eq!(auth_source, oauth_creds_path.to_string_lossy());
    }

    /// Verifies "Unknown" returned when no auth credentials available.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_no_auth() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // Clean environment variables
        let _gemini_guard = EnvVarGuard::remove("GEMINI_API_KEY");
        let _google_guard = EnvVarGuard::remove("GOOGLE_API_KEY");

        // Create empty gemini dir but no credentials
        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "Unknown");
        assert_eq!(auth_source, "Unknown");
    }

    /// Verifies "Unknown" returned when HOME env var is missing.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_no_home() {
        use crate::test_support::EnvVarGuard;

        let _home_guard = EnvVarGuard::remove("HOME");

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "Unknown");
        assert_eq!(auth_source, "Unknown");
    }

    /// Verifies fallback to env vars when settings.json is malformed.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_malformed_settings() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        // Create malformed settings.json
        let settings_path = gemini_dir.join("settings.json");
        std::fs::write(&settings_path, "{ invalid json }").unwrap();

        // Should fallback to env vars when settings parsing fails
        let _gemini_api_key_guard = EnvVarGuard::set("GEMINI_API_KEY", "test-key");

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "gemini-api-key");
        assert_eq!(auth_source, "GEMINI_API_KEY");
    }

    /// Verifies "configured but invalid" for unrecognized auth type.
    #[test]
    #[serial_test::serial(env)]
    fn test_detect_auth_details_sync_unknown_auth_type() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "unknown-auth-type"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .unwrap();

        let agent = GeminiAgent::new();
        let (auth_method, auth_source) = agent.detect_auth_details_sync();

        assert_eq!(auth_method, "unknown-auth-type");
        assert_eq!(auth_source, "configured but invalid");
    }

    // Tests for get_gemini_status method

    // Mock GeminiAgent for testing get_gemini_status
    struct MockGeminiAgent {
        binary_path: String,
        should_timeout: bool,
        should_fail: bool,
        should_not_exist: bool,
        version_to_return: Option<String>,
    }

    impl MockGeminiAgent {
        fn new() -> Self {
            Self {
                binary_path: "gemini".to_string(),
                should_timeout: false,
                should_fail: false,
                should_not_exist: false,
                version_to_return: Some("1.0.0".to_string()),
            }
        }

        fn with_timeout(mut self) -> Self {
            self.should_timeout = true;
            self
        }

        fn with_failure(mut self) -> Self {
            self.should_fail = true;
            self
        }

        fn with_not_found(mut self) -> Self {
            self.should_not_exist = true;
            self
        }

        fn with_version(mut self, version: &str) -> Self {
            self.version_to_return = Some(version.to_string());
            self
        }

        async fn detect_version(&self) -> AgentResult<AgentVersion> {
            if self.should_not_exist {
                return Err(AgentError::AgentNotFound(self.binary_path.clone()));
            }

            if self.should_fail {
                return Err(AgentError::ProcessSpawnFailed(std::io::Error::other(
                    "Test failure",
                )));
            }

            if self.should_timeout {
                // Simulate a hanging operation
                tokio::time::sleep(tokio::time::Duration::from_millis(3000)).await;
            }

            Ok(AgentVersion {
                version: self.version_to_return.clone().unwrap_or("1.0.0".to_string()),
                commit: None,
                release_date: None,
            })
        }

        fn detect_auth_details_sync(&self) -> (String, String) {
            // Use the real implementation
            let agent = GeminiAgent::new();
            agent.detect_auth_details_sync()
        }

        async fn get_gemini_status(&self) -> AgentStatus {
            // Check CLI availability by detecting version with timeout
            let (available, version, error) = match tokio::time::timeout(
                std::time::Duration::from_millis(1500),
                self.detect_version(),
            )
            .await
            {
                Ok(Ok(version_info)) => (true, Some(version_info.version), None),
                Ok(Err(AgentError::AgentNotFound(_))) => (
                    false,
                    None,
                    Some("Gemini CLI not found in PATH".to_string()),
                ),
                Ok(Err(e)) => (false, None, Some(e.to_string())),
                Err(_) => (false, None, Some("Version detection timed out".to_string())),
            };

            if !available {
                return AgentStatus {
                    available: false,
                    version: None,
                    authenticated: false,
                    auth_method: None,
                    auth_source: None,
                    error,
                };
            }

            // Check authentication status using synchronous method to avoid hanging
            let (auth_method, auth_source) = self.detect_auth_details_sync();
            let authenticated = auth_method != "Unknown" && auth_source != "Unknown";

            AgentStatus {
                available,
                version,
                authenticated,
                auth_method: if authenticated {
                    Some(auth_method)
                } else {
                    None
                },
                auth_source: if authenticated {
                    Some(auth_source)
                } else {
                    None
                },
                error,
            }
        }
    }

    /// Verifies status reports unavailable when Gemini CLI is not found.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_gemini_status_agent_not_found() {
        let mock_agent = MockGeminiAgent::new().with_not_found();
        let status = mock_agent.get_gemini_status().await;

        assert!(!status.available);
        assert_eq!(status.version, None);
        assert!(!status.authenticated);
        assert_eq!(status.auth_method, None);
        assert_eq!(status.auth_source, None);
        assert_eq!(
            status.error,
            Some("Gemini CLI not found in PATH".to_string())
        );
    }

    /// Verifies status handles version detection timeout gracefully.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_gemini_status_timeout() {
        let mock_agent = MockGeminiAgent::new().with_timeout();
        let status = mock_agent.get_gemini_status().await;

        assert!(!status.available);
        assert_eq!(status.version, None);
        assert!(!status.authenticated);
        assert_eq!(status.auth_method, None);
        assert_eq!(status.auth_source, None);
        assert_eq!(
            status.error,
            Some("Version detection timed out".to_string())
        );
    }

    /// Verifies status reports version detection failure error.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_gemini_status_version_detection_failed() {
        let mock_agent = MockGeminiAgent::new().with_failure();
        let status = mock_agent.get_gemini_status().await;

        assert!(!status.available);
        assert_eq!(status.version, None);
        assert!(!status.authenticated);
        assert_eq!(status.auth_method, None);
        assert_eq!(status.auth_source, None);
        assert_eq!(
            status.error,
            Some("Failed to spawn agent process: Test failure".to_string())
        );
    }

    /// Verifies successful status with version and gemini-api-key auth.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_gemini_status_successful_with_auth() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // Set up authentication
        let _gemini_api_key_guard = EnvVarGuard::set("GEMINI_API_KEY", "test-key");

        let mock_agent = MockGeminiAgent::new().with_version("1.2.3");
        let status = mock_agent.get_gemini_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("1.2.3".to_string()));
        assert!(status.authenticated);
        assert_eq!(status.auth_method, Some("gemini-api-key".to_string()));
        assert_eq!(status.auth_source, Some("GEMINI_API_KEY".to_string()));
        assert_eq!(status.error, None);
    }

    /// Verifies status shows available but not authenticated.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_gemini_status_successful_no_auth() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // Clean environment variables
        let _gemini_guard = EnvVarGuard::remove("GEMINI_API_KEY");
        let _google_guard = EnvVarGuard::remove("GOOGLE_API_KEY");

        let mock_agent = MockGeminiAgent::new().with_version("2.0.0");
        let status = mock_agent.get_gemini_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("2.0.0".to_string()));
        assert!(!status.authenticated);
        assert_eq!(status.auth_method, None);
        assert_eq!(status.auth_source, None);
        assert_eq!(status.error, None);
    }

    /// Verifies status with vertex-ai auth from GOOGLE_API_KEY.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_gemini_status_with_vertex_ai_auth() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        let settings_content = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "vertex-ai"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings_content).unwrap(),
        )
        .unwrap();

        let _google_api_key_guard = EnvVarGuard::set("GOOGLE_API_KEY", "test-google-key");

        let mock_agent = MockGeminiAgent::new().with_version("0.5.0");
        let status = mock_agent.get_gemini_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("0.5.0".to_string()));
        assert!(status.authenticated);
        assert_eq!(status.auth_method, Some("vertex-ai".to_string()));
        assert_eq!(status.auth_source, Some("GOOGLE_API_KEY".to_string()));
        assert_eq!(status.error, None);
    }

    /// Verifies status with oauth-personal auth from oauth_creds.json.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_gemini_status_with_oauth_auth() {
        use crate::test_support::EnvVarGuard;

        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let _home_guard = EnvVarGuard::set("HOME", home_dir);

        // Clean environment variables
        let _gemini_guard = EnvVarGuard::remove("GEMINI_API_KEY");
        let _google_guard = EnvVarGuard::remove("GOOGLE_API_KEY");

        let gemini_dir = home_dir.join(".gemini");
        std::fs::create_dir_all(&gemini_dir).unwrap();

        // Create oauth_creds.json file
        let oauth_creds_path = gemini_dir.join("oauth_creds.json");
        std::fs::write(&oauth_creds_path, r#"{"token": "test"}"#).unwrap();

        let mock_agent = MockGeminiAgent::new().with_version("1.5.0");
        let status = mock_agent.get_gemini_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("1.5.0".to_string()));
        assert!(status.authenticated);
        assert_eq!(status.auth_method, Some("oauth-personal".to_string()));
        assert_eq!(
            status.auth_source,
            Some(oauth_creds_path.to_string_lossy().to_string())
        );
        assert_eq!(status.error, None);
    }

    // MCP configuration tests

    /// Verifies HTTP MCP server config written with httpUrl field.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_configure_mcp_servers_http() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let mcp_servers = vec![crate::mcp_config::McpServerConfig {
            name: "http-server".to_string(),
            transport_type: crate::mcp_config::McpTransportType::Http,
            command: None,
            args: None,
            url: Some("http://localhost:8080".to_string()),
            env: None,
            headers: None,
            timeout: Some(30000),
            tools: None,
        }];

        let config = AgentLaunchConfig::new(home_dir)
            .mcp_servers(mcp_servers)
            .working_dir(temp_dir.path())
            .interactive(false); // Non-interactive mode

        let new_server_names = agent.configure_mcp_servers(&config).await.unwrap();

        // Verify returned server names
        assert_eq!(new_server_names.len(), 1);
        assert_eq!(new_server_names[0], "http-server");

        // Verify settings.json was created with httpUrl field
        let settings_path = home_dir.join(".gemini").join("settings.json");
        assert!(settings_path.exists());

        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        assert_eq!(
            settings["mcpServers"]["http-server"]["httpUrl"],
            "http://localhost:8080"
        );
        assert_eq!(settings["mcpServers"]["http-server"]["timeout"], 30000);
        // trust should be true in non-interactive mode
        assert_eq!(settings["mcpServers"]["http-server"]["trust"], true);
    }

    /// Verifies SSE MCP server config written with url field.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_configure_mcp_servers_sse() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let mcp_servers = vec![crate::mcp_config::McpServerConfig {
            name: "sse-server".to_string(),
            transport_type: crate::mcp_config::McpTransportType::Sse,
            command: None,
            args: None,
            url: Some("sse://localhost:9090/events".to_string()),
            env: None,
            headers: None,
            timeout: Some(45000),
            tools: None,
        }];

        let config = AgentLaunchConfig::new(home_dir)
            .mcp_servers(mcp_servers)
            .working_dir(temp_dir.path())
            .interactive(true); // Interactive mode

        let new_server_names = agent.configure_mcp_servers(&config).await.unwrap();

        assert_eq!(new_server_names.len(), 1);
        assert_eq!(new_server_names[0], "sse-server");

        let settings_path = home_dir.join(".gemini").join("settings.json");
        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        // SSE servers use "url" field (not "httpUrl")
        assert_eq!(
            settings["mcpServers"]["sse-server"]["url"],
            "sse://localhost:9090/events"
        );
        assert_eq!(settings["mcpServers"]["sse-server"]["timeout"], 45000);
        // trust should be false in interactive mode
        assert_eq!(settings["mcpServers"]["sse-server"]["trust"], false);
    }

    /// Verifies stdio MCP server config with command, args, and cwd.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_configure_mcp_servers_stdio() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let working_dir = temp_dir.path().join("work");
        std::fs::create_dir_all(&working_dir).unwrap();

        let mcp_servers = vec![crate::mcp_config::McpServerConfig {
            name: "stdio-server".to_string(),
            transport_type: crate::mcp_config::McpTransportType::Stdio,
            command: Some("node".to_string()),
            args: Some(vec![
                "server.js".to_string(),
                "--port".to_string(),
                "3000".to_string(),
            ]),
            url: None,
            env: Some(
                [("NODE_ENV".to_string(), "production".to_string())].iter().cloned().collect(),
            ),
            headers: None,
            timeout: Some(60000),
            tools: None,
        }];

        let config = AgentLaunchConfig::new(home_dir)
            .mcp_servers(mcp_servers)
            .working_dir(&working_dir)
            .interactive(false); // Non-interactive mode

        let new_server_names = agent.configure_mcp_servers(&config).await.unwrap();

        assert_eq!(new_server_names.len(), 1);
        assert_eq!(new_server_names[0], "stdio-server");

        let settings_path = home_dir.join(".gemini").join("settings.json");
        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        assert_eq!(settings["mcpServers"]["stdio-server"]["command"], "node");
        assert_eq!(
            settings["mcpServers"]["stdio-server"]["args"],
            serde_json::json!(["server.js", "--port", "3000"])
        );
        assert_eq!(
            settings["mcpServers"]["stdio-server"]["env"]["NODE_ENV"],
            "production"
        );
        assert_eq!(settings["mcpServers"]["stdio-server"]["timeout"], 60000);
        // Verify cwd is set to working_dir
        assert_eq!(
            settings["mcpServers"]["stdio-server"]["cwd"],
            working_dir.to_string_lossy().to_string()
        );
        // trust should be true in non-interactive mode
        assert_eq!(settings["mcpServers"]["stdio-server"]["trust"], true);
    }

    /// Verifies existing MCP servers preserved when adding new ones.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_configure_mcp_servers_preserves_existing() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let gemini_dir = home_dir.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();

        // Create existing settings.json with a pre-configured server
        let existing_settings = serde_json::json!({
            "mcpServers": {
                "existing-server": {
                    "command": "node",
                    "args": ["old-server.js"]
                }
            },
            "someOtherSetting": "value"
        });
        let settings_path = gemini_dir.join("settings.json");
        tokio::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&existing_settings).unwrap(),
        )
        .await
        .unwrap();

        // Now add a new MCP server
        let mcp_servers = vec![crate::mcp_config::McpServerConfig {
            name: "new-server".to_string(),
            transport_type: crate::mcp_config::McpTransportType::Http,
            command: None,
            args: None,
            url: Some("http://localhost:9090".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        let config = AgentLaunchConfig::new(home_dir)
            .mcp_servers(mcp_servers)
            .working_dir(temp_dir.path());

        let new_server_names = agent.configure_mcp_servers(&config).await.unwrap();

        // Should only return the newly added server
        assert_eq!(new_server_names.len(), 1);
        assert_eq!(new_server_names[0], "new-server");

        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        // Existing server should still be there
        assert!(settings["mcpServers"]["existing-server"].is_object());
        assert_eq!(settings["mcpServers"]["existing-server"]["command"], "node");

        // New server should be added with httpUrl
        assert!(settings["mcpServers"]["new-server"].is_object());
        assert_eq!(
            settings["mcpServers"]["new-server"]["httpUrl"],
            "http://localhost:9090"
        );

        // Other settings should be preserved
        assert_eq!(settings["someOtherSetting"], "value");
    }

    /// Verifies existing MCP server config updated with new values.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_configure_mcp_servers_updates_existing() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let gemini_dir = home_dir.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();

        // Create existing settings.json with a server
        let existing_settings = serde_json::json!({
            "mcpServers": {
                "test-server": {
                    "httpUrl": "http://localhost:8080"
                }
            }
        });
        let settings_path = gemini_dir.join("settings.json");
        tokio::fs::write(
            &settings_path,
            serde_json::to_string_pretty(&existing_settings).unwrap(),
        )
        .await
        .unwrap();

        // Update the server with a new URL
        let mcp_servers = vec![crate::mcp_config::McpServerConfig {
            name: "test-server".to_string(),
            transport_type: crate::mcp_config::McpTransportType::Http,
            command: None,
            args: None,
            url: Some("http://localhost:9999".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        let config = AgentLaunchConfig::new(home_dir)
            .mcp_servers(mcp_servers)
            .working_dir(temp_dir.path());

        let new_server_names = agent.configure_mcp_servers(&config).await.unwrap();

        assert_eq!(new_server_names.len(), 1);
        assert_eq!(new_server_names[0], "test-server");

        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        // Server should be updated with new URL
        assert_eq!(
            settings["mcpServers"]["test-server"]["httpUrl"],
            "http://localhost:9999"
        );
    }

    /// Verifies multiple MCP servers configured with default timeout.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_configure_mcp_servers_multiple() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let mcp_servers = vec![
            crate::mcp_config::McpServerConfig {
                name: "server1".to_string(),
                transport_type: crate::mcp_config::McpTransportType::Http,
                command: None,
                args: None,
                url: Some("http://localhost:8080".to_string()),
                env: None,
                headers: None,
                timeout: None, // Should default to 600,000ms
                tools: None,
            },
            crate::mcp_config::McpServerConfig {
                name: "server2".to_string(),
                transport_type: crate::mcp_config::McpTransportType::Stdio,
                command: Some("python".to_string()),
                args: Some(vec!["server.py".to_string()]),
                url: None,
                env: None,
                headers: None,
                timeout: None, // Should default to 600,000ms
                tools: None,
            },
            crate::mcp_config::McpServerConfig {
                name: "server3".to_string(),
                transport_type: crate::mcp_config::McpTransportType::Sse,
                command: None,
                args: None,
                url: Some("sse://localhost:9090".to_string()),
                env: None,
                headers: None,
                timeout: None, // Should default to 600,000ms
                tools: None,
            },
        ];

        let config = AgentLaunchConfig::new(home_dir)
            .mcp_servers(mcp_servers)
            .working_dir(temp_dir.path())
            .interactive(true); // Interactive mode

        let new_server_names = agent.configure_mcp_servers(&config).await.unwrap();

        assert_eq!(new_server_names.len(), 3);
        assert!(new_server_names.contains(&"server1".to_string()));
        assert!(new_server_names.contains(&"server2".to_string()));
        assert!(new_server_names.contains(&"server3".to_string()));

        let settings_path = home_dir.join(".gemini").join("settings.json");
        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        assert!(settings["mcpServers"]["server1"].is_object());
        assert!(settings["mcpServers"]["server2"].is_object());
        assert!(settings["mcpServers"]["server3"].is_object());

        // Verify default timeout of 600,000ms (10 minutes) for all servers
        assert_eq!(settings["mcpServers"]["server1"]["timeout"], 600_000);
        assert_eq!(settings["mcpServers"]["server2"]["timeout"], 600_000);
        assert_eq!(settings["mcpServers"]["server3"]["timeout"], 600_000);

        // Verify trust is false in interactive mode
        assert_eq!(settings["mcpServers"]["server1"]["trust"], false);
        assert_eq!(settings["mcpServers"]["server2"]["trust"], false);
        assert_eq!(settings["mcpServers"]["server3"]["trust"], false);

        // Verify cwd is set for stdio server
        assert_eq!(
            settings["mcpServers"]["server2"]["cwd"],
            temp_dir.path().to_string_lossy().to_string()
        );
    }

    /// Regression: generated review prompts can include sensitive context and
    /// must not be exposed through `/proc/<pid>/cmdline` or `ps`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn test_prepare_launch_uses_stdin_file_for_non_interactive_prompt() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let prompt = "---\ntitle: Review Prompt\n---\nRun the review.";

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .prompt(prompt)
            .interactive(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        assert_eq!(
            cmd.as_std().get_program().to_string_lossy(),
            "sh",
            "non-interactive prompt launches should use the stdin wrapper"
        );
        let args_vec: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(
            !args_vec.iter().any(|arg| arg == prompt),
            "prompt body must not appear in argv: {args_vec:?}"
        );
        assert!(
            !args_vec.iter().any(|arg| arg == "--prompt" || arg.starts_with("--prompt=")),
            "stdin prompt launches should not pass prompt values through Gemini argv: {args_vec:?}"
        );
        assert!(
            !args_vec.iter().any(
                |arg| arg == "--prompt-interactive" || arg.starts_with("--prompt-interactive=")
            ),
            "non-interactive launches should not use interactive prompt flags: {args_vec:?}"
        );

        let prompt_file = args_vec.get(3).map(PathBuf::from).unwrap_or_else(|| {
            panic!("prompt file argument missing from wrapper argv: {args_vec:?}")
        });
        assert_eq!(
            std::fs::read_to_string(&prompt_file).expect("prompt file should be readable"),
            prompt
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&prompt_file)
                .expect("prompt file metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "prompt file should be owner-only");
        }
    }

    /// Regression: the stdin wrapper should delete the temporary prompt file
    /// after Gemini consumes it, avoiding durable prompt residue.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn test_prompt_stdin_wrapper_feeds_prompt_and_cleans_file() {
        let temp_home = tempfile::tempdir().unwrap();
        let temp_work = tempfile::tempdir().unwrap();
        let prompt = "sensitive gemini review context\n";
        let prompt_file = write_prompt_stdin_file(temp_home.path(), prompt).await.unwrap();
        let captured_prompt = temp_work.path().join("captured-prompt.txt");

        let mut original = Command::new("sh");
        original
            .current_dir(temp_work.path())
            .arg("-c")
            .arg(r#"cat > "$1""#)
            .arg("capture-stdin")
            .arg(&captured_prompt);

        let mut wrapped = wrap_command_with_prompt_stdin(original, &prompt_file);
        let status = wrapped.status().await.unwrap();

        assert!(status.success(), "wrapper command failed: {status:?}");
        assert_eq!(
            tokio::fs::read_to_string(&captured_prompt).await.unwrap(),
            prompt
        );
        assert!(
            !prompt_file.exists(),
            "prompt file should be removed after the wrapped command exits"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_trusts_workspace_for_non_interactive_mode() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .prompt("test prompt")
            .interactive(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().to_string(),
                        value.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();

        assert_eq!(
            envs.get("GEMINI_CLI_TRUST_WORKSPACE").map(String::as_str),
            Some("true")
        );
    }

    /// REGRESSION: an isolated HOME must be published to the Gemini child under
    /// BOTH `HOME` and `USERPROFILE`. Gemini CLI is a Node program and Node's
    /// `os.homedir()` reads `USERPROFILE` on Windows, so publishing only `HOME`
    /// left it reading the developer's real `~/.gemini/settings.json` and dying
    /// with "Invalid auth method selected" — which is how every per-version
    /// gemini record-matrix cell failed on Windows.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_isolates_home_under_both_windows_and_unix_vars() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .prompt("test prompt")
            .interactive(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().to_string(),
                        value.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();

        let expected = home_dir.to_string_lossy().to_string();
        assert_eq!(
            envs.get("HOME").map(String::as_str),
            Some(expected.as_str()),
            "isolated HOME must be published to the gemini child"
        );
        assert_eq!(
            envs.get("USERPROFILE").map(String::as_str),
            Some(expected.as_str()),
            "isolated HOME must ALSO be published as USERPROFILE — Node's \
             os.homedir() reads USERPROFILE on Windows"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_uses_prompt_interactive_for_interactive_mode() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .prompt("test prompt")
            .interactive(true);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args_vec: Vec<String> =
            cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

        assert!(args_vec.contains(&"--prompt-interactive=test prompt".to_string()));
        assert!(!args_vec.iter().any(|arg| arg == "--prompt" || arg.starts_with("--prompt=")));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_selects_gemini_api_key_auth_when_api_key_is_configured() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .api_key("test-key")
            .copy_credentials(false);

        let _cmd = agent.prepare_launch(config).await.unwrap();

        let settings_path = home_dir.join(".gemini").join("settings.json");
        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        assert_eq!(
            settings["security"]["auth"]["selectedType"],
            "gemini-api-key"
        );
    }

    /// SAC-M0: a skill reaches the session home's `~/.gemini/skills`, the user
    /// skills directory Gemini CLI reads (`Storage.getUserSkillsDir()`).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sac_m0_prepare_launch_installs_skills_into_the_session_gemini_home() {
        let agent = GeminiAgent::new();
        assert!(agent.supports_skills());
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(home.path())
            .working_dir(work.path())
            .api_key("test-key")
            .copy_credentials(false)
            .skill(SkillConfig {
                name: "release-notes".to_string(),
                content: "---\nname: release-notes\ndescription: d\n---\nbody\n".to_string(),
            });
        let _cmd = agent.prepare_launch(config).await.unwrap();
        let written = home.path().join(".gemini/skills/release-notes/SKILL.md");
        assert_eq!(
            std::fs::read_to_string(&written).unwrap(),
            "---\nname: release-notes\ndescription: d\n---\nbody\n"
        );
        assert!(
            !work.path().join(".gemini").exists(),
            "nothing is written into the workspace"
        );
    }

    /// SAC-M0: a launch in the operator's own home writes no skill into the
    /// real `~/.gemini/skills` (`no-session-private-location`).
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn sac_m0_prepare_launch_writes_no_skill_into_the_operators_home() {
        use crate::test_support::EnvVarGuard;

        let agent = GeminiAgent::new();
        let home = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set("HOME", home.path());
        let config = AgentLaunchConfig::new(home.path())
            .working_dir(home.path())
            .copy_credentials(false)
            .skill(SkillConfig {
                name: "release-notes".to_string(),
                content: "body".to_string(),
            });
        assert!(!config.uses_isolated_home());
        let _cmd = agent.prepare_launch(config).await.unwrap();
        assert!(!home.path().join(".gemini/skills").exists());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn placeholder_after_agent_launch_config_preserves_and_normalizes_gemini_alias() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path())
            .working_dir(temp_dir.path())
            .api_server("http://127.0.0.1:18081")
            .placeholder_api_key("ah-proxy-managed")
            .env("GOOGLE_API_KEY", "operator-google-key")
            .copy_credentials(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let envs: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                Some((
                    key.to_string_lossy().into_owned(),
                    value?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        for name in ["GEMINI_API_KEY", "GOOGLE_API_KEY"] {
            assert_eq!(
                envs.get(name).map(String::as_str),
                Some("operator-google-key")
            );
        }
        assert_eq!(
            envs.get("GOOGLE_GEMINI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:18081")
        );
        assert!(envs.values().all(|value| value != "ah-proxy-managed"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_preserves_existing_gemini_auth_selection() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let gemini_dir = home_dir.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();
        tokio::fs::write(
            gemini_dir.join("settings.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "security": {
                    "auth": {
                        "selectedType": "vertex-ai"
                    }
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .api_key("test-key")
            .copy_credentials(false);

        let _cmd = agent.prepare_launch(config).await.unwrap();

        let settings: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(gemini_dir.join("settings.json")).await.unwrap(),
        )
        .unwrap();

        assert_eq!(settings["security"]["auth"]["selectedType"], "vertex-ai");
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_replaces_oauth_selection_when_api_key_is_available() {
        use crate::test_support::EnvVarGuard;

        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();
        let gemini_dir = home_dir.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir).await.unwrap();
        tokio::fs::write(
            gemini_dir.join("settings.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "security": {
                    "auth": {
                        "selectedType": "oauth-personal"
                    }
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let _gemini_api_key_guard = EnvVarGuard::set("GEMINI_API_KEY", "test-key");

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .copy_credentials(false);

        let _cmd = agent.prepare_launch(config).await.unwrap();

        let settings: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(gemini_dir.join("settings.json")).await.unwrap(),
        )
        .unwrap();

        assert_eq!(
            settings["security"]["auth"]["selectedType"],
            "gemini-api-key"
        );
    }

    /// Verifies prepare_launch includes --allowed-mcp-server-names flag.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_with_mcp_servers() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let mcp_servers = vec![
            crate::mcp_config::McpServerConfig {
                name: "test-http".to_string(),
                transport_type: crate::mcp_config::McpTransportType::Http,
                command: None,
                args: None,
                url: Some("http://localhost:8080".to_string()),
                env: None,
                headers: None,
                timeout: Some(30000),
                tools: None,
            },
            crate::mcp_config::McpServerConfig {
                name: "test-stdio".to_string(),
                transport_type: crate::mcp_config::McpTransportType::Stdio,
                command: Some("node".to_string()),
                args: Some(vec!["server.js".to_string()]),
                url: None,
                env: None,
                headers: None,
                timeout: None,
                tools: None,
            },
        ];

        let config = AgentLaunchConfig::new(home_dir)
            .mcp_servers(mcp_servers)
            .working_dir(temp_dir.path())
            .prompt("test prompt");

        let cmd = agent.prepare_launch(config).await.unwrap();

        // Verify settings.json was created
        let settings_path = home_dir.join(".gemini").join("settings.json");
        assert!(settings_path.exists());

        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();

        // Verify both servers are in settings.json
        assert!(settings["mcpServers"]["test-http"].is_object());
        assert!(settings["mcpServers"]["test-stdio"].is_object());
        assert_eq!(
            settings["mcpServers"]["test-http"]["httpUrl"],
            "http://localhost:8080"
        );
        assert_eq!(settings["mcpServers"]["test-stdio"]["command"], "node");

        // Verify command includes --allowed-mcp-server-names flag
        let program_and_args: Vec<String> = std::iter::once(cmd.as_std().get_program())
            .chain(cmd.as_std().get_args())
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        let command_str = program_and_args.join(" ");
        assert!(command_str.contains("--allowed-mcp-server-names"));

        // Find the argument after --allowed-mcp-server-names
        let args_vec: Vec<&str> = program_and_args.iter().map(|s| s.as_str()).collect();
        if let Some(pos) = args_vec.iter().position(|&arg| arg == "--allowed-mcp-server-names") {
            let server_names_arg = args_vec.get(pos + 1).expect("Should have server names arg");
            // Should contain both server names (order doesn't matter)
            assert!(server_names_arg.contains("test-http"));
            assert!(server_names_arg.contains("test-stdio"));
            assert!(server_names_arg.contains(",")); // Should be comma-separated
        } else {
            panic!("--allowed-mcp-server-names flag not found in command");
        }
    }

    /// Verifies no --allowed-mcp-server-names when no servers configured.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_without_mcp_servers() {
        let agent = GeminiAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path();

        let config = AgentLaunchConfig::new(home_dir)
            .working_dir(temp_dir.path())
            .prompt("test prompt");

        let cmd = agent.prepare_launch(config).await.unwrap();

        // Verify command does NOT include --allowed-mcp-server-names flag
        let program_and_args: Vec<String> = std::iter::once(cmd.as_std().get_program())
            .chain(cmd.as_std().get_args())
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        let command_str = program_and_args.join(" ");
        assert!(!command_str.contains("--allowed-mcp-server-names"));
    }
}

#[cfg(all(test, unix))]
mod google_oauth_tests {
    //! Synthetic installations: no real secret appears here (the prefix is
    //! built from parts, the bodies are filler).

    use super::*;
    use ah_credentials::google_login::GEMINI_CLIENT_ID;

    const PREFIX: &str = concat!("GOCS", "PX-");

    /// The `oauth2.js` of an installation embedding `secret` beside the
    /// client id (as Gemini CLI's own module does).
    fn oauth_module(secret: &str) -> String {
        format!(
            "const OAUTH_CLIENT_ID = '{GEMINI_CLIENT_ID}';\nconst OAUTH_CLIENT_SECRET = '{secret}';\n"
        )
    }

    fn executable(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        ah_test_process_tree::write_executable(path, text).expect("write");
    }

    /// The unbundled layout behind a shell wrapper (as Nix packages Gemini
    /// CLI): the wrapper names `dist/index.js`, and the secret is in the
    /// core package's `code_assist/oauth2.js`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_client_is_read_from_an_unbundled_install_behind_a_wrapper() {
        let root = tempfile::tempdir().expect("root");
        let share = root.path().join("share/gemini-cli/node_modules");
        let index = share.join("@google/gemini-cli/dist/index.js");
        std::fs::create_dir_all(index.parent().expect("dist")).expect("dist");
        std::fs::write(&index, "import './src/gemini.js';\n").expect("index");
        let secret = format!("{PREFIX}{}", "w".repeat(28));
        let oauth = share.join("@google/gemini-cli-core/dist/src/code_assist/oauth2.js");
        std::fs::create_dir_all(oauth.parent().expect("dir")).expect("dir");
        std::fs::write(&oauth, oauth_module(&secret)).expect("oauth2.js");
        let wrapper = root.path().join("bin/gemini");
        executable(
            &wrapper,
            &format!(
                "#!/bin/sh -e\nexec \"/usr/bin/node\"  --no-warnings=DEP0040 {} \"$@\"\n",
                index.display()
            ),
        );
        let client = gemini_google_oauth_client_from_install(&wrapper).expect("client");
        assert_eq!(client.client_id, GEMINI_CLIENT_ID);
        assert_eq!(client.client_secret_candidates, vec![secret]);
    }

    /// The npm release: `bin/gemini` links to `bundle/gemini.js`, whose
    /// chunks hold the modules. A chunk with a secret but without Gemini
    /// CLI's client id (another library's client) is not used.
    #[test]
    #[serial_test::parallel(env)]
    fn the_client_is_read_from_the_npm_bundle_and_only_beside_the_client_id() {
        let root = tempfile::tempdir().expect("root");
        let package = root.path().join("lib/node_modules/@google/gemini-cli");
        let main = package.join("bundle/gemini.js");
        executable(&main, "#!/usr/bin/env node\nimport './chunk-a.js';\n");
        let secret = format!("{PREFIX}{}", "q".repeat(28));
        let other = format!("{PREFIX}{}", "z".repeat(28));
        std::fs::write(package.join("bundle/chunk-a.js"), oauth_module(&secret)).expect("chunk");
        std::fs::write(
            package.join("bundle/chunk-b.js"),
            format!("const OTHER_SECRET = '{other}';\n"),
        )
        .expect("chunk");
        let bin = root.path().join("bin/gemini");
        std::fs::create_dir_all(bin.parent().expect("bin")).expect("bin");
        std::os::unix::fs::symlink(&main, &bin).expect("link");
        let client = gemini_google_oauth_client_from_install(&bin).expect("client");
        assert_eq!(client.client_secret_candidates, vec![secret]);
    }

    /// A bundle copied whole behind a shell wrapper (as Nix packages Gemini
    /// CLI 0.40): the wrapper names `gemini.js`, and the secret is in a
    /// sibling chunk.
    #[test]
    #[serial_test::parallel(env)]
    fn the_client_is_read_from_a_bundle_beside_the_wrapped_entry_script() {
        let root = tempfile::tempdir().expect("root");
        let share = root.path().join("share/gemini-cli");
        std::fs::create_dir_all(&share).expect("share");
        let main = share.join("gemini.js");
        std::fs::write(&main, "import './chunk-X.js';\n").expect("main");
        let secret = format!("{PREFIX}{}", "k".repeat(28));
        std::fs::write(share.join("chunk-X.js"), oauth_module(&secret)).expect("chunk");
        let wrapper = root.path().join("bin/gemini");
        executable(
            &wrapper,
            &format!(
                "#!/bin/sh -e\nexec \"/usr/bin/node\" {} \"$@\"\n",
                main.display()
            ),
        );
        let client = gemini_google_oauth_client_from_install(&wrapper).expect("client");
        assert_eq!(client.client_secret_candidates, vec![secret]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_installation_or_no_secret_records_no_client() {
        let root = tempfile::tempdir().expect("root");
        assert!(gemini_google_oauth_client_from_install(&root.path().join("missing")).is_none());
        let bare = root.path().join("bin/gemini");
        executable(&bare, &format!("#!/bin/sh\n# {GEMINI_CLIENT_ID}\n"));
        assert!(gemini_google_oauth_client_from_install(&bare).is_none());
    }
}
