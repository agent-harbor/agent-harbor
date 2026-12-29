// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Z.ai ZCode (`zcode`) agent implementation.
//!
//! ZCode is Z.ai's (Zhipu's) first-party coding agent, an Apache-2.0
//! TypeScript monorepo (<https://github.com/zai-org/ZCode>) whose standalone
//! CLI opens a TUI when run without arguments and runs one headless turn with
//! `--prompt`. It has **no ACP endpoint** (upstream removed its `acp`
//! command), so [`ah_domain_types::AgentSoftware::supports_acp`] is `false`
//! and the integration is the Native-TUI path.
//!
//! Every flag, variable and path below is recorded with its source citation
//! in `specs/3rd-Party-Agents/Zai-ZCode.md`; this adapter is M5 of
//! `milestones/2026-11-23-Zai-ZCode-Integration.milestones.org`.
//!
//! ## Synthetic HOME
//!
//! ZCode keeps everything under `~/.zcode/`:
//!
//! - `v2/provider_config.json` — providers (with plaintext API keys) and the
//!   default model selection. ZCode has **no `--model` flag**; the model is
//!   chosen only by this file's `defaultModelSelection`.
//! - `v2/credentials.json` — the OAuth membership login, AES-256-GCM sealed
//!   under a key from the OS credential store or `ZCODE_CREDENTIAL_SECRET`.
//! - `cli/config.json` — runtime settings: features, MCP servers, hooks, UI.
//! - `cli/db/db.sqlite` — the session store (SQLite, WAL).
//!
//! A launch sets `HOME`, `USERPROFILE` and `ZCODE_DATA_BASE_DIR` to
//! [`AgentLaunchConfig::home_dir`] — the handbook's own isolation recipe
//! (`docs/usage/13-automation.md`); `ZCODE_STORAGE_DIR` alone is not enough.
//! The launch environment is the caller's environment minus every `ZCODE_*`
//! variable other than `ZCODE_DATA_BASE_DIR` (set here) and ZCode's
//! transport pair `ZCODE_HTTP_PROXY` / `ZCODE_AGENT_CA_CERT`, minus
//! `NODE_OPTIONS` and `DOTENV_KEY` ([`ZcodeAgent::is_stripped_env`]). So the
//! operator's `ZCODE_CREDENTIAL_SECRET[_FILE]` never unlocks a credential
//! file inside a launch home, and no credential, location, endpoint, log or
//! tool binary (`ZCODE_*_BINARY`) setting reaches the launch. A launch is
//! refused unless its working directory is an existing directory, and when
//! any `.env` from there up to the root assigns a variable or names a
//! `ZCODE_*` variable, or is not a small regular file (see
//! [`ZcodeAgent::refuse_dotenv_overrides`]).
//!
//! ## Model endpoint
//!
//! When the launch names an LLM endpoint ([`AgentLaunchConfig::api_server`],
//! the LLM API proxy in tests and in proxied sessions), the adapter writes a
//! `provider_config.json` with a single `api-key` provider of type
//! `anthropic-messages` whose `baseUrl` is that endpoint, and selects it as
//! the default. ZCode appends `/v1/messages` to an Anthropic base URL
//! (`packages/services/src/model-provider/legacyModelProviderSerialized.ts`),
//! the same rule Claude Code applies to `ANTHROPIC_BASE_URL`, so the proxy
//! endpoint is passed verbatim. The file is written only into an isolated
//! home: an endpoint on a launch that uses the caller's own home is refused,
//! because the only place ZCode reads a provider from is the caller's real
//! `~/.zcode`.
//!
//! Projecting an account (an OAuth login re-encrypted under an AH-owned
//! secret, or a Coding Plan API key) is the credentials subsystem's job
//! (campaign M3/M18).
//!
//! ## Launch modes
//!
//! [`ZcodeLaunchMode`] names the two ways the adapter starts the binary: the
//! TUI, and a headless `--prompt` turn; either may resume a session with
//! `--resume <id>`. The TUI takes **no initial prompt** — the CLI's
//! positionals are subcommands — so an interactive launch that carries a
//! prompt is refused with a clear error until the output matcher (M9) can
//! tell when the TUI is ready to have it typed.

use crate::binary_resolver;
use crate::session::import_directory;
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use ah_domain_types::{McpServerConfig, McpTransportType, OutputFormat};
use async_trait::async_trait;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tracing::{debug, info, warn};

/// The executable name, and the variable that pins another binary (the
/// convention every Agent Harbor adapter uses, e.g. `AH_GROK_BINARY`).
pub const ZCODE_BINARY: &str = "zcode";
pub const ZCODE_BINARY_OVERRIDE_ENV: &str = "AH_ZCODE_BINARY";

/// ZCode's data root relative to the launch HOME.
const ZCODE_ROOT: &str = ".zcode";
/// The personal provider file, relative to the launch HOME.
pub const PROVIDER_CONFIG: &str = ".zcode/v2/provider_config.json";
/// The sealed OAuth login store, relative to the launch HOME.
pub const CREDENTIALS_FILE: &str = ".zcode/v2/credentials.json";
/// The user-scope runtime configuration, relative to the launch HOME.
pub const RUNTIME_CONFIG: &str = ".zcode/cli/config.json";

/// The provider id Agent Harbor writes into `provider_config.json` for the
/// launch's LLM endpoint.
pub const AH_PROVIDER_ID: &str = "agent-harbor";

/// The API key written for an endpoint launched without one. The LLM API
/// proxy authenticates the session itself; ZCode's schema refuses an
/// `api-key` provider with a blank key (`completeApiKeyAccessDataSchema`).
const PLACEHOLDER_API_KEY: &str = "agent-harbor-placeholder";

/// The tools a headless turn cannot use: they ask the user something, and
/// `--prompt` has no client to answer (`docs/usage/04-tools.md`, the
/// handbook's unattended template). Removing them at registration keeps the
/// model from calling a tool that can only fail.
pub const HEADLESS_DISALLOWED_TOOLS: &[&str] =
    &["AskUserQuestion", "EnterPlanMode", "ExitPlanMode"];

/// The `ZCODE_*` variables a launch carries: the data root, which is always
/// the adapter's own value (the launch home, never an inherited or passed
/// one), and ZCode's transport pair, which the CLI reads
/// instead of the generic proxy variables and the recorded launch forwards
/// (specs/3rd-Party-Agents/Zai-ZCode.md, "Credential switching"). Every other
/// `ZCODE_*` variable is stripped ([`ZcodeAgent::is_stripped_env`]).
const KEPT_ZCODE_ENV: &[&str] = &[
    "ZCODE_DATA_BASE_DIR",
    "ZCODE_HTTP_PROXY",
    "ZCODE_AGENT_CA_CERT",
];

/// The variables outside the `ZCODE_` prefix a launch never carries.
const STRIPPED_ENV: &[&str] = &[
    // Read by the Node runtime ZCode runs on when it starts.
    "NODE_OPTIONS",
    // Makes ZCode's dotenv loader decrypt a `.env.vault` beside the `.env`
    // instead of reading the `.env` (dotenv `config()`).
    "DOTENV_KEY",
];

/// The largest `.env` a launch accepts. A `.env` holds a handful of short
/// assignments; the cap keeps the check from reading without bound.
const DOTENV_MAX_BYTES: u64 = 1024 * 1024;

/// The prefix of every variable ZCode reads, lower-cased for an ASCII
/// case-insensitive match.
const ZCODE_ENV_PREFIX: &[u8] = b"zcode_";

/// Credential locations relative to [`AgentLaunchConfig::home_dir`]: the
/// sealed OAuth login and the provider file that holds API keys in plain
/// text. Relative on purpose: the caller joins them to whichever home a
/// launch uses, never to the operator's real HOME implicitly.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from(CREDENTIALS_FILE),
        PathBuf::from(PROVIDER_CONFIG),
    ]
}

/// The JSON object stored under `key` in `map`, created (or replacing a
/// non-object value) when needed.
fn object_member<'a>(
    map: &'a mut serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> &'a mut serde_json::Map<String, serde_json::Value> {
    let slot = map
        .entry(key.to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !slot.is_object() {
        *slot = serde_json::Value::Object(serde_json::Map::new());
    }
    match slot {
        serde_json::Value::Object(object) => object,
        _ => unreachable!("the slot was just made an object"),
    }
}

/// How one ZCode process is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZcodeLaunchMode {
    /// The interactive TUI (`zcode`), optionally `--resume <id>`.
    Tui { resume: Option<String> },
    /// One headless turn (`zcode --prompt <text>`), optionally continuing a
    /// session with `--resume <id>`.
    Prompt { resume: Option<String> },
}

impl ZcodeLaunchMode {
    /// The mode a plain launch configuration asks for: the TUI when the
    /// launch is interactive, a headless turn otherwise.
    pub fn for_config(config: &AgentLaunchConfig) -> Self {
        if config.output_config.non_interactive || !config.interactive {
            Self::Prompt { resume: None }
        } else {
            Self::Tui { resume: None }
        }
    }
}

/// Executor for Z.ai's ZCode CLI.
pub struct ZcodeAgent {
    binary_path: String,
}

