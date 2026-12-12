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
//!
//! The variables that relocate ZCode's credentials, provider file, storage,
//! session store or product endpoint are never inherited — and never left
//! unset either. ZCode fills every variable a launch leaves unset from the
//! nearest `.env` file up the tree from its working directory (`dotenv` with
//! `override: false`, `apps/zcode-cli/packages/cli/src/env.ts`), so an unset
//! one is one the repository chooses. Each is therefore pinned (`STRIPPED_ENV`):
//! a location to ZCode's own default inside the launch home, and the rest to
//! the empty string ZCode reads as "not configured" — the inherited
//! `ZCODE_CREDENTIAL_SECRET[_FILE]` (the operator's secret must never unlock a
//! credential file inside a launch home), the legacy `ZCODE_API_KEY` /
//! `ZCODE_MODEL` (the new config format ignores them) and `ZCODE_BASE_URL`
//! (ZCode's *product* endpoint, not the model API) with its aliases
//! (`ZCODE_ENDPOINT_ORIGIN`, `ZCODE_PRODUCTION_BASE_URL`,
//! `ZCODE_TEST_BASE_URL`, the `ZCODE_ENV` that picks between them) and the
//! login endpoints (`BIGMODEL_*`, `ZAI_*`); the session store's alias
//! `ZCODE_SESSION_DB` gets the same in-home path as `ZCODE_SESSION_DB_PATH`.
//!
//! The TUI loads the `.env` again after the launch's check: when it creates
//! its first app, on `/new`, `/resume`, a fork, `/login` and `/logout`
//! (`prepareTuiAppRuntime`, `loginForTui`, `logoutForTui`), adding each key
//! its environment lacks. A pinned variable is one no reload can set. A TUI
//! launch is refused while a directory on the `.env` search path is one
//! another user can write (`/tmp` above a working directory under it, for
//! one): they could plant a `.env` there for the next reload.
//!
//! ZCode loads *every* key of that `.env` into its own environment, which its
//! Bash, MCP and WebFetch children inherit: `BASH_ENV`, `NODE_OPTIONS`,
//! `LD_PRELOAD` or `GIT_CONFIG_*` there run code no approval saw, a proxy plus
//! a CA variable reroutes tool traffic, `OTEL_EXPORTER_OTLP_*` redirects
//! telemetry — and ZCode reads more `ZCODE_*` variables than a launch can
//! pin. ZCode has no switch that stops a TUI or `--prompt` run from loading
//! the file. So a launch is refused while any `.env` up the tree defines a
//! key outside the shared launch-environment allowlist
//! ([`crate::launch_env::LAUNCH_ENV_ALLOWLIST`]: formatting, locale and limits
//! only; no `ZCODE_*` key is on it): the "no stray `.env`" step of the spec's
//! synthetic HOME recipe.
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

/// The value a launch gives one of the variables it never inherits
/// ([`STRIPPED_ENV`]).
///
/// None is left unset: ZCode fills every unset variable from the nearest
/// `.env` up the tree from its working directory (see the module docs), so an
/// unset variable is one a repository can choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pinned {
    /// This path under the launch HOME: ZCode's own default location for the
    /// variable there, so the launch behaves as if it were absent.
    InHome(&'static str),
    /// The empty string. Every read of these variables in ZCode 0.18.0 tests
    /// them for truthiness or trims them (`systemCredentialCipher.ts`,
    /// `credentialFile.ts`, `zcodeEndpoint.ts` `readRuntimeEnvValue`), so an
    /// empty one means "not configured" and ZCode's own default applies.
    /// They have no in-home location; pinning the secret file to its default
    /// path would even make ZCode demand that file instead of falling back to
    /// the OS credential store.
    Empty,
}

