// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server, fleet, and sandbox-related configuration types

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How the local daemon authenticates to a connected server
/// (`[servers.<name>] auth_mode`). See `specs/Remote-Mode.md` §3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerAuthMode {
    /// OSS per-user API key, sent as `Authorization: ApiKey <key>`.
    ApiKey,
    /// Cooperative self-identification via the `X-User-Id` header only.
    Header,
    /// Commercial platform OAuth2/OIDC bearer credentials (registered by
    /// `ah login`; the token itself lives in the credentials vault, not here).
    Oauth2,
}

impl ServerAuthMode {
    /// The stable TOML/string spelling of this auth mode.
    pub fn as_str(self) -> &'static str {
        match self {
            ServerAuthMode::ApiKey => "api_key",
            ServerAuthMode::Header => "header",
            ServerAuthMode::Oauth2 => "oauth2",
        }
    }
}

/// A single connected-server entry in the workstation's servers catalog
/// (`[servers.<name>]`). The local resident daemon reads every enabled entry and
/// maintains an authenticated control connection to it (`specs/Remote-Mode.md`
/// §3). The map KEY is the server's short name; this struct is the value.
///
/// The catalog's keys are written in `snake_case` (`auth_mode`, `api_key`,
/// `api_key_file`, `user_id`). The kebab-case spellings used by the rest of the
/// configuration (`auth-mode`, `api-key`, `api-key-file`, `user-id`) are
/// accepted as aliases, so a hand-written catalog in either style loads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ServerEntry {
    /// Base URL of the remote Agent Harbor server.
    pub url: String,
    /// How the daemon authenticates to this server.
    #[serde(alias = "auth-mode")]
    pub auth_mode: ServerAuthMode,
    /// OSS per-user API key (only meaningful for `auth_mode = "api_key"`).
    ///
    /// Secret credential material: kept here so the daemon can send
    /// `Authorization: ApiKey <key>`. Prefer [`Self::api_key_file`] for a
    /// config file that is managed by dotfiles tooling or committed anywhere.
    #[serde(default, alias = "api-key", skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Path to a file holding the API key (supports `~` expansion; trailing
    /// whitespace is trimmed). Takes precedence over [`Self::api_key`], with the
    /// same semantics as `[[llm-provider]] api-key-file`.
    #[serde(
        default,
        alias = "api-key-file",
        skip_serializing_if = "Option::is_none"
    )]
    pub api_key_file: Option<PathBuf>,
    /// Cooperative user identity, sent as `X-User-Id` for attribution (OSS M2).
    #[serde(default, alias = "user-id", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Whether the daemon should connect to this server. Defaults to `true`.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl ServerEntry {
    /// Validate a server entry independent of any file format.
    ///
    /// Enforces the invariants the catalog relies on: a non-empty `http(s)` URL,
    /// and an API key present whenever `auth_mode = "api_key"` (an api-key entry
    /// with no key would silently authenticate as nobody). Returns a
    /// human-readable message on failure so both the CLI and the daemon reload
    /// can surface the same diagnostic.
    pub fn validate(&self) -> Result<(), String> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err("server url must not be empty".to_string());
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!(
                "server url '{url}' must start with http:// or https://"
            ));
        }
        if matches!(self.auth_mode, ServerAuthMode::ApiKey)
            && self.api_key.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.api_key_file.as_deref().is_none_or(|path| path.as_os_str().is_empty())
        {
            return Err(
                "auth_mode = \"api_key\" requires a non-empty api_key or an api_key_file"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// Resolve the API key this entry authenticates with.
    ///
    /// Priority mirrors `[[llm-provider]]` (`LlmProviderPreset::resolve_api_key`):
    /// 1. `api_key_file` — read with `~` expansion, surrounding whitespace
    ///    (the trailing newline editors add) trimmed; a missing or unreadable
    ///    file is an error, an empty one falls through;
    /// 2. `api_key` — the inline value.
    ///
    /// Like the llm-provider loader, the key file's permissions are not
    /// enforced. Only meaningful for `auth_mode = "api_key"`; other modes
    /// return `Ok(None)` without touching the file. The error names the file
    /// but never contains key material.
    pub fn resolve_api_key(&self) -> Result<Option<String>, String> {
        if !matches!(self.auth_mode, ServerAuthMode::ApiKey) {
            return Ok(None);
        }
        if let Some(path) = &self.api_key_file {
            let path_str = path.to_string_lossy();
            let expanded = shellexpand::tilde(&path_str);
            let key = std::fs::read_to_string(expanded.as_ref())
                .map_err(|err| format!("failed to read api_key_file '{expanded}': {err}"))?;
            let key = key.trim();
            if !key.is_empty() {
                return Ok(Some(key.to_string()));
            }
        }
        Ok(self.api_key.clone().filter(|key| !key.trim().is_empty()))
    }
}

/// The `[servers]` section of a config file: name → entry.
///
/// Deserialized from the same TOML document the rest of the config lives in, but
/// parsed on its own (both the CLI catalog commands and the daemon's
/// `config/reload` "servers" subsystem read it in isolation) so a catalog
/// mutation never has to round-trip the entire [`crate`] config model.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ServersFile {
    /// The connected-servers catalog, keyed by short name.
    #[serde(default)]
    pub servers: BTreeMap<String, ServerEntry>,
}