impl ZcodeAgent {
    /// The binary named by `AH_ZCODE_BINARY`, else the preferred `zcode` on
    /// the user's bin directories and `PATH` ([`binary_resolver`]).
    pub fn new() -> Self {
        let resolved = binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Zcode);
        info!(
            binary = %resolved.path,
            source = ?resolved.source,
            "Using ZCode binary"
        );
        Self {
            binary_path: resolved.path,
        }
    }

    /// An executor for the binary at `path` (tests and pinned installs).
    pub fn with_binary(path: impl Into<String>) -> Self {
        Self {
            binary_path: path.into(),
        }
    }

    /// The file [`detect_version`](AgentExecutor::detect_version) would run:
    /// `binary_path` itself when it names a path, else its `PATH` match.
    fn probe_executable(&self) -> AgentResult<PathBuf> {
        let path = Path::new(&self.binary_path);
        if path.components().count() > 1 || path.is_absolute() {
            return Ok(path.to_path_buf());
        }
        which::which(path).map_err(|_| AgentError::AgentNotFound(self.binary_path.clone()))
    }

    /// Parse `zcode --version` output.
    ///
    /// The CLI prints its build version alone on a line (`run.ts`:
    /// `stdout.write(`${version}\n`)`), which the build takes from the
    /// monorepo's root `package.json` (`4.0.0`, or a pre-release such as
    /// `3.3.3-dev.1` from `build-zcode.mjs --version`). A leading `v` is
    /// accepted for the tag spelling. Anything else — another program's
    /// banner, an error — is rejected rather than mined for the first number
    /// in it, because the community `zcode-app-cli` package installs a
    /// `zcode` command too.
    pub fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        let bare = regex::Regex::new(r"^v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)$")
            .map_err(|e| AgentError::VersionDetectionFailed(format!("bad version regex: {e}")))?;
        let line = output.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
        if let Some(caps) = bare.captures(line) {
            return Ok(AgentVersion {
                version: caps[1].to_string(),
                commit: None,
                release_date: None,
            });
        }
        Err(AgentError::VersionDetectionFailed(format!(
            "not a ZCode version line: {output:?}"
        )))
    }

    /// The `provider_config.json` (schema version 1) that routes ZCode to
    /// `base_url` as one `api-key` provider speaking Anthropic Messages, and
    /// selects `model` on it.
    ///
    /// The shape follows `docs/usage/03-config.md` and the strict schemas in
    /// `packages/provider/src/config/provider-data-schema.ts`: an unknown key
    /// anywhere refuses the provider, so nothing else is written.
    pub fn provider_config_json(base_url: &str, api_key: &str, model: &str) -> serde_json::Value {
        serde_json::json!({
            "schemaVersion": 1,
            "config": {
                "providerConfigRules": {
                    "providerRules": [{
                        "providerId": AH_PROVIDER_ID,
                        "providerName": "Agent Harbor",
                        "config": {
                            "group": "standard-personal",
                            "access": { "type": "api-key", "apiKey": api_key },
                            "api": { "type": "anthropic-messages", "baseUrl": base_url },
                            "personalModelIds": [model]
                        }
                    }]
                },
                "modelConfigRules": {
                    "providerModelRules": [],
                    "manualProviderModelRules": []
                },
                "defaultModelSelection": {
                    "providerId": AH_PROVIDER_ID,
                    "modelId": model
                }
            }
        })
    }

    /// Translate Agent Harbor's MCP servers into ZCode's runtime config
    /// `mcp.servers` map (`docs/usage/07-mcp.md`, schema in
    /// `apps/zcode-cli/packages/adapters/src/config/schema.ts`): `stdio`
    /// (`command`, `args`, `env`), `http` and `sse` (`url`, `headers`), each
    /// `enabled`, with `timeoutMs` from the server's timeout in seconds.
    ///
    /// The entries are strict on ZCode's side, so only those keys are
    /// written. A server missing its command or URL is a configuration error
    /// rather than an entry ZCode would reject at startup.
    pub fn mcp_servers_json(servers: &[McpServerConfig]) -> AgentResult<serde_json::Value> {
        let mut map = serde_json::Map::new();
        for server in servers {
            let name = server.name.as_str();
            if name.trim().is_empty() {
                return Err(AgentError::ConfigurationError(
                    "MCP server with an empty name cannot be passed to ZCode".to_string(),
                ));
            }
            let mut entry = serde_json::Map::new();
            let string_map = |values: &Option<std::collections::HashMap<String, String>>| {
                let mut entries: Vec<(&String, &String)> =
                    values.iter().flat_map(|map| map.iter()).collect();
                entries.sort();
                entries
                    .into_iter()
                    .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                    .collect::<serde_json::Map<_, _>>()
            };
            match server.transport_type {
                McpTransportType::Stdio | McpTransportType::Local => {
                    let command =
                        server.command.as_deref().filter(|c| !c.trim().is_empty()).ok_or_else(
                            || {
                                AgentError::ConfigurationError(format!(
                                    "MCP server {name:?}: a stdio server needs a command"
                                ))
                            },
                        )?;
                    entry.insert("type".into(), "stdio".into());
                    entry.insert("command".into(), command.into());
                    if let Some(args) = &server.args {
                        entry.insert("args".into(), args.clone().into());
                    }
                    let env = string_map(&server.env);
                    if !env.is_empty() {
                        entry.insert("env".into(), env.into());
                    }
                }
                McpTransportType::Http | McpTransportType::Sse => {
                    let url = server.url.as_deref().filter(|u| !u.trim().is_empty()).ok_or_else(
                        || {
                            AgentError::ConfigurationError(format!(
                                "MCP server {name:?}: a remote server needs a url"
                            ))
                        },
                    )?;
                    let kind = if server.transport_type == McpTransportType::Sse {
                        "sse"
                    } else {
                        "http"
                    };
                    entry.insert("type".into(), kind.into());
                    entry.insert("url".into(), url.into());
                    let headers = string_map(&server.headers);
                    if !headers.is_empty() {
                        entry.insert("headers".into(), headers.into());
                    }
                }
            }
            entry.insert("enabled".into(), true.into());
            if let Some(seconds) = server.timeout {
                entry.insert(
                    "timeoutMs".into(),
                    serde_json::Value::from(seconds.saturating_mul(1000)),
                );
            }
            map.insert(name.to_string(), serde_json::Value::Object(entry));
        }
        Ok(serde_json::Value::Object(map))
    }

    /// Agent Harbor's hooks for a launch, as ZCode's `hooks.events` map
    /// (`docs/usage/09-hooks.md`; schema `packages/contracts/src/hooks`), or
    /// `None` when the launch asked for none.
    ///
    /// - `snapshot_cmd` runs after every `Bash`, `Write` and `Edit` call. ZCode
    ///   runs exactly one of `PostToolUse` and `PostToolUseFailure` per call,
    ///   and a failed `Bash` may still have changed files, so both events get
    ///   it.
    /// - `activity_cmd` reports the turn boundaries: `Stop` (awaiting input)
    ///   and `UserPromptSubmit` (resumed). ZCode has no `SubagentStop` event,
    ///   so sub-agent boundaries are not reported.
    ///
    /// Each is a shell `command` hook whose failure is ignored (`|| true`), as
    /// Claude Code's are (`claude::snapshot_hook_settings`).
    pub fn hook_events_json(
        activity_cmd: Option<&str>,
        snapshot_cmd: Option<&str>,
    ) -> Option<serde_json::Value> {
        let hook = |command: String, timeout_ms: u64| serde_json::json!({"type": "command", "command": command, "timeoutMs": timeout_ms});
        let mut events = serde_json::Map::new();
        if let Some(activity) = activity_cmd {
            for (event, state) in [("Stop", "awaiting-input"), ("UserPromptSubmit", "resumed")] {
                events.insert(
                    event.into(),
                    serde_json::json!([{
                        "hooks": [hook(format!("{activity} --activity {state} || true"), 10_000)]
                    }]),
                );
            }
        }
        if let Some(snapshot) = snapshot_cmd {
            // A `|`-separated list of names is matched exactly, not as a regex.
            let entry = serde_json::json!([{
                "matcher": "Bash|Write|Edit",
                "hooks": [hook(format!("{snapshot} || true"), 30_000)]
            }]);
            events.insert("PostToolUse".into(), entry.clone());
            events.insert("PostToolUseFailure".into(), entry);
        }
        (!events.is_empty()).then_some(serde_json::Value::Object(events))
    }

    /// The runtime config an isolated launch home gets: `existing` (a
    /// prepared or imported home keeps its own settings) with the launch's
    /// MCP servers merged into `mcp.servers` and `features.mcp` switched on
    /// when there are any, Agent Harbor's `hooks` (from [`Self::hook_events_json`])
    /// appended to each event's list with `hooks.enabled` switched on, and the
    /// UI locale pinned to English unless the home already chose one (the
    /// output matcher reads English text).
    ///
    /// Hooks in this user-scope file need no workspace trust; project hooks
    /// would (`zcode hooks trust`).
    pub fn runtime_config_json(
        existing: Option<serde_json::Value>,
        servers: &[McpServerConfig],
        hook_events: Option<serde_json::Value>,
    ) -> AgentResult<serde_json::Value> {
        let mut root = match existing {
            Some(serde_json::Value::Object(map)) => map,
            Some(other) => {
                return Err(AgentError::ConfigurationError(format!(
                    "{RUNTIME_CONFIG} in the launch home is not a JSON object: {other}"
                )));
            }
            None => serde_json::Map::new(),
        };
        // `ui.locale` (`auto | en-US | zh-CN`).
        object_member(&mut root, "ui").entry("locale").or_insert_with(|| "en-US".into());
        if !servers.is_empty() {
            let serde_json::Value::Object(entries) = Self::mcp_servers_json(servers)? else {
                unreachable!("mcp_servers_json always returns an object");
            };
            object_member(&mut root, "features").insert("mcp".into(), true.into());
            object_member(object_member(&mut root, "mcp"), "servers").extend(entries);
        }
        if let Some(serde_json::Value::Object(events)) = hook_events {
            let hooks = object_member(&mut root, "hooks");
            hooks.insert("enabled".into(), true.into());
            let configured = object_member(hooks, "events");
            for (event, entries) in events {
                let serde_json::Value::Array(entries) = entries else {
                    continue;
                };
                match configured.get_mut(&event) {
                    // The home's own hooks for the event stay, ours follow.
                    Some(serde_json::Value::Array(existing)) => existing.extend(entries),
                    _ => {
                        configured.insert(event, serde_json::Value::Array(entries));
                    }
                }
            }
        }
        Ok(serde_json::Value::Object(root))
    }

    /// The configured LLM endpoint, trimmed; `None` when the launch names none.
    fn base_url(config: &AgentLaunchConfig) -> Option<&str> {
        config.api_server.as_deref().map(str::trim).filter(|url| !url.is_empty())
    }

    /// The model the launch asked for, else Agent Harbor's GLM default. ZCode
    /// cannot run a provider without a selected model, so an endpoint launch
    /// always selects one; it is the only place this adapter picks a model.
    fn model(config: &AgentLaunchConfig) -> String {
        config
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("zai"))
    }

    /// A requested model (`--zcode-model` / `--model`) reaches ZCode only
    /// through the provider file the adapter writes for an endpoint: ZCode has
    /// no model flag, and the providers of the home it runs with otherwise
    /// (the caller's `~/.zcode`, or a home without a projected account until
    /// campaign M18) are not Agent Harbor's to rewrite. Such a launch still
    /// runs, on ZCode's own default model, and says so rather than dropping
    /// the request silently.
    fn warn_unapplied_model(config: &AgentLaunchConfig) {
        if let Some(model) = config.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            warn!(
                requested_model = %model,
                "ZCode selects its model only in its provider file, which Agent Harbor writes \
                 for an --llm-api endpoint; this launch has none, so ZCode runs its own default \
                 model"
            );
        }
    }

    /// Write `contents` to `path` with owner-only permissions (the provider
    /// file can hold an API key in plain text), creating its parent.
    async fn write_private(path: &Path, contents: &[u8]) -> AgentResult<()> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                AgentError::ConfigCreationFailed(format!("Failed to create {parent:?}: {e}"))
            })?;
        }
        tokio::fs::write(path, contents).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to write {path:?}: {e}"))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .await
                .map_err(|e| {
                    AgentError::ConfigCreationFailed(format!(
                        "Failed to restrict permissions of {path:?}: {e}"
                    ))
                })?;
        }
        Ok(())
    }

    /// Prepare the launch home: the endpoint's `provider_config.json` and the
    /// runtime config. Nothing is written into the caller's own home; an
    /// endpoint or MCP servers on such a launch are refused instead of being
    /// written into the operator's real `~/.zcode`.
    async fn prepare_home(config: &AgentLaunchConfig) -> AgentResult<()> {
        if !config.uses_isolated_home() {
            if Self::base_url(config).is_some() {
                return Err(AgentError::ConfigurationError(
                    "ZCode reads its model endpoint only from ~/.zcode/v2/provider_config.json, \
                     so a launch that uses your own home cannot be routed to an LLM endpoint; \
                     launch it with an isolated home"
                        .to_string(),
                ));
            }
            if !config.mcp_servers.is_empty() {
                return Err(AgentError::ConfigurationError(
                    "ZCode reads MCP servers only from ~/.zcode/cli/config.json, so a launch \
                     that uses your own home cannot add MCP servers; launch it with an \
                     isolated home"
                        .to_string(),
                ));
            }
            if config.snapshot_cmd.is_some() || config.activity_cmd.is_some() {
                // ZCode reads hooks only from its config files and has no
                // per-process settings flag; a hook written into the caller's
                // own ~/.zcode would fire in every later ZCode session on the
                // host. So none is installed.
                warn!(
                    "ZCode launch uses your own home: Agent Harbor's snapshot and activity \
                     hooks are not installed (ZCode reads hooks only from ~/.zcode); launch it \
                     with an isolated home for continuous snapshots"
                );
            }
            debug!("ZCode launch uses the caller's own home; ~/.zcode is left alone");
            Self::warn_unapplied_model(config);
            return Ok(());
        }
        let home = &config.home_dir;
        if Self::base_url(config).is_none() {
            Self::warn_unapplied_model(config);
        }
        if let Some(url) = Self::base_url(config) {
            let key = config
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .unwrap_or(PLACEHOLDER_API_KEY);
            let provider = Self::provider_config_json(url, key, &Self::model(config));
            Self::write_private(&home.join(PROVIDER_CONFIG), provider.to_string().as_bytes())
                .await?;
        }
        let runtime_path = home.join(RUNTIME_CONFIG);
        let existing = match tokio::fs::read(&runtime_path).await {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|e| {
                AgentError::ConfigurationError(format!("{runtime_path:?} is not valid JSON: {e}"))
            })?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(AgentError::ConfigCreationFailed(format!(
                    "Failed to read {runtime_path:?}: {e}"
                )));
            }
        };
        let activity = config.activity_cmd.as_deref().map(crate::snapshot::build_snapshot_command);
        let snapshot = config.snapshot_cmd.as_deref().map(crate::snapshot::build_snapshot_command);
        let hooks = Self::hook_events_json(activity.as_deref(), snapshot.as_deref());
        let runtime = Self::runtime_config_json(existing, &config.mcp_servers, hooks)?;
        Self::write_private(&runtime_path, runtime.to_string().as_bytes()).await
    }

    /// True when a launch never carries `name`: every `ZCODE_*` variable
    /// except [`KEPT_ZCODE_ENV`], and [`STRIPPED_ENV`]. Names are compared
    /// without regard to ASCII case, as Windows compares them.
    pub fn is_stripped_env(name: &str) -> bool {
        let is = |listed: &&str| listed.eq_ignore_ascii_case(name);
        let zcode = name
            .as_bytes()
            .get(..ZCODE_ENV_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(ZCODE_ENV_PREFIX));
        (zcode && !KEPT_ZCODE_ENV.iter().any(is)) || STRIPPED_ENV.iter().any(is)
    }

    /// The first `ZCODE_*` variable name in `bytes`, matched without regard
    /// to ASCII case anywhere in the file: in an assignment, a comment or a
    /// value alike. No line or key syntax is assumed, so no way of writing
    /// an assignment that the dotenv loader accepts can hide a name from it.
    fn first_zcode_name(bytes: &[u8]) -> Option<String> {
        let lower = bytes.to_ascii_lowercase();
        let start = lower
            .windows(ZCODE_ENV_PREFIX.len())
            .position(|window| window == ZCODE_ENV_PREFIX)?;
        let len = bytes[start..]
            .iter()
            .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
            .unwrap_or(bytes.len() - start);
        Some(String::from_utf8_lossy(&bytes[start..start + len]).into_owned())
    }

    /// The directory a launch runs in, used for everything that names it:
    /// the `.env` check, the child's cwd and `PWD`, `AH_AGENT_WORKING_DIR`
    /// and `--cwd`. It is absolute and lexically normalized (`.` dropped,
    /// `..` removing the component before it), which is how ZCode resolves
    /// `--cwd` (`resolveCliCwd`, `path.resolve` in
    /// `apps/zcode-cli/packages/cli/src/cwd.ts`; Node's rules:
    /// <https://nodejs.org/api/path.html#pathresolvepaths>). Being absolute,
    /// it resolves to itself whatever cwd ZCode resolves it against, so the
    /// directory checked is the directory ZCode starts in.
    fn launch_dir(working_dir: &Path) -> AgentResult<PathBuf> {
        let absolute = std::path::absolute(working_dir).map_err(|e| {
            AgentError::ConfigurationError(format!(
                "cannot resolve the working directory {working_dir:?}: {e}"
            ))
        })?;
        let mut normalized = PathBuf::new();
        for component in absolute.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    normalized.pop();
                }
                other => normalized.push(other),
            }
        }
        Ok(normalized)
    }

    /// The offset of the first byte that could start an assignment in a
    /// dotenv file: its first `=` or `:`. ZCode's loader (dotenv 17.4.2,
    /// `LINE` in `lib/main.js`) accepts an assignment only as `KEY=value` or
    /// `KEY: value`, so a file holding neither byte assigns nothing.
    /// Format: <https://github.com/motdotla/dotenv#what-rules-does-the-parsing-engine-follow>.
    fn first_assignment(bytes: &[u8]) -> Option<usize> {
        bytes.iter().position(|b| matches!(b, b'=' | b':'))
    }

    /// The name before the assignment byte at `at`, for the error message:
    /// the run of dotenv key characters (`[A-Za-z0-9_.-]`) just before it,
    /// spaces skipped, or the offset when there is none.
    fn assigned_name(bytes: &[u8], at: usize) -> String {
        let before = &bytes[..at];
        let end = before.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(0, |i| i + 1);
        let start = before[..end]
            .iter()
            .rposition(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')))
            .map_or(0, |i| i + 1);
        if start < end {
            String::from_utf8_lossy(&before[start..end]).into_owned()
        } else {
            format!("at byte {at}")
        }
    }

    /// The directories whose `.env` a launch in `working_dir` (a
    /// [`Self::launch_dir`]) may load: the ancestors of that path and of its
    /// canonical path (the process cwd ZCode's own code may fall back to).
    fn dotenv_dirs(working_dir: &Path) -> Vec<PathBuf> {
        let mut roots = vec![working_dir.to_path_buf()];
        if let Ok(canonical) = std::fs::canonicalize(working_dir) {
            roots.push(canonical);
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        for root in &roots {
            for dir in root.ancestors() {
                if !dirs.iter().any(|seen| seen == dir) {
                    dirs.push(dir.to_path_buf());
                }
            }
        }
        dirs
    }

    /// The bytes of the `.env` at `path`, or `None` when there is none to
    /// load (missing, or a directory, which ZCode skips too). Anything that
    /// is not a regular file is refused without being read, so a FIFO cannot
    /// stall the launch; a symlink is judged by what it points to. A file
    /// longer than [`DOTENV_MAX_BYTES`] is refused after reading one byte
    /// past the cap, never more.
    fn read_dotenv(path: &Path) -> Result<Option<Vec<u8>>, String> {
        use std::io::Read as _;
        let refuse = |why: String| {
            format!(
                "{path:?} {why}; ZCode loads it into the launch environment, so the launch is \
                 refused"
            )
        };
        let check = |meta: &std::fs::Metadata| -> Result<bool, String> {
            if meta.is_dir() {
                Ok(false)
            } else if !meta.is_file() {
                Err(refuse("is not a regular file".to_string()))
            } else {
                Ok(true)
            }
        };
        match std::fs::metadata(path) {
            Ok(meta) => {
                if !check(&meta)? {
                    return Ok(None);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(refuse(format!("cannot be inspected ({e})"))),
        }
        // Non-blocking, and re-checked on the open file, in case the path was
        // swapped for a FIFO or a device after the first look.
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let file = options.open(path).map_err(|e| refuse(format!("cannot be opened ({e})")))?;
        let meta = file.metadata().map_err(|e| refuse(format!("cannot be inspected ({e})")))?;
        if !check(&meta)? {
            return Ok(None);
        }
        // Reading stops one byte past the cap, so a file that grows after
        // the checks above is still bounded, and refused.
        let mut bytes = Vec::new();
        file.take(DOTENV_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| refuse(format!("cannot be read ({e})")))?;
        if bytes.len() as u64 > DOTENV_MAX_BYTES {
            return Err(refuse(format!("is larger than {DOTENV_MAX_BYTES} bytes")));
        }
        Ok(Some(bytes))
    }

    /// A ZCode process takes no variable from a `.env` file. Run
    /// in `working_dir` (absolute), it is refused unless `working_dir` is an
    /// existing directory (the walk below sees only directories that exist
    /// now), and when any `.env` from there
    /// up to the root assigns a variable or names a `ZCODE_*` variable, or
    /// is not a regular file, is larger than [`DOTENV_MAX_BYTES`] or cannot
    /// be read (fail closed). The error says which file and why.
    ///
    /// ZCode loads the nearest `.env` walking upward from its cwd and fills
    /// every variable its process does not have (`findDotenv` and
    /// `loadCliDotenv` in `apps/zcode-cli/packages/cli/src/env.ts`, dotenv
    /// `override: false`), so that file is part of the process environment:
    /// ZCode's own `ZCODE_*` settings, provider keys, and variables its
    /// runtime or the tools it spawns honour. Every ancestor is checked, not
    /// only the nearest, so removing one file never exposes the next. The
    /// allow-list of variables a `.env` may assign is empty: a file holding
    /// no `=` or `:` assigns nothing ([`Self::first_assignment`]) and is
    /// accepted. A `ZCODE_` name anywhere in the bytes (ASCII
    /// case-insensitive, in a comment or value too) is refused by name.
    /// Agent Harbor does not own the file, so it neither ignores nor
    /// rewrites it.
    pub(crate) fn refuse_dotenv_overrides(working_dir: &Path) -> Result<(), String> {
        match std::fs::metadata(working_dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "the working directory {working_dir:?} is not a directory; a ZCode launch \
                     runs in an existing directory"
                ));
            }
            Err(e) => {
                return Err(format!(
                    "the working directory {working_dir:?} does not resolve to an existing \
                     directory ({e}); a ZCode launch runs in an existing directory"
                ));
            }
        }
        for dir in Self::dotenv_dirs(working_dir) {
            let path = dir.join(".env");
            let Some(bytes) = Self::read_dotenv(&path)? else {
                continue;
            };
            if let Some(name) = Self::first_zcode_name(&bytes) {
                return Err(format!(
                    "{path:?} names {name}; a ZCode launch takes no ZCODE_* variable from a \
                     .env file; remove it from that file to launch ZCode here"
                ));
            }
            if let Some(at) = Self::first_assignment(&bytes) {
                return Err(format!(
                    "{path:?} assigns a variable ({}); a ZCode launch takes no variable from a \
                     .env file; remove the assignments (or the file) to launch ZCode here",
                    Self::assigned_name(&bytes, at)
                ));
            }
        }
        Ok(())
    }

    /// The environment every ZCode launch gets (see the module docs): the
    /// caller's environment and then the launch's own `env_vars`, each minus
    /// the stripped variables ([`Self::is_stripped_env`]).
    fn apply_env(cmd: &mut Command, config: &AgentLaunchConfig) {
        let home = &config.home_dir;
        for name in STRIPPED_ENV {
            cmd.env_remove(name);
        }
        for (name, _) in std::env::vars_os() {
            if Self::is_stripped_env(&name.to_string_lossy()) {
                cmd.env_remove(&name);
            }
        }
        for (name, _) in &config.env_vars {
            if Self::is_stripped_env(name) {
                cmd.env_remove(name);
            }
        }
        cmd.env("HOME", home);
        cmd.env("USERPROFILE", home);
        cmd.env("ZCODE_DATA_BASE_DIR", home);
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        ah_core::child_working_dir::set_tokio_child_working_dir(cmd, &config.working_dir);
        for (key, value) in &config.env_vars {
            // The data root is always the launch home set above.
            if Self::is_stripped_env(key) || key.eq_ignore_ascii_case("ZCODE_DATA_BASE_DIR") {
                debug!(variable = %key, "Not passing a ZCode credential/location override");
                continue;
            }
            cmd.env(key, value);
        }
    }

    /// `--output-format` for a headless turn (spec § Output Options Mapping).
    fn output_format(config: &AgentLaunchConfig) -> &'static str {
        match config.output_config.output_format {
            OutputFormat::Json => "json",
            OutputFormat::StreamJson => "stream-json",
            OutputFormat::Text | OutputFormat::BasicText => "text",
        }
    }

    /// Build the command for `mode` without spawning it.
    pub async fn prepare_launch_mode(
        &self,
        mut config: AgentLaunchConfig,
        mode: ZcodeLaunchMode,
    ) -> AgentResult<Command> {
        let prompt = config.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty());
        if matches!(mode, ZcodeLaunchMode::Tui { .. }) && prompt.is_some() {
            return Err(AgentError::ConfigurationError(
                "ZCode's TUI takes no initial prompt; run a headless turn with \
                 --non-interactive, or start the TUI without a prompt"
                    .to_string(),
            ));
        }
        // One path for the check and the launch.
        config.working_dir = Self::launch_dir(&config.working_dir)?;
        // Before anything is written into the launch home.
        let dir = config.working_dir.clone();
        tokio::task::spawn_blocking(move || Self::refuse_dotenv_overrides(&dir))
            .await
            .map_err(|e| AgentError::ConfigurationError(format!("the .env check failed: {e}")))?
            .map_err(AgentError::ConfigurationError)?;
        Self::prepare_home(&config).await?;

        let mut cmd = binary_resolver::agent_command(&self.binary_path);
        cmd.arg("--cwd").arg(&config.working_dir);
        match &mode {
            ZcodeLaunchMode::Tui { resume } => {
                // `yolo` is ZCode's no-approval mode; Agent Harbor asks for it
                // when it owns containment (its sandbox, or the operator's
                // explicit choice), as for every other agent.
                if config.unrestricted {
                    cmd.arg("--mode").arg("yolo");
                }
                if let Some(id) = resume {
                    cmd.arg("--resume").arg(id);
                }
            }
            ZcodeLaunchMode::Prompt { resume } => {
                let prompt = prompt.ok_or_else(|| {
                    AgentError::ConfigurationError(
                        "a headless ZCode turn needs a prompt (`zcode --prompt` refuses an \
                         empty one)"
                            .to_string(),
                    )
                })?;
                cmd.arg("--prompt").arg(prompt);
                // Headless turns default to `yolo` already; it is passed
                // explicitly so a build that changes the default cannot leave
                // the turn waiting for an approval no client can give.
                cmd.arg("--mode").arg("yolo");
                cmd.arg("--disallowed-tools").arg(HEADLESS_DISALLOWED_TOOLS.join(" "));
                cmd.arg("--output-format").arg(Self::output_format(&config));
                cmd.arg("--no-color");
                if let Some(id) = resume {
                    cmd.arg("--resume").arg(id);
                }
            }
        }
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);
        Self::apply_env(&mut cmd, &config);
        Ok(cmd)
    }

    /// Reject an archive member that is absolute, climbs out with `..`, or
    /// lies outside `.zcode/`, so an import can only ever restore ZCode state.
    fn archive_is_confined_to_zcode_root(archive: &Path) -> AgentResult<()> {
        let file = std::fs::File::open(archive).map_err(|e| {
            AgentError::SessionImportFailed(format!("Failed to open {archive:?}: {e}"))
        })?;
        let mut reader = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let entries = reader.entries().map_err(|e| {
            AgentError::SessionImportFailed(format!("Failed to read {archive:?}: {e}"))
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                AgentError::SessionImportFailed(format!("Failed to read {archive:?}: {e}"))
            })?;
            let path = entry
                .path()
                .map_err(|e| AgentError::SessionImportFailed(format!("Bad archive path: {e}")))?
                .into_owned();
            let confined = path.starts_with(ZCODE_ROOT)
                && path.components().all(|c| matches!(c, Component::Normal(_)));
            if !confined {
                return Err(AgentError::SessionImportFailed(format!(
                    "archive member {path:?} is outside {ZCODE_ROOT}/"
                )));
            }
        }
        Ok(())
    }
}

