// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code (`mcode`) agent implementation.
//!
//! MiniMax Code is MiniMax's first-party coding agent, an MIT TypeScript/Node
//! CLI (<https://github.com/MiniMax-AI/minimax-code>, npm `@minimax-ai/code`)
//! with three entry points, all of which this adapter can start:
//!
//! - the interactive TUI, `mcode [prompt]` (the prompt is submitted as the
//!   first task);
//! - one headless turn, `mcode exec [prompt]`, printing `text`, one `json`
//!   result or a `stream-json` event stream;
//! - an Agent Client Protocol server over stdio, `mcode acp`, so
//!   [`ah_domain_types::AgentSoftware::supports_acp`] is `true`.
//!
//! Every flag, variable and path below is recorded with its source citation
//! in `specs/3rd-Party-Agents/MiniMax-Code.md` (§ "Measured behaviour" holds
//! what the 0.7.6 PoC showed); this adapter is M5 of
//! `milestones/2026-11-23-MiniMax-Code-Integration.milestones.org`.
//!
//! ## Synthetic data directory
//!
//! MiniMax Code keeps everything under its data directory, `~/.minimax`,
//! which `MINIMAX_DATA_DIR` moves (it wins over the compat `MAVIS_DATA_DIR`):
//!
//! - `config.yaml` — runtime settings: `defaultModel`, custom providers (with
//!   plaintext API keys), `permissionMode`, feature switches.
//! - `mcp.json` — global MCP servers (`mcpServers`, Claude-compatible shape).
//! - `auth/<env>/<region>/<client>/auth.json` — the MiniMax account OAuth
//!   login, a plain file store.
//! - `v2/sessions/<YYYY>/<MM>/<DD>/<time>-session_<b64>/` — per-session
//!   `manifest.json` and `messages.jsonl`; SQLite indexes in `v2/sqlite/`.
//!
//! A launch sets `HOME`, `USERPROFILE` and `MINIMAX_DATA_DIR` to the launch
//! home (and its `.minimax`), and never inherits `MAVIS_DATA_DIR`,
//! `MAVIS_PROFILE` or `MCODE_CONFIG_DIR` (which would move the data or config
//! directory back out of the launch home), nor the `MAVIS_ACCESS_TOKEN` and
//! `MCODE_PROVIDER_API_KEY` credentials of the operator's own environment.
//!
//! ## Region
//!
//! `mcode` and its logins default to MiniMax's **China** services when not
//! told otherwise, so every launch names its account's region
//! ([`MinimaxRegion`]): the account's `region` companion (`global` or `cn`),
//! carried in the launch's own variables as [`MINIMAX_ACCOUNT_REGION_ENV`].
//! A run gets `MAVIS_REGION` (`en` or `cn`) from it, set after the launch's
//! own variables; a login ([`MinimaxCodeAgent::prepare_login`]) also gets
//! `--region global|cn`. A launch that names no account region keeps a
//! launch-level, then an inherited, `MAVIS_REGION` (refusing one other than
//! `en` or `cn`); with neither it fails
//! closed and sets none, which `mcode` reads as China, as it always has, so
//! a China account is never run as global
//! ([`MinimaxCodeAgent::run_mavis_region`]). An unknown region refuses the
//! launch.
//!
//! ## Model endpoint
//!
//! When the launch names an LLM endpoint ([`AgentLaunchConfig::api_server`],
//! the LLM API proxy in tests and proxied sessions), the adapter writes a
//! `custom_provider` named [`AH_PROVIDER_ID`] into `config.yaml`, speaking
//! `anthropic-messages` at that base URL, and makes it the `defaultModel`.
//! MiniMax Code appends `/v1/messages` to the base URL (measured), the same
//! rule Claude Code applies to `ANTHROPIC_BASE_URL`, so the endpoint is passed
//! verbatim. The file is written only into an isolated home: an endpoint or
//! MCP servers on a launch that uses the caller's own home are refused, as
//! the ZCode adapter does, because the only place `mcode` reads a provider
//! from is the data directory.
//!
//! ## Agent Harbor's hooks
//!
//! A launch that asks for continuous snapshots or activity reports
//! ([`AgentLaunchConfig::snapshot_cmd`], [`AgentLaunchConfig::activity_cmd`])
//! gets them as a local plugin, [`AH_PLUGIN_DIR`]: a Claude-Code-compatible
//! `.claude-plugin/plugin.json` and `hooks/hooks.json`. MiniMax Code enables a
//! plugin in its `local` marketplace (`<data-dir>/plugins`) without an install
//! step, and runs its hooks in the TUI and in `exec` alike (measured with
//! 0.7.6, spec § "Support for custom hooks").
//!
//! Projecting a MiniMax account (the OAuth login, or a Token Plan key from a
//! `KeyPlan::Minimax` account) is the credentials subsystem's job (campaign
//! M3/M18).

use crate::binary_resolver;
use crate::llm_credentials::MINIMAX_CODE_API_KEY_ROLE;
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
/// convention every Agent Harbor adapter uses, e.g. `AH_ZCODE_BINARY`).
pub const MCODE_BINARY: &str = "mcode";
pub const MCODE_BINARY_OVERRIDE_ENV: &str = "AH_MCODE_BINARY";

/// MiniMax Code's data root relative to the launch HOME.
const MINIMAX_ROOT: &str = ".minimax";
/// The runtime configuration, relative to the launch HOME.
pub const CONFIG_FILE: &str = ".minimax/config.yaml";
/// The global MCP server list, relative to the launch HOME.
pub const MCP_FILE: &str = ".minimax/mcp.json";
/// The OAuth login store root, relative to the launch HOME. The login itself
/// sits at `auth/<buildEnv>/<region>/<client-id>/auth.json` below it.
pub const AUTH_DIR: &str = ".minimax/auth";

/// The `custom_provider` id Agent Harbor writes into `config.yaml` for the
/// launch's LLM endpoint. MiniMax Code names the provider of a model
/// `custom_provider:<id>` in `defaultModel` and in its session records.
pub const AH_PROVIDER_ID: &str = "agent-harbor";

/// The API key written for an endpoint launched without one. The LLM API
/// proxy authenticates the session itself; MiniMax Code sends the key as
/// `x-api-key`.
const PLACEHOLDER_API_KEY: &str = "agent-harbor-placeholder";

/// The Token Plan key variable of MiniMax Code's built-in provider, and the
/// variable that carries an endpoint launch's key to this adapter
/// ([`MINIMAX_CODE_API_KEY_ROLE`]).
const MCODE_PROVIDER_API_KEY: &str = "MCODE_PROVIDER_API_KEY";

/// The variable that carries the session account's MiniMax region to a
/// launch: the account's `region` companion (`global` or `cn`,
/// `ah_subscriptions::coding_plan::MINIMAX_REGION_COMPANION`). Read only from
/// the launch's own `env_vars`: a value in the launcher's environment (a
/// daemon's, which serves several accounts) names no account.
pub const MINIMAX_ACCOUNT_REGION_ENV: &str = "AH_MINIMAX_REGION";

/// The `MAVIS_REGION` value `mcode` reads to choose its region's services
/// (`agent.minimax.io` for `en`, `agent.minimax.cn` for `cn`). Unset, it means
/// China, whatever `MCODE_REGION` says (spec § "Measured behaviour", Hosts),
/// so a launch sets it whenever its region is known
/// ([`MinimaxCodeAgent::run_mavis_region`]).
pub const MAVIS_REGION_ENV: &str = "MAVIS_REGION";

/// The region of the MiniMax account a launch runs for (spec § "Known issues
/// and quirks"). MiniMax's international and China services keep separate
/// accounts and keys, so every `mcode` run and login names the account's
/// region rather than letting `mcode` fall back to China.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MinimaxRegion {
    /// `global` (`minimax.io`), the account default.
    #[default]
    Global,
    /// `cn` (`minimax.cn` / `minimaxi.com`).
    China,
}

impl MinimaxRegion {
    /// Parse an account `region` companion value. The values and their
    /// spelling are the MiniMax recipe's (`ah_subscriptions::coding_plan`,
    /// `MINIMAX_REGION_COMPANION`): `global` or `cn`, trimmed, in any case,
    /// as `ah accounts add minimax --field region=…` accepts them. Any other
    /// value is refused, as onboarding refuses it, rather than guessed.
    pub fn parse(value: &str) -> AgentResult<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("global") {
            Ok(Self::Global)
        } else if value.eq_ignore_ascii_case("cn") {
            Ok(Self::China)
        } else {
            Err(AgentError::ConfigurationError(format!(
                "unknown MiniMax account region {value:?} in {MINIMAX_ACCOUNT_REGION_ENV} \
                 (expected `global` or `cn`)"
            )))
        }
    }

    /// The account region a launch names: [`MINIMAX_ACCOUNT_REGION_ENV`] in
    /// the launch's own `env_vars` (the last entry wins, as it would in the
    /// child's environment), `None` when it names none. Never the launcher's
    /// own environment: a daemon serving several accounts must not give one
    /// account's region to another.
    pub fn for_launch(config: &AgentLaunchConfig) -> AgentResult<Option<Self>> {
        Self::from_launch(
            config
                .env_vars
                .iter()
                .rev()
                .find(|(key, _)| key == MINIMAX_ACCOUNT_REGION_ENV)
                .map(|(_, value)| value.as_str()),
        )
    }

    /// [`Self::for_launch`] over the launch's value: `None` when absent or
    /// blank, else the parsed region.
    pub fn from_launch(value: Option<&str>) -> AgentResult<Option<Self>> {
        value.filter(|value| !value.trim().is_empty()).map(Self::parse).transpose()
    }

    /// The `--region` value of `mcode login` and `mcode acp login`.
    pub fn login_region(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::China => "cn",
        }
    }

    /// The `MAVIS_REGION` value of every `mcode` run.
    pub fn mavis_region(self) -> &'static str {
        match self {
            Self::Global => "en",
            Self::China => "cn",
        }
    }
}

/// Agent Harbor's hook plugin, relative to the launch HOME (see the module
/// docs). A plugin directory in the `local` marketplace is enabled as found.
pub const AH_PLUGIN_DIR: &str = ".minimax/plugins/agent-harbor";

/// Variables a launch never inherits (see the module docs).
const STRIPPED_ENV: &[&str] = &[
    "MINIMAX_DATA_DIR",
    "MAVIS_DATA_DIR",
    "MAVIS_PROFILE",
    "MCODE_CONFIG_DIR",
    "MAVIS_ACCESS_TOKEN",
    MCODE_PROVIDER_API_KEY,
];

/// Variables a launch's own `env_vars` may not set: they would move the data
/// or configuration directory out of the launch home. A credential variable
/// such as `MCODE_PROVIDER_API_KEY` is allowed there, because a launch that
/// names it does so on purpose.
const LOCATION_ENV: &[&str] = &[
    "MINIMAX_DATA_DIR",
    "MAVIS_DATA_DIR",
    "MAVIS_PROFILE",
    "MCODE_CONFIG_DIR",
    "HOME",
    "USERPROFILE",
];

/// Credential locations relative to [`AgentLaunchConfig::home_dir`]: the
/// OAuth login store and the configuration file that holds custom-provider
/// API keys in plain text. Relative on purpose: the caller joins them to
/// whichever home a launch uses, never to the operator's real HOME.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![PathBuf::from(AUTH_DIR), PathBuf::from(CONFIG_FILE)]
}

/// The YAML mapping stored under `key` in `map`, created (or replacing a
/// non-mapping value) when needed.
fn mapping_member<'a>(map: &'a mut serde_yaml::Mapping, key: &str) -> &'a mut serde_yaml::Mapping {
    let key = serde_yaml::Value::String(key.to_string());
    if !map.get(&key).is_some_and(serde_yaml::Value::is_mapping) {
        map.insert(
            key.clone(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
    }
    match map.get_mut(&key) {
        Some(serde_yaml::Value::Mapping(mapping)) => mapping,
        _ => unreachable!("the slot was just made a mapping"),
    }
}

/// How one MiniMax Code process is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MinimaxCodeLaunchMode {
    /// The interactive TUI (`mcode [prompt]`), optionally `--session <id>`.
    Tui { session: Option<String> },
    /// One headless turn (`mcode exec <prompt>`), optionally continuing a
    /// session with `--session <id>`.
    Exec { session: Option<String> },
    /// The ACP server over stdio (`mcode acp`).
    Acp,
}

impl MinimaxCodeLaunchMode {
    /// The mode a plain launch configuration asks for: the TUI when the
    /// launch is interactive, a headless turn otherwise.
    pub fn for_config(config: &AgentLaunchConfig) -> Self {
        if config.output_config.non_interactive || !config.interactive {
            Self::Exec { session: None }
        } else {
            Self::Tui { session: None }
        }
    }
}