/// Parse the `[servers.*]` catalog out of a TOML document body.
///
/// Pure (no IO): the caller reads the file. Shared by `ah servers` (CLI) and the
/// daemon's `config/reload` "servers" subsystem so both agree on the schema.
pub fn parse_servers_catalog(toml_body: &str) -> Result<BTreeMap<String, ServerEntry>, String> {
    if toml_body.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let parsed: ServersFile = toml::from_str(toml_body).map_err(|err: toml::de::Error| {
        // These diagnostics reach logs and config-reload responses. Neither
        // Display nor message() is safe: both can contain credential values,
        // including a secret accidentally pasted into a non-secret field.
        let location =
            err.span().map(|span| format!(" at byte {}", span.start)).unwrap_or_default();
        format!("failed to parse servers catalog{location}: invalid TOML or catalog fields")
    })?;
    Ok(parsed.servers)
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct Server {
    /// Server name for reference
    pub name: Option<String>,
    /// Server URL
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct Fleet {
    /// Fleet name
    pub name: Option<String>,
    /// Fleet members - combination of local testing strategies and remote servers
    #[serde(default)]
    pub member: Vec<FleetMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct FleetMember {
    /// Member type - either a sandbox profile name or "remote"
    #[serde(rename = "type")]
    pub r#type: Option<String>,
    /// For sandbox members: the sandbox profile name. For remote members: server URL
    pub profile: Option<String>,
    /// For remote members: explicit server URL (alternative to server name reference)
    pub url: Option<String>,
}

/// Named sandbox profile for fleet configurations.
///
/// This defines a reusable sandbox profile that can be referenced by fleet members.
/// For sandbox runtime configuration (mode, limits, etc.), see `SandboxConfig` in
/// the `sandbox` module.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct SandboxProfile {
    /// Sandbox profile name
    pub name: Option<String>,
    /// Sandbox type
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

#[cfg(test)]
mod api_key_resolution_tests {
    use super::*;

    fn entry(toml_body: &str) -> ServerEntry {
        parse_servers_catalog(toml_body).expect("parse").remove("dev").expect("dev")
    }

    /// `api_key_file` wins over an inline `api_key`; the file's trailing
    /// newline is trimmed; both key spellings load.
    #[test]
    fn api_key_file_takes_precedence_and_is_trimmed() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("dev.apikey");
        std::fs::write(&key_file, "from-file\n").unwrap();
        for key in ["api_key_file", "api-key-file"] {
            let body = format!(
                "[servers.dev]\nurl = \"https://h.example\"\nauth_mode = \"api_key\"\n\
                 api_key = \"inline\"\n{key} = {:?}\n",
                key_file.display().to_string()
            );
            let parsed = entry(&body);
            assert_eq!(parsed.api_key_file.as_deref(), Some(key_file.as_path()));
            assert_eq!(
                parsed.resolve_api_key().unwrap().as_deref(),
                Some("from-file")
            );
            parsed.validate().unwrap();
        }
    }

    /// An empty key file falls through to the inline key (llm-provider
    /// semantics); a file-only entry validates.
    #[test]
    fn empty_key_file_falls_through_and_file_only_entry_validates() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("empty.apikey");
        std::fs::write(&key_file, "\n").unwrap();
        let mut parsed = ServerEntry {
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("inline".into()),
            api_key_file: Some(key_file.clone()),
            user_id: None,
            enabled: true,
        };
        assert_eq!(parsed.resolve_api_key().unwrap().as_deref(), Some("inline"));
        parsed.api_key = None;
        parsed.validate().expect("a file reference satisfies auth_mode = api_key");
        assert_eq!(parsed.resolve_api_key().unwrap(), None);
        parsed.api_key_file = None;
        assert!(parsed.validate().is_err());
    }

    /// A missing key file is a clear error naming the file — never a silent
    /// fallback to the inline key, and never containing key material.
    #[test]
    fn missing_key_file_is_an_error_naming_the_file() {
        let parsed = ServerEntry {
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("inline-secret".into()),
            api_key_file: Some(PathBuf::from("/nonexistent/ah-test/dev.apikey")),
            user_id: None,
            enabled: true,
        };
        let err = parsed.resolve_api_key().unwrap_err();
        assert!(err.contains("/nonexistent/ah-test/dev.apikey"), "{err}");
        assert!(!err.contains("inline-secret"), "{err}");
    }

    /// `~` in the key file path expands to the home directory.
    #[cfg(unix)]
    #[test]
    fn key_file_path_expands_tilde() {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", home.path());
        std::fs::write(home.path().join("k.apikey"), "tilde-key").unwrap();
        let parsed = entry(
            "[servers.dev]\nurl = \"https://h.example\"\nauth-mode = \"api_key\"\napi-key-file = \"~/k.apikey\"\n",
        );
        assert_eq!(
            parsed.resolve_api_key().unwrap().as_deref(),
            Some("tilde-key")
        );
    }

    /// Non-api-key modes never read the file.
    #[test]
    fn header_mode_ignores_key_file() {
        let parsed = ServerEntry {
            url: "https://h.example".into(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: Some(PathBuf::from("/nonexistent/key")),
            user_id: None,
            enabled: true,
        };
        assert_eq!(parsed.resolve_api_key().unwrap(), None);
    }
}