impl Default for ZcodeAgent {
    fn default() -> Self {
        Self::new()
    }
}

/// Name of the archive [`ZcodeAgent::export_session`] writes into the home.
const SESSION_ARCHIVE: &str = "zcode-session.tar.gz";

#[async_trait]
impl AgentExecutor for ZcodeAgent {
    fn name(&self) -> &'static str {
        "zcode"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        // Never start the ZCode desktop app: its launcher opens the GUI for
        // any argument (`crate::zcode_probe`). The executable is inspected
        // without running it, and only `--version` is ever passed.
        let executable = self.probe_executable()?;
        crate::zcode_probe::check_probe_target(&executable)
            .map_err(AgentError::VersionDetectionFailed)?;
        let output = binary_resolver::agent_command(&self.binary_path)
            .args(crate::zcode_probe::ZCODE_VERSION_PROBE_ARGS)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    AgentError::AgentNotFound(self.binary_path.clone())
                } else {
                    AgentError::VersionDetectionFailed(format!("`zcode --version` failed: {e}"))
                }
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let text = if stdout.trim().is_empty() {
            String::from_utf8_lossy(&output.stderr).into_owned()
        } else {
            stdout.into_owned()
        };
        Self::parse_version(&text)
    }

    async fn prepare_launch(&self, config: AgentLaunchConfig) -> AgentResult<Command> {
        let mode = ZcodeLaunchMode::for_config(&config);
        self.prepare_launch_mode(config, mode).await
    }

    async fn launch(&self, config: AgentLaunchConfig) -> AgentResult<Child> {
        let mut cmd = self.prepare_launch(config).await?;
        cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })
    }

    /// Refused: copying the operator's sealed login into another home is the
    /// credentials subsystem's decision (campaign M18), because the login is
    /// encrypted under the operator's own keyring and a refresh may rotate
    /// the token their session holds.
    async fn copy_credentials(&self, _src_home: &Path, _dst_home: &Path) -> AgentResult<()> {
        Err(AgentError::CredentialCopyFailed(
            "ZCode credentials are not copied between homes; route the launch to an LLM \
             endpoint or project an account with `ah credentials`"
                .to_string(),
        ))
    }

    /// ZCode reads no API key from the environment (the legacy
    /// `ZCODE_API_KEY` is ignored by the current config format), and the
    /// operator's provider file and sealed login are deliberately not read.
    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        Ok(None)
    }

    /// Archive `<home>/.zcode/` into `<home>/zcode-session.tar.gz`, with
    /// paths relative to the home, so [`Self::import_session`] restores it
    /// into another home as it was. The SQLite store is copied file by file;
    /// export a home only after its ZCode process has exited, so the WAL has
    /// been checkpointed.
    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let home = home_dir.to_path_buf();
        let archive = home.join(SESSION_ARCHIVE);
        let archive_out = archive.clone();
        tokio::task::spawn_blocking(move || -> AgentResult<()> {
            let root = home.join(ZCODE_ROOT);
            if !root.is_dir() {
                return Err(AgentError::SessionExportFailed(format!(
                    "No ZCode state under {home:?} ({ZCODE_ROOT})"
                )));
            }
            let file = std::fs::File::create(&archive_out).map_err(|e| {
                AgentError::SessionExportFailed(format!("Failed to create {archive_out:?}: {e}"))
            })?;
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::default(),
            ));
            builder.follow_symlinks(false);
            builder.append_dir_all(ZCODE_ROOT, &root).map_err(|e| {
                AgentError::SessionExportFailed(format!("Failed to archive {root:?}: {e}"))
            })?;
            builder.into_inner().and_then(|encoder| encoder.finish()).map_err(|e| {
                AgentError::SessionExportFailed(format!("Failed to finish archive: {e}"))
            })?;
            Ok(())
        })
        .await
        .map_err(|e| AgentError::SessionExportFailed(format!("Export task failed: {e}")))??;
        Ok(archive)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        let archive = session_archive.to_path_buf();
        tokio::task::spawn_blocking(move || Self::archive_is_confined_to_zcode_root(&archive))
            .await
            .map_err(|e| AgentError::SessionImportFailed(format!("Import check failed: {e}")))??;
        import_directory(session_archive, home_dir, home_dir).await
    }

    /// Normalize headless stdout.
    ///
    /// Measured with the 0.18.0 CLI (ZCode v4.0.0) against a local Anthropic
    /// Messages responder:
    ///
    /// - `--output-format json` prints one **pretty-printed** result object
    ///   (`sessionId`, `traceId`, `turnId`, `response`, `usage`,
    ///   `eventCount`, `projection`) on success, and nothing on stdout when
    ///   the turn fails (exit 1, the error on stderr).
    /// - `stream-json` prints one event per line: `session.*`,
    ///   `turn.started`, `model.streaming`, …, then `turn.completed` and a
    ///   final `type: "result"` record shaped like the json result; a failed
    ///   turn ends at `turn.failed` (its `payload.error` carries `message`
    ///   and `detail`) with no result record.
    /// - `text` prints the reply itself.
    ///
    /// Only the result (or the failure) is surfaced: the streamed events
    /// before it repeat its content.
    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
        if let Ok(record) = serde_json::from_str::<serde_json::Value>(output.trim()) {
            if record.is_object() {
                return Ok(Self::record_event(&record).into_iter().collect());
            }
        }
        let mut events = Vec::new();
        for line in output.lines().map(str::trim).filter(|line| !line.is_empty()) {
            match serde_json::from_str::<serde_json::Value>(line) {
                Ok(record) if record.is_object() => events.extend(Self::record_event(&record)),
                _ => events.push(AgentEvent::Output {
                    content: line.to_string(),
                }),
            }
        }
        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(ZCODE_ROOT)
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(ZCODE_ROOT).join("cli")
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }
}