/// Variables a launch never inherits — from the operator's environment, the
/// launch's own `env_vars` or a `.env` file — each with the value the launch
/// sets it to (see the module docs).
const STRIPPED_ENV: &[(&str, Pinned)] = &[
    // The secret that unlocks a sealed `credentials.json`.
    ("ZCODE_CREDENTIAL_SECRET", Pinned::Empty),
    ("ZCODE_CREDENTIAL_SECRET_FILE", Pinned::Empty),
    // The sealed login, and the provider file with its plaintext API keys.
    ("ZCODE_CREDENTIALS_FILE", Pinned::InHome(CREDENTIALS_FILE)),
    (
        "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE",
        Pinned::InHome(PROVIDER_CONFIG),
    ),
    // The storage root and the session store (`DefaultRuntimeConfig.storage`:
    // `~/.zcode` and `~/.zcode/cli/db/db.sqlite`). ZCode's env config takes
    // any value of these as the path itself, empty included. A beta build
    // (`ZCODE_BETA=1`, `ZCODE_ENV=beta`, a `zcode-beta` binary) would default
    // to `~/.zcode-beta` instead (`applyBetaStorageDefault`); pinned, it uses
    // the `.zcode` this adapter writes to and imports sessions from.
    ("ZCODE_STORAGE_DIR", Pinned::InHome(ZCODE_ROOT)),
    (
        "ZCODE_SESSION_DB_PATH",
        Pinned::InHome(crate::zcode_session::STORE_RELATIVE),
    ),
    // The session store's alias: `parseEnvConfig` takes the last of
    // `ZCODE_SESSION_DB_PATH` and `ZCODE_SESSION_DB` in key order, empty
    // included, so both carry the same in-home path.
    (
        "ZCODE_SESSION_DB",
        Pinned::InHome(crate::zcode_session::STORE_RELATIVE),
    ),
    // Legacy variables the new config format ignores.
    ("ZCODE_API_KEY", Pinned::Empty),
    ("ZCODE_MODEL", Pinned::Empty),
    // ZCode's product endpoint (login, plan gateway), not the model API, and
    // its aliases: `resolveRuntimeZCodeEndpointOrigin`
    // (`packages/shared/src/zcodeEndpoint.ts`) takes `ZCODE_BASE_URL`, then
    // `ZCODE_ENDPOINT_ORIGIN`, then `ZCODE_PRODUCTION_BASE_URL` or
    // `ZCODE_TEST_BASE_URL` as `ZCODE_ENV` selects (empty: production).
    ("ZCODE_BASE_URL", Pinned::Empty),
    ("ZCODE_ENDPOINT_ORIGIN", Pinned::Empty),
    ("ZCODE_PRODUCTION_BASE_URL", Pinned::Empty),
    ("ZCODE_TEST_BASE_URL", Pinned::Empty),
    ("ZCODE_ENV", Pinned::Empty),
    // The endpoints `/login` talks to, from the same file and read the same
    // way (`readRuntimeEnvValue` trims, so empty means ZCode's default):
    // BigModel's API, and Z.ai's OAuth origin, business API and client. The
    // TUI reloads the `.env` on `/login` and `/logout`; a pinned variable is
    // one that reload cannot set.
    ("BIGMODEL_API_BASE_URL", Pinned::Empty),
    ("BIGMODEL_PRODUCTION_API_BASE_URL", Pinned::Empty),
    ("BIGMODEL_TEST_API_BASE_URL", Pinned::Empty),
    ("ZAI_OAUTH_ORIGIN", Pinned::Empty),
    ("ZAI_PRODUCTION_OAUTH_ORIGIN", Pinned::Empty),
    ("ZAI_TEST_OAUTH_ORIGIN", Pinned::Empty),
    ("ZAI_BUSINESS_BASE_URL", Pinned::Empty),
    ("ZAI_PRODUCTION_BUSINESS_BASE_URL", Pinned::Empty),
    ("ZAI_TEST_BUSINESS_BASE_URL", Pinned::Empty),
    ("ZAI_OAUTH_CLIENT_ID", Pinned::Empty),
    ("ZAI_PRODUCTION_OAUTH_CLIENT_ID", Pinned::Empty),
    ("ZAI_TEST_OAUTH_CLIENT_ID", Pinned::Empty),
    ("ZAI_OAUTH_APP_ID", Pinned::Empty),
];