/// Which of MiniMax Code's account login commands to start
/// ([`MinimaxCodeAgent::prepare_login`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinimaxCodeLoginSurface {
    /// `mcode login`, the CLI's device-authorization login.
    Cli,
    /// `mcode acp login`, the same login for an ACP client, out of band.
    Acp,
}

/// Executor for MiniMax's MiniMax Code CLI.
pub struct MinimaxCodeAgent {
    binary_path: String,
}

impl MinimaxCodeAgent {
    /// The binary named by `AH_MCODE_BINARY`, else the preferred `mcode` on
    /// the user's bin directories and `PATH` ([`binary_resolver`]).
    pub fn new() -> Self {
        let resolved =
            binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::MinimaxCode);
        info!(
            binary = %resolved.path,
            source = ?resolved.source,
            "Using MiniMax Code binary"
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

    /// Parse `mcode --version` output.
    ///
    /// The CLI (commander.js `.version()`) prints the package version alone
    /// on a line (`0.7.6`). A leading `v` and a pre-release suffix are
    /// accepted. Anything else — another program's banner, an error — is
    /// rejected rather than mined for the first number in it, because the
    /// unrelated MiniMax CLI (`mmx`) and other `mcode` commands exist.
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
            "not a MiniMax Code version line: {output:?}"
        )))
    }

    /// The `defaultModel` value that selects `model` on Agent Harbor's
    /// custom provider (`custom_provider:<id>/<model>`, as `mcode provider
    /// add --use` writes it).
    pub fn ah_default_model(model: &str) -> String {
        format!("custom_provider:{AH_PROVIDER_ID}/{model}")
    }

    /// The `custom_provider` entry that routes MiniMax Code to `base_url` as
    /// one `api-key` provider speaking Anthropic Messages and offering
    /// `model`. The shape is what `mcode provider add` (0.7.6) writes.
    pub fn custom_provider_yaml(base_url: &str, api_key: &str, model: &str) -> serde_yaml::Value {
        let mut options = serde_yaml::Mapping::new();
        options.insert("baseURL".into(), base_url.into());
        options.insert("authMode".into(), "api-key".into());
        options.insert("apiKey".into(), api_key.into());
        let mut models = serde_yaml::Mapping::new();
        models.insert(
            model.into(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
        let mut provider = serde_yaml::Mapping::new();
        provider.insert("name".into(), AH_PROVIDER_ID.into());
        provider.insert("kind".into(), "custom".into());
        provider.insert("enabled".into(), true.into());
        provider.insert("api".into(), "anthropic-messages".into());
        provider.insert("options".into(), serde_yaml::Value::Mapping(options));
        provider.insert("models".into(), serde_yaml::Value::Mapping(models));
        serde_yaml::Value::Mapping(provider)
    }

    /// The `config.yaml` an isolated launch home gets: `existing` (a
    /// prepared or imported home keeps its own settings) with
    ///
    /// - `dataContribution.enabled: false` unless the home already chose
    ///   (`mcode` defaults it on; a sandboxed session contributes nothing);
    /// - `permissionMode: bypassPermissions` when Agent Harbor owns
    ///   containment (`unrestricted`), so the TUI and ACP never stop at an
    ///   approval no client is there to give;
    /// - the endpoint's custom provider selected as `defaultModel` when the
    ///   launch names one (`endpoint` is `(base_url, api_key, model)`).
    pub fn config_yaml(
        existing: Option<serde_yaml::Value>,
        endpoint: Option<(&str, &str, &str)>,
        unrestricted: bool,
    ) -> AgentResult<serde_yaml::Value> {
        let mut root = match existing {
            Some(serde_yaml::Value::Mapping(map)) => map,
            // An empty file parses as null.
            Some(serde_yaml::Value::Null) | None => serde_yaml::Mapping::new(),
            Some(other) => {
                return Err(AgentError::ConfigurationError(format!(
                    "{CONFIG_FILE} in the launch home is not a YAML mapping: {other:?}"
                )));
            }
        };
        mapping_member(&mut root, "dataContribution")
            .entry("enabled".into())
            .or_insert(false.into());
        if unrestricted {
            root.insert("permissionMode".into(), "bypassPermissions".into());
        }
        if let Some((base_url, api_key, model)) = endpoint {
            mapping_member(&mut root, "custom_provider").insert(
                AH_PROVIDER_ID.into(),
                Self::custom_provider_yaml(base_url, api_key, model),
            );
            root.insert("defaultModel".into(), Self::ah_default_model(model).into());
        }
        Ok(serde_yaml::Value::Mapping(root))
    }

    /// Translate Agent Harbor's MCP servers into the `mcpServers` map of
    /// `mcp.json` (the Claude-Code-compatible shape the spec records, § "How
    /// to run the agent with a set of MCP servers?"): `stdio` (`command`,
    /// `args`, `env`) and remote `http` / `sse` servers (`url`, `headers`).
    /// A server missing its command or URL is a configuration error rather
    /// than an entry `mcode` would reject at startup.
    pub fn mcp_servers_json(servers: &[McpServerConfig]) -> AgentResult<serde_json::Value> {
        let mut map = serde_json::Map::new();
        for server in servers {
            let name = server.name.as_str();
            if name.trim().is_empty() {
                return Err(AgentError::ConfigurationError(
                    "MCP server with an empty name cannot be passed to MiniMax Code".to_string(),
                ));
            }
            let string_map = |values: &Option<std::collections::HashMap<String, String>>| {
                let mut entries: Vec<(&String, &String)> =
                    values.iter().flat_map(|map| map.iter()).collect();
                entries.sort();
                entries
                    .into_iter()
                    .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                    .collect::<serde_json::Map<_, _>>()
            };
            let mut entry = serde_json::Map::new();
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
            map.insert(name.to_string(), serde_json::Value::Object(entry));
        }
        Ok(serde_json::Value::Object(map))
    }

    /// `existing` `mcp.json` with `servers` merged into `mcpServers` (a
    /// launch's server replaces an existing one of the same name).
    pub fn mcp_json(
        existing: Option<serde_json::Value>,
        servers: &[McpServerConfig],
    ) -> AgentResult<serde_json::Value> {
        let mut root = match existing {
            Some(serde_json::Value::Object(map)) => map,
            None => serde_json::Map::new(),
            Some(other) => {
                return Err(AgentError::ConfigurationError(format!(
                    "{MCP_FILE} in the launch home is not a JSON object: {other}"
                )));
            }
        };
        let serde_json::Value::Object(entries) = Self::mcp_servers_json(servers)? else {
            unreachable!("mcp_servers_json always returns an object");
        };
        let slot = root
            .entry("mcpServers".to_string())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !slot.is_object() {
            *slot = serde_json::Value::Object(serde_json::Map::new());
        }
        if let serde_json::Value::Object(map) = slot {
            map.extend(entries);
        }
        Ok(serde_json::Value::Object(root))
    }

    /// The configured LLM endpoint, trimmed; `None` when the launch names none.
    fn base_url(config: &AgentLaunchConfig) -> Option<&str> {
        config.api_server.as_deref().map(str::trim).filter(|url| !url.is_empty())
    }

    /// The key an endpoint launch's custom provider sends, by the shared
    /// precedence (`llm_credentials::credential_for_var_in_roles`): a
    /// configured key; for a placeholder, the operator's own exported
    /// `MCODE_PROVIDER_API_KEY` (how the REST executor hands MiniMax Code its
    /// provider key, never in argv), else the placeholder; and
    /// [`PLACEHOLDER_API_KEY`] when the launch carries no key at all.
    fn endpoint_api_key(config: &AgentLaunchConfig) -> String {
        config
            .credential_for_var_in_roles(&[MINIMAX_CODE_API_KEY_ROLE], MCODE_PROVIDER_API_KEY)
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| PLACEHOLDER_API_KEY.to_string())
    }

    /// The model the launch asked for, trimmed.
    fn requested_model(config: &AgentLaunchConfig) -> Option<&str> {
        config.model.as_deref().map(str::trim).filter(|m| !m.is_empty())
    }

    /// The model of an endpoint launch's custom provider: the requested one,
    /// else Agent Harbor's MiniMax default. A custom provider needs a model
    /// id, so it is the only place this adapter picks a model.
    fn endpoint_model(config: &AgentLaunchConfig) -> String {
        Self::requested_model(config)
            .map(str::to_string)
            .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("minimax"))
    }

    /// The `--model <provider/model>` value of a launch without an endpoint:
    /// a requested `provider/model` passes verbatim, a bare model id names
    /// MiniMax's built-in provider (`minimax/<id>`). `None` when the launch
    /// asked for no model, so `mcode` keeps its own default.
    pub fn model_flag(model: Option<&str>) -> Option<String> {
        let model = model.map(str::trim).filter(|m| !m.is_empty())?;
        Some(if model.contains('/') {
            model.to_string()
        } else {
            format!("minimax/{model}")
        })
    }

    /// Agent Harbor's hooks for a launch, as a Claude-Code-compatible
    /// `hooks/hooks.json` (MiniMax Code's `compatibility-reader.ts` reads that
    /// shape, and passes the hook Claude Code's payload with Claude Code's tool
    /// names), or `None` when the launch asked for none.
    ///
    /// - `snapshot_cmd` runs after every `Bash`, `Write` and `Edit` call
    ///   (`PostToolUse`; the matcher is Claude Code's, an alternation of
    ///   tool names).
    /// - `activity_cmd` reports the turn boundaries: `Stop` (awaiting input)
    ///   and `UserPromptSubmit` (resumed).
    ///
    /// Each is a shell `command` hook whose failure is ignored (`|| true`), as
    /// Claude Code's are (`claude::snapshot_hook_settings`).
    pub fn hooks_json(
        activity_cmd: Option<&str>,
        snapshot_cmd: Option<&str>,
    ) -> Option<serde_json::Value> {
        let hook = |command: String, timeout_seconds: u64| serde_json::json!({"type": "command", "command": command, "timeout": timeout_seconds});
        let mut events = serde_json::Map::new();
        if let Some(activity) = activity_cmd {
            for (event, state) in [("Stop", "awaiting-input"), ("UserPromptSubmit", "resumed")] {
                events.insert(
                    event.into(),
                    serde_json::json!([{
                        "hooks": [hook(format!("{activity} --activity {state} || true"), 10)]
                    }]),
                );
            }
        }
        if let Some(snapshot) = snapshot_cmd {
            events.insert(
                "PostToolUse".into(),
                serde_json::json!([{
                    "matcher": "Bash|Write|Edit",
                    "hooks": [hook(format!("{snapshot} || true"), 30)]
                }]),
            );
        }
        (!events.is_empty()).then(|| serde_json::json!({ "hooks": events }))
    }

    /// Write Agent Harbor's hook plugin ([`AH_PLUGIN_DIR`]) into the isolated
    /// launch `home`, or remove a stale one when the launch asks for no hooks
    /// (a reused home would otherwise keep firing the hooks of an earlier
    /// launch).
    async fn write_hook_plugin(home: &Path, hooks: Option<serde_json::Value>) -> AgentResult<()> {
        let dir = home.join(AH_PLUGIN_DIR);
        let Some(hooks) = hooks else {
            return match tokio::fs::remove_dir_all(&dir).await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(AgentError::ConfigCreationFailed(format!(
                    "Failed to remove the stale hook plugin {dir:?}: {e}"
                ))),
            };
        };
        let manifest = serde_json::json!({
            "name": "agent-harbor",
            "version": "1.0.0",
            "description": "Agent Harbor's snapshot and activity hooks for this launch",
        });
        Self::write_private(
            &dir.join(".claude-plugin/plugin.json"),
            manifest.to_string().as_bytes(),
        )
        .await?;
        Self::write_private(&dir.join("hooks/hooks.json"), hooks.to_string().as_bytes()).await
    }

    /// Write `contents` to `path` with owner-only permissions (the file can
    /// hold an API key in plain text), creating its parent.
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

    /// Read `path`, `None` when it does not exist.
    async fn read_optional(path: &Path) -> AgentResult<Option<Vec<u8>>> {
        match tokio::fs::read(path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AgentError::ConfigCreationFailed(format!(
                "Failed to read {path:?}: {e}"
            ))),
        }
    }

    /// Prepare the launch home: `config.yaml` (endpoint, permissions, data
    /// contribution off), `mcp.json` and Agent Harbor's hook plugin. Nothing is written into the caller's
    /// own home; an endpoint or MCP servers on such a launch are refused
    /// instead of being written into the operator's real `~/.minimax`.
    async fn prepare_home(config: &AgentLaunchConfig) -> AgentResult<()> {
        if !config.uses_isolated_home() {
            if Self::base_url(config).is_some() {
                return Err(AgentError::ConfigurationError(
                    "MiniMax Code reads its model endpoint only from ~/.minimax/config.yaml, \
                     so a launch that uses your own home cannot be routed to an LLM endpoint; \
                     launch it with an isolated home"
                        .to_string(),
                ));
            }
            if !config.mcp_servers.is_empty() {
                return Err(AgentError::ConfigurationError(
                    "MiniMax Code reads MCP servers only from ~/.minimax/mcp.json, so a launch \
                     that uses your own home cannot add MCP servers; launch it with an \
                     isolated home"
                        .to_string(),
                ));
            }
            if config.snapshot_cmd.is_some() || config.activity_cmd.is_some() {
                // A plugin written into the caller's own ~/.minimax would fire
                // in every later MiniMax Code session on the host, so none is
                // installed.
                warn!(
                    "MiniMax Code launch uses your own home: Agent Harbor's snapshot and \
                     activity hooks are not installed (MiniMax Code reads hooks only from \
                     plugins under ~/.minimax); launch it with an isolated home for \
                     continuous snapshots"
                );
            }
            debug!("MiniMax Code launch uses the caller's own home; ~/.minimax is left alone");
            return Ok(());
        }
        let home = &config.home_dir;
        let config_path = home.join(CONFIG_FILE);
        let existing = match Self::read_optional(&config_path).await? {
            Some(bytes) => Some(serde_yaml::from_slice(&bytes).map_err(|e| {
                AgentError::ConfigurationError(format!("{config_path:?} is not valid YAML: {e}"))
            })?),
            None => None,
        };
        let model = Self::endpoint_model(config);
        let key = Self::endpoint_api_key(config);
        let endpoint = Self::base_url(config).map(|url| (url, key.as_str(), model.as_str()));
        let yaml = Self::config_yaml(existing, endpoint, config.unrestricted)?;
        let text = serde_yaml::to_string(&yaml).map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to render {CONFIG_FILE}: {e}"))
        })?;
        Self::write_private(&config_path, text.as_bytes()).await?;

        if !config.mcp_servers.is_empty() {
            let mcp_path = home.join(MCP_FILE);
            let existing = match Self::read_optional(&mcp_path).await? {
                Some(bytes) => Some(serde_json::from_slice(&bytes).map_err(|e| {
                    AgentError::ConfigurationError(format!("{mcp_path:?} is not valid JSON: {e}"))
                })?),
                None => None,
            };
            let mcp = Self::mcp_json(existing, &config.mcp_servers)?;
            Self::write_private(&mcp_path, mcp.to_string().as_bytes()).await?;
        }
        let activity = config.activity_cmd.as_deref().map(crate::snapshot::build_snapshot_command);
        let snapshot = config.snapshot_cmd.as_deref().map(crate::snapshot::build_snapshot_command);
        Self::write_hook_plugin(
            home,
            Self::hooks_json(activity.as_deref(), snapshot.as_deref()),
        )
        .await
    }

    /// True when `name` is one of the variables a launch never inherits.
    pub fn is_stripped_env(name: &str) -> bool {
        STRIPPED_ENV.contains(&name)
    }

    /// The environment every MiniMax Code launch gets (see the module docs),
    /// then the launch's own `env_vars` minus the location overrides, then
    /// `mavis_region` ([`Self::launch_mavis_region`]) when there is one, set
    /// last and explicitly so that a launch whose account region is known
    /// runs in it whatever the operator's environment or a launch-level
    /// `MAVIS_REGION` says.
    fn apply_env(cmd: &mut Command, config: &AgentLaunchConfig, mavis_region: Option<&str>) {
        let home = &config.home_dir;
        for name in STRIPPED_ENV {
            cmd.env_remove(name);
        }
        cmd.env("HOME", home);
        cmd.env("USERPROFILE", home);
        cmd.env("MINIMAX_DATA_DIR", home.join(MINIMAX_ROOT));
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        ah_core::child_working_dir::set_tokio_child_working_dir(cmd, &config.working_dir);
        for (key, value) in &config.env_vars {
            if LOCATION_ENV.contains(&key.as_str()) {
                debug!(variable = %key, "Not passing a MiniMax Code location override");
                continue;
            }
            if key == MAVIS_REGION_ENV {
                // Decided below, from this value among others.
                continue;
            }
            cmd.env(key, value);
        }
        if let Some(region) = mavis_region {
            cmd.env(MAVIS_REGION_ENV, region);
        }
    }

    /// [`Self::run_mavis_region`] for a launch: its account region, its own
    /// last `MAVIS_REGION`, and the one this process inherited.
    fn launch_mavis_region(
        config: &AgentLaunchConfig,
        account: Option<MinimaxRegion>,
    ) -> AgentResult<Option<String>> {
        let launch_level = config
            .env_vars
            .iter()
            .rev()
            .find(|(key, _)| key == MAVIS_REGION_ENV)
            .map(|(_, value)| value.as_str());
        let inherited = std::env::var(MAVIS_REGION_ENV).ok();
        Self::run_mavis_region(account, launch_level, inherited.as_deref())
    }

    /// The `MAVIS_REGION` a MiniMax Code run gets, `None` for none. The
    /// account's region when the launch names one. Otherwise, until every
    /// launch path names its account's region
    /// (`issues/2026-12-10-no-launch-path-carries-a-minimax-accounts-region-…`),
    /// a launch-level value, then an inherited one, is kept (blank counts as
    /// absent; `en` or `cn` in any case and padding, passed on as `en` or
    /// `cn`; any other value is refused, since `mcode` knows only those two),
    /// and with neither none is set: the adapter fails closed. Unset, `mcode` means China, as it did before the adapter set
    /// the variable, so a China account whose region the launch does not
    /// carry is never sent to the international services with its China key;
    /// a global account in that position keeps the China default until the
    /// region is carried.
    pub fn run_mavis_region(
        account: Option<MinimaxRegion>,
        launch_level: Option<&str>,
        inherited: Option<&str>,
    ) -> AgentResult<Option<String>> {
        if let Some(region) = account {
            return Ok(Some(region.mavis_region().to_string()));
        }
        let Some(value) = [launch_level, inherited]
            .into_iter()
            .flatten()
            .find(|value| !value.trim().is_empty())
        else {
            return Ok(None);
        };
        [MinimaxRegion::Global, MinimaxRegion::China]
            .into_iter()
            .map(MinimaxRegion::mavis_region)
            .find(|known| value.trim().eq_ignore_ascii_case(known))
            .map(|known| Some(known.to_string()))
            .ok_or_else(|| {
                AgentError::ConfigurationError(format!(
                    "unknown MiniMax Code region {MAVIS_REGION_ENV}={value:?} (expected `en` \
                     or `cn`); set {MAVIS_REGION_ENV} to one of them, or unset it"
                ))
            })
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
        config: AgentLaunchConfig,
        mode: MinimaxCodeLaunchMode,
    ) -> AgentResult<Command> {
        let prompt = config.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty());
        if matches!(mode, MinimaxCodeLaunchMode::Exec { .. }) && prompt.is_none() {
            return Err(AgentError::ConfigurationError(
                "a headless MiniMax Code turn needs a prompt (`mcode exec` reads none \
                 otherwise)"
                    .to_string(),
            ));
        }
        // Resolved before the home is written, so an unknown region refuses
        // the launch without leaving anything behind.
        let account = MinimaxRegion::for_launch(&config)?;
        let mavis_region = Self::launch_mavis_region(&config, account)?;
        Self::prepare_home(&config).await?;
        // An endpoint launch selects its model through `defaultModel`; a
        // `--model` flag would override it with a built-in provider's model.
        let model_flag = if Self::base_url(&config).is_some() {
            None
        } else {
            Self::model_flag(Self::requested_model(&config))
        };

        let mut cmd = binary_resolver::agent_command(&self.binary_path);
        match &mode {
            MinimaxCodeLaunchMode::Tui { session } => {
                if let Some(model) = &model_flag {
                    cmd.arg("--model").arg(model);
                }
                if let Some(id) = session {
                    cmd.arg("--session").arg(id);
                }
                crate::passthrough_args::append(&mut cmd, &config.passthrough_args);
                if let Some(prompt) = prompt {
                    // `--` keeps a prompt that starts with `-` a positional.
                    cmd.arg("--").arg(prompt);
                }
            }
            MinimaxCodeLaunchMode::Exec { session } => {
                cmd.arg("exec");
                cmd.arg("--cwd").arg(&config.working_dir);
                // `full` skips every approval; `smart` (the default) still
                // refuses risky calls headlessly. `ask` is refused by `exec`.
                let permission = if config.unrestricted { "full" } else { "smart" };
                cmd.arg("--permission").arg(permission);
                cmd.arg("--output-format").arg(Self::output_format(&config));
                if let Some(model) = &model_flag {
                    cmd.arg("--model").arg(model);
                }
                if let Some(id) = session {
                    cmd.arg("--session").arg(id);
                }
                crate::passthrough_args::append(&mut cmd, &config.passthrough_args);
                if let Some(prompt) = prompt {
                    cmd.arg("--").arg(prompt);
                }
            }
            MinimaxCodeLaunchMode::Acp => {
                cmd.arg("acp");
                crate::passthrough_args::append(&mut cmd, &config.passthrough_args);
            }
        }
        Self::apply_env(&mut cmd, &config, mavis_region.as_deref());
        // Last: the agent starts from a cleared environment plus the base
        // allowlist and what the launch set above (`crate::launch_env`).
        crate::launch_env::clear_inherited_env(&mut cmd, "minimax-code");
        Ok(cmd)
    }

    /// Build the account login command for `surface` without spawning it:
    /// `mcode login --region <r>` or `mcode acp login --region <r>`, where
    /// `<r>` is the launch's account region ([`MinimaxRegion::for_launch`]),
    /// else the region of the `MAVIS_REGION` the login runs with (`global`
    /// for `en`, `cn` for `cn`; [`Self::run_mavis_region`]). With neither, the
    /// flag is left out and `mcode` keeps its own default (China), as the
    /// runs do: it fails closed. An unknown region of either kind refuses the
    /// login, as it refuses a run. Nothing calls
    /// it yet: the region-explicit login is milestone M18's. Both commands
    /// default to China without the flag
    /// (spec § "Known issues and quirks"). The login runs in the launch's
    /// data directory with the same environment as a run, `MAVIS_REGION`
    /// included, so its device authorization goes to the region's account
    /// host and its credential lands under `auth/<buildEnv>/<region>/`.
    /// Nothing is written into the home: `mcode` creates its own login store.
    pub fn prepare_login(
        &self,
        config: &AgentLaunchConfig,
        surface: MinimaxCodeLoginSurface,
    ) -> AgentResult<Command> {
        let account = MinimaxRegion::for_launch(config)?;
        let mavis_region = Self::launch_mavis_region(config, account)?;
        // `launch_mavis_region` yields only `en` or `cn`.
        let region = account.or(match mavis_region.as_deref() {
            Some(region) if region == MinimaxRegion::China.mavis_region() => {
                Some(MinimaxRegion::China)
            }
            Some(_) => Some(MinimaxRegion::Global),
            None => None,
        });
        let mut cmd = binary_resolver::agent_command(&self.binary_path);
        if surface == MinimaxCodeLoginSurface::Acp {
            cmd.arg("acp");
        }
        cmd.arg("login");
        if let Some(region) = region {
            cmd.arg("--region").arg(region.login_region());
        }
        Self::apply_env(&mut cmd, config, mavis_region.as_deref());
        // The same environment as a run (see above): cleared, plus the base
        // allowlist and what the login set (`crate::launch_env`).
        crate::launch_env::clear_inherited_env(&mut cmd, "minimax-code");
        Ok(cmd)
    }

    /// Reject an archive member that is absolute, climbs out with `..`, or
    /// lies outside `.minimax/`, so an import can only restore MiniMax Code
    /// state.
    fn archive_is_confined_to_minimax_root(archive: &Path) -> AgentResult<()> {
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
            let confined = path.starts_with(MINIMAX_ROOT)
                && path.components().all(|c| matches!(c, Component::Normal(_)));
            if !confined {
                return Err(AgentError::SessionImportFailed(format!(
                    "archive member {path:?} is outside {MINIMAX_ROOT}/"
                )));
            }
        }
        Ok(())
    }

    /// Whether `relative` (a path below the data root) is regenerated by
    /// `mcode` on start or is a cache, so a session export leaves it out:
    /// observability logs, the model and plugin caches, the seeded built-in
    /// skills and agents, and the `rm`/trash shims it installs.
    fn is_export_excluded(relative: &Path) -> bool {
        const EXCLUDED: &[&str] = &[
            "v2/observability",
            "model-cache.json",
            "plugins/cache",
            ".builtin-skills",
            "agents/.builtin",
            "shims",
            "bin",
        ];
        EXCLUDED.iter().any(|prefix| relative.starts_with(prefix))
    }
}