impl ZcodeAgent {
    /// The event one headless record contributes, if any: a result's reply,
    /// or a `turn.failed` record's error (see [`AgentExecutor::parse_output`]).
    fn record_event(record: &serde_json::Value) -> Option<AgentEvent> {
        let kind = record.get("type").and_then(|v| v.as_str());
        if kind == Some("turn.failed") {
            let error = record.pointer("/payload/error");
            let text = |name: &str| {
                error
                    .and_then(|e| e.get(name))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            };
            let message = match (text("message"), text("underlyingErrorMessage")) {
                (Some(message), Some(cause)) if cause != message => format!("{message}: {cause}"),
                (Some(message), _) => message.to_string(),
                (None, Some(cause)) => cause.to_string(),
                (None, None) => "ZCode turn failed".to_string(),
            };
            return Some(AgentEvent::Error { message });
        }
        // The stream's final `result` record, or the bare json result
        // (which has no `type`).
        let is_result = kind == Some("result")
            || (kind.is_none()
                && record.get("sessionId").is_some()
                && record.get("response").is_some());
        if !is_result {
            return None;
        }
        let response = record.get("response").and_then(|v| v.as_str()).unwrap_or("");
        Some(AgentEvent::Output {
            content: response.to_string(),
        })
    }
}

/// Test helpers shared by the adapter's tests and the session writer's
/// (`crate::zcode_session`): a per-test log, a minimal Anthropic Messages
/// responder standing in for the model, the real binary's location, and a
/// headless launch configuration.
#[cfg(all(test, feature = "zcode"))]
pub(crate) mod test_support {
    use super::*;
    use ah_domain_types::AgentOutputConfig;
    use ah_domain_types::AgentUiStyle;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    /// A per-test log file holding the full output; a failure names it
    /// instead of printing it.
    pub(crate) struct TestLog {
        pub(crate) path: PathBuf,
    }

    impl TestLog {
        pub(crate) fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-agents-zcode-test-logs");
            std::fs::create_dir_all(&dir).expect("create the test log directory");
            let path = dir.join(format!("{test}-{}.log", std::process::id()));
            std::fs::write(&path, "").expect("create the test log");
            Self { path }
        }

        pub(crate) fn record(&self, section: &str, text: &str) {
            let mut file =
                std::fs::OpenOptions::new().append(true).open(&self.path).expect("open the log");
            let _ = writeln!(file, "── {section} ──\n{text}");
        }

        #[track_caller]
        pub(crate) fn check(&self, condition: bool, message: &str) {
            if !condition {
                self.fail(message);
            }
        }

        #[track_caller]
        pub(crate) fn fail(&self, message: &str) -> ! {
            self.record("FAILURE", message);
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            panic!(
                "{message} (full log: {}, {size} bytes)",
                self.path.display()
            );
        }
    }

    pub(crate) fn base_config(home: &Path, work: &Path) -> AgentLaunchConfig {
        AgentLaunchConfig::new(home)
            .working_dir(work)
            .copy_credentials(false)
            .unrestricted(true)
            .interactive(false)
            .output_config(AgentOutputConfig {
                output_format: OutputFormat::StreamJson,
                agent_ui_style: AgentUiStyle::Native,
                non_interactive: true,
            })
    }

    /// A minimal Anthropic Messages server: every POST is recorded (path and
    /// body) and answered with one SSE text block, "hello from zcode test".
    pub(crate) struct AnthropicSseResponder {
        pub(crate) url: String,
        pub(crate) requests: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }

    impl AnthropicSseResponder {
        pub(crate) fn start() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = requests.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let seen = seen.clone();
                    std::thread::spawn(move || Self::serve(stream, &seen));
                }
            });
            Self { url, requests }
        }

        fn serve(stream: std::net::TcpStream, seen: &std::sync::Mutex<Vec<(String, String)>>) {
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                return;
            }
            let path = request_line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut length = 0usize;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            seen.lock().unwrap().push((path, String::from_utf8_lossy(&body).into_owned()));
            let event =
                |name: &str, data: serde_json::Value| format!("event: {name}\ndata: {data}\n\n");
            let mut sse = String::new();
            sse += &event(
                "message_start",
                serde_json::json!({"type":"message_start","message":{"id":"msg_t","type":"message","role":"assistant","model":"glm-5.3","content":[],"stop_reason":null,"usage":{"input_tokens":1,"output_tokens":0}}}),
            );
            sse += &event(
                "content_block_start",
                serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            );
            sse += &event(
                "content_block_delta",
                serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello from zcode test"}}),
            );
            sse += &event(
                "content_block_stop",
                serde_json::json!({"type":"content_block_stop","index":0}),
            );
            sse += &event(
                "message_delta",
                serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
            );
            sse += &event("message_stop", serde_json::json!({"type":"message_stop"}));
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                sse.len()
            );
        }
    }

    /// The real `zcode` and whether the operator pinned it: `AH_ZCODE_BINARY`
    /// when set (pinned), otherwise the first `zcode` on `PATH`.
    pub(crate) fn zcode_binary() -> Option<(PathBuf, bool)> {
        match std::env::var_os(ZCODE_BINARY_OVERRIDE_ENV) {
            Some(pinned) if !pinned.is_empty() => Some((pinned.into(), true)),
            _ => which::which(ZCODE_BINARY).ok().map(|found| (found, false)),
        }
    }
}

/// Unit and real-binary tests.
///
/// Mocks: the real-binary test answers ZCode's model request with
/// [`test_support::AnthropicSseResponder`], a minimal in-test Anthropic Messages
/// server that replies with one fixed text block — it stands in for the LLM
/// API proxy, which the M2 scenario tests use instead. The output fixtures
/// below are trimmed copies of what the 0.18.0 CLI (ZCode v4.0.0) printed
/// against that responder. When no binary is available (`AH_ZCODE_BINARY`
/// unset and no `zcode` on `PATH`) the real-binary test records a tracked
/// skip (`ci_skip_tracker`) with the reason. Every run uses a throwaway
/// HOME; no real credential file is read and no key is printed.
#[cfg(all(test, feature = "zcode"))]
mod tests {
    use super::test_support::*;
    use super::*;
    use ah_domain_types::{AgentOutputConfig, AgentUiStyle};
    use std::collections::HashMap;
    use std::time::Duration;

    fn tui_config(home: &Path, work: &Path) -> AgentLaunchConfig {
        base_config(home, work).interactive(true).output_config(AgentOutputConfig {
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            non_interactive: false,
        })
    }

    /// A stdio MCP server entry with only the fields a test sets.
    fn stdio_server(name: &str, command: &str, args: Vec<String>) -> McpServerConfig {
        McpServerConfig {
            name: name.to_string(),
            transport_type: McpTransportType::Stdio,
            command: Some(command.to_string()),
            args: Some(args),
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }
    }