/// The file ZCode loads variables from, looked for in its working directory
/// and then in each parent up to the root (`findDotenv` in
/// `apps/zcode-cli/packages/cli/src/env.ts`; a directory of that name is
/// skipped).
const DOTENV_FILE: &str = ".env";

/// The most of a file in the launch home the adapter reads back (the
/// runtime configuration it merges into). A real one is a few kilobytes.
const HOME_FILE_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The most of one `.env` file the launch guard reads. A real `.env` is a few
/// kilobytes; a larger one is refused rather than read whole or checked only
/// in part.
const DOTENV_MAX_BYTES: u64 = 1024 * 1024;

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

    /// Refuse `path` unless it lies inside the launch `home` without passing
    /// through a symbolic link: the location-safety walk Agent Harbor's
    /// managed-home delivery uses ([`keyed_files::unsafe_location`]).
    ///
    /// A launch home can be shared between sessions, and every agent that ran
    /// in it could write it: a `.zcode` (or any directory below it, or the
    /// file itself) replaced by a link to a file outside the home would
    /// otherwise have the launcher, which runs outside the agent's sandbox,
    /// read that file and overwrite it with the runtime configuration.
    ///
    /// [`keyed_files::unsafe_location`]: crate::agent_config::keyed_files::unsafe_location
    fn refuse_unsafe_home_path(home: &Path, path: &Path) -> AgentResult<()> {
        match crate::agent_config::keyed_files::unsafe_location(home, path) {
            None => Ok(()),
            Some(at) => Err(AgentError::ConfigurationError(format!(
                "refusing to use {} for the ZCode launch: {} leaves the launch home {} or is a \
                 symbolic link. Remove the link, or launch with a fresh home",
                path.display(),
                at.display(),
                home.display()
            ))),
        }
    }

    /// Read the file at `path` inside the launch `home`, `None` when it does
    /// not exist, after the location-safety walk
    /// ([`Self::refuse_unsafe_home_path`]) and with `O_NOFOLLOW`, so a link
    /// put in its place after the walk is not followed either. Only a regular
    /// file of at most [`HOME_FILE_MAX_BYTES`] is read (a FIFO would block,
    /// a device or a huge file would never end).
    fn read_in_home(home: &Path, path: &Path) -> AgentResult<Option<Vec<u8>>> {
        use std::io::Read as _;
        Self::refuse_unsafe_home_path(home, path)?;
        let failed = |e: std::io::Error| {
            AgentError::ConfigCreationFailed(format!("Failed to read {path:?}: {e}"))
        };
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match options.open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(failed(e)),
        };
        if !file.metadata().map_err(failed)?.is_file() {
            return Err(AgentError::ConfigurationError(format!(
                "{path:?} is not a regular file"
            )));
        }
        let mut bytes = Vec::new();
        file.take(HOME_FILE_MAX_BYTES + 1).read_to_end(&mut bytes).map_err(failed)?;
        if bytes.len() as u64 > HOME_FILE_MAX_BYTES {
            return Err(AgentError::ConfigurationError(format!(
                "{path:?} is larger than {HOME_FILE_MAX_BYTES} bytes"
            )));
        }
        Ok(Some(bytes))
    }

    /// Write `contents` to `path` inside the launch `home` with owner-only
    /// permissions (the provider file can hold an API key in plain text),
    /// never through a symbolic link.
    ///
    /// The location-safety walk ([`Self::refuse_unsafe_home_path`]) runs
    /// before and after the missing directories are created (each one by
    /// one, mode `0700`, refusing a link in its place); the contents go to a
    /// new file next to `path`, created with `O_CREAT | O_EXCL` (which never
    /// follows a link) and mode `0600`, synced, and renamed over `path`: the
    /// rename replaces a link put at `path` instead of writing through it, and
    /// a reader sees the old file or the new one, never a partial write.
    fn write_in_home(home: &Path, path: &Path, contents: &[u8]) -> AgentResult<()> {
        use std::io::Write as _;
        Self::refuse_unsafe_home_path(home, path)?;
        let failed = |what: &str, at: &Path, e: std::io::Error| {
            AgentError::ConfigCreationFailed(format!("Failed to {what} {at:?}: {e}"))
        };
        let parent = path.parent().ok_or_else(|| {
            AgentError::ConfigurationError(format!("{path:?} has no parent directory"))
        })?;
        let relative = parent
            .strip_prefix(home)
            .map_err(|_| AgentError::ConfigurationError(format!("{path:?} is outside {home:?}")))?;
        let mut dir = home.to_path_buf();
        for component in relative.components() {
            dir.push(component);
            match std::fs::symlink_metadata(&dir) {
                Ok(metadata) if metadata.is_dir() => continue,
                Ok(_) => {
                    return Err(AgentError::ConfigurationError(format!(
                        "refusing to use {dir:?} for the ZCode launch: it is not a directory \
                         (a symbolic link or a file)"
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(failed("inspect", &dir, e)),
            }
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            match builder.create(&dir) {
                Ok(()) => {}
                // Created meanwhile: the next walk decides whether it is one.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(failed("create", &dir, e)),
            }
        }
        Self::refuse_unsafe_home_path(home, path)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".ah-zcode-").suffix(".tmp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            builder.permissions(std::fs::Permissions::from_mode(0o600));
        }
        let mut temp =
            builder.tempfile_in(parent).map_err(|e| failed("create a file in", parent, e))?;
        temp.write_all(contents).map_err(|e| failed("write", temp.path(), e))?;
        temp.as_file().sync_all().map_err(|e| failed("sync", temp.path(), e))?;
        temp.persist(path).map_err(|e| failed("replace", path, e.error))?;
        Ok(())
    }

    /// [`Self::write_in_home`] off the async runtime.
    async fn write_private(home: &Path, path: &Path, contents: &[u8]) -> AgentResult<()> {
        let (home, path, contents) = (home.to_path_buf(), path.to_path_buf(), contents.to_vec());
        tokio::task::spawn_blocking(move || Self::write_in_home(&home, &path, &contents))
            .await
            .map_err(|e| AgentError::ConfigCreationFailed(format!("The home write failed: {e}")))?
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
            Self::write_private(
                home,
                &home.join(PROVIDER_CONFIG),
                provider.to_string().as_bytes(),
            )
            .await?;
        }
        let runtime_path = home.join(RUNTIME_CONFIG);
        let read = {
            let (home, runtime_path) = (home.clone(), runtime_path.clone());
            tokio::task::spawn_blocking(move || Self::read_in_home(&home, &runtime_path))
                .await
                .map_err(|e| {
                    AgentError::ConfigCreationFailed(format!("The home read failed: {e}"))
                })??
        };
        let existing = match read {
            Some(bytes) => Some(serde_json::from_slice(&bytes).map_err(|e| {
                AgentError::ConfigurationError(format!("{runtime_path:?} is not valid JSON: {e}"))
            })?),
            None => None,
        };
        let activity = config.activity_cmd.as_deref().map(crate::snapshot::build_snapshot_command);
        let snapshot = config.snapshot_cmd.as_deref().map(crate::snapshot::build_snapshot_command);
        let hooks = Self::hook_events_json(activity.as_deref(), snapshot.as_deref());
        let runtime = Self::runtime_config_json(existing, &config.mcp_servers, hooks)?;
        Self::write_private(home, &runtime_path, runtime.to_string().as_bytes()).await
    }

    /// True when `name` is one of the variables a launch never inherits.
    pub fn is_stripped_env(name: &str) -> bool {
        STRIPPED_ENV.iter().any(|(stripped, _)| *stripped == name)
    }

    /// Each variable a launch never inherits, with the value a launch whose
    /// HOME is `home` sets it to: an in-home path, or the empty string. The
    /// schema-template run sets the same
    /// ([`crate::zcode_session::schema_template_from_binary`]).
    pub(crate) fn pinned_env(home: &Path) -> Vec<(&'static str, std::ffi::OsString)> {
        STRIPPED_ENV
            .iter()
            .map(|&(name, pinned)| {
                let value = match pinned {
                    Pinned::InHome(relative) => home.join(relative).into_os_string(),
                    Pinned::Empty => std::ffi::OsString::new(),
                };
                (name, value)
            })
            .collect()
    }

    /// The directories ZCode looks for a `.env` in: the directory it resolves
    /// its `--cwd` to, then each parent up to the root.
    ///
    /// The launch starts ZCode in `working_dir` and passes the same path as
    /// `--cwd`, which ZCode resolves against its own working directory with
    /// Node's `path.resolve` (`resolveCliCwd` in
    /// `apps/zcode-cli/packages/cli/src/cwd.ts`): `.` and `..` are resolved
    /// by name, symbolic links are not followed. An absolute `working_dir`
    /// (what [`AgentLaunchConfig`] defaults to) is that directory; a relative
    /// one resolves inside itself, so the directories above
    /// `working_dir/working_dir` are listed too.
    fn dotenv_search_dirs(working_dir: &Path) -> Vec<PathBuf> {
        fn resolve(base: &Path, path: &Path) -> PathBuf {
            let mut resolved = PathBuf::new();
            for component in base.join(path).components() {
                match component {
                    Component::CurDir => {}
                    Component::ParentDir => {
                        resolved.pop();
                    }
                    other => resolved.push(other),
                }
            }
            resolved
        }
        let start = resolve(&std::env::current_dir().unwrap_or_default(), working_dir);
        let mut starts = vec![start.clone()];
        if working_dir.is_relative() {
            starts.push(resolve(&start, working_dir));
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        for dir in starts.iter().flat_map(|start| start.ancestors()) {
            if !dirs.iter().any(|seen| seen == dir) {
                dirs.push(dir.to_path_buf());
            }
        }
        dirs
    }

    /// Make an empty `.env` in `dir`, a private directory the caller created,
    /// so that a ZCode run started there loads no `.env` above it.
    ///
    /// ZCode loads only the nearest regular file named `.env` up the tree
    /// from its working directory (`findDotenv`), so an empty one in `dir`
    /// ends the search there. For a run Agent Harbor starts in a directory
    /// of its own — the schema-template run — that is the whole `.env` guard:
    /// [`Self::refuse_stray_dotenv`] would read every `.env` above it, such
    /// as a `/tmp/.env` any local user can create, and refuse the run on it.
    /// The file is created exclusively (`O_CREAT | O_EXCL`, which never
    /// follows a link) with mode `0600`.
    pub(crate) fn shield_dotenv_search(dir: &Path) -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options.open(dir.join(DOTENV_FILE)).map(drop)
    }

    /// The keys a `.env` file's `contents` define, each once, as written.
    ///
    /// The `dotenv` ZCode uses takes a key only as the first word of a line,
    /// after optional whitespace and one optional `export`: its `LINE`
    /// pattern is `^\s*(?:export\s+)?([\w.-]+)(?:\s*=…|:\s…)` with the `m`
    /// flag, after `\r\n?` became `\n`. This reads the first word of every
    /// line the same way — splitting at every line break JavaScript's `^`
    /// honours, skipping every character its `\s` matches, and any number of
    /// `export`s — so it finds every key `dotenv` would, and possibly more (a
    /// line inside a multi-line quoted value, a word with no `=` after it):
    /// the launch guard may refuse more than ZCode would load, never less.
    fn dotenv_keys(contents: &str) -> Vec<String> {
        // JavaScript's `\s` is Unicode White_Space plus U+FEFF (a BOM).
        let is_space = |c: char| c.is_whitespace() || c == '\u{feff}';
        let mut keys: Vec<String> = Vec::new();
        for line in contents.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
            let mut rest = line.trim_start_matches(is_space);
            while let Some(after) = rest.strip_prefix("export") {
                if !after.starts_with(is_space) {
                    break;
                }
                rest = after.trim_start_matches(is_space);
            }
            // `[\w.-]+` in a JavaScript pattern without the `u` flag: ASCII.
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
                .unwrap_or(rest.len());
            let key = &rest[..end];
            if !key.is_empty() && !keys.iter().any(|seen| seen == key) {
                keys.push(key.to_string());
            }
        }
        keys
    }

    /// The text of the `.env` at `path`, decoded as Node decodes it (UTF-8,
    /// invalid sequences replaced), or why the launch guard cannot check it.
    fn read_dotenv(path: &Path) -> Result<String, String> {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(DOTENV_MAX_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("cannot be read ({e})"))?;
        if bytes.len() as u64 > DOTENV_MAX_BYTES {
            return Err(format!(
                "is larger than {DOTENV_MAX_BYTES} bytes, too large to check"
            ));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Refuse a launch while a `.env` up the tree from `working_dir` defines a
    /// key outside the launch-environment allowlist
    /// ([`crate::launch_env::is_allowlisted`]), or cannot be checked.
    ///
    /// ZCode fills every variable a launch leaves unset from the nearest
    /// `.env` up the tree, and its tool children (Bash, MCP servers,
    /// WebFetch) inherit them all: a code-loading variable there (`BASH_ENV`,
    /// `NODE_OPTIONS`, `LD_PRELOAD`, `GIT_CONFIG_*`) runs code past every
    /// approval, a proxy and CA variable reroutes tool traffic with the
    /// session's tokens, `OTEL_EXPORTER_OTLP_*` redirects telemetry, and the
    /// `ZCODE_*` surface (`ZCODE_HTTP_PROXY`, `ZCODE_AGENT_CA_CERT`, the
    /// session-store and endpoint aliases, whatever a later release adds) is
    /// wider than a launch can pin. ZCode 0.18.0 has no switch that keeps a
    /// TUI or `--prompt` run from loading the file (only its `app-server`
    /// skips it). So only the allowlist's formatting, locale and limit
    /// variables may come from a `.env` — the list every launcher shares
    /// with `ah`'s launch-environment check. Every `.env` up the tree is
    /// checked, not only the nearest one ZCode 0.18.0 loads, so the guard does
    /// not depend on which one a release picks. The refusal names files and
    /// keys, never values.
    fn refuse_stray_dotenv(working_dir: &Path) -> AgentResult<()> {
        let mut findings = Vec::new();
        for dir in Self::dotenv_search_dirs(working_dir) {
            let path = dir.join(DOTENV_FILE);
            // ZCode loads only a regular file (`statSync(…).isFile()`, which
            // follows symbolic links) and skips a path it cannot stat.
            if !std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                continue;
            }
            match Self::read_dotenv(&path) {
                Ok(contents) => {
                    let keys: Vec<String> = Self::dotenv_keys(&contents)
                        .into_iter()
                        .filter(|key| !crate::launch_env::is_allowlisted(key))
                        .collect();
                    if !keys.is_empty() {
                        findings.push(format!("{} defines {}", path.display(), keys.join(", ")));
                    }
                }
                Err(reason) => findings.push(format!("{} {reason}", path.display())),
            }
        }
        if findings.is_empty() {
            return Ok(());
        }
        warn!(
            findings = ?findings,
            "Refusing a ZCode launch: a .env up the tree from its working directory sets \
             variables outside the launch-environment allowlist"
        );
        Err(AgentError::ConfigurationError(format!(
            "refusing to launch ZCode: {}. ZCode loads `.env` files from its working directory \
             upward and passes every variable the launch has not set to its Bash, MCP and \
             WebFetch children, so such a key could load code past approvals, reroute tool \
             traffic or telemetry, or move the launch's credentials, provider, session store \
             or endpoint outside its home. Only the launch-environment allowlist (formatting, \
             locale and limits) may come from a `.env`; remove the other keys, or launch from \
             a directory without them",
            findings.join("; ")
        )))
    }

    /// The first directory on the `.env` search path from `working_dir`
    /// ([`Self::dotenv_search_dirs`]) in which a user other than this one can
    /// create or replace a `.env`, with why; `None` when there is none.
    ///
    /// The TUI loads the `.env` again after the launch's one-time check
    /// ([`Self::refuse_stray_dotenv`]): when it creates its first app (at the
    /// first prompt), on `/new`, `/resume` and a fork
    /// (`prepareTuiAppRuntime` in
    /// `apps/zcode-cli/packages/cli/src/tui-prompt-handler-runtime.ts`), and
    /// on `/login` and `/logout` (`loginForTui`, `logoutForTui` in
    /// `tui-auth.ts`); each reload adds every key its environment lacks. A
    /// directory another user can write lets them plant a `.env` for the next
    /// reload: one owned by another user (root excepted), one writable by
    /// everyone (the sticky bit of `/tmp` only stops them removing someone
    /// else's entry, not adding their own), or one writable by a group other
    /// than this user's own. A directory on the path that does not exist is
    /// skipped: creating it takes write access to its parent, which is
    /// checked too. A symbolic link is followed, as the lookup follows it.
    #[cfg(unix)]
    fn foreign_writable_dotenv_dir(working_dir: &Path) -> Option<(PathBuf, String)> {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: `geteuid` and `getegid` have no preconditions and cannot
        // fail (POSIX).
        let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
        for dir in Self::dotenv_search_dirs(working_dir) {
            let Ok(metadata) = std::fs::metadata(&dir) else {
                continue;
            };
            let mode = metadata.mode() & 0o7777;
            let why = if metadata.uid() != euid && metadata.uid() != 0 {
                format!("is owned by user {}", metadata.uid())
            } else if mode & 0o002 != 0 {
                format!("is writable by every user (mode {mode:o})")
            } else if mode & 0o020 != 0 && metadata.gid() != egid {
                format!("is writable by group {} (mode {mode:o})", metadata.gid())
            } else {
                continue;
            };
            return Some((dir, why));
        }
        None
    }

    /// Refuse a TUI launch whose `.env` search path another user can write
    /// ([`Self::foreign_writable_dotenv_dir`]): the TUI reloads the `.env`
    /// after the launch's check, so such a user could add any key to it. A
    /// headless turn loads the file once, at its start, right after the
    /// check. Not checked on Windows, whose access lists this does not read.
    fn refuse_reloadable_dotenv(working_dir: &Path) -> AgentResult<()> {
        #[cfg(unix)]
        if let Some((dir, why)) = Self::foreign_writable_dotenv_dir(working_dir) {
            warn!(
                directory = %dir.display(),
                reason = %why,
                "Refusing a ZCode TUI launch: another user can plant a .env it reloads"
            );
            return Err(AgentError::ConfigurationError(format!(
                "refusing to launch the ZCode TUI in {}: {} {why}. The TUI loads `.env` files \
                 from its working directory upward again on /login, /logout, /new, /resume and \
                 a fork, after the launch's check, so another user could plant one there. \
                 Launch it from a directory only you can write to (not under /tmp), or run a \
                 headless turn",
                working_dir.display(),
                dir.display()
            )));
        }
        #[cfg(not(unix))]
        let _ = working_dir;
        Ok(())
    }

    /// The environment every ZCode launch gets (see the module docs), then
    /// the launch's own `env_vars` minus the stripped variables.
    fn apply_env(cmd: &mut Command, config: &AgentLaunchConfig) {
        let home = &config.home_dir;
        // Set, never removed: ZCode fills a variable the launch leaves unset
        // from a `.env` up the tree from its working directory.
        for (name, value) in Self::pinned_env(home) {
            cmd.env(name, value);
        }
        cmd.env("HOME", home);
        cmd.env("USERPROFILE", home);
        cmd.env("ZCODE_DATA_BASE_DIR", home);
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        ah_core::child_working_dir::set_tokio_child_working_dir(cmd, &config.working_dir);
        for (key, value) in &config.env_vars {
            if Self::is_stripped_env(key) {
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
        config: AgentLaunchConfig,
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
        // Before anything is written into the home.
        let working_dir = config.working_dir.clone();
        let reloads = matches!(mode, ZcodeLaunchMode::Tui { .. });
        tokio::task::spawn_blocking(move || {
            Self::refuse_stray_dotenv(&working_dir)?;
            if reloads {
                Self::refuse_reloadable_dotenv(&working_dir)?;
            }
            Ok::<(), AgentError>(())
        })
        .await
        .map_err(|e| AgentError::ConfigurationError(format!("The .env check failed: {e}")))??;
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
        // Last: the agent starts from a cleared environment plus the base
        // allowlist and what the launch set above (`crate::launch_env`).
        crate::launch_env::clear_inherited_env(&mut cmd, "zcode");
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
        import_directory(session_archive, home_dir).await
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
    use tempfile::TempDir;

    /// A temporary directory no other user can plant a `.env` above: beside
    /// this test executable, in the build's own target directory, instead of
    /// under the shared temporary directory a TUI launch refuses
    /// (`ZcodeAgent::refuse_reloadable_dotenv`).
    fn private_tempdir() -> TempDir {
        let exe = std::env::current_exe().expect("the test executable's path");
        let dir = exe.parent().expect("the test executable's directory");
        tempfile::Builder::new()
            .prefix("ah-zcode-test-")
            .tempdir_in(dir)
            .expect("create a private temporary directory")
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
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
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
        // Each is set, never removed: ZCode fills an unset one from a `.env`
        // up the tree (the `.env` cases are in `tests/zcode_stray_env_guard.rs`).
        for (var, value) in ZcodeAgent::pinned_env(home.path()) {
            let want = value.to_string_lossy().into_owned();
            log.check(
                env.get(var) == Some(&Some(want.clone())),
                &format!("{var} is set to {want:?}, neither inherited nor removed"),
            );
        }
        log.check(
            env.get("ZCODE_CREDENTIAL_SECRET") == Some(&Some(String::new())),
            "the launch's own ZCODE_CREDENTIAL_SECRET does not pass",
        );
        log.check(
            env.get("ZCODE_CREDENTIALS_FILE")
                == Some(&Some(
                    home.path().join(CREDENTIALS_FILE).to_string_lossy().into_owned(),
                )),
            "the credential file is the launch home's",
        );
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
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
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
        let home = TempDir::new().unwrap();
        // Not under the shared temporary directory: a TUI refuses a `.env`
        // search path another user can write.
        let work = private_tempdir();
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

    /// The caller's own home is never written to: an endpoint or MCP servers
    /// on such a launch are refused, and a plain launch writes nothing.
    #[tokio::test]
    async fn zcode_callers_own_home_is_never_written() {
        let log = TestLog::new("zcode_callers_own_home_is_never_written");
        let Some(own_home) = ah_core::user_home::resolve_os_account_home() else {
            ci_skip_tracker::skip_void!("this host has no resolvable account home");
        };
        let work = TempDir::new().unwrap();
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
        let src = TempDir::new().unwrap();
        let db = src.path().join(".zcode/cli/db/db.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"not really sqlite").unwrap();
        std::fs::write(src.path().join("outside.txt"), b"not exported").unwrap();
        let archive = agent.export_session(src.path()).await.expect("export");
        let dst = TempDir::new().unwrap();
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

        let empty = TempDir::new().unwrap();
        log.check(
            agent.export_session(empty.path()).await.is_err(),
            "no state, no export",
        );

        // An archive with a member outside .zcode/ is refused.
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
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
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
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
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
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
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

        let plain = TempDir::new().unwrap();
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