impl Default for MinimaxCodeAgent {
    fn default() -> Self {
        Self::new()
    }
}

/// Name of the archive [`MinimaxCodeAgent::export_session`] writes into the
/// home.
const SESSION_ARCHIVE: &str = "minimax-code-session.tar.gz";

#[async_trait]
impl AgentExecutor for MinimaxCodeAgent {
    fn name(&self) -> &'static str {
        "minimax-code"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        let output = binary_resolver::agent_command(&self.binary_path)
            .arg("--version")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    AgentError::AgentNotFound(self.binary_path.clone())
                } else {
                    AgentError::VersionDetectionFailed(format!("`mcode --version` failed: {e}"))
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
        let mode = MinimaxCodeLaunchMode::for_config(&config);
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

    /// Refused: copying the operator's MiniMax login into another home is the
    /// credentials subsystem's decision (campaign M18), because a refresh in
    /// the copy may rotate the token the operator's own session holds.
    async fn copy_credentials(&self, _src_home: &Path, _dst_home: &Path) -> AgentResult<()> {
        Err(AgentError::CredentialCopyFailed(
            "MiniMax Code credentials are not copied between homes; route the launch to an \
             LLM endpoint or project an account with `ah credentials`"
                .to_string(),
        ))
    }

    /// The Token Plan key MiniMax Code's built-in provider reads by default,
    /// `MCODE_PROVIDER_API_KEY` (`mcode provider set-minimax-key`), when the
    /// operator's environment sets it. The operator's login store and
    /// `config.yaml` are deliberately not read.
    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        Ok(ah_proc_contain::server_secrets::var(MCODE_PROVIDER_API_KEY)
            .ok()
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty()))
    }

    /// Archive `<home>/.minimax/` into `<home>/minimax-code-session.tar.gz`,
    /// with paths relative to the home, so [`Self::import_session`] restores
    /// it into another home as it was, minus logs and caches `mcode`
    /// regenerates. Export a home only after its `mcode` process has exited,
    /// so the SQLite WAL files are checkpointed.
    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let home = home_dir.to_path_buf();
        let archive = home.join(SESSION_ARCHIVE);
        let archive_out = archive.clone();
        tokio::task::spawn_blocking(move || -> AgentResult<()> {
            let root = home.join(MINIMAX_ROOT);
            if !root.is_dir() {
                return Err(AgentError::SessionExportFailed(format!(
                    "No MiniMax Code state under {home:?} ({MINIMAX_ROOT})"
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
            let fail = |e: &dyn std::fmt::Display| {
                AgentError::SessionExportFailed(format!("Failed to archive {root:?}: {e}"))
            };
            // Depth-first, without following symlinks (a link is archived as
            // a link), skipping excluded subtrees.
            let mut pending = vec![root.clone()];
            while let Some(dir) = pending.pop() {
                let mut entries = std::fs::read_dir(&dir)
                    .and_then(|it| it.collect::<Result<Vec<_>, _>>())
                    .map_err(|e| fail(&e))?;
                entries.sort_by_key(std::fs::DirEntry::file_name);
                for entry in entries {
                    let path = entry.path();
                    let relative = path.strip_prefix(&root).map_err(|e| fail(&e))?;
                    if Self::is_export_excluded(relative) {
                        continue;
                    }
                    let name = Path::new(MINIMAX_ROOT).join(relative);
                    let file_type = entry.file_type().map_err(|e| fail(&e))?;
                    if file_type.is_dir() {
                        builder.append_dir(&name, &path).map_err(|e| fail(&e))?;
                        pending.push(path);
                    } else {
                        builder.append_path_with_name(&path, &name).map_err(|e| fail(&e))?;
                    }
                }
            }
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
        tokio::task::spawn_blocking(move || Self::archive_is_confined_to_minimax_root(&archive))
            .await
            .map_err(|e| AgentError::SessionImportFailed(format!("Import check failed: {e}")))??;
        import_directory(session_archive, home_dir).await
    }

    /// Normalize headless stdout.
    ///
    /// Measured with 0.7.6 against a local Anthropic Messages responder:
    ///
    /// - `--output-format json` prints one `exec.result` object on one line
    ///   (`status`, `output`, `sessionId`, `model`, `usage`, …).
    /// - `stream-json` prints one event per line (`exec.started`,
    ///   `session.started`, `turn.started`, `item.started|completed`,
    ///   `turn.completed`), ending with `exec.completed`, whose `result` is
    ///   the same `exec.result` object; a failure is a `turn.failed` event
    ///   or a result whose `status` is not `succeeded`.
    /// - `text` prints the reply itself.
    ///
    /// Only the result (or the failure) is surfaced: the streamed items
    /// before it repeat its content.
    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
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
        home.join(MINIMAX_ROOT)
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(MINIMAX_ROOT).join("v2")
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }
}

impl MinimaxCodeAgent {
    /// The event one headless record contributes, if any: a result's reply
    /// or failure, or a `turn.failed` event's error (see
    /// [`AgentExecutor::parse_output`]).
    fn record_event(record: &serde_json::Value) -> Option<AgentEvent> {
        let text = |value: Option<&serde_json::Value>| {
            value
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let error_message = |value: Option<&serde_json::Value>| {
            value.and_then(|error| text(Some(error)).or_else(|| text(error.get("message"))))
        };
        match record.get("type").and_then(|v| v.as_str()) {
            Some("turn.failed") => Some(AgentEvent::Error {
                message: error_message(record.get("error"))
                    .unwrap_or_else(|| "MiniMax Code turn failed".to_string()),
            }),
            Some("exec.completed") => record.get("result").and_then(Self::result_event),
            Some("exec.result") => Self::result_event(record),
            _ => None,
        }
    }

    /// The event an `exec.result` object stands for.
    fn result_event(result: &serde_json::Value) -> Option<AgentEvent> {
        let status = result.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let output = result.get("output").and_then(|v| v.as_str()).unwrap_or("");
        if status == "succeeded" {
            return Some(AgentEvent::Output {
                content: output.to_string(),
            });
        }
        let detail = result
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .map(str::to_string)
                    .or_else(|| e.get("message").and_then(|m| m.as_str()).map(str::to_string))
            })
            .filter(|s| !s.trim().is_empty());
        Some(AgentEvent::Error {
            message: match detail {
                Some(detail) => format!("MiniMax Code run {status}: {detail}"),
                None => format!("MiniMax Code run {status}"),
            },
        })
    }
}

/// Unit and real-binary tests.
///
/// Mocks: the real-binary test answers MiniMax Code's model requests with
/// [`tests::AnthropicResponder`], a minimal in-test Anthropic Messages server
/// that replies with one fixed text block (and answers `count_tokens`) — it
/// stands in for the LLM API proxy, which the M7 scenario tests use instead.
/// The output fixtures below are trimmed copies of what 0.7.6 printed against
/// that responder. When no binary is available (`AH_MCODE_BINARY` unset and
/// no `mcode` on `PATH`) the real-binary test records a tracked skip
/// (`ci_skip_tracker`) with the reason. Every run uses a throwaway HOME; no
/// real credential file is read and no key is printed.
#[cfg(all(test, feature = "minimax-code"))]
pub(crate) mod tests {
    use super::*;
    use ah_domain_types::{AgentOutputConfig, AgentUiStyle};
    use std::collections::HashMap;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::time::Duration;
    use tempfile::TempDir;

    /// A per-test log file holding the full output; a failure names it
    /// instead of printing it.
    struct TestLog {
        path: PathBuf,
    }

    impl TestLog {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-agents-minimax-code-test-logs");
            std::fs::create_dir_all(&dir).expect("create the test log directory");
            let path = dir.join(format!("{test}-{}.log", std::process::id()));
            std::fs::write(&path, "").expect("create the test log");
            Self { path }
        }

        fn record(&self, section: &str, text: &str) {
            let mut file =
                std::fs::OpenOptions::new().append(true).open(&self.path).expect("open the log");
            let _ = writeln!(file, "── {section} ──\n{text}");
        }

        #[track_caller]
        fn check(&self, condition: bool, message: &str) {
            if !condition {
                self.fail(message);
            }
        }

        #[track_caller]
        fn fail(&self, message: &str) -> ! {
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

    fn read_yaml(path: &Path) -> serde_yaml::Value {
        serde_yaml::from_slice(&std::fs::read(path).expect("read yaml")).expect("parse yaml")
    }

    fn yaml_at<'a>(value: &'a serde_yaml::Value, path: &[&str]) -> Option<&'a serde_yaml::Value> {
        path.iter().try_fold(value, |node, key| node.get(*key))
    }

    #[test]
    fn test_minimax_code_detect_version_parses() {
        let log = TestLog::new("test_minimax_code_detect_version_parses");
        // What `mcode --version` prints for the 0.7.6 npm build.
        let parsed = MinimaxCodeAgent::parse_version("0.7.6\n").expect("bare CLI version");
        log.check(parsed.version == "0.7.6", "the CLI version is kept");
        log.check(parsed.commit.is_none(), "no build label");
        for (input, want) in [
            ("0.7.9", "0.7.9"),
            ("v0.7.2\n", "0.7.2"),
            ("  0.8.0-beta.1  \n", "0.8.0-beta.1"),
        ] {
            let got = MinimaxCodeAgent::parse_version(input).expect(input).version;
            log.check(got == want, &format!("{input:?} -> {got}, want {want}"));
        }
        for refused in ["", "mmx 1.2.3", "error: unknown option", "v0", "0.7"] {
            log.check(
                MinimaxCodeAgent::parse_version(refused).is_err(),
                &format!("{refused:?} must not parse as a MiniMax Code version"),
            );
        }
    }

    #[test]
    fn test_minimax_code_credential_paths() {
        let log = TestLog::new("test_minimax_code_credential_paths");
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let paths = agent.credential_paths();
        log.check(
            paths
                == vec![
                    PathBuf::from(".minimax/auth"),
                    PathBuf::from(".minimax/config.yaml"),
                ],
            &format!("credential paths: {paths:?}"),
        );
        log.check(
            paths.iter().all(|p| p.is_relative()),
            "paths are home-relative",
        );
        let home = Path::new("/h");
        log.check(
            agent.config_dir(home) == home.join(".minimax"),
            "config dir",
        );
        log.check(
            agent.state_dir(home) == home.join(".minimax/v2"),
            "state dir",
        );
        log.check(agent.name() == "minimax-code", "adapter name");
    }

    /// The resolver's literal spelling and the adapter's constants agree.
    #[test]
    fn minimax_code_binary_resolution_matches_the_adapter_constants() {
        let log = TestLog::new("minimax_code_binary_resolution_matches_the_adapter_constants");
        let resolution =
            binary_resolver::launch_resolution(ah_domain_types::AgentSoftware::MinimaxCode)
                .expect("mcode launches from a local executable");
        log.check(resolution.binary == MCODE_BINARY, "binary name");
        log.check(
            resolution.override_env_var == MCODE_BINARY_OVERRIDE_ENV,
            "override variable",
        );
        let software = ah_domain_types::AgentSoftware::MinimaxCode;
        log.check(
            software.acp_binary_name() == MCODE_BINARY,
            "the ACP binary is the CLI",
        );
    }

    #[tokio::test]
    async fn minimax_code_exec_launch_routes_to_the_endpoint() {
        let log = TestLog::new("minimax_code_exec_launch_routes_to_the_endpoint");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = MinimaxCodeAgent::with_binary("/opt/mcode/bin/mcode");
        let mut config = base_config(home.path(), work.path())
            .prompt("fix the test")
            .api_server("http://127.0.0.1:4141")
            .api_key("sk-test-not-real")
            .model("MiniMax-M3.1")
            .passthrough_args(vec!["--max-steps".to_string(), "5".to_string()]);
        config.env_vars = vec![
            ("MAVIS_DATA_DIR".to_string(), "/elsewhere".to_string()),
            ("KEEP_ME".to_string(), "1".to_string()),
        ];
        let cmd = agent.prepare_launch(config).await.expect("prepare a headless launch");
        let argv = args(&cmd);
        log.record("argv", &format!("{argv:?}"));
        log.check(
            argv.first().map(String::as_str) == Some("exec"),
            "exec mode",
        );
        log.check(
            argv.ends_with(&["--".to_string(), "fix the test".to_string()]),
            "the prompt is the last positional",
        );
        log.check(
            value_after(&argv, "--permission") == Some("full"),
            "unrestricted -> --permission full",
        );
        log.check(
            value_after(&argv, "--output-format") == Some("stream-json"),
            "the output format maps through",
        );
        log.check(
            value_after(&argv, "--cwd") == Some(work.path().to_str().unwrap()),
            "--cwd is the working directory",
        );
        log.check(
            value_after(&argv, "--max-steps") == Some("5"),
            "passthrough arguments pass",
        );
        log.check(
            !argv.contains(&"--model".to_string()),
            "an endpoint launch selects its model in config.yaml, not with --model",
        );

        let env = envs(&cmd);
        let home_str = home.path().to_string_lossy().into_owned();
        for var in ["HOME", "USERPROFILE"] {
            log.check(
                env.get(var) == Some(&Some(home_str.clone())),
                &format!("{var} is the launch home"),
            );
        }
        log.check(
            env.get("MINIMAX_DATA_DIR")
                == Some(&Some(
                    home.path().join(".minimax").to_string_lossy().into_owned(),
                )),
            "MINIMAX_DATA_DIR is the launch home's .minimax",
        );
        for var in STRIPPED_ENV.iter().filter(|v| **v != "MINIMAX_DATA_DIR") {
            log.check(env.get(*var) == Some(&None), &format!("{var} is removed"));
        }
        log.check(
            env.get("KEEP_ME") == Some(&Some("1".to_string())),
            "launch env passes",
        );

        let config_path = home.path().join(CONFIG_FILE);
        let yaml = read_yaml(&config_path);
        log.record("config.yaml", &serde_yaml::to_string(&yaml).unwrap());
        log.check(
            yaml_at(&yaml, &["defaultModel"]).and_then(|v| v.as_str())
                == Some("custom_provider:agent-harbor/MiniMax-M3.1"),
            "the AH provider's model is the default",
        );
        let provider = yaml_at(&yaml, &["custom_provider", AH_PROVIDER_ID]).unwrap();
        log.check(
            provider
                == &MinimaxCodeAgent::custom_provider_yaml(
                    "http://127.0.0.1:4141",
                    "sk-test-not-real",
                    "MiniMax-M3.1",
                ),
            "the provider routes to the endpoint with the key and model",
        );
        log.check(
            yaml_at(&yaml, &["dataContribution", "enabled"]) == Some(&false.into()),
            "data contribution is off",
        );
        log.check(
            yaml_at(&yaml, &["permissionMode"]).and_then(|v| v.as_str())
                == Some("bypassPermissions"),
            "unrestricted -> bypassPermissions",
        );
        log.check(
            !home.path().join(MCP_FILE).exists(),
            "no mcp.json without servers",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&config_path).unwrap().permissions().mode() & 0o777;
            log.check(mode == 0o600, &format!("config.yaml mode {mode:o}"));
        }
    }

    /// MiniMax Code campaign M19: the REST executor hands MiniMax Code its
    /// provider key as `MCODE_PROVIDER_API_KEY` in the environment, never as
    /// `--llm-api-key`, so the nested launcher sees only a placeholder. The
    /// endpoint's custom provider then takes the exported key; a configured
    /// key still wins over it, and the placeholder is written only when no
    /// key is exported.
    #[tokio::test]
    async fn minimax_code_endpoint_key_follows_the_credential_precedence() {
        let log = TestLog::new("minimax_code_endpoint_key_follows_the_credential_precedence");
        let api_key_of = |config: AgentLaunchConfig| async move {
            let home = PathBuf::from(&config.home_dir);
            MinimaxCodeAgent::with_binary("mcode")
                .prepare_launch(config)
                .await
                .expect("prepare");
            let yaml = read_yaml(&home.join(CONFIG_FILE));
            yaml_at(
                &yaml,
                &["custom_provider", AH_PROVIDER_ID, "options", "apiKey"],
            )
            .and_then(|v| v.as_str())
            .map(str::to_string)
        };
        let work = TempDir::new().unwrap();
        let launch = |home: &TempDir| {
            base_config(home.path(), work.path())
                .prompt("hi")
                .api_server("http://127.0.0.1:9")
        };

        let home = TempDir::new().unwrap();
        let exported = launch(&home)
            .placeholder_api_key("custom-endpoint-placeholder")
            .env(MCODE_PROVIDER_API_KEY, "invented-exported-key");
        log.check(
            api_key_of(exported).await.as_deref() == Some("invented-exported-key"),
            "a placeholder launch writes the exported key",
        );

        let home = TempDir::new().unwrap();
        let configured = launch(&home)
            .api_key("invented-configured-key")
            .env(MCODE_PROVIDER_API_KEY, "invented-exported-key");
        log.check(
            api_key_of(configured).await.as_deref() == Some("invented-configured-key"),
            "a configured key wins over an exported one",
        );

        // The operator's own process environment is the other place an
        // exported key comes from; this case holds only without one.
        if crate::llm_credentials::exported_in_process_env(MCODE_PROVIDER_API_KEY).is_none() {
            let home = TempDir::new().unwrap();
            let none = launch(&home).placeholder_api_key("custom-endpoint-placeholder");
            log.check(
                api_key_of(none).await.as_deref() == Some("custom-endpoint-placeholder"),
                "with no exported key the custom provider gets the placeholder",
            );
        }
    }

    /// An endpoint launch without a key or model still writes a provider
    /// `mcode` accepts: a placeholder key and Agent Harbor's MiniMax default.
    /// An existing `config.yaml` keeps its other settings.
    #[tokio::test]
    async fn minimax_code_endpoint_without_key_or_model_merges_into_existing_config() {
        let log =
            TestLog::new("minimax_code_endpoint_without_key_or_model_merges_into_existing_config");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        std::fs::create_dir_all(home.path().join(".minimax")).unwrap();
        std::fs::write(
            home.path().join(CONFIG_FILE),
            "logLevel: debug\ndataContribution:\n  enabled: true\ncustom_provider:\n  mine:\n    api: openai-completions\n",
        )
        .unwrap();
        let config = base_config(home.path(), work.path())
            .prompt("hi")
            .unrestricted(false)
            .api_server("  http://127.0.0.1:9/  ");
        let cmd = MinimaxCodeAgent::with_binary("mcode")
            .prepare_launch(config)
            .await
            .expect("prepare");
        log.check(
            value_after(&args(&cmd), "--permission") == Some("smart"),
            "a restricted turn keeps smart approvals",
        );
        let yaml = read_yaml(&home.path().join(CONFIG_FILE));
        log.record("config.yaml", &serde_yaml::to_string(&yaml).unwrap());
        let options = yaml_at(&yaml, &["custom_provider", AH_PROVIDER_ID, "options"]).unwrap();
        log.check(
            options.get("apiKey").and_then(|v| v.as_str()) == Some(PLACEHOLDER_API_KEY),
            "placeholder key",
        );
        log.check(
            options.get("baseURL").and_then(|v| v.as_str()) == Some("http://127.0.0.1:9/"),
            "the endpoint is trimmed",
        );
        let default_model = ah_domain_types::model_defaults::provider_model("minimax");
        log.check(
            yaml_at(&yaml, &["defaultModel"]).and_then(|v| v.as_str())
                == Some(MinimaxCodeAgent::ah_default_model(&default_model).as_str()),
            "AH's MiniMax default model",
        );
        log.check(
            yaml_at(&yaml, &["logLevel"]).and_then(|v| v.as_str()) == Some("debug"),
            "other keys are kept",
        );
        log.check(
            yaml_at(&yaml, &["custom_provider", "mine"]).is_some(),
            "existing providers are kept",
        );
        log.check(
            yaml_at(&yaml, &["dataContribution", "enabled"]) == Some(&true.into()),
            "the home's own data-contribution choice is kept",
        );
        log.check(
            yaml_at(&yaml, &["permissionMode"]).is_none(),
            "a restricted launch leaves permissionMode alone",
        );
        log.check(
            MinimaxCodeAgent::config_yaml(Some(serde_yaml::Value::from(3)), None, false).is_err(),
            "a non-mapping config.yaml is refused",
        );
    }

    #[tokio::test]
    async fn minimax_code_tui_and_acp_launches() {
        let log = TestLog::new("minimax_code_tui_and_acp_launches");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let agent = MinimaxCodeAgent::with_binary("mcode");

        let tui = agent
            .prepare_launch(
                tui_config(home.path(), work.path()).prompt("-explain").model("MiniMax-M3"),
            )
            .await
            .expect("prepare the TUI with a prompt");
        let argv = args(&tui);
        log.record("tui argv", &format!("{argv:?}"));
        log.check(
            argv == vec!["--model", "minimax/MiniMax-M3", "--", "-explain"],
            "the TUI takes the model and the prompt as a positional",
        );

        let resumed = agent
            .prepare_launch_mode(
                tui_config(home.path(), work.path()).model("custom/x"),
                MinimaxCodeLaunchMode::Tui {
                    session: Some("mvs_abc".to_string()),
                },
            )
            .await
            .expect("prepare a TUI resume");
        log.check(
            args(&resumed) == vec!["--model", "custom/x", "--session", "mvs_abc"],
            &format!("TUI resume argv: {:?}", args(&resumed)),
        );

        let exec_resume = agent
            .prepare_launch_mode(
                base_config(home.path(), work.path()).prompt("continue"),
                MinimaxCodeLaunchMode::Exec {
                    session: Some("mvs_abc".to_string()),
                },
            )
            .await
            .expect("prepare a headless resume");
        log.check(
            value_after(&args(&exec_resume), "--session") == Some("mvs_abc"),
            "a headless turn resumes by id",
        );

        let acp = agent
            .prepare_launch_mode(
                tui_config(home.path(), work.path()),
                MinimaxCodeLaunchMode::Acp,
            )
            .await
            .expect("prepare ACP");
        log.check(args(&acp) == vec!["acp"], "ACP is `mcode acp`");
        log.check(
            envs(&acp).get("MINIMAX_DATA_DIR").is_some_and(Option::is_some),
            "ACP runs in the launch data dir",
        );

        let empty = agent.prepare_launch(base_config(home.path(), work.path())).await;
        log.check(
            empty.is_err(),
            "a headless turn without a prompt is refused",
        );
        log.check(
            MinimaxCodeAgent::model_flag(Some("  ")).is_none(),
            "a blank model names none",
        );
    }

    /// Regression test for the adapter that set no `MAVIS_REGION` (spec
    /// § "Known issues and quirks", recorded 2026-11-30): `mcode` picks its
    /// region from `MAVIS_REGION` and falls back to China when it is unset
    /// (spec § "Measured behaviour", Hosts), so every launch
    /// surface carries the account's region: `en` for a `global` account, `cn`
    /// for a `cn` one. A region the launch's own `env_vars` spell as
    /// `MAVIS_REGION` does not displace the account's; when the launch names no
    /// account region it is kept, because it may be the only thing sending a
    /// China account to China. `MINIMAX_DATA_DIR` is the control: it is set on
    /// every launch whatever the region.
    #[tokio::test]
    async fn minimax_code_every_launch_carries_the_accounts_mavis_region() {
        let log = TestLog::new("minimax_code_every_launch_carries_the_accounts_mavis_region");
        let agent = MinimaxCodeAgent::with_binary("mcode");
        // (account region as the launch names it, the MAVIS_REGION expected)
        let accounts: [(Option<&str>, &str); 4] = [
            (None, "en"),
            (Some("global"), "en"),
            (Some(" CN "), "cn"),
            (Some("cn"), "cn"),
        ];
        for (account_region, expected) in accounts {
            let surfaces: [(&str, Option<&str>, MinimaxCodeLaunchMode); 4] = [
                ("tui", None, MinimaxCodeLaunchMode::Tui { session: None }),
                ("exec", None, MinimaxCodeLaunchMode::Exec { session: None }),
                (
                    "exec at an endpoint",
                    Some("http://127.0.0.1:4141"),
                    MinimaxCodeLaunchMode::Exec { session: None },
                ),
                ("acp", None, MinimaxCodeLaunchMode::Acp),
            ];
            for (surface, endpoint, mode) in surfaces {
                let home = TempDir::new().unwrap();
                let work = TempDir::new().unwrap();
                let mut config = base_config(home.path(), work.path()).prompt("hello");
                if let Some(endpoint) = endpoint {
                    config = config.api_server(endpoint);
                }
                // A stray launch-level MAVIS_REGION naming the other region.
                let stray = if expected == "en" { "cn" } else { "en" };
                config.env_vars = vec![("MAVIS_REGION".to_string(), stray.to_string())];
                if let Some(region) = account_region {
                    config
                        .env_vars
                        .push((MINIMAX_ACCOUNT_REGION_ENV.to_string(), region.to_string()));
                }
                let cmd = agent
                    .prepare_launch_mode(config, mode)
                    .await
                    .unwrap_or_else(|err| log.fail(&format!("prepare {surface}: {err}")));
                let env = envs(&cmd);
                log.record(
                    &format!("{surface}, account region {account_region:?}"),
                    &format!("{env:?}"),
                );
                log.check(
                    env.get("MINIMAX_DATA_DIR").is_some_and(Option::is_some),
                    &format!("{surface}: MINIMAX_DATA_DIR is set (control)"),
                );
                // Without an account region, the launch-level value stands.
                let expected = if account_region.is_some() {
                    expected
                } else {
                    stray
                };
                log.check(
                    env.get("MAVIS_REGION") == Some(&Some(expected.to_string())),
                    &format!(
                        "{surface}, account region {account_region:?}: MAVIS_REGION is \
                         {expected}, got {:?}",
                        env.get("MAVIS_REGION")
                    ),
                );
            }
        }
    }

    /// Set only in the child processes of
    /// [`minimax_code_inherited_region_variables_decide_nothing_for_an_account`]:
    /// the `MAVIS_REGION` the probe's launch must carry, and the account region
    /// its launch names (`-` for none).
    const PROBE_EXPECT_ENV: &str = "AH_MINIMAX_TEST_PROBE_EXPECT";
    const PROBE_ACCOUNT_ENV: &str = "AH_MINIMAX_TEST_PROBE_ACCOUNT";

    /// The child half of the tests below. Run on its own (no
    /// [`PROBE_EXPECT_ENV`]) it checks nothing; run by them it prepares every
    /// launch surface (TUI, `exec`, `exec` at an endpoint, ACP) and both
    /// logins in the environment the parent gave it, and checks the
    /// `MAVIS_REGION` each one's `mcode` sees (`-`: none, which `mcode` reads
    /// as China) and each login's `--region` (none when `MAVIS_REGION` is
    /// none, `global` for `en`, `cn` for `cn`). `!` expects every launch and
    /// login to be refused for an unknown `MAVIS_REGION`.
    #[tokio::test]
    async fn minimax_code_region_probe_child() {
        let Ok(expected) = std::env::var(PROBE_EXPECT_ENV) else {
            return;
        };
        let expected = (expected != "-").then_some(expected);
        let expected_login = match expected.as_deref() {
            Some("cn") => Some("cn"),
            Some("en") => Some("global"),
            _ => None,
        };
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let config = |endpoint: Option<&str>| {
            let mut config = base_config(home.path(), work.path()).prompt("hello");
            if let Some(endpoint) = endpoint {
                config = config.api_server(endpoint);
            }
            match std::env::var(PROBE_ACCOUNT_ENV).as_deref() {
                Ok("-") | Err(_) => {}
                Ok(region) => config
                    .env_vars
                    .push((MINIMAX_ACCOUNT_REGION_ENV.to_string(), region.to_string())),
            }
            config
        };
        // The child inherits what the command does not set, so an unset
        // entry means the inherited value reaches `mcode`.
        let seen = |cmd: &Command| match envs(cmd).get(MAVIS_REGION_ENV) {
            Some(Some(value)) => Some(value.clone()),
            Some(None) => None,
            None => std::env::var(MAVIS_REGION_ENV).ok().filter(|v| !v.trim().is_empty()),
        };
        let surfaces: [(&str, Option<&str>, MinimaxCodeLaunchMode); 4] = [
            ("tui", None, MinimaxCodeLaunchMode::Tui { session: None }),
            ("exec", None, MinimaxCodeLaunchMode::Exec { session: None }),
            (
                "exec at an endpoint",
                Some("http://127.0.0.1:4141"),
                MinimaxCodeLaunchMode::Exec { session: None },
            ),
            ("acp", None, MinimaxCodeLaunchMode::Acp),
        ];
        // `!`: the MAVIS_REGION is not one mcode knows, so every launch and
        // login is refused, naming the variable, and the home is not written.
        if expected.as_deref() == Some("!") {
            let refused = |result: AgentResult<Command>, what: &str| match result {
                Err(AgentError::ConfigurationError(msg)) if msg.contains(MAVIS_REGION_ENV) => {}
                other => panic!(
                    "{what}: expected a refusal naming {MAVIS_REGION_ENV}, got {:?}",
                    other.map(|cmd| envs(&cmd).get(MAVIS_REGION_ENV).cloned())
                ),
            };
            for (surface, endpoint, mode) in surfaces {
                refused(
                    agent.prepare_launch_mode(config(endpoint), mode).await,
                    surface,
                );
            }
            for surface in [MinimaxCodeLoginSurface::Cli, MinimaxCodeLoginSurface::Acp] {
                refused(
                    agent.prepare_login(&config(None), surface),
                    &format!("{surface:?} login"),
                );
            }
            assert!(
                !home.path().join(CONFIG_FILE).exists(),
                "a refused launch writes no config.yaml"
            );
            return;
        }
        for (surface, endpoint, mode) in surfaces {
            let cmd = agent
                .prepare_launch_mode(config(endpoint), mode)
                .await
                .expect("prepare the probe launch");
            assert_eq!(
                seen(&cmd),
                expected,
                "{surface}: the MAVIS_REGION mcode sees"
            );
        }
        for surface in [MinimaxCodeLoginSurface::Cli, MinimaxCodeLoginSurface::Acp] {
            let cmd = agent.prepare_login(&config(None), surface).expect("prepare the login");
            let argv = args(&cmd);
            assert_eq!(
                seen(&cmd),
                expected,
                "{surface:?} login: the MAVIS_REGION mcode sees"
            );
            assert_eq!(
                value_after(&argv, "--region"),
                expected_login,
                "{surface:?} login: --region in {argv:?}"
            );
        }
    }

    /// Run [`minimax_code_region_probe_child`] in a child process of this test
    /// binary with exactly these inherited variables, expecting `mcode` to
    /// see `expected` (`-`: no `MAVIS_REGION`), so no test changes this
    /// process's environment.
    fn run_region_probe(
        log: &TestLog,
        inherited_account: Option<&str>,
        inherited_mavis: Option<&str>,
        account: &str,
        expected: &str,
    ) {
        let exe = std::env::current_exe().expect("the test binary");
        let mut child = std::process::Command::new(&exe);
        child
            .args([
                "--exact",
                "minimax_code::tests::minimax_code_region_probe_child",
                "--test-threads=1",
            ])
            .env_remove(MINIMAX_ACCOUNT_REGION_ENV)
            .env_remove(MAVIS_REGION_ENV)
            .env(PROBE_EXPECT_ENV, expected)
            .env(PROBE_ACCOUNT_ENV, account);
        if let Some(value) = inherited_account {
            child.env(MINIMAX_ACCOUNT_REGION_ENV, value);
        }
        if let Some(value) = inherited_mavis {
            child.env(MAVIS_REGION_ENV, value);
        }
        let output = {
            use ah_process_output::ReliableOutput as _;
            child.reliable_output().expect("run the probe")
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let case = format!(
            "inherited {MINIMAX_ACCOUNT_REGION_ENV}={inherited_account:?}, \
             inherited {MAVIS_REGION_ENV}={inherited_mavis:?}, account {account}"
        );
        log.record(
            &case,
            &format!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr)),
        );
        log.check(
            stdout.contains("1 passed"),
            &format!("{case}: the probe ran and passed, expecting MAVIS_REGION={expected}"),
        );
    }

    /// Landing condition for the MAVIS_REGION fix: it fails closed. Until the
    /// launch names its account's region (nothing exports it yet), a launch
    /// with no region at all must not run as `global`: it gets no
    /// `MAVIS_REGION`, and a login no `--region`, which is what `mcode` did
    /// before the fix (China). A China account is then never sent to the
    /// international services with its China key. Every launch surface and
    /// both logins are checked, with nothing inherited, with only an
    /// inherited `AH_MINIMAX_REGION` (a daemon's, which names no account),
    /// and with only blank values.
    #[test]
    fn minimax_code_a_launch_without_an_account_region_never_falls_back_to_global() {
        let log = TestLog::new(
            "minimax_code_a_launch_without_an_account_region_never_falls_back_to_global",
        );
        run_region_probe(&log, None, None, "-", "-");
        run_region_probe(&log, Some("global"), None, "-", "-");
        run_region_probe(&log, Some("cn"), Some(" "), "-", "-");
    }

    /// `mcode` knows only `en` and `cn`. A `MAVIS_REGION` that would reach it
    /// with any other value (given at launch level or inherited, with no
    /// account region to override it) refuses the launch and the login with
    /// an error naming the variable, before the home is written, rather than
    /// being passed on for `mcode` to read as it likes. A known account
    /// region still overrides it, and any letter case of `en`/`cn` is
    /// accepted and passed on in lower case.
    #[test]
    fn minimax_code_an_unknown_mavis_region_is_refused() {
        let log = TestLog::new("minimax_code_an_unknown_mavis_region_is_refused");
        run_region_probe(&log, None, Some("eu"), "-", "!");
        run_region_probe(&log, None, Some("global"), "-", "!");
        run_region_probe(&log, None, Some(" CN "), "-", "cn");
        run_region_probe(&log, Some("cn"), Some("eu"), "cn", "cn");
    }

    /// An unknown launch-level `MAVIS_REGION` is refused the same way.
    #[tokio::test]
    async fn minimax_code_an_unknown_launch_level_mavis_region_is_refused() {
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let mut config = base_config(home.path(), work.path()).prompt("hello");
        config.env_vars = vec![(MAVIS_REGION_ENV.to_string(), "us".to_string())];
        let launch = agent
            .prepare_launch_mode(
                config.clone(),
                MinimaxCodeLaunchMode::Exec { session: None },
            )
            .await;
        assert!(
            matches!(&launch, Err(AgentError::ConfigurationError(msg))
                if msg.contains(MAVIS_REGION_ENV) && msg.contains("\"us\"")),
            "an unknown MAVIS_REGION refuses the launch: {:?}",
            launch.as_ref().err()
        );
        assert!(
            matches!(agent.prepare_login(&config, MinimaxCodeLoginSurface::Cli),
                Err(AgentError::ConfigurationError(msg)) if msg.contains(MAVIS_REGION_ENV)),
            "an unknown MAVIS_REGION refuses the login"
        );
        assert!(
            !home.path().join(CONFIG_FILE).exists(),
            "a refused launch writes no config.yaml"
        );
    }

    /// Review findings on the MAVIS_REGION fix. (1) Until the launch names its
    /// account's region, an inherited `MAVIS_REGION` is kept, and none is set
    /// when none exists: unset, `mcode` meant China, which was right for a
    /// China account. (3) An `AH_MINIMAX_REGION` in the launcher's own
    /// environment is no account's region: a daemon serving several accounts
    /// must not apply it to a launch that names none. Each case runs the probe
    /// above in a child process with exactly these variables, so the test
    /// never changes this process's environment.
    #[test]
    fn minimax_code_inherited_region_variables_decide_nothing_for_an_account() {
        let log =
            TestLog::new("minimax_code_inherited_region_variables_decide_nothing_for_an_account");
        // (inherited AH_MINIMAX_REGION, inherited MAVIS_REGION, launch's
        // account region, the MAVIS_REGION mcode must see; `-`: none)
        let cases: [(Option<&str>, Option<&str>, &str, &str); 6] = [
            (None, None, "-", "-"),
            (Some("cn"), None, "-", "-"),
            (None, Some("cn"), "-", "cn"),
            (Some("cn"), Some("cn"), "global", "en"),
            (None, Some("en"), "cn", "cn"),
            (Some("global"), Some("cn"), "-", "cn"),
        ];
        for (inherited_account, inherited_mavis, account, expected) in cases {
            run_region_probe(&log, inherited_account, inherited_mavis, account, expected);
        }
    }

    /// The account region's vocabulary is the MiniMax recipe's (`global`,
    /// `cn`, trimmed, any case); a launch-level value wins over an inherited
    /// one, a blank one counts as absent, and an absent one names none.
    #[test]
    fn minimax_region_parses_the_account_companion_and_its_precedence() {
        use MinimaxRegion::{China, Global};
        for (value, expected) in [
            ("global", Global),
            (" Global ", Global),
            ("cn", China),
            ("CN", China),
        ] {
            assert_eq!(
                MinimaxRegion::parse(value).ok(),
                Some(expected),
                "{value:?}"
            );
        }
        for value in ["en", "china", "us", "global,cn"] {
            assert!(MinimaxRegion::parse(value).is_err(), "{value:?} is refused");
        }
        assert_eq!(MinimaxRegion::default(), Global);
        // Only the launch's own variables name its account: an inherited
        // AH_MINIMAX_REGION (a daemon's own environment) applies to none, so
        // `from_launch` takes no inherited value at all (the end-to-end
        // check is `minimax_code_inherited_region_variables_decide_nothing_for_an_account`).
        let cases: [(Option<&str>, Option<MinimaxRegion>); 5] = [
            (None, None),
            (Some(""), None),
            (Some("  "), None),
            (Some("global"), Some(Global)),
            (Some("cn"), Some(China)),
        ];
        for (launch, expected) in cases {
            assert_eq!(
                MinimaxRegion::from_launch(launch).ok(),
                Some(expected),
                "launch {launch:?}"
            );
        }
        assert!(MinimaxRegion::from_launch(Some("mars")).is_err());
        // (account, launch-level MAVIS_REGION, inherited MAVIS_REGION, run);
        // a run of `None` sets no MAVIS_REGION (fails closed; `mcode` means
        // China).
        type Run<'a> = (
            Option<MinimaxRegion>,
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
        );
        let runs: [Run; 9] = [
            (Some(Global), Some("cn"), Some("cn"), Some("en")),
            (Some(China), Some("en"), None, Some("cn")),
            (None, Some("cn"), Some("en"), Some("cn")),
            (None, None, Some("cn"), Some("cn")),
            (None, Some(" "), Some("cn"), Some("cn")),
            (None, Some(""), Some(""), None),
            (None, None, None, None),
            (None, Some(" EN "), None, Some("en")),
            // A known account region overrides an unknown value.
            (Some(China), Some("eu"), Some("eu"), Some("cn")),
        ];
        for (account, launch_level, inherited, expected) in runs {
            assert_eq!(
                MinimaxCodeAgent::run_mavis_region(account, launch_level, inherited)
                    .expect("a known region")
                    .as_deref(),
                expected,
                "account {account:?}, launch {launch_level:?}, inherited {inherited:?}"
            );
        }
        for (launch_level, inherited) in [
            (Some("eu"), None),
            (None, Some("global")),
            (Some("x"), Some("cn")),
        ] {
            assert!(
                matches!(
                    MinimaxCodeAgent::run_mavis_region(None, launch_level, inherited),
                    Err(AgentError::ConfigurationError(msg)) if msg.contains(MAVIS_REGION_ENV)
                ),
                "launch {launch_level:?}, inherited {inherited:?} is refused"
            );
        }
        assert_eq!(
            (Global.mavis_region(), Global.login_region()),
            ("en", "global")
        );
        assert_eq!((China.mavis_region(), China.login_region()), ("cn", "cn"));

        // The last launch-level entry wins, as it would in the child's
        // environment.
        let home = TempDir::new().unwrap();
        let mut config = base_config(home.path(), home.path());
        config.env_vars = vec![
            (MINIMAX_ACCOUNT_REGION_ENV.to_string(), "global".to_string()),
            (MINIMAX_ACCOUNT_REGION_ENV.to_string(), "cn".to_string()),
        ];
        assert_eq!(MinimaxRegion::for_launch(&config).ok(), Some(Some(China)));
    }

    /// `mcode login` and `mcode acp login` default to China without
    /// `--region`, so both name the account's region, and run with its
    /// `MAVIS_REGION` in the launch data directory.
    #[test]
    fn minimax_code_logins_pass_the_accounts_region() {
        let log = TestLog::new("minimax_code_logins_pass_the_accounts_region");
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let surfaces = [
            (MinimaxCodeLoginSurface::Cli, vec!["login"]),
            (MinimaxCodeLoginSurface::Acp, vec!["acp", "login"]),
        ];
        // (account region, launch-level MAVIS_REGION, --region, MAVIS_REGION)
        let accounts: [(Option<&str>, Option<&str>, &str, &str); 4] = [
            (None, Some("cn"), "cn", "cn"),
            (Some("global"), Some("cn"), "global", "en"),
            (Some("cn"), None, "cn", "cn"),
            (Some("cn"), Some("en"), "cn", "cn"),
        ];
        for (surface, words) in &surfaces {
            for (account_region, launch_mavis, flag, mavis) in accounts {
                let mut config = base_config(home.path(), work.path());
                if let Some(region) = account_region {
                    config
                        .env_vars
                        .push((MINIMAX_ACCOUNT_REGION_ENV.to_string(), region.to_string()));
                }
                if let Some(value) = launch_mavis {
                    config.env_vars.push((MAVIS_REGION_ENV.to_string(), value.to_string()));
                }
                let cmd = agent
                    .prepare_login(&config, *surface)
                    .unwrap_or_else(|err| log.fail(&format!("prepare {surface:?}: {err}")));
                let argv = args(&cmd);
                let env = envs(&cmd);
                log.record(
                    &format!("{surface:?}, account region {account_region:?}"),
                    &format!("{argv:?}\n{env:?}"),
                );
                let mut expected: Vec<String> = words.iter().map(|w| w.to_string()).collect();
                expected.extend(["--region".to_string(), flag.to_string()]);
                log.check(argv == expected, &format!("{surface:?} argv {argv:?}"));
                log.check(
                    env.get(MAVIS_REGION_ENV) == Some(&Some(mavis.to_string())),
                    &format!("{surface:?}: MAVIS_REGION {mavis}"),
                );
                log.check(
                    env.get("MINIMAX_DATA_DIR")
                        == Some(&Some(
                            home.path().join(MINIMAX_ROOT).to_string_lossy().into_owned(),
                        )),
                    &format!("{surface:?}: the login runs in the launch data dir"),
                );
            }
        }
        log.check(
            std::fs::read_dir(home.path()).unwrap().next().is_none(),
            "preparing a login writes nothing into the home",
        );
    }

    /// A region other than `global` or `cn` refuses the launch and the login
    /// before anything is written, as onboarding refuses it.
    #[tokio::test]
    async fn minimax_code_unknown_account_region_is_refused() {
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let mut config = base_config(home.path(), work.path())
            .prompt("hello")
            .api_server("http://127.0.0.1:4141");
        config.env_vars = vec![(MINIMAX_ACCOUNT_REGION_ENV.to_string(), "en".to_string())];
        let launch = agent
            .prepare_launch_mode(
                config.clone(),
                MinimaxCodeLaunchMode::Exec { session: None },
            )
            .await;
        assert!(
            matches!(&launch, Err(AgentError::ConfigurationError(msg)) if msg.contains("\"en\"")),
            "an unknown region refuses the launch: {:?}",
            launch.as_ref().err()
        );
        assert!(
            agent.prepare_login(&config, MinimaxCodeLoginSurface::Cli).is_err(),
            "an unknown region refuses the login"
        );
        assert!(
            !home.path().join(CONFIG_FILE).exists(),
            "a refused launch writes no config.yaml"
        );
    }

    /// The caller's own home is never written to: an endpoint or MCP servers
    /// on such a launch are refused, and a plain launch writes nothing.
    #[tokio::test]
    async fn minimax_code_callers_own_home_is_never_written() {
        let log = TestLog::new("minimax_code_callers_own_home_is_never_written");
        let Some(own_home) = ah_core::user_home::resolve_os_account_home() else {
            ci_skip_tracker::skip_void!("this host has no resolvable account home");
        };
        let work = TempDir::new().unwrap();
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let stamp =
            || std::fs::metadata(own_home.join(CONFIG_FILE)).ok().map(|m| m.modified().ok());
        let before = stamp();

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
        log.check(before == stamp(), "~/.minimax/config.yaml is untouched");
    }

    /// A launch with snapshot and activity commands gets Agent Harbor's hook
    /// plugin in the `local` marketplace, in the Claude-Code-compatible shape
    /// MiniMax Code reads; a later launch of the same home without them
    /// removes it; the caller's own home never gets one.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn minimax_code_snapshot_and_activity_hooks_become_a_local_plugin() {
        let log = TestLog::new("minimax_code_snapshot_and_activity_hooks_become_a_local_plugin");
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        // SAFETY: serial(env) — no other test reads the variable meanwhile.
        unsafe { std::env::remove_var("AH_RECORDER_IPC_SOCKET") };
        let agent = MinimaxCodeAgent::with_binary("mcode");
        agent
            .prepare_launch(
                base_config(home.path(), work.path())
                    .prompt("hi")
                    .snapshot_cmd("ah agent fs snapshot")
                    .activity_cmd("ah agent notify"),
            )
            .await
            .expect("prepare");
        let plugin = home.path().join(AH_PLUGIN_DIR);
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(plugin.join(".claude-plugin/plugin.json")).unwrap(),
        )
        .unwrap();
        log.check(
            manifest["name"] == "agent-harbor",
            "the manifest names the plugin",
        );
        let hooks: serde_json::Value =
            serde_json::from_slice(&std::fs::read(plugin.join("hooks/hooks.json")).unwrap())
                .unwrap();
        log.record("hooks", &serde_json::to_string_pretty(&hooks).unwrap());
        let events = &hooks["hooks"];
        let post = &events["PostToolUse"][0];
        log.check(post["matcher"] == "Bash|Write|Edit", "PostToolUse matcher");
        log.check(
            post["hooks"][0]["type"] == "command"
                && post["hooks"][0]["command"] == "ah agent fs snapshot || true",
            "PostToolUse runs the snapshot command",
        );
        log.check(
            events["Stop"][0]["hooks"][0]["command"]
                == "ah agent notify --activity awaiting-input || true",
            "Stop reports awaiting input",
        );
        log.check(
            events["UserPromptSubmit"][0]["hooks"][0]["command"]
                == "ah agent notify --activity resumed || true",
            "UserPromptSubmit reports the resumed turn",
        );

        agent
            .prepare_launch(base_config(home.path(), work.path()).prompt("hi"))
            .await
            .expect("prepare without hooks");
        log.check(
            !plugin.exists(),
            "a launch without hooks removes the stale plugin",
        );

        if let Some(own_home) = ah_core::user_home::resolve_os_account_home() {
            let own_plugin = own_home.join(AH_PLUGIN_DIR);
            let existed = own_plugin.exists();
            agent
                .prepare_launch(
                    base_config(&own_home, work.path())
                        .prompt("hi")
                        .snapshot_cmd("ah agent fs snapshot"),
                )
                .await
                .expect("a hooked launch on the caller's own home is allowed");
            log.check(
                own_plugin.exists() == existed,
                "the caller's own ~/.minimax gets no plugin",
            );
        }
    }

    #[tokio::test]
    async fn minimax_code_mcp_servers_become_mcp_json_entries() {
        let log = TestLog::new("minimax_code_mcp_servers_become_mcp_json_entries");
        let mut stdio = stdio_server("local", "node", vec!["server.mjs".to_string()]);
        stdio.env = Some(HashMap::from([("TOKEN".to_string(), "t".to_string())]));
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
            "mcpServers": { "kept": { "command": "x" } },
            "other": 1
        });
        let mcp =
            MinimaxCodeAgent::mcp_json(Some(existing), &[stdio.clone(), http, sse]).expect("merge");
        log.record("mcp.json", &mcp.to_string());
        log.check(
            mcp.pointer("/other") == Some(&serde_json::json!(1)),
            "other keys kept",
        );
        log.check(
            mcp.pointer("/mcpServers/kept").is_some(),
            "existing servers kept",
        );
        log.check(
            mcp.pointer("/mcpServers/local")
                == Some(&serde_json::json!({
                    "command": "node", "args": ["server.mjs"], "env": { "TOKEN": "t" }
                })),
            "stdio entry",
        );
        log.check(
            mcp.pointer("/mcpServers/remote")
                == Some(&serde_json::json!({
                    "type": "http", "url": "https://example.invalid/mcp",
                    "headers": { "X-Key": "k" }
                })),
            "http entry",
        );
        log.check(
            mcp.pointer("/mcpServers/legacy/type") == Some(&serde_json::json!("sse")),
            "sse entry",
        );
        let mut broken = stdio_server("broken", "", vec![]);
        broken.command = None;
        log.check(
            MinimaxCodeAgent::mcp_servers_json(&[broken]).is_err(),
            "a stdio server without a command is refused",
        );
        log.check(
            MinimaxCodeAgent::mcp_json(Some(serde_json::json!([1])), &[]).is_err(),
            "a non-object mcp.json is refused",
        );

        // An isolated launch writes them into the data dir.
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        MinimaxCodeAgent::with_binary("mcode")
            .prepare_launch(
                base_config(home.path(), work.path()).prompt("hi").mcp_servers(vec![stdio]),
            )
            .await
            .expect("prepare");
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.path().join(MCP_FILE)).unwrap()).unwrap();
        log.check(
            written.pointer("/mcpServers/local/command") == Some(&serde_json::json!("node")),
            "mcp.json is written into the launch home",
        );
    }

    #[test]
    fn minimax_code_parse_output_reads_measured_shapes() {
        let log = TestLog::new("minimax_code_parse_output_reads_measured_shapes");
        let agent = MinimaxCodeAgent::with_binary("mcode");
        // `--output-format json`: one exec.result object (0.7.6, trimmed).
        let json = r#"{"schemaVersion":1,"type":"exec.result","runId":"exec_turn_1","sessionId":"mvs_b5fc","turnId":"turn_1","status":"succeeded","output":"hello from mcode test","usage":{"inputTokens":1,"outputTokens":4,"totalTokens":5},"durationMs":483}"#;
        let events = agent.parse_output(json.as_bytes()).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "hello from mcode test"),
            &format!("json result: {events:?}"),
        );
        // `stream-json` success: items, then turn.completed and exec.completed.
        let stream = concat!(
            "{\"schemaVersion\":1,\"sequence\":1,\"sessionId\":\"mvs_1\",\"type\":\"exec.started\"}\n",
            "{\"schemaVersion\":1,\"sequence\":4,\"sessionId\":\"mvs_1\",\"type\":\"item.started\",\"item\":{\"id\":\"m:message\",\"type\":\"agent_message\",\"contentDelta\":\"hello from mcode test\"}}\n",
            "{\"schemaVersion\":1,\"sequence\":5,\"sessionId\":\"mvs_1\",\"type\":\"item.completed\",\"item\":{\"id\":\"m:message\",\"type\":\"agent_message\",\"content\":\"hello from mcode test\"}}\n",
            "{\"schemaVersion\":1,\"sequence\":6,\"sessionId\":\"mvs_1\",\"type\":\"turn.completed\",\"durationMs\":581}\n",
            "{\"schemaVersion\":1,\"sequence\":7,\"sessionId\":\"mvs_1\",\"type\":\"exec.completed\",\"result\":{\"schemaVersion\":1,\"type\":\"exec.result\",\"sessionId\":\"mvs_1\",\"status\":\"succeeded\",\"output\":\"hello from mcode test\"}}\n",
        );
        let events = agent.parse_output(stream.as_bytes()).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "hello from mcode test"),
            &format!("stream result: {events:?}"),
        );
        // A failed run: a turn.failed event and a non-succeeded result.
        let failed = concat!(
            "{\"type\":\"turn.failed\",\"sessionId\":\"mvs_0\",\"error\":{\"message\":\"Provider rejected the request\"}}\n",
            "{\"type\":\"exec.completed\",\"result\":{\"type\":\"exec.result\",\"status\":\"failed\",\"output\":\"\",\"error\":{\"message\":\"Provider rejected the request\"}}}\n",
        );
        let events = agent.parse_output(failed.as_bytes()).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Error { message: a }, AgentEvent::Error { message: b }]
                if a == "Provider rejected the request"
                    && b == "MiniMax Code run failed: Provider rejected the request"),
            &format!("failure: {events:?}"),
        );
        // Text output is the reply.
        let events = agent.parse_output(b"hello from mcode test\n").unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "hello from mcode test"),
            &format!("text: {events:?}"),
        );
        log.check(agent.parse_output(b"").unwrap().is_empty(), "empty output");
    }

    #[tokio::test]
    async fn test_minimax_code_session_export_import_roundtrip_is_confined() {
        let log = TestLog::new("test_minimax_code_session_export_import_roundtrip_is_confined");
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let src = TempDir::new().unwrap();
        let session = src.path().join(".minimax/v2/sessions/2026/11/24/05-53-53-951-session_x");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(session.join("messages.jsonl"), b"{}\n").unwrap();
        let logs = src.path().join(".minimax/v2/observability/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("runtime.log"), b"noise").unwrap();
        std::fs::write(src.path().join(".minimax/model-cache.json"), b"{}").unwrap();
        std::fs::write(src.path().join("outside.txt"), b"not exported").unwrap();
        let archive = agent.export_session(src.path()).await.expect("export");
        let dst = TempDir::new().unwrap();
        agent.import_session(&archive, dst.path()).await.expect("import");
        log.check(
            std::fs::read(
                dst.path()
                    .join(".minimax/v2/sessions/2026/11/24/05-53-53-951-session_x/messages.jsonl"),
            )
            .ok()
            .as_deref()
                == Some(b"{}\n".as_slice()),
            "the session history round-trips",
        );
        log.check(
            !dst.path().join(".minimax/v2/observability").exists(),
            "logs are not exported",
        );
        log.check(
            !dst.path().join(".minimax/model-cache.json").exists(),
            "caches are not exported",
        );
        log.check(
            !dst.path().join("outside.txt").exists(),
            "nothing outside .minimax/",
        );

        let empty = TempDir::new().unwrap();
        log.check(
            agent.export_session(empty.path()).await.is_err(),
            "no state, no export",
        );

        // An archive with a member outside .minimax/ is refused.
        let evil_dir = TempDir::new().unwrap();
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
        let target = TempDir::new().unwrap();
        log.check(
            agent.import_session(&evil, target.path()).await.is_err(),
            "a member outside .minimax/ is refused",
        );
        log.check(
            !target.path().join(".bashrc").exists(),
            "nothing was extracted",
        );
    }

    #[tokio::test]
    async fn minimax_code_copy_credentials_is_refused() {
        let log = TestLog::new("minimax_code_copy_credentials_is_refused");
        let agent = MinimaxCodeAgent::with_binary("mcode");
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        log.check(
            agent.copy_credentials(a.path(), b.path()).await.is_err(),
            "copy refused",
        );
    }

    /// A minimal Anthropic Messages server: every request is recorded (path
    /// and body). `count_tokens` is answered with a token count, a streamed
    /// request with one SSE text block, any other with the same block as one
    /// JSON message — "hello from mcode test" in each case.
    pub(crate) struct AnthropicResponder {
        pub(crate) url: String,
        pub(crate) requests: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }

    pub(crate) const REPLY: &str = "hello from mcode test";

    impl AnthropicResponder {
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
            let body = String::from_utf8_lossy(&body).into_owned();
            seen.lock().unwrap().push((path.clone(), body.clone()));
            let request: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let model = request["model"].as_str().unwrap_or("m").to_string();
            let (content_type, payload) = if path.ends_with("/count_tokens") {
                (
                    "application/json",
                    serde_json::json!({"input_tokens": 1}).to_string(),
                )
            } else if request["stream"].as_bool() == Some(true) {
                let event = |name: &str, data: serde_json::Value| {
                    format!("event: {name}\ndata: {data}\n\n")
                };
                let mut sse = String::new();
                sse += &event(
                    "message_start",
                    serde_json::json!({"type":"message_start","message":{"id":"msg_t","type":"message","role":"assistant","model":model,"content":[],"stop_reason":null,"usage":{"input_tokens":1,"output_tokens":0}}}),
                );
                sse += &event(
                    "content_block_start",
                    serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                );
                sse += &event(
                    "content_block_delta",
                    serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":REPLY}}),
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
                ("text/event-stream", sse)
            } else {
                (
                    "application/json",
                    serde_json::json!({"id":"msg_t","type":"message","role":"assistant","model":model,"content":[{"type":"text","text":REPLY}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":4}}).to_string(),
                )
            };
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
        }
    }

    /// The real `mcode`: `AH_MCODE_BINARY` when set, otherwise the first
    /// `mcode` on `PATH`.
    pub(crate) fn mcode_binary() -> Option<PathBuf> {
        match std::env::var_os(MCODE_BINARY_OVERRIDE_ENV) {
            Some(pinned) if !pinned.is_empty() => Some(pinned.into()),
            _ => which::which(MCODE_BINARY).ok(),
        }
    }

    /// Whether a run died of the native-teardown abort the 0.7.6 build
    /// shows in about a third of runs (better-sqlite3's `Statement`
    /// destructor asserting in `node::RemoveEnvironmentCleanupHook`) before
    /// it completed: SIGABRT, the assertion on stderr, and no
    /// `exec.completed` event on stdout. The abort can strike at startup
    /// (empty stdout) or after `turn.started`. Recorded in
    /// `issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-teardown-in-a-third-of-runs.org`.
    pub(crate) fn is_upstream_teardown_abort(output: &std::process::Output) -> bool {
        #[cfg(unix)]
        let aborted = {
            use std::os::unix::process::ExitStatusExt as _;
            output.status.signal() == Some(6) || output.status.code() == Some(134)
        };
        #[cfg(not(unix))]
        let aborted = !output.status.success();
        aborted
            && !String::from_utf8_lossy(&output.stdout).contains("\"exec.completed\"")
            && String::from_utf8_lossy(&output.stderr).contains("RemoveEnvironmentCleanupHook")
    }

    /// The real binary, launched through the adapter, runs a headless turn
    /// against the endpoint it was given, in a synthetic home, with no
    /// onboarding: the model request reaches `/v1/messages` with the API key
    /// the adapter wrote, the reply comes back as the result, the session
    /// history lands in the synthetic home, and the hook plugin's turn
    /// boundary hooks run.
    ///
    /// A run that dies of the upstream teardown abort (see
    /// [`is_upstream_teardown_abort`]) is retried in a fresh home, at most
    /// three attempts in all, each logged; any other failure fails at once.
    #[tokio::test]
    async fn test_minimax_code_real_binary_exec_turn_in_synthetic_home() {
        let log = TestLog::new("test_minimax_code_real_binary_exec_turn_in_synthetic_home");
        let Some(binary) = mcode_binary() else {
            ci_skip_tracker::skip_void!(
                "`mcode` (MiniMax Code) is not on PATH and AH_MCODE_BINARY is unset; the dev \
                 shell packages it from milestones/2026-11-23-MiniMax-Code-Integration.milestones.org M15"
            );
        };
        let agent = MinimaxCodeAgent::with_binary(binary.to_string_lossy());
        match agent.detect_version().await {
            Ok(version) => log.record("version", &version.version),
            Err(e) => log.fail(&format!("{binary:?} is not MiniMax Code: {e}")),
        }
        let responder = AnthropicResponder::start();
        let work = TempDir::new().unwrap();
        const ATTEMPTS: usize = 3;
        let mut finished = None;
        for attempt in 1..=ATTEMPTS {
            let home = TempDir::new().unwrap();
            // The activity hook appends its arguments to a marker file, which
            // shows that the projected plugin's hooks run in a headless turn.
            let marker = home.path().join("activity-hook.log");
            let config = base_config(home.path(), work.path())
                .prompt("say hi")
                .api_server(responder.url.clone())
                .api_key("sk-mcode-test")
                .activity_cmd(format!("echo >> '{}'", marker.display()));
            let mut cmd = agent.prepare_launch(config).await.expect("prepare");
            cmd.stdin(Stdio::null()).kill_on_drop(true);
            log.record("argv", &format!("{:?}", args(&cmd)));
            let output = match tokio::time::timeout(Duration::from_secs(180), cmd.output()).await {
                Ok(Ok(output)) => output,
                Ok(Err(e)) => log.fail(&format!("spawn mcode: {e}")),
                Err(_) => log.fail("mcode did not finish within 180 s"),
            };
            log.record(
                &format!("attempt {attempt} status"),
                &format!("{:?}", output.status),
            );
            log.record("stdout", &String::from_utf8_lossy(&output.stdout));
            log.record("stderr", &String::from_utf8_lossy(&output.stderr));
            if is_upstream_teardown_abort(&output) && attempt < ATTEMPTS {
                log.record("retry", "upstream teardown abort; retrying in a fresh home");
                continue;
            }
            finished = Some((output, home));
            break;
        }
        let Some((output, home)) = finished else {
            log.fail("no attempt finished");
        };
        log.check(output.status.success(), "the headless turn succeeds");
        let events = agent.parse_output(&output.stdout).unwrap();
        log.check(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == REPLY),
            &format!("result: {events:?}"),
        );
        let requests = responder.requests.lock().unwrap().clone();
        let turns: Vec<&(String, String)> =
            requests.iter().filter(|(path, _)| path == "/v1/messages").collect();
        log.check(
            !turns.is_empty(),
            &format!("the endpoint saw a model request: {requests:?}"),
        );
        let body: serde_json::Value = serde_json::from_str(&turns[0].1).unwrap_or_default();
        let tools: Vec<&str> = body["tools"]
            .as_array()
            .map(|t| t.iter().filter_map(|t| t["name"].as_str()).collect())
            .unwrap_or_default();
        log.record("tools", &format!("{tools:?}"));
        log.check(tools.contains(&"bash"), "the agent tool set is declared");
        fn has_history(dir: &Path) -> bool {
            std::fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
                let path = entry.path();
                entry.file_name() == "messages.jsonl" || (path.is_dir() && has_history(&path))
            })
        }
        let history = has_history(&home.path().join(".minimax/v2/sessions"));
        log.check(history, "the session history lands in the synthetic home");
        let activity =
            std::fs::read_to_string(home.path().join("activity-hook.log")).unwrap_or_default();
        log.record("activity hook", &activity);
        log.check(
            activity.contains("--activity resumed")
                && activity.contains("--activity awaiting-input"),
            "the hook plugin's UserPromptSubmit and Stop hooks ran",
        );
    }
}