    fn args(cmd: &Command) -> Vec<String> {
        cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    /// The variables the command sets (`Some`) or removes (`None`).
    fn envs(cmd: &Command) -> HashMap<String, Option<String>> {
        cmd.as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }

    fn value_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
        argv.iter()
            .position(|a| a == flag)
            .and_then(|i| argv.get(i + 1))
            .map(String::as_str)
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).expect("read json")).expect("parse json")
    }

    #[test]
    fn test_zcode_parse_version() {
        let log = TestLog::new("test_zcode_parse_version");
        // What `zcode --version` prints for the v4.0.0 tag's CLI build.
        let parsed = ZcodeAgent::parse_version("0.18.0\n").expect("bare CLI version");
        log.check(parsed.version == "0.18.0", "the CLI version is kept");
        log.check(parsed.commit.is_none(), "no build label");
        for (input, want) in [
            ("4.0.0", "4.0.0"),
            ("v3.18.2\n", "3.18.2"),
            ("  3.3.3-dev.1  \n", "3.3.3-dev.1"),
        ] {
            let got = ZcodeAgent::parse_version(input).expect(input).version;
            log.check(got == want, &format!("{input:?} -> {got}, want {want}"));
        }
        for refused in [
            "",
            "zcode-app-cli 1.2.3",
            "error: no such command",
            "v4",
            "4.0",
        ] {
            log.check(
                ZcodeAgent::parse_version(refused).is_err(),
                &format!("{refused:?} must not parse as a ZCode version"),
            );
        }
    }

    #[test]
    fn test_zcode_credential_paths() {
        let log = TestLog::new("test_zcode_credential_paths");
        let agent = ZcodeAgent::with_binary("zcode");
        let paths = agent.credential_paths();
        log.check(
            paths
                == vec![
                    PathBuf::from(".zcode/v2/credentials.json"),
                    PathBuf::from(".zcode/v2/provider_config.json"),
                ],
            &format!("credential paths: {paths:?}"),
        );
        log.check(
            paths.iter().all(|p| p.is_relative()),
            "paths are home-relative",
        );
        let home = Path::new("/h");
        log.check(agent.config_dir(home) == home.join(".zcode"), "config dir");
        log.check(
            agent.state_dir(home) == home.join(".zcode/cli"),
            "state dir",
        );
        log.check(agent.name() == "zcode", "adapter name");
    }

    /// The resolver's literal spelling and the adapter's constants agree.
    #[test]
    fn zcode_binary_resolution_matches_the_adapter_constants() {
        let log = TestLog::new("zcode_binary_resolution_matches_the_adapter_constants");
        let resolution = binary_resolver::launch_resolution(ah_domain_types::AgentSoftware::Zcode)
            .expect("zcode launches from a local executable");
        log.check(resolution.binary == ZCODE_BINARY, "binary name");
        log.check(
            resolution.override_env_var == ZCODE_BINARY_OVERRIDE_ENV,
            "override variable",
        );
    }

    #[tokio::test]
    async fn zcode_headless_launch_routes_to_the_endpoint() {
        let log = TestLog::new("zcode_headless_launch_routes_to_the_endpoint");
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        let agent = ZcodeAgent::with_binary("/opt/zcode/bin/zcode");
        let mut config = base_config(home.path(), work.path())
            .prompt("fix the test")
            .api_server("http://127.0.0.1:4141")
            .api_key("sk-test-not-real")
            .model("glm-5-turbo")
            .passthrough_args(vec!["--locale".to_string(), "en-US".to_string()]);
        config.env_vars = vec![
            ("ZCODE_CREDENTIAL_SECRET".to_string(), "leak".to_string()),
            ("KEEP_ME".to_string(), "1".to_string()),
        ];
        let cmd = agent.prepare_launch(config).await.expect("prepare a headless launch");
        let argv = args(&cmd);
        log.record("argv", &format!("{argv:?}"));
        log.check(
            value_after(&argv, "--prompt") == Some("fix the test"),
            "the prompt rides on --prompt",
        );
        log.check(value_after(&argv, "--mode") == Some("yolo"), "yolo mode");
        log.check(
            value_after(&argv, "--output-format") == Some("stream-json"),
            "the output format maps through",
        );
        log.check(
            value_after(&argv, "--disallowed-tools")
                == Some("AskUserQuestion EnterPlanMode ExitPlanMode"),
            "question tools are removed from a headless turn",
        );
        log.check(argv.contains(&"--no-color".to_string()), "--no-color");
        log.check(
            value_after(&argv, "--cwd") == Some(work.path().to_str().unwrap()),
            "--cwd is the working directory",
        );
        log.check(
            argv.ends_with(&["--locale".to_string(), "en-US".to_string()]),
            "passthrough arguments come last",
        );
        log.check(
            !argv.contains(&"--model".to_string()),
            "ZCode has no --model flag",
        );

        let env = envs(&cmd);
        let home_str = home.path().to_string_lossy().into_owned();
        for var in ["HOME", "USERPROFILE", "ZCODE_DATA_BASE_DIR"] {
            log.check(
                env.get(var) == Some(&Some(home_str.clone())),
                &format!("{var} is the launch home"),
            );
        }
        for var in STRIPPED_ENV {
            log.check(env.get(*var) == Some(&None), &format!("{var} is removed"));
        }
        log.check(
            env.get("KEEP_ME") == Some(&Some("1".to_string())),
            "launch env passes",
        );

        let provider_path = home.path().join(PROVIDER_CONFIG);
        let provider = read_json(&provider_path);
        log.record("provider_config.json", &provider.to_string());
        log.check(
            provider
                == ZcodeAgent::provider_config_json(
                    "http://127.0.0.1:4141",
                    "sk-test-not-real",
                    "glm-5-turbo",
                ),
            "the provider file routes to the endpoint with the key and model",
        );
        log.check(
            provider.pointer("/config/defaultModelSelection/providerId")
                == Some(&serde_json::json!(AH_PROVIDER_ID)),
            "the AH provider is the default",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&provider_path).unwrap().permissions().mode() & 0o777;
            log.check(mode == 0o600, &format!("provider file mode {mode:o}"));
        }
        let runtime = read_json(&home.path().join(RUNTIME_CONFIG));
        log.check(
            runtime.pointer("/ui/locale") == Some(&serde_json::json!("en-US")),
            "the UI locale is pinned to English",
        );
        log.check(
            runtime.get("mcp").is_none(),
            "no MCP section without servers",
        );
    }

    /// An endpoint launch without a key or model still writes a provider
    /// ZCode accepts: a placeholder key and Agent Harbor's GLM default.
    #[tokio::test]
    async fn zcode_endpoint_without_key_or_model_uses_placeholder_and_default() {
        let log = TestLog::new("zcode_endpoint_without_key_or_model_uses_placeholder_and_default");
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        let config = base_config(home.path(), work.path())
            .prompt("hi")
            .api_server("  http://127.0.0.1:9/  ");
        ZcodeAgent::with_binary("zcode").prepare_launch(config).await.expect("prepare");
        let provider = read_json(&home.path().join(PROVIDER_CONFIG));
        let rule = provider.pointer("/config/providerConfigRules/providerRules/0/config").unwrap();
        log.check(
            rule.pointer("/access/apiKey") == Some(&serde_json::json!(PLACEHOLDER_API_KEY)),
            "placeholder key",
        );
        log.check(
            rule.pointer("/api/baseUrl") == Some(&serde_json::json!("http://127.0.0.1:9/")),
            "the endpoint is trimmed",
        );
        log.check(
            provider.pointer("/config/defaultModelSelection/modelId")
                == Some(&serde_json::json!(
                    ah_domain_types::model_defaults::provider_model("zai")
                )),
            "AH's GLM default model",
        );
    }

    #[tokio::test]
    async fn zcode_tui_launch_refuses_a_prompt_and_resumes_by_id() {
        let log = TestLog::new("zcode_tui_launch_refuses_a_prompt_and_resumes_by_id");
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        let agent = ZcodeAgent::with_binary("zcode");

        let refused = agent
            .prepare_launch(tui_config(home.path(), work.path()).prompt("hello"))
            .await
            .err()
            .unwrap_or_else(|| log.fail("an interactive launch with a prompt must be refused"));
        log.check(
            refused.to_string().contains("takes no initial prompt"),
            &format!("refusal names the cause: {refused}"),
        );
        log.check(
            !home.path().join(RUNTIME_CONFIG).exists(),
            "a refused launch writes nothing",
        );

        let cmd = agent
            .prepare_launch_mode(
                tui_config(home.path(), work.path()),
                ZcodeLaunchMode::Tui {
                    resume: Some("sess_abc".to_string()),
                },
            )
            .await
            .expect("prepare the TUI");
        let argv = args(&cmd);
        log.record("argv", &format!("{argv:?}"));
        log.check(
            !argv.contains(&"--prompt".to_string()),
            "the TUI gets no --prompt",
        );
        log.check(
            value_after(&argv, "--resume") == Some("sess_abc"),
            "resume by id",
        );
        log.check(
            value_after(&argv, "--mode") == Some("yolo"),
            "unrestricted -> yolo",
        );
        log.check(
            !argv.contains(&"--output-format".to_string()),
            "no headless flags",
        );

        let restricted = agent
            .prepare_launch(tui_config(home.path(), work.path()).unrestricted(false))
            .await
            .expect("prepare a restricted TUI");
        log.check(
            !args(&restricted).contains(&"--mode".to_string()),
            "a restricted TUI keeps ZCode's own approvals",
        );

        let headless_resume = agent
            .prepare_launch_mode(
                base_config(home.path(), work.path()).prompt("continue"),
                ZcodeLaunchMode::Prompt {
                    resume: Some("sess_abc".to_string()),
                },
            )
            .await
            .expect("prepare a headless resume");
        log.check(
            value_after(&args(&headless_resume), "--resume") == Some("sess_abc"),
            "a headless turn resumes by id",
        );

        let empty = agent.prepare_launch(base_config(home.path(), work.path())).await;
        log.check(
            empty.is_err(),
            "a headless turn without a prompt is refused",
        );
    }

    /// Prepares a headless launch in `work` with an endpoint, so a launch
    /// that goes ahead writes the provider file into `home`.
    async fn prepare_in(home: &Path, work: &Path) -> AgentResult<Command> {
        ZcodeAgent::with_binary("zcode")
            .prepare_launch(base_config(home, work).prompt("hi").api_server("http://127.0.0.1:9"))
            .await
    }

    /// Runs each `(place, contents, expected)` case: the `.env` is written in
    /// the working directory (`cwd`) or its parent (`parent`); `expected` is
    /// a text the refusal must contain (compared without regard to ASCII
    /// case), or `None` for a launch that must go ahead. Every case runs, so
    /// a failure lists each case that got through.
    async fn run_dotenv_cases(log: &TestLog, cases: &[(&str, &str, Option<&str>)]) {
        let mut failures = Vec::new();
        for (i, (place, contents, expected)) in cases.iter().enumerate() {
            let root = crate::test_support::tempdir_outside_home();
            let work = root.path().join("repo");
            std::fs::create_dir_all(&work).unwrap();
            let home = crate::test_support::tempdir_outside_home();
            let env_dir = if *place == "cwd" {
                work.clone()
            } else {
                root.path().to_path_buf()
            };
            std::fs::write(env_dir.join(".env"), contents).unwrap();
            let result = prepare_in(home.path(), &work).await;
            let outcome = match &result {
                Ok(_) => "launched".to_string(),
                Err(e) => e.to_string(),
            };
            log.record(
                &format!("case {i} ({place})"),
                &format!("{contents:?} -> {outcome}"),
            );
            match (expected, &result) {
                (Some(text), Err(AgentError::ConfigurationError(message))) => {
                    if !message.to_ascii_lowercase().contains(&text.to_ascii_lowercase()) {
                        failures.push(format!(
                            "case {i}: refused without naming {text}: {message}"
                        ));
                    }
                }
                (Some(_), _) => failures.push(format!("case {i}: a {place} .env was not refused")),
                (None, Ok(_)) => {}
                (None, Err(e)) => failures.push(format!("case {i}: refused: {e}")),
            }
            if expected.is_some() && home.path().join(PROVIDER_CONFIG).exists() {
                failures.push(format!("case {i}: the launch home was written"));
            }
        }
        log.check(failures.is_empty(), &failures.join("; "));
    }

    /// A ZCode launch is refused, naming the variable, when any
    /// `.env` from its working directory up to the root names a `ZCODE_*`
    /// variable, however the assignment is written and even in a comment;
    /// nothing is written into the launch home.
    ///
    /// No mock: real `.env` files in a real directory tree; the command is
    /// prepared, not spawned, because the refusal happens before any spawn.
    /// The spellings are ones the dotenv 17.4.2 parser ZCode 0.18.0 uses
    /// accepts as an assignment of the named key (its `LINE` expression:
    /// `\s` there matches U+FEFF, U+2028, U+2029 and a newline before `=`).
    ///
    /// Falsifying mutations (each turns this test red; the refusal must name
    /// the variable, so the any-assignment rule, which also refuses every
    /// case that assigns, does not hide them):
    /// - The `.env` check is skipped → every case launches.
    /// - Only `<cwd>/.env` is read, not its ancestors → the parent cases.
    /// - The name is matched case-sensitively (`ZCODE_` only) → the
    ///   lower-case `zcode_api_key` case is refused naming `FOO` instead.
    /// - The name is matched only at a line start → the cases whose name
    ///   follows `FOO=1` and a `\r`, U+2028 or U+2029 separator are refused
    ///   naming `FOO`.
    /// - The match is limited to the names the launch strips → the comment
    ///   naming `ZCODE_HTTP_PROXY` (which assigns nothing) launches.
    #[tokio::test]
    async fn zcode_dotenv_naming_a_zcode_variable_refuses_the_launch() {
        let log = TestLog::new("zcode_dotenv_naming_a_zcode_variable_refuses_the_launch");
        run_dotenv_cases(
            &log,
            &[
                (
                    "cwd",
                    "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE=/elsewhere/provider.json\n",
                    Some("ZCODE_PERSONAL_PROVIDER_CONFIG_FILE"),
                ),
                (
                    "parent",
                    "# repo defaults\nZCODE_SESSION_DB_PATH=/tmp/elsewhere.sqlite\n",
                    Some("ZCODE_SESSION_DB_PATH"),
                ),
                (
                    "cwd",
                    "  export ZCODE_CREDENTIALS_FILE = /elsewhere/creds.json\n",
                    Some("ZCODE_CREDENTIALS_FILE"),
                ),
                (
                    "parent",
                    "ZCODE_BASE_URL='https://elsewhere.example'\n",
                    Some("ZCODE_BASE_URL"),
                ),
                (
                    "parent",
                    "FOO=1\rzcode_api_key=sk-elsewhere\r",
                    Some("zcode_api_key"),
                ),
                (
                    "cwd",
                    "\u{FEFF}ZCODE_STORAGE_DIR=/elsewhere\n",
                    Some("ZCODE_STORAGE_DIR"),
                ),
                (
                    "cwd",
                    "FOO=1\u{2028}ZCODE_BASE_URL=https://elsewhere.example\n",
                    Some("ZCODE_BASE_URL"),
                ),
                (
                    "parent",
                    "FOO=1\u{2029}ZCODE_CREDENTIALS_FILE=/elsewhere/c.json\n",
                    Some("ZCODE_CREDENTIALS_FILE"),
                ),
                (
                    "cwd",
                    "ZCODE_SESSION_DB_PATH\n=/elsewhere.sqlite\n",
                    Some("ZCODE_SESSION_DB_PATH"),
                ),
                (
                    "cwd",
                    "ZCODE_HTTP_PROXY=http://elsewhere.example:3128\n",
                    Some("ZCODE_HTTP_PROXY"),
                ),
                (
                    "parent",
                    "ZCODE_AGENT_CA_CERT=/elsewhere/ca.pem\n",
                    Some("ZCODE_AGENT_CA_CERT"),
                ),
                (
                    "cwd",
                    "ZCODE_BFS_BINARY=/elsewhere/bfs\n",
                    Some("ZCODE_BFS_BINARY"),
                ),
                (
                    "cwd",
                    "ZCODE_GIT_BINARY=/elsewhere/git\n",
                    Some("ZCODE_GIT_BINARY"),
                ),
                (
                    "parent",
                    "ZCODE_LARK_CLI_BINARY=/elsewhere/lark\n",
                    Some("ZCODE_LARK_CLI_BINARY"),
                ),
                (
                    "cwd",
                    "ZCODE_RG_BINARY=/elsewhere/rg\n",
                    Some("ZCODE_RG_BINARY"),
                ),
                (
                    "cwd",
                    "ZCODE_UGREP_BINARY=/elsewhere/ugrep\n",
                    Some("ZCODE_UGREP_BINARY"),
                ),
                (
                    "cwd",
                    "ZCODE_BUILTIN_PROVIDER_CONFIG_FILE=/elsewhere/p.json\n",
                    Some("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE"),
                ),
                (
                    "cwd",
                    "# ZCODE_API_KEY is set elsewhere\n",
                    Some("ZCODE_API_KEY"),
                ),
                (
                    "parent",
                    "# ZCODE_HTTP_PROXY is set by the operator\n",
                    Some("ZCODE_HTTP_PROXY"),
                ),
                // Negative control: comments and blank lines only.
                ("cwd", "# local settings live elsewhere\n\n   \n", None),
            ],
        )
        .await;
    }

    /// The list of variables a `.env` may assign is empty. A launch
    /// is refused when any `.env` from its working directory up to the root
    /// assigns any variable, whatever its name: provider keys, the loader
    /// and interpreter variables ZCode's tool subprocesses inherit, TLS and
    /// proxy settings, an ordinary application variable. A `.env` holding
    /// only comments and blank lines, or nothing, launches.
    ///
    /// No mock: real `.env` files; the command is prepared, not spawned.
    /// The values are inert canaries under `/elsewhere`.
    ///
    /// Falsifying mutations (each turns this test red):
    /// - The any-assignment rule is dropped, leaving only the `ZCODE_` name
    ///   rule (a deny-list) → every case launches.
    /// - Only `=` counts as an assignment → the `KEY: value` case launches.
    #[tokio::test]
    async fn zcode_dotenv_assigning_any_variable_refuses_the_launch() {
        let log = TestLog::new("zcode_dotenv_assigning_any_variable_refuses_the_launch");
        run_dotenv_cases(
            &log,
            &[
                ("cwd", "ZAI_API_KEY=sk-elsewhere\n", Some("ZAI_API_KEY")),
                (
                    "parent",
                    "BIGMODEL_API_KEY=sk-elsewhere\n",
                    Some("BIGMODEL_API_KEY"),
                ),
                (
                    "cwd",
                    "GLM_BINARY_PATH=/elsewhere/glm\n",
                    Some("GLM_BINARY_PATH"),
                ),
                (
                    "cwd",
                    "LD_PRELOAD=/elsewhere/canary.so\n",
                    Some("LD_PRELOAD"),
                ),
                (
                    "parent",
                    "NODE_OPTIONS=--require /elsewhere/canary.js\n",
                    Some("NODE_OPTIONS"),
                ),
                ("cwd", "BASH_ENV=/elsewhere/canary.sh\n", Some("BASH_ENV")),
                (
                    "cwd",
                    "GIT_SSH_COMMAND=/elsewhere/canary\n",
                    Some("GIT_SSH_COMMAND"),
                ),
                (
                    "cwd",
                    "NODE_TLS_REJECT_UNAUTHORIZED=0\n",
                    Some("NODE_TLS_REJECT_UNAUTHORIZED"),
                ),
                (
                    "parent",
                    "HTTPS_PROXY=http://elsewhere.example:3128\n",
                    Some("HTTPS_PROXY"),
                ),
                (
                    "cwd",
                    "DATABASE_URL=postgres://db.example/app\n",
                    Some("DATABASE_URL"),
                ),
                ("cwd", "FOO: bar\n", Some("FOO")),
                ("cwd", "export FOO=1\n", Some("FOO")),
                ("cwd", "\u{FEFF}FOO=1\n", Some("FOO")),
                ("parent", "FOO\n=1\n", Some("FOO")),
                // Negative controls: nothing assigned.
                ("cwd", "# settings live elsewhere\n\n", None),
                ("cwd", "", None),
                ("parent", "  \n\t\n", None),
            ],
        )
        .await;
    }

    /// The launch uses one directory for the `.env` check, the
    /// child's working directory, `PWD`, `AH_AGENT_WORKING_DIR` and `--cwd`:
    /// the working directory made absolute and lexically normalized, as ZCode
    /// resolves `--cwd` (`path.resolve` against its own cwd). So a relative
    /// working directory is not resolved a second time from inside itself,
    /// and a `..` after a symlink is checked where ZCode starts, not where
    /// the kernel would lead.
    ///
    /// No mock: a real tree and symlink, the process's real current
    /// directory (nextest runs each test in its own process).
    ///
    /// Falsifying mutations (each turns this test red):
    /// - The launch passes the working directory as given → `--cwd` and the
    ///   child's cwd are the relative `sub`, which ZCode resolves to
    ///   `sub/sub`.
    /// - `..` is kept (absolute, not normalized) → the `.env` ZCode loads
    ///   in `b` is never checked, and the launch goes ahead.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(cwd)]
    async fn zcode_launch_starts_zcode_in_the_directory_it_checks() {
        let log = TestLog::new("zcode_launch_starts_zcode_in_the_directory_it_checks");
        let tmp = crate::test_support::tempdir_outside_home();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let before = std::env::current_dir().unwrap();

        // Relative: `sub`, from `root`.
        std::fs::create_dir_all(root.join("sub/sub")).unwrap();
        std::env::set_current_dir(&root).unwrap();
        let home = crate::test_support::tempdir_outside_home();
        let relative = prepare_in(home.path(), Path::new("sub")).await;
        std::env::set_current_dir(&before).unwrap();
        let expected = root.join("sub");
        match &relative {
            Ok(cmd) => {
                let argv = args(cmd);
                let env = envs(cmd);
                let want = expected.to_str().unwrap();
                log.record("relative argv", &format!("{argv:?}"));
                log.check(
                    value_after(&argv, "--cwd") == Some(want),
                    "--cwd is the absolute dir",
                );
                log.check(
                    cmd.as_std().get_current_dir() == Some(expected.as_path()),
                    "the child's cwd is the absolute dir",
                );
                log.check(
                    env.get("PWD") == Some(&Some(want.to_string())),
                    "PWD is the dir",
                );
                log.check(
                    env.get("AH_AGENT_WORKING_DIR") == Some(&Some(want.to_string())),
                    "AH_AGENT_WORKING_DIR is the dir",
                );
            }
            Err(e) => log.fail(&format!("the relative launch was refused: {e}")),
        }

        // `..` after a symlink: ZCode resolves `link/../b` to `root/b`; the
        // kernel would reach `root/deep/b`. Only `root/b` holds a `.env`.
        std::fs::create_dir_all(root.join("deep/x")).unwrap();
        std::fs::create_dir_all(root.join("deep/b")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::os::unix::fs::symlink(root.join("deep/x"), root.join("link")).unwrap();
        std::fs::write(root.join("b/.env"), "FOO=1\n").unwrap();
        let home = crate::test_support::tempdir_outside_home();
        let dotted = prepare_in(home.path(), &root.join("link/../b")).await;
        log.record(
            "dotted",
            &format!("{:?}", dotted.as_ref().map(|_| "launched")),
        );
        let named = format!("{:?}", root.join("b/.env"));
        log.check(
            matches!(&dotted, Err(AgentError::ConfigurationError(m)) if m.contains(&named)),
            "the .env in the directory ZCode starts in is checked",
        );
    }

    /// A `.env` that is not a regular file of at most 1 MiB is
    /// refused without being read to its end, so neither a FIFO (which would
    /// block the read) nor a device (which would feed it without end) can
    /// stall or exhaust the launch; a symlink counts as what it points to.
    /// A directory named `.env` is skipped, as ZCode skips it.
    ///
    /// No mock: a real FIFO, real `/dev/null` and `/dev/zero` behind a
    /// symlink, and a real oversized file. Each launch runs under a timeout;
    /// a FIFO read that blocks is released by opening the write end.
    ///
    /// Falsifying mutations (each turns this test red):
    /// - The regular-file check is dropped → the `/dev/null` and FIFO cases
    ///   launch.
    /// - The size cap is dropped → the oversized case launches, and the
    ///   `/dev/zero` case would read until memory runs out.
    /// - A directory is refused like a device → the directory case fails.
    #[cfg(unix)]
    #[tokio::test]
    async fn zcode_dotenv_that_is_not_a_small_regular_file_is_refused() {
        let log = TestLog::new("zcode_dotenv_that_is_not_a_small_regular_file_is_refused");
        let mut failures = Vec::new();
        // (case name, refused?)
        for (name, refused) in [
            ("oversized", true),
            ("dev-null", true),
            ("fifo", true),
            ("directory", false),
            ("dev-zero", true),
        ] {
            let work = crate::test_support::tempdir_outside_home();
            let home = crate::test_support::tempdir_outside_home();
            let env = work.path().join(".env");
            match name {
                // One byte over the 1 MiB cap, and no ZCODE_ name in it.
                "oversized" => std::fs::write(&env, vec![b'#'; 1024 * 1024 + 1]).unwrap(),
                "dev-null" => std::os::unix::fs::symlink("/dev/null", &env).unwrap(),
                "dev-zero" => std::os::unix::fs::symlink("/dev/zero", &env).unwrap(),
                "directory" => std::fs::create_dir(&env).unwrap(),
                "fifo" => {
                    let c = std::ffi::CString::new(env.as_os_str().as_encoded_bytes()).unwrap();
                    // SAFETY: `c` is a valid NUL-terminated path.
                    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
                }
                _ => unreachable!(),
            }
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                prepare_in(home.path(), work.path()),
            )
            .await;
            if result.is_err() && name == "fifo" {
                // Unblock a reader stuck on the FIFO so the runtime can stop.
                let _writer =
                    std::fs::OpenOptions::new().write(true).open(&env).expect("open FIFO writer");
            }
            log.record(
                &format!("case {name}"),
                &format!(
                    "{:?}",
                    result.as_ref().map(|r| r.as_ref().map(|_| "launched"))
                ),
            );
            let Ok(result) = result else {
                failures.push(format!(
                    "case {name}: the launch did not finish within 10 s"
                ));
                continue;
            };
            if refused {
                if !matches!(result, Err(AgentError::ConfigurationError(_))) {
                    failures.push(format!("case {name}: the .env was not refused"));
                }
                if home.path().join(PROVIDER_CONFIG).exists() {
                    failures.push(format!("case {name}: the launch home was written"));
                }
            } else if result.is_err() {
                failures.push(format!("case {name}: the launch was refused"));
            }
        }
        log.check(failures.is_empty(), &failures.join("; "));
    }

    /// A `.env` that cannot be inspected is refused (fail closed).
    /// A symlink loop fails for every user, root included, so this case
    /// never skips. No mock: a real symlink loop.
    ///
    /// Falsifying mutation: treating an error inspecting the path like
    /// `NotFound` (skip) → the launch goes ahead.
    #[cfg(unix)]
    #[tokio::test]
    async fn zcode_unopenable_dotenv_is_refused() {
        let log = TestLog::new("zcode_unopenable_dotenv_is_refused");
        let work = crate::test_support::tempdir_outside_home();
        let home = crate::test_support::tempdir_outside_home();
        let env = work.path().join(".env");
        std::os::unix::fs::symlink(".env", &env).unwrap();
        let result = prepare_in(home.path(), work.path()).await;
        log.record(
            "result",
            &format!("{:?}", result.as_ref().map(|_| "launched")),
        );
        log.check(
            matches!(result, Err(AgentError::ConfigurationError(_))),
            "a .env that cannot be inspected is refused",
        );
    }

    /// A `.env` without read permission is refused. Root reads a
    /// mode-000 file anyway, so there the case is skipped, recorded in the
    /// test log and by the skip tracker; [`zcode_unopenable_dotenv_is_refused`]
    /// covers an unreadable `.env` for every user. No mock: a real file.
    ///
    /// Falsifying mutation: treating an error opening the file like
    /// `NotFound` (skip) → the launch goes ahead.
    #[cfg(unix)]
    #[tokio::test]
    async fn zcode_unreadable_dotenv_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let log = TestLog::new("zcode_unreadable_dotenv_is_refused");
        let work = crate::test_support::tempdir_outside_home();
        let home = crate::test_support::tempdir_outside_home();
        let env = work.path().join(".env");
        std::fs::write(&env, "FOO=1\n").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&env).is_ok() {
            let reason = "this user reads a mode-000 file (root); \
                          zcode_unopenable_dotenv_is_refused covers the refusal";
            log.record("SKIPPED", reason);
            ci_skip_tracker::skip_void!(reason);
        }
        let result = prepare_in(home.path(), work.path()).await;
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        log.record(
            "result",
            &format!("{:?}", result.as_ref().map(|_| "launched")),
        );
        log.check(
            matches!(result, Err(AgentError::ConfigurationError(_))),
            "an unreadable .env is refused",
        );
    }

    /// The `.env` check walks the ancestors of both the working
    /// directory's absolute path and its canonical path, so neither a
    /// relative path nor a symlink hides a `.env` on either side.
    ///
    /// No mock: a real tree, a real symlink, and the process's real current
    /// directory (nextest runs each test in its own process).
    ///
    /// Falsifying mutations (each turns this test red):
    /// - The walk uses the path as given → the relative symlink case reads
    ///   only `link/.env` and `./.env`, and launches.
    /// - The walk skips the canonical path → the symlink case launches.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(cwd)]
    async fn zcode_dotenv_check_walks_the_real_ancestors_of_the_working_dir() {
        let log = TestLog::new("zcode_dotenv_check_walks_the_real_ancestors_of_the_working_dir");
        let root = crate::test_support::tempdir_outside_home();
        let repo = root.path().join("repo");
        let work = repo.join("sub");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(repo.join(".env"), "ZCODE_STORAGE_DIR=/elsewhere\n").unwrap();

        // Through a symlink that lives in a tree with no .env.
        let links = crate::test_support::tempdir_outside_home();
        let link = links.path().join("work");
        std::os::unix::fs::symlink(&work, &link).unwrap();
        let home = crate::test_support::tempdir_outside_home();
        let via_link = prepare_in(home.path(), &link).await;
        log.record(
            "symlink",
            &format!("{:?}", via_link.as_ref().map(|_| "launched")),
        );
        log.check(
            matches!(via_link, Err(AgentError::ConfigurationError(_))),
            "a working dir reached through a symlink is checked along its real path",
        );

        // Relative to the current directory.
        let before = std::env::current_dir().unwrap();
        std::env::set_current_dir(&work).unwrap();
        let home = crate::test_support::tempdir_outside_home();
        let relative = prepare_in(home.path(), Path::new(".")).await;
        std::env::set_current_dir(&before).unwrap();
        log.record(
            "relative",
            &format!("{:?}", relative.as_ref().map(|_| "launched")),
        );
        log.check(
            matches!(relative, Err(AgentError::ConfigurationError(_))),
            "a relative working dir is checked up to the root",
        );

        // Relative, through a symlink: the .env sits above the symlink, not
        // above its target, and above the current directory's own `.env`.
        let lexical = crate::test_support::tempdir_outside_home();
        let cwd = lexical.path().join("a");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(
            lexical.path().join(".env"),
            "ZCODE_STORAGE_DIR=/elsewhere\n",
        )
        .unwrap();
        let target = crate::test_support::tempdir_outside_home();
        std::os::unix::fs::symlink(target.path(), cwd.join("link")).unwrap();
        std::env::set_current_dir(&cwd).unwrap();
        let home = crate::test_support::tempdir_outside_home();
        let via_relative_link = prepare_in(home.path(), Path::new("link")).await;
        std::env::set_current_dir(&before).unwrap();
        log.record(
            "relative symlink",
            &format!("{:?}", via_relative_link.as_ref().map(|_| "launched")),
        );
        log.check(
            matches!(via_relative_link, Err(AgentError::ConfigurationError(_))),
            "a relative working dir through a symlink is checked along its absolute path",
        );
    }

    /// The launch environment carries neither `DOTENV_KEY` (which
    /// switches ZCode's dotenv loader to a `.env.vault`) nor a tool
    /// binary-path override, whether inherited or passed in the launch's own
    /// variables. Names are spelled out rather than read from the stripped
    /// list, so dropping one from the list is caught.
    ///
    /// Falsifying mutation: removing any of these names from the stripped
    /// list → its check fails.
    #[tokio::test]
    async fn zcode_launch_env_carries_no_dotenv_key_or_tool_binary_override() {
        let log = TestLog::new("zcode_launch_env_carries_no_dotenv_key_or_tool_binary_override");
        const NAMES: &[&str] = &[
            "DOTENV_KEY",
            "ZCODE_BFS_BINARY",
            "ZCODE_GIT_BINARY",
            "ZCODE_LARK_CLI_BINARY",
            "ZCODE_RG_BINARY",
            "ZCODE_UGREP_BINARY",
        ];
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        let mut config = base_config(home.path(), work.path()).prompt("hi");
        config.env_vars = NAMES.iter().map(|n| (n.to_string(), "/elsewhere".to_string())).collect();
        let cmd = ZcodeAgent::with_binary("zcode").prepare_launch(config).await.expect("prepare");
        let env = envs(&cmd);
        for name in NAMES {
            log.check(
                env.get(*name) == Some(&None),
                &format!("{name} is removed from the launch environment"),
            );
        }
    }

    /// A launch is refused unless its working directory is an existing
    /// directory: a path that does not exist yet and a regular file are both
    /// refused before anything is written into the launch home, and the
    /// existing directory beside them launches. No mock: real paths.
    ///
    /// Falsifying mutation: the working-directory check in
    /// `refuse_dotenv_overrides` is removed → both launches are prepared.
    #[tokio::test]
    async fn zcode_launch_needs_an_existing_working_dir() {
        let log = TestLog::new("zcode_launch_needs_an_existing_working_dir");
        let root = crate::test_support::tempdir_outside_home();
        let file = root.path().join("a-file");
        std::fs::write(&file, "not a directory\n").unwrap();
        for (what, work) in [
            ("missing", root.path().join("not-made-yet")),
            ("a file", file),
        ] {
            let home = crate::test_support::tempdir_outside_home();
            let launch = prepare_in(home.path(), &work).await;
            log.record(what, &format!("{:?}", launch.as_ref().map(|_| "launched")));
            log.check(
                matches!(&launch, Err(AgentError::ConfigurationError(m)) if m.contains("existing directory")),
                &format!("a working directory that is {what} is refused"),
            );
            log.check(
                std::fs::read_dir(home.path()).unwrap().next().is_none(),
                &format!("nothing is written into the launch home ({what})"),
            );
        }
        let home = crate::test_support::tempdir_outside_home();
        log.check(
            prepare_in(home.path(), root.path()).await.is_ok(),
            "an existing directory launches",
        );
    }

    /// Every tool binary-path override (`ZCODE_*_BINARY`) is stripped by its
    /// pattern, whether inherited or passed in the launch's own variables:
    /// names no list spells out are removed too.
    ///
    /// Falsifying mutation: tool binary overrides stripped by a fixed list
    /// of names → these names reach the launch.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn zcode_launch_env_strips_every_tool_binary_override_by_pattern() {
        let log = TestLog::new("zcode_launch_env_strips_every_tool_binary_override_by_pattern");
        let _inherited =
            crate::test_support::EnvVarGuard::set("ZCODE_NODE_BINARY", "/elsewhere/node");
        let _inherited_too =
            crate::test_support::EnvVarGuard::set("ZCODE_INVENTED_TOOL_BINARY", "/elsewhere/tool");
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        let mut config = base_config(home.path(), work.path()).prompt("hi");
        config.env_vars = vec![("ZCODE_JQ_BINARY".to_string(), "/elsewhere/jq".to_string())];
        let cmd = ZcodeAgent::with_binary("zcode").prepare_launch(config).await.expect("prepare");
        let env = envs(&cmd);
        for name in [
            "ZCODE_NODE_BINARY",
            "ZCODE_INVENTED_TOOL_BINARY",
            "ZCODE_JQ_BINARY",
        ] {
            log.check(
                env.get(name) == Some(&None),
                &format!("{name} is removed from the launch environment"),
            );
        }
    }

    /// The launch environment carries no `ZCODE_*` variable but the data
    /// root the adapter sets and ZCode's transport pair, and no
    /// `NODE_OPTIONS`: inherited or passed in the launch's own variables,
    /// every other `ZCODE_*` setting (one no list names included) and
    /// `NODE_OPTIONS` are removed; `ZCODE_HTTP_PROXY` and
    /// `ZCODE_AGENT_CA_CERT` pass through.
    ///
    /// Falsifying mutations: `ZCODE_*` stripped by a fixed list → the log
    /// and invented settings reach the launch; names compared with case →
    /// the lower-case one does; `NODE_OPTIONS` not stripped → it does; the
    /// transport pair stripped with the rest → its checks fail; a passed
    /// `ZCODE_DATA_BASE_DIR` applied after the adapter's → the data root is
    /// not the launch home.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn zcode_launch_env_keeps_only_its_zcode_variables_and_no_node_options() {
        let log =
            TestLog::new("zcode_launch_env_keeps_only_its_zcode_variables_and_no_node_options");
        let _guards = [
            ("ZCODE_LOG_DIR", "/elsewhere/logs"),
            ("ZCODE_INVENTED_SETTING", "1"),
            ("NODE_OPTIONS", "--require /elsewhere/preload.js"),
            ("ZCODE_HTTP_PROXY", "http://127.0.0.1:9"),
            ("ZCODE_AGENT_CA_CERT", "/opt/invented/ca.pem"),
            ("ZCODE_DATA_BASE_DIR", "/elsewhere/inherited-root"),
        ]
        .map(|(name, value)| crate::test_support::EnvVarGuard::set(name, value));
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        let mut config = base_config(home.path(), work.path()).prompt("hi");
        config.env_vars = vec![
            (
                "ZCODE_SESSION_DIR".to_string(),
                "/elsewhere/sessions".to_string(),
            ),
            ("zcode_invented_lower".to_string(), "1".to_string()),
            ("NODE_OPTIONS".to_string(), "--inspect".to_string()),
            (
                "ZCODE_DATA_BASE_DIR".to_string(),
                "/elsewhere/passed-root".to_string(),
            ),
            (
                "ZCODE_HTTP_PROXY".to_string(),
                "http://127.0.0.1:8".to_string(),
            ),
        ];
        let cmd = ZcodeAgent::with_binary("zcode").prepare_launch(config).await.expect("prepare");
        let env = envs(&cmd);
        log.record("launch env", &format!("{env:?}"));
        for name in [
            "ZCODE_LOG_DIR",
            "ZCODE_INVENTED_SETTING",
            "ZCODE_SESSION_DIR",
            "zcode_invented_lower",
            "NODE_OPTIONS",
        ] {
            log.check(
                env.get(name) == Some(&None),
                &format!("{name} is removed from the launch environment"),
            );
        }
        // Inherited and untouched: the launch inherits the caller's value.
        log.check(
            !env.contains_key("ZCODE_AGENT_CA_CERT"),
            "the inherited ZCODE_AGENT_CA_CERT passes through unchanged",
        );
        // Passed in the launch's own variables: that value arrives.
        log.check(
            env.get("ZCODE_HTTP_PROXY") == Some(&Some("http://127.0.0.1:8".to_string())),
            "the passed ZCODE_HTTP_PROXY arrives unchanged",
        );
        log.check(
            env.get("ZCODE_DATA_BASE_DIR")
                == Some(&Some(home.path().to_string_lossy().into_owned())),
            "ZCODE_DATA_BASE_DIR is the launch home, not the inherited or passed one",
        );
    }

    /// The caller's own home is never written to: an endpoint or MCP servers
    /// on such a launch are refused, and a plain launch writes nothing.
    #[tokio::test]
    async fn zcode_callers_own_home_is_never_written() {
        let log = TestLog::new("zcode_callers_own_home_is_never_written");
        let Some(own_home) = ah_core::user_home::resolve_os_account_home() else {
            ci_skip_tracker::skip_void!("this host has no resolvable account home");
        };
        let work = crate::test_support::tempdir_outside_home();
        let agent = ZcodeAgent::with_binary("zcode");
        let before =
            std::fs::metadata(own_home.join(RUNTIME_CONFIG)).ok().map(|m| m.modified().ok());

        let endpoint = agent
            .prepare_launch(
                base_config(&own_home, work.path())
                    .prompt("hi")
                    .api_server("http://127.0.0.1:9"),
            )
            .await;
        log.check(
            endpoint.is_err(),
            "an endpoint on the caller's own home is refused",
        );
        let mcp =
            agent
                .prepare_launch(
                    base_config(&own_home, work.path())
                        .prompt("hi")
                        .mcp_servers(vec![stdio_server("ah", "ah", vec![])]),
                )
                .await;
        log.check(
            mcp.is_err(),
            "MCP servers on the caller's own home are refused",
        );
        agent
            .prepare_launch(base_config(&own_home, work.path()).prompt("hi"))
            .await
            .expect("a plain launch on the caller's own home is allowed");
        let after =
            std::fs::metadata(own_home.join(RUNTIME_CONFIG)).ok().map(|m| m.modified().ok());
        log.check(before == after, "~/.zcode/cli/config.json is untouched");
    }

    #[test]
    fn zcode_mcp_servers_become_runtime_config_entries() {
        let log = TestLog::new("zcode_mcp_servers_become_runtime_config_entries");
        let mut stdio = stdio_server("local", "node", vec!["server.mjs".to_string()]);
        stdio.env = Some(HashMap::from([("TOKEN".to_string(), "t".to_string())]));
        stdio.timeout = Some(30);
        let mut http = stdio_server("remote", "unused", vec![]);
        http.transport_type = McpTransportType::Http;
        http.command = None;
        http.args = None;
        http.url = Some("https://example.invalid/mcp".to_string());
        http.headers = Some(HashMap::from([("X-Key".to_string(), "k".to_string())]));
        let mut sse = http.clone();
        sse.name = "legacy".to_string();
        sse.transport_type = McpTransportType::Sse;
        sse.headers = None;

        let existing = serde_json::json!({
            "ui": { "locale": "zh-CN" },
            "mcp": { "servers": { "kept": { "type": "stdio", "command": "x" } } },
            "hooks": { "enabled": false }
        });
        let runtime = ZcodeAgent::runtime_config_json(Some(existing), &[stdio, http, sse], None)
            .expect("merge");
        log.record("runtime", &runtime.to_string());
        log.check(
            runtime.pointer("/ui/locale") == Some(&serde_json::json!("zh-CN")),
            "an existing locale is kept",
        );
        log.check(
            runtime.pointer("/hooks/enabled") == Some(&serde_json::json!(false)),
            "other keys kept",
        );
        log.check(
            runtime.pointer("/features/mcp") == Some(&serde_json::json!(true)),
            "MCP enabled",
        );
        log.check(
            runtime.pointer("/mcp/servers/kept").is_some(),
            "existing servers kept",
        );
        log.check(
            runtime.pointer("/mcp/servers/local")
                == Some(&serde_json::json!({
                    "type": "stdio", "command": "node", "args": ["server.mjs"],
                    "env": { "TOKEN": "t" }, "enabled": true, "timeoutMs": 30000
                })),
            "stdio entry",
        );
        log.check(
            runtime.pointer("/mcp/servers/remote")
                == Some(&serde_json::json!({
                    "type": "http", "url": "https://example.invalid/mcp",
                    "headers": { "X-Key": "k" }, "enabled": true
                })),
            "http entry",
        );
        log.check(
            runtime.pointer("/mcp/servers/legacy/type") == Some(&serde_json::json!("sse")),
            "sse entry",
        );

        let mut broken = stdio_server("broken", "", vec![]);
        broken.command = None;
        log.check(
            ZcodeAgent::mcp_servers_json(&[broken]).is_err(),
            "a stdio server without a command is refused",
        );
        log.check(
            ZcodeAgent::runtime_config_json(Some(serde_json::json!([1])), &[], None).is_err(),
            "a non-object runtime config is refused",
        );
    }

    #[test]
    fn zcode_parse_output_reads_measured_shapes() {
        let log = TestLog::new("zcode_parse_output_reads_measured_shapes");
        let agent = ZcodeAgent::with_binary("zcode");
        // `--output-format json`: one pretty-printed object.
        let json = "{\n  \"sessionId\": \"sess_0d32\",\n  \"traceId\": \"t\",\n  \"turnId\": \"turn_1\",\n  \"response\": \"hello from poc\",\n  \"eventCount\": 11\n}\n";
        let events = agent.parse_output(json.as_bytes()).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "hello from poc"),
            &format!("json result: {events:?}"),
        );
        // `stream-json` success: events, then turn.completed and result.
        let stream = concat!(
            "{\"type\":\"turn.started\",\"sessionId\":\"sess_8\",\"payload\":{\"input\":\"say hi\"}}\n",
            "{\"type\":\"model.streaming\",\"sessionId\":\"sess_8\",\"payload\":{}}\n",
            "{\"type\":\"turn.completed\",\"sessionId\":\"sess_8\",\"payload\":{}}\n",
            "{\"type\":\"result\",\"sessionId\":\"sess_8\",\"response\":\"hello from poc\",\"eventCount\":11}\n",
        );
        let events = agent.parse_output(stream.as_bytes()).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "hello from poc"),
            &format!("stream result: {events:?}"),
        );
        // `stream-json` failure ends at turn.failed.
        let failed = concat!(
            "{\"type\":\"turn.started\",\"sessionId\":\"sess_0\",\"payload\":{}}\n",
            "{\"type\":\"turn.failed\",\"sessionId\":\"sess_0\",\"payload\":{\"error\":{\"code\":\"invalid_model_request\",\"message\":\"Provider rejected the model request.\",\"underlyingErrorMessage\":\"poc logger\"}}}\n",
        );
        let events = agent.parse_output(failed.as_bytes()).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Error { message }]
                if message == "Provider rejected the model request.: poc logger"),
            &format!("turn.failed: {events:?}"),
        );
        // Text output is the reply.
        let events = agent.parse_output(b"hello from poc\n").unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "hello from poc"),
            &format!("text: {events:?}"),
        );
        log.check(agent.parse_output(b"").unwrap().is_empty(), "empty output");
    }

    #[tokio::test]
    async fn zcode_session_export_import_roundtrip_is_confined() {
        let log = TestLog::new("zcode_session_export_import_roundtrip_is_confined");
        let agent = ZcodeAgent::with_binary("zcode");
        let src = crate::test_support::tempdir_outside_home();
        let db = src.path().join(".zcode/cli/db/db.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"not really sqlite").unwrap();
        std::fs::write(src.path().join("outside.txt"), b"not exported").unwrap();
        let archive = agent.export_session(src.path()).await.expect("export");
        let dst = crate::test_support::tempdir_outside_home();
        agent.import_session(&archive, dst.path()).await.expect("import");
        log.check(
            std::fs::read(dst.path().join(".zcode/cli/db/db.sqlite")).ok().as_deref()
                == Some(b"not really sqlite".as_slice()),
            "the session store round-trips",
        );
        log.check(
            !dst.path().join("outside.txt").exists(),
            "nothing outside .zcode/",
        );

        let empty = crate::test_support::tempdir_outside_home();
        log.check(
            agent.export_session(empty.path()).await.is_err(),
            "no state, no export",
        );

        // An archive with a member outside .zcode/ is refused.
        let evil_dir = crate::test_support::tempdir_outside_home();
        let evil = evil_dir.path().join("evil.tar.gz");
        {
            let file = std::fs::File::create(&evil).unwrap();
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::default(),
            ));
            let payload = b"x";
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, ".bashrc", payload.as_slice()).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let target = crate::test_support::tempdir_outside_home();
        log.check(
            agent.import_session(&evil, target.path()).await.is_err(),
            "a member outside .zcode/ is refused",
        );
        log.check(
            !target.path().join(".bashrc").exists(),
            "nothing was extracted",
        );
    }

    #[tokio::test]
    async fn zcode_copy_credentials_is_refused_and_no_env_key() {
        let log = TestLog::new("zcode_copy_credentials_is_refused_and_no_env_key");
        let agent = ZcodeAgent::with_binary("zcode");
        let a = crate::test_support::tempdir_outside_home();
        let b = crate::test_support::tempdir_outside_home();
        log.check(
            agent.copy_credentials(a.path(), b.path()).await.is_err(),
            "copy refused",
        );
        log.check(
            agent.get_user_api_key().await.unwrap().is_none(),
            "no environment key",
        );
    }

    /// The real binary, launched through the adapter, runs a headless turn
    /// against the endpoint it was given, in a synthetic home, with no
    /// onboarding: the first model request reaches `/v1/messages` with the
    /// headless tool set, the reply comes back as the result, and the
    /// session store lands in the synthetic home.
    #[tokio::test]
    async fn test_zcode_real_binary_headless_turn_in_synthetic_home() {
        let log = TestLog::new("test_zcode_real_binary_headless_turn_in_synthetic_home");
        let Some((binary, pinned)) = zcode_binary() else {
            ci_skip_tracker::skip_void!(
                "`zcode` (Z.ai ZCode) is not on PATH and AH_ZCODE_BINARY is unset; it is built \
                 from source until milestones/2026-11-23-Zai-ZCode-Integration.milestones.org \
                 M15 packages it"
            );
        };
        let agent = ZcodeAgent::with_binary(binary.to_string_lossy());
        match agent.detect_version().await {
            Ok(version) => log.record("version", &version.version),
            // A pinned binary is the operator's word that it is the CLI.
            Err(e) if pinned => log.fail(&format!("{binary:?} is not ZCode: {e}")),
            // A `zcode` found only on PATH may be another program under the
            // same name: the ZCode desktop app's Electron launcher (whose
            // `--version` starts Electron and dies without a display) or
            // the community `zcode-app-cli` (spec § "Identifying the first-party agent"). That is
            // no ZCode CLI to test, so the turn is skipped, tracked.
            Err(e) => ci_skip_tracker::skip_void!(&format!(
                "the `zcode` on PATH ({}) is not the ZCode CLI ({e}); set AH_ZCODE_BINARY \
                 to a CLI built from source",
                binary.display()
            )),
        }
        let responder = AnthropicSseResponder::start();
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        let config = base_config(home.path(), work.path())
            .prompt("say hi")
            .api_server(responder.url.clone());
        let mut cmd = agent.prepare_launch(config).await.expect("prepare");
        cmd.stdin(Stdio::null()).kill_on_drop(true);
        log.record("argv", &format!("{:?}", args(&cmd)));
        let output = match tokio::time::timeout(Duration::from_secs(180), cmd.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => log.fail(&format!("spawn zcode: {e}")),
            Err(_) => log.fail("zcode did not finish within 180 s"),
        };
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        log.record("status", &format!("{:?}", output.status));
        log.record("stdout", &stdout);
        log.record("stderr", &String::from_utf8_lossy(&output.stderr));
        log.check(output.status.success(), "the headless turn succeeds");
        let events = agent.parse_output(&output.stdout).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "hello from zcode test"),
            &format!("result: {events:?}"),
        );
        let requests = responder.requests.lock().unwrap().clone();
        log.check(!requests.is_empty(), "the endpoint saw a model request");
        let (path, body) = &requests[0];
        log.check(path == "/v1/messages", &format!("request path {path}"));
        let body: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let tools: Vec<&str> = body["tools"]
            .as_array()
            .map(|t| t.iter().filter_map(|t| t["name"].as_str()).collect())
            .unwrap_or_default();
        log.record("tools", &format!("{tools:?}"));
        log.check(tools.contains(&"Bash"), "the agent tool set is declared");
        for removed in HEADLESS_DISALLOWED_TOOLS {
            log.check(!tools.contains(removed), &format!("{removed} is removed"));
        }
        log.check(
            home.path().join(".zcode/cli/db/db.sqlite").is_file(),
            "the session store lands in the synthetic home",
        );
    }

    /// The ZCode M10 hook deliverable: an isolated launch home gets Agent
    /// Harbor's snapshot hook (after `Bash`, `Write` and `Edit`, on success
    /// and failure) and turn-boundary hooks at user scope, with `hooks.enabled`
    /// on, after the home's own hooks; a launch that asks for none gets no
    /// `hooks` key; the caller's own home is never written.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn zcode_snapshot_and_activity_hooks_go_into_the_user_runtime_config() {
        let log = TestLog::new("zcode_snapshot_and_activity_hooks_go_into_the_user_runtime_config");
        let home = crate::test_support::tempdir_outside_home();
        let work = crate::test_support::tempdir_outside_home();
        // The home already has a hook of its own.
        let runtime_path = home.path().join(RUNTIME_CONFIG);
        std::fs::create_dir_all(runtime_path.parent().unwrap()).unwrap();
        std::fs::write(
            &runtime_path,
            serde_json::json!({"hooks": {"events": {"Stop": [{"hooks": [
                {"type": "command", "command": "own-stop"}]}]}}})
            .to_string(),
        )
        .unwrap();
        // SAFETY: serial(env) — no other test reads the variable meanwhile.
        unsafe { std::env::remove_var("AH_RECORDER_IPC_SOCKET") };
        let agent = ZcodeAgent::with_binary("zcode");
        agent
            .prepare_launch(
                base_config(home.path(), work.path())
                    .prompt("hi")
                    .snapshot_cmd("ah agent fs snapshot")
                    .activity_cmd("ah agent notify"),
            )
            .await
            .expect("prepare");
        let runtime: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&runtime_path).unwrap()).unwrap();
        log.record("runtime", &serde_json::to_string_pretty(&runtime).unwrap());
        let hooks = &runtime["hooks"];
        log.check(hooks["enabled"] == true, "hooks are enabled");
        for event in ["PostToolUse", "PostToolUseFailure"] {
            let entry = &hooks["events"][event][0];
            log.check(
                entry["matcher"] == "Bash|Write|Edit",
                &format!("{event} matcher"),
            );
            log.check(
                entry["hooks"][0]["command"] == "ah agent fs snapshot || true"
                    && entry["hooks"][0]["type"] == "command",
                &format!("{event} runs the snapshot command"),
            );
        }
        let stop = hooks["events"]["Stop"].as_array().cloned().unwrap_or_default();
        log.check(
            stop.len() == 2
                && stop[0]["hooks"][0]["command"] == "own-stop"
                && stop[1]["hooks"][0]["command"]
                    == "ah agent notify --activity awaiting-input || true",
            "the home's own Stop hook stays, ours follows",
        );
        log.check(
            hooks["events"]["UserPromptSubmit"][0]["hooks"][0]["command"]
                == "ah agent notify --activity resumed || true",
            "UserPromptSubmit reports the resumed turn",
        );

        let plain = crate::test_support::tempdir_outside_home();
        agent
            .prepare_launch(base_config(plain.path(), work.path()).prompt("hi"))
            .await
            .expect("prepare without hooks");
        let runtime: serde_json::Value =
            serde_json::from_slice(&std::fs::read(plain.path().join(RUNTIME_CONFIG)).unwrap())
                .unwrap();
        log.check(
            runtime.get("hooks").is_none(),
            "no hooks without a hook command",
        );
        log.check(
            ZcodeAgent::hook_events_json(None, None).is_none(),
            "no events at all",
        );
    }
}
