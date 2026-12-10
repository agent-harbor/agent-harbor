// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Muse Code (`muse`) agent implementation.
//!
//! Muse Code is Meta's closed-source terminal coding agent: a native Rust
//! binary with a full-screen TUI, a headless `exec` mode that streams JSONL
//! runtime records, `resume`, and **MSP** — a JSON-RPC 2.0 session host served
//! over stdio by `muse serve`. It has no ACP endpoint, so
//! [`ah_domain_types::AgentSoftware::supports_acp`] is `false` for it.
//!
//! The integration facts this adapter relies on — every flag, variable and
//! path below — are recorded with their evidence in
//! `specs/3rd-Party-Agents/Muse.md`; the milestone that introduced the adapter
//! is M3 of `milestones/Muse-Build-Integration.milestones.org`.
//!
//! ## Synthetic HOME
//!
//! Muse keeps its state in two XDG roots, on macOS as well as Linux:
//!
//! - config: `$XDG_CONFIG_HOME/muse/` — `settings.json`, `auth.json` (file
//!   credential backend), `trust.json`;
//! - data: `$XDG_DATA_HOME/muse/` — `sessions/…/session.jsonl`,
//!   `session-index.db`, the MSP view cache, unpacked plugins and skills.
//!
//! Every launch points `HOME` and the XDG roots inside
//! [`AgentLaunchConfig::home_dir`], selects the **file** credential backend
//! (`TBH_CREDENTIAL_BACKEND=file`, so a macOS launch never reads or refreshes
//! the operator's Keychain login), and moves `CODEX_HOME` / `CLAUDE_CONFIG_DIR`
//! inside the home as well: Muse imports "foreign personal context" (Claude
//! and Codex rules and skills) from those locations by default.
//!
//! The operator's own Muse login is never read, copied or refreshed: the only
//! credential this adapter passes is `META_API_KEY`, in the child environment.
//! Projecting an account login (`auth.json`) is Agent Harbor's credentials
//! subsystem's job (campaign M10), behind an explicit operator confirmation,
//! because a refresh by Agent Harbor may rotate the refresh token the
//! operator's own session holds.
//!
//! ## Launch modes
//!
//! [`MuseLaunchMode`] names the four ways the adapter starts the binary: the
//! TUI (optionally `resume <ref>`), headless `exec` (optionally continuing a
//! session with `--session-id`), and the `serve` MSP host. The
//! [`AgentExecutor::prepare_launch`] entry point derives the mode from the
//! launch configuration ([`MuseLaunchMode::for_config`]); callers that need a
//! resume or the MSP host use [`MuseAgent::prepare_launch_mode`].

use crate::binary_resolver;
use crate::session::import_directory;
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
// Muse's single credential role (`META_API_KEY`), in the shape the shared
// precedence rules take: a configured key wins, a placeholder defers to a key
// the operator exported. It lives in `llm_credentials` so the REST task
// executor and `ah agent start` read the same table as this adapter.
use crate::llm_credentials::META_API_KEY_ROLE;
use ah_domain_types::{McpServerConfig, McpTransportType, OutputFormat};
use async_trait::async_trait;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tracing::{debug, info};

/// The executable name, and the variable that pins another binary (the
/// convention every Agent Harbor adapter uses, e.g. `AH_GROK_BINARY`).
pub const MUSE_BINARY: &str = "muse";
pub const MUSE_BINARY_OVERRIDE_ENV: &str = "AH_MUSE_BINARY";

/// The Meta API key variable. It always beats a stored account login
/// (`muse login --help`), so passing it in the child environment masks the
/// operator's login for that one process without touching it.
pub const META_API_KEY: &str = "META_API_KEY";

/// Config root relative to the launch HOME (`$XDG_CONFIG_HOME/muse`, with
/// `XDG_CONFIG_HOME` set to `<home>/.config`).
const CONFIG_ROOT: &str = ".config/muse";
/// Data root relative to the launch HOME (`$XDG_DATA_HOME/muse`).
const DATA_ROOT: &str = ".local/share/muse";

/// The `settings.json` written into a fresh synthetic home.
///
/// Only keys the 1.4.8 binary knows: an unknown **top-level** member is
/// reported at startup (`tbh: ignoring unknown top-level member in settings
/// file …`) and an unsupported `schema_version` refuses the run, both verified
/// offline. `tui.foreign_context_notice_shown` suppresses the TUI's one-time
/// notice about importing foreign personal context (the key the TUI itself
/// writes after showing it).
pub const SEED_SETTINGS_JSON: &str =
    r#"{"schema_version":1,"tui":{"foreign_context_notice_shown":true}}"#;

/// Name of the archive [`MuseAgent::export_session`] writes into the home.
const SESSION_ARCHIVE: &str = "muse-session.tar.gz";

/// The id of Agent Harbor's own Muse plugin, which runs the filesystem
/// snapshot command after each tool call (Agent Time Travel).
pub const SNAPSHOT_PLUGIN_ID: &str = "ah-snapshot";
/// Its one hook: Muse names it `plugin:ah-snapshot:post-tool-use-snapshot`
/// in `hookRun` items and in the `runtime_capabilities` trust it records.
pub const SNAPSHOT_HOOK_ID: &str = "post-tool-use-snapshot";
/// Where the plugin's bundle is written, relative to an isolated launch
/// home: outside Muse's roots, because `muse plugins install` copies the
/// bundle into its own content-addressed cache
/// (`$XDG_DATA_HOME/muse/plugins/cache/local/ah-snapshot/<sha256>/`).
const SNAPSHOT_PLUGIN_BUNDLE: &str = ".ah/muse-plugins/ah-snapshot";
/// The hook script inside the bundle.
const SNAPSHOT_HOOK_SCRIPT: &str = "hooks/post-tool-use.sh";
/// The variables `ah agent fs snapshot` reads to find what to snapshot and
/// how (`crates/ah-cli/src/agent/fs.rs`): Muse runs hooks with a scrubbed
/// environment, so the hook command sets the launch's values itself.
const SNAPSHOT_HOOK_ENV: &[&str] = &[
    "AH_RECORDER_IPC_SOCKET",
    "AH_BRANCH_EXEC_PATH",
    "AH_SNAPSHOT_PROVIDER",
    "AH_SNAPSHOT_CLEANUP_TOKEN",
    "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
];

/// Prefixes of the provider variables Muse 1.4.8 carries next to its own
/// provider settings (`ANTHROPIC_API_KEY`/`_BASE_URL`, `OPENAI_…`,
/// `OPENROUTER_…`). Offline they were inert — neither `echo` nor `meta`
/// contacted the URLs or used the keys (spec Q11) — but they belong to
/// provider back ends the binary ships and does not yet expose, and Muse's
/// tool subprocesses inherit its environment, so Agent Harbor never hands
/// another provider's credential to Muse.
const STRIPPED_ENV_PREFIXES: &[&str] = &["ANTHROPIC_", "OPENAI_", "OPENROUTER_"];

/// Credential locations relative to [`AgentLaunchConfig::home_dir`].
///
/// `auth.json` is the file credential backend's store
/// (`$XDG_CONFIG_HOME/muse/auth.json`). Relative on purpose: the caller joins
/// it to whichever home a launch uses, never to the operator's real HOME
/// implicitly.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![PathBuf::from(CONFIG_ROOT).join("auth.json")]
}

/// What [`MuseAgent::mcp_config_overrides`] produces: the
/// `mcpServers.<name>=<json>` values (one `-c` each), and the
/// `(variable, value)` pairs their `${VAR}` leaves reference.
pub type MuseMcpOverrides = (Vec<String>, Vec<(String, String)>);

/// How one Muse process is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuseLaunchMode {
    /// The interactive TUI (`muse [OPTIONS] [PROMPT]`); with `resume`, the
    /// session given by its UUID or name (`muse [OPTIONS] resume <ref>`).
    Tui { resume: Option<String> },
    /// Headless single prompt (`muse exec [OPTIONS] <PROMPT>`); with
    /// `session_id`, appended to that existing session (`--session-id`),
    /// which Muse records as `session.resumed`.
    Exec { session_id: Option<String> },
    /// The MSP session host over stdio (`muse serve`).
    Serve,
}

impl MuseLaunchMode {
    /// The mode a plain launch configuration asks for: the TUI when the launch
    /// is interactive, `exec` otherwise.
    pub fn for_config(config: &AgentLaunchConfig) -> Self {
        if config.output_config.non_interactive || !config.interactive {
            Self::Exec { session_id: None }
        } else {
            Self::Tui { resume: None }
        }
    }
}

/// Executor for Meta's Muse Code CLI.
pub struct MuseAgent {
    binary_path: String,
}

impl MuseAgent {
    /// The binary named by `AH_MUSE_BINARY`, else the preferred `muse` on the
    /// user's bin directories and `PATH` ([`binary_resolver`]).
    pub fn new() -> Self {
        let resolved = binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Muse);
        info!(
            binary = %resolved.path,
            source = ?resolved.source,
            "Using Muse Code binary"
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

    /// Parse `muse --version` output.
    ///
    /// The binary prints `Muse Code 1.4.8 (1.4.8-R6256.1)`; a bare semver is
    /// accepted too (packagers and the release channel use it). The
    /// parenthesised build label (`<semver>-R<build>.<n>`) is kept in
    /// [`AgentVersion::commit`], the field the other adapters use for a
    /// build identifier. Anything else — another agent's banner, an error —
    /// is rejected rather than mined for the first number in it.
    pub fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        let banner = regex::Regex::new(r"^Muse Code (\d+\.\d+\.\d+)(?: \(([^)\s]+)\))?\s*$")
            .map_err(|e| AgentError::VersionDetectionFailed(format!("bad version regex: {e}")))?;
        let bare = regex::Regex::new(r"^v?(\d+\.\d+\.\d+)\s*$")
            .map_err(|e| AgentError::VersionDetectionFailed(format!("bad version regex: {e}")))?;
        let line = output.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
        if let Some(caps) = banner.captures(line) {
            return Ok(AgentVersion {
                version: caps[1].to_string(),
                commit: caps.get(2).map(|build| build.as_str().to_string()),
                release_date: None,
            });
        }
        if let Some(caps) = bare.captures(line) {
            return Ok(AgentVersion {
                version: caps[1].to_string(),
                commit: None,
                release_date: None,
            });
        }
        Err(AgentError::VersionDetectionFailed(format!(
            "not a Muse Code version banner: {output:?}"
        )))
    }

    /// The manifest of the AH snapshot plugin
    /// (`.muse-plugin/plugin.json`, the native plugin contract Muse 1.4.8
    /// validates): one `PostToolUse` hook running [`SNAPSHOT_HOOK_SCRIPT`].
    /// Native plugin hooks take no `matcher` (`muse plugins validate`
    /// refuses it), so the hook runs after every tool call, as OpenCode's
    /// `tool.execute.after` plugin does; a failed call does not fire
    /// `PostToolUse` and takes no snapshot.
    pub fn snapshot_plugin_manifest() -> String {
        serde_json::json!({
            "schemaVersion": 1,
            "name": SNAPSHOT_PLUGIN_ID,
            "displayName": "Agent Harbor snapshots",
            "version": "1.0.0",
            "description": "Runs the Agent Harbor filesystem snapshot command after each tool call.",
            "compat": { "source": "native", "manifestDir": ".muse-plugin" },
            "capabilities": {
                "hooks": [{
                    "id": SNAPSHOT_HOOK_ID,
                    "event": "PostToolUse",
                    "command": ["sh", SNAPSHOT_HOOK_SCRIPT],
                    "timeoutMs": 30_000
                }]
            }
        })
        .to_string()
    }

    /// The plugin's hook script. Muse runs a plugin hook with a scrubbed
    /// environment (`HOME`, `PATH`, `TERM`, `TMPDIR` and its own `MUSE_*` /
    /// `*PLUGIN_*` variables, verified with 1.4.8), so the snapshot command —
    /// recorder socket included — is written into the script rather than
    /// passed through the environment (see [`Self::snapshot_hook_command`]
    /// for the variables it needs). The hook's JSON payload is drained
    /// from stdin, and the command's output is discarded so that Muse never
    /// reads it as a hook decision; a failed snapshot never fails the tool.
    pub fn snapshot_hook_script(snapshot_cmd: &str) -> String {
        format!(
            "#!/bin/sh\n\
             # Agent Harbor ({SNAPSHOT_PLUGIN_ID}): take a filesystem snapshot after a Muse tool \
             call.\n\
             # Generated for each launch; edits are overwritten.\n\
             cat >/dev/null\n\
             {snapshot_cmd} </dev/null >/dev/null 2>&1 || true\n\
             exit 0\n"
        )
    }

    /// The shell command a snapshot hook runs: `snapshot_cmd`, after
    /// exporting the launch's [`SNAPSHOT_HOOK_ENV`] values (the launch's own
    /// `env_vars` win over the inherited environment), which the hook's
    /// scrubbed environment would otherwise drop.
    fn snapshot_hook_command(config: &AgentLaunchConfig, snapshot_cmd: &str) -> String {
        let exports: Vec<String> = SNAPSHOT_HOOK_ENV
            .iter()
            .filter_map(|name| {
                let value = config
                    .env_vars
                    .iter()
                    .rev()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
                    .or_else(|| std::env::var(name).ok());
                value
                    .filter(|value| !value.is_empty())
                    .map(|value| format!("{name}={}", shell_words::quote(&value)))
            })
            .collect();
        if exports.is_empty() {
            snapshot_cmd.to_string()
        } else {
            format!("export {}; {snapshot_cmd}", exports.join(" "))
        }
    }

    /// The `-c` setting that gives a launch in the caller's own home the
    /// same hook for that process only: Muse also reads Claude-style hooks
    /// from `settings.json` and from `-c hooks.<Event>=…` (both verified
    /// with 1.4.8, spec Q9), and a `-c` override writes nothing. A plugin
    /// installed into the operator's own home would outlive the session and
    /// fire in every later Muse session there.
    pub fn snapshot_hooks_config_override(snapshot_cmd: &str) -> String {
        let hooks = serde_json::Value::Array(vec![Self::snapshot_hook_group(snapshot_cmd)]);
        format!("hooks.PostToolUse={hooks}")
    }

    /// The `PostToolUse` matcher group of [`Self::snapshot_hooks_config_override`].
    fn snapshot_hook_group(snapshot_cmd: &str) -> serde_json::Value {
        serde_json::json!({
            "matcher": ".*",
            "hooks": [{ "type": "command", "command": format!("{snapshot_cmd} || true") }]
        })
    }

    /// Install and trust the AH snapshot plugin in an isolated launch home
    /// through Muse's own commands (`muse plugins install <bundle> --scope
    /// user`, then `muse plugins approve`: a third-party plugin's hooks stay
    /// inactive until approved, which records the hook's trusted definition
    /// hash in `settings.json`). Both are idempotent and rewrite the cached
    /// copy when the bundle changed, so every launch reinstalls the bundle
    /// with its own snapshot command.
    ///
    /// The bundle lies in Agent Harbor's managed home, which the Muse
    /// sessions before this one could write while this launcher runs outside
    /// their sandbox: a symbolic link one of them left at `~/.ah`, anywhere
    /// on the way to the bundle or at one of its files used to get the file
    /// written wherever the link points (a shell profile, say). Each file is
    /// written through [`crate::managed_home_files::write`], which refuses
    /// such a link and replaces the file by a rename, never through it. A new
    /// file gets mode `0600`. The hook script needs no executable bit (it
    /// never had one): the manifest runs it as `sh hooks/post-tool-use.sh`.
    /// And it holds the launch's snapshot settings, which nobody else needs
    /// to read.
    async fn install_snapshot_plugin(
        &self,
        config: &AgentLaunchConfig,
        snapshot_cmd: &str,
    ) -> AgentResult<()> {
        let bundle = config.home_dir.join(SNAPSHOT_PLUGIN_BUNDLE);
        for (relative, content) in [
            (".muse-plugin/plugin.json", Self::snapshot_plugin_manifest()),
            (
                SNAPSHOT_HOOK_SCRIPT,
                Self::snapshot_hook_script(snapshot_cmd),
            ),
        ] {
            let path = bundle.join(relative);
            crate::managed_home_files::write(
                &config.home_dir,
                &Path::new(SNAPSHOT_PLUGIN_BUNDLE).join(relative),
                content.as_bytes(),
            )
            .map_err(|e| {
                AgentError::ConfigCreationFailed(format!(
                    "Failed to write the Muse snapshot plugin file {path:?}: {e}"
                ))
            })?;
        }

        let bundle_arg = bundle.to_string_lossy().into_owned();
        for step in [
            vec![
                "plugins",
                "install",
                bundle_arg.as_str(),
                "--scope",
                "user",
                "--json",
            ],
            vec!["plugins", "approve", SNAPSHOT_PLUGIN_ID, "--json"],
        ] {
            let mut cmd = binary_resolver::agent_command(&self.binary_path);
            Self::apply_env(&mut cmd, config);
            let output =
                cmd.args(&step).stdin(Stdio::null()).kill_on_drop(true).output().await.map_err(
                    |e| {
                        AgentError::ConfigCreationFailed(format!(
                            "Failed to run `muse {}`: {e}",
                            step.join(" ")
                        ))
                    },
                )?;
            if !output.status.success() {
                return Err(AgentError::ConfigCreationFailed(format!(
                    "`muse {}` failed ({}): {}",
                    step.join(" "),
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
        }
        debug!(bundle = %bundle.display(), "Muse snapshot plugin installed and approved");
        Ok(())
    }

    /// Give the launch its snapshot hook when one is requested: the AH plugin
    /// in an isolated home, or (returned) a `-c` override for a launch in the
    /// caller's own home.
    async fn prepare_snapshot_hook(
        &self,
        config: &AgentLaunchConfig,
    ) -> AgentResult<Option<serde_json::Value>> {
        let Some(snapshot_cmd) = config.snapshot_cmd.as_deref() else {
            return Ok(None);
        };
        let snapshot_cmd = Self::snapshot_hook_command(
            config,
            &crate::snapshot::build_snapshot_command(snapshot_cmd),
        );
        if config.uses_isolated_home() {
            self.install_snapshot_plugin(config, &snapshot_cmd).await?;
            Ok(None)
        } else {
            Ok(Some(Self::snapshot_hook_group(&snapshot_cmd)))
        }
    }

    /// The `-c hooks.<Event>=…` settings of a launch: Agent Harbor's own
    /// snapshot group (a host-home launch), then the Shared Agent
    /// Configuration hook entries (`specs/Shared-Agent-Configuration/Hooks.md`),
    /// one setting per event, since a second `-c` for an event replaces the
    /// first ([`crate::agent_config::hooks::registration::muse_hook_overrides`]).
    fn hook_overrides(
        own_snapshot_group: Option<serde_json::Value>,
        config: &AgentLaunchConfig,
    ) -> Vec<String> {
        let own: Vec<(&'static str, serde_json::Value)> =
            own_snapshot_group.into_iter().map(|group| ("PostToolUse", group)).collect();
        let shared = config.agent_config_hooks.as_ref().filter(|hooks| {
            hooks.registration
                == ah_scenario_format::agent_question::config_facet::HookRegistration::MuseConfigFlag
        });
        crate::agent_config::hooks::registration::muse_hook_overrides(&own, shared)
    }

    fn apply_hook_override(cmd: &mut Command, hook_overrides: &[String]) {
        for setting in hook_overrides {
            cmd.arg("-c").arg(setting);
        }
    }

    /// The config root of a launch home.
    fn config_root(home: &Path) -> PathBuf {
        home.join(CONFIG_ROOT)
    }

    /// The data root of a launch home.
    fn data_root(home: &Path) -> PathBuf {
        home.join(DATA_ROOT)
    }

    /// Write [`SEED_SETTINGS_JSON`] into an isolated home's config root unless
    /// a `settings.json` is already there (a prepared or imported home keeps
    /// its own). The caller's own home is never written to.
    ///
    /// The isolated home is Agent Harbor's managed home, which the Muse
    /// sessions before this one could write while this launcher runs outside
    /// their sandbox. A symbolic link one of them left at `~/.config/muse`, or
    /// at `settings.json` itself, used to get the seed created wherever it
    /// points (an existence check follows a link and finds a dangling one
    /// absent). [`crate::managed_home_files::write_if_absent`] creates the file
    /// exclusively below the home, keeps a regular file already there, and
    /// refuses a link at its name or on the way.
    async fn seed_settings(config: &AgentLaunchConfig) -> AgentResult<()> {
        if !config.uses_isolated_home() {
            debug!("Muse launch uses the caller's own home; settings.json is left alone");
            return Ok(());
        }
        crate::managed_home_files::write_if_absent(
            &config.home_dir,
            &Path::new(CONFIG_ROOT).join("settings.json"),
            SEED_SETTINGS_JSON.as_bytes(),
        )?;
        Ok(())
    }

    /// The `META_API_KEY` this launch hands Muse: a configured key, else (for
    /// a placeholder) the operator's own exported key or the placeholder.
    /// `None` leaves the inherited environment alone.
    fn meta_api_key(config: &AgentLaunchConfig) -> Option<String> {
        config.credential_for_var_in_roles(&[META_API_KEY_ROLE], META_API_KEY)
    }

    /// Whether Agent Harbor's posture asks Muse's own approvals and sandbox to
    /// stand down. `unrestricted` is how a launch says that Agent Harbor (its
    /// sandbox, or the operator's explicit choice) owns containment; nesting
    /// Muse's Seatbelt/Bubblewrap sandbox inside Agent Harbor's is untested
    /// (spec "Known issues"), so the outer one is the only one.
    fn ah_owns_containment(config: &AgentLaunchConfig) -> bool {
        config.unrestricted
    }

    /// Whether Muse's own sandbox is turned off for this launch: where Agent
    /// Harbor owns containment, unless `agent-config.agent-sandbox` decided
    /// the sandbox itself (its flags arrive among the agent-config
    /// arguments: `--sandbox-network`, `--permission-profile`, or its own
    /// `--disable-sandbox`; `crate::agent_config::agent_sandbox`).
    fn disables_own_sandbox(config: &AgentLaunchConfig) -> bool {
        Self::ah_owns_containment(config)
            && !config.agent_config_args.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--sandbox-network" | "--permission-profile" | "--disable-sandbox"
                )
            })
    }

    /// True when `name` is one of the provider variables Muse must not see.
    pub fn is_stripped_env(name: &str) -> bool {
        STRIPPED_ENV_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
    }

    /// The environment every Muse launch gets (see the module docs), then the
    /// launch's own `env_vars` — minus the stripped provider variables, which
    /// are also removed from what the child would inherit.
    fn apply_env(cmd: &mut Command, config: &AgentLaunchConfig) {
        let home = &config.home_dir;
        cmd.env("HOME", home);
        cmd.env("USERPROFILE", home);
        cmd.env("XDG_CONFIG_HOME", home.join(".config"));
        cmd.env("XDG_DATA_HOME", home.join(".local/share"));
        cmd.env("XDG_CACHE_HOME", home.join(".cache"));
        cmd.env("TBH_CREDENTIAL_BACKEND", "file");
        cmd.env("TBH_DISABLE_TELEMETRY", "1");
        cmd.env("CODEX_HOME", home.join(".codex"));
        cmd.env("CLAUDE_CONFIG_DIR", home.join(".claude"));
        // The approval judge is an LLM call that may settle an approval
        // before Agent Harbor sees it. `exec` and the TUI also get
        // `--approval-judge off`; `serve` has no such flag, and this variable
        // (read by `approval_judge_disable_env_is_truthy` in the binary) is
        // the only switch it takes [inferred from strings; checked against
        // the LLM mock with MSP approvals in campaign M6].
        cmd.env("MUSE_DISABLE_APPROVAL_JUDGE", "1");
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        ah_core::child_working_dir::set_tokio_child_working_dir(cmd, &config.working_dir);

        if let Some(key) = Self::meta_api_key(config) {
            cmd.env(META_API_KEY, key);
        }

        for (key, value) in &config.env_vars {
            if Self::is_stripped_env(key) {
                debug!(variable = %key, "Not passing a foreign provider variable to Muse");
                continue;
            }
            cmd.env(key, value);
        }
        for (key, _) in std::env::vars_os() {
            if let Some(key) = key.to_str() {
                if Self::is_stripped_env(key) {
                    cmd.env_remove(key);
                }
            }
        }
    }

    /// Flags shared by the TUI and `exec`: workspace trust for this run only
    /// (an untrusted workspace's skills and rules are not loaded, and trust
    /// is not saved), a deterministic approval path, and Agent Harbor's
    /// containment posture.
    fn apply_session_flags(cmd: &mut Command, config: &AgentLaunchConfig, headless: bool) {
        cmd.arg("--trust-workspace");
        cmd.arg("--approval-judge").arg("off");
        if Self::disables_own_sandbox(config) {
            cmd.arg("--disable-sandbox");
        }
        if headless || Self::ah_owns_containment(config) {
            cmd.arg("--approval-mode").arg("never");
        }
        Self::apply_model(cmd, config);
    }

    fn apply_model(cmd: &mut Command, config: &AgentLaunchConfig) {
        if let Some(model) = config.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            cmd.arg("--model").arg(model);
        }
    }

    /// The configured LLM endpoint, verbatim. Muse takes the provider base
    /// URL **with** its `/v1` suffix and derives the catalog URL by dropping
    /// it (`…/v1` → `GET …/muse-code/models`, verified offline in M1).
    fn base_url(config: &AgentLaunchConfig) -> Option<&str> {
        config.api_server.as_deref().map(str::trim).filter(|url| !url.is_empty())
    }

    /// The `-c endpoint_transport.base_url=<json>` override, the only
    /// endpoint override `serve` accepts (it has no `--base-url`). The value
    /// is JSON, as for every `-c` setting.
    pub fn endpoint_config_override(url: &str) -> String {
        format!(
            "endpoint_transport.base_url={}",
            serde_json::Value::String(url.to_string())
        )
    }

    /// Translate Agent Harbor's MCP servers into Muse's per-run `-c`
    /// settings, one `mcpServers.<name>=<json>` per server (the whole map is
    /// refused on the command line), plus the environment variables the
    /// entries reference.
    ///
    /// The shape is the **settings** form, settled offline against 1.4.8
    /// (spec Q9), which differs from the MSP `session/start` wire form:
    ///
    /// - `transport` is `"stdio"` (the default, needs `command`, refuses
    ///   `url`) or `"streamable_http"` (needs `url`); the MSP spelling
    ///   `streamableHttp` and a `type` key refuse the run. Muse has no SSE
    ///   transport, so an SSE server is a configuration error rather than a
    ///   server silently dropped.
    /// - `env` and `headers` values are *secret leaves*: each must be exactly
    ///   one `${VAR}` naming a variable set in Muse's environment, and a
    ///   literal value refuses the run. Every value is therefore passed as a
    ///   generated variable `AH_MUSE_MCP_<server>_<entry>` (indices, so two
    ///   names cannot collide) and referenced from the entry.
    /// - `mode` stays at its default, `required`: a server Agent Harbor
    ///   configured that fails to start fails the run visibly.
    ///
    /// `timeout` and `tools` have no Muse counterpart and are not carried.
    pub fn mcp_config_overrides(servers: &[McpServerConfig]) -> AgentResult<MuseMcpOverrides> {
        let mut overrides = Vec::with_capacity(servers.len());
        let mut env = Vec::new();
        for (server_index, server) in servers.iter().enumerate() {
            let name = server.name.as_str();
            // `-c mcpServers.<name>` addresses one map entry by a dotted
            // path; any other character would address something else.
            if name.is_empty()
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(AgentError::ConfigurationError(format!(
                    "MCP server name {name:?} cannot be passed to Muse: names must be \
                     non-empty ASCII letters, digits, '_' or '-'"
                )));
            }
            let mut secret_leaves = |values: &Option<std::collections::HashMap<String, String>>| {
                let mut entries: Vec<(&String, &String)> =
                    values.iter().flat_map(|map| map.iter()).collect();
                entries.sort();
                let mut object = serde_json::Map::new();
                for (entry_index, (key, value)) in entries.into_iter().enumerate() {
                    let var = format!("AH_MUSE_MCP_{server_index}_{entry_index}");
                    object.insert(
                        key.clone(),
                        serde_json::Value::String(format!("${{{var}}}")),
                    );
                    env.push((var, value.clone()));
                }
                object
            };
            let mut entry = serde_json::Map::new();
            match server.transport_type {
                McpTransportType::Stdio | McpTransportType::Local => {
                    let command = server.command.as_deref().ok_or_else(|| {
                        AgentError::ConfigurationError(format!(
                            "MCP server {name:?}: a stdio server needs a command"
                        ))
                    })?;
                    entry.insert("transport".into(), "stdio".into());
                    entry.insert("command".into(), command.into());
                    if let Some(args) = &server.args {
                        entry.insert("args".into(), args.clone().into());
                    }
                    let leaves = secret_leaves(&server.env);
                    if !leaves.is_empty() {
                        entry.insert("env".into(), leaves.into());
                    }
                }
                McpTransportType::Http => {
                    let url = server.url.as_deref().ok_or_else(|| {
                        AgentError::ConfigurationError(format!(
                            "MCP server {name:?}: an HTTP server needs a url"
                        ))
                    })?;
                    entry.insert("transport".into(), "streamable_http".into());
                    entry.insert("url".into(), url.into());
                    let leaves = secret_leaves(&server.headers);
                    if !leaves.is_empty() {
                        entry.insert("headers".into(), leaves.into());
                    }
                }
                McpTransportType::Sse => {
                    return Err(AgentError::ConfigurationError(format!(
                        "MCP server {name:?}: Muse Code has no SSE transport (stdio and \
                         streamable HTTP only)"
                    )));
                }
            }
            overrides.push(format!(
                "mcpServers.{name}={}",
                serde_json::Value::Object(entry)
            ));
        }
        Ok((overrides, env))
    }

    /// Append the MCP overrides and set the variables they reference.
    fn apply_mcp(cmd: &mut Command, config: &AgentLaunchConfig) -> AgentResult<()> {
        let (overrides, env) = Self::mcp_config_overrides(&config.mcp_servers)?;
        for value in overrides {
            cmd.arg("-c").arg(value);
        }
        for (key, value) in env {
            cmd.env(key, value);
        }
        Ok(())
    }

    /// Build the command for one launch in `mode`.
    ///
    /// `prepare_launch` is this with [`MuseLaunchMode::for_config`]; resume
    /// and the MSP host are reachable only through here, because the shared
    /// launch configuration has no field that names them.
    pub async fn prepare_launch_mode(
        &self,
        config: AgentLaunchConfig,
        mode: MuseLaunchMode,
    ) -> AgentResult<Command> {
        if config.resumed_session_file.is_some() {
            // Carrying a forked session into a home is the fork milestone's
            // work (campaign M7); refusing beats resuming the wrong session.
            return Err(AgentError::ConfigurationError(
                "Muse cannot yet continue a seeded session file (--resume-session-file); \
                 resume by session id instead"
                    .to_string(),
            ));
        }
        if config.copy_credentials {
            debug!(
                "Muse launch: the operator's Muse login is never copied; only META_API_KEY \
                 is passed (account projection is `ah credentials`' job)"
            );
        }
        Self::seed_settings(&config).await?;
        let hook_override =
            Self::hook_overrides(self.prepare_snapshot_hook(&config).await?, &config);

        let mut cmd = binary_resolver::agent_command(&self.binary_path);
        Self::apply_env(&mut cmd, &config);

        let prompt = config.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty());
        match &mode {
            MuseLaunchMode::Tui { resume } => {
                Self::apply_session_flags(&mut cmd, &config, false);
                if let Some(url) = Self::base_url(&config) {
                    cmd.arg("--base-url").arg(url);
                }
                Self::apply_mcp(&mut cmd, &config)?;
                Self::apply_hook_override(&mut cmd, &hook_override);
                // Root options may stand on either side of `resume`
                // (`muse resume --help`), so the operator's arguments keep
                // their place before the subcommand.
                // Shared Agent Configuration's launch arguments (`crate::agent_config`:
                // session settings such as the reasoning effort), before the operator's own.
                cmd.args(&config.agent_config_args);
                crate::passthrough_args::append(&mut cmd, &config.passthrough_args);
                match resume {
                    Some(session) => {
                        if prompt.is_some() {
                            return Err(AgentError::ConfigurationError(
                                "`muse resume` takes no prompt; send it once the session \
                                 is open"
                                    .to_string(),
                            ));
                        }
                        // `muse resume <ref>`, the recovery capability
                        // registry's recipe.
                        let refused = |why: String| {
                            AgentError::ConfigurationError(format!(
                                "cannot resume Muse session {session:?}: {why}"
                            ))
                        };
                        let resume = ah_recovery_capability::registry()
                            .native_resume(ah_domain_types::AgentSoftware::Muse)
                            .map_err(|refusal| refused(refusal.to_string()))?
                            .passthrough_args(session)
                            .map_err(|error| refused(error.to_string()))?;
                        cmd.args(resume);
                    }
                    None => {
                        if let Some(prompt) = prompt {
                            cmd.arg(prompt);
                        }
                    }
                }
                cmd.stdin(Stdio::inherit());
                cmd.stdout(Stdio::inherit());
                cmd.stderr(Stdio::inherit());
            }
            MuseLaunchMode::Exec { session_id } => {
                let prompt = prompt.ok_or_else(|| {
                    AgentError::ConfigurationError(
                        "Muse non-interactive launch requires a prompt".to_string(),
                    )
                })?;
                cmd.arg("exec");
                if matches!(
                    config.output_config.output_format,
                    OutputFormat::Json | OutputFormat::StreamJson
                ) {
                    cmd.arg("--json");
                }
                Self::apply_session_flags(&mut cmd, &config, true);
                // Reminder agents add model calls of their own on every turn
                // (an `exec`-only switch). Other agents' personal rules and
                // skills follow `agent-config.context.read-other-agents`
                // alone, in every launch mode (`-c context.foreign_personal_*`
                // among the agent-config arguments); unset, Muse keeps its
                // default (Session-Settings.md § Delivery of session
                // settings).
                cmd.arg("--disable-reminders");
                if let Some(url) = Self::base_url(&config) {
                    cmd.arg("--base-url").arg(url);
                }
                if let Some(session_id) = session_id {
                    cmd.arg("--session-id").arg(session_id);
                }
                Self::apply_mcp(&mut cmd, &config)?;
                Self::apply_hook_override(&mut cmd, &hook_override);
                // Shared Agent Configuration's launch arguments (`crate::agent_config`:
                // session settings such as the reasoning effort), before the operator's own.
                cmd.args(&config.agent_config_args);
                crate::passthrough_args::append(&mut cmd, &config.passthrough_args);
                cmd.arg(prompt);
                cmd.stdin(Stdio::null());
                cmd.stdout(Stdio::piped());
                cmd.stderr(Stdio::piped());
            }
            MuseLaunchMode::Serve => {
                cmd.arg("serve");
                cmd.arg("--trust-workspace");
                if Self::disables_own_sandbox(&config) {
                    cmd.arg("--disable-sandbox");
                }
                Self::apply_model(&mut cmd, &config);
                if let Some(url) = Self::base_url(&config) {
                    cmd.arg("-c").arg(Self::endpoint_config_override(url));
                }
                Self::apply_mcp(&mut cmd, &config)?;
                Self::apply_hook_override(&mut cmd, &hook_override);
                // Shared Agent Configuration's launch arguments (`crate::agent_config`:
                // session settings such as the reasoning effort), before the operator's own.
                cmd.args(&config.agent_config_args);
                crate::passthrough_args::append(&mut cmd, &config.passthrough_args);
                // The MSP client owns stdin and stdout; it is the host's only
                // connection (`muse serve --help`).
                cmd.stdin(Stdio::piped());
                cmd.stdout(Stdio::piped());
                cmd.stderr(Stdio::piped());
            }
        }
        debug!(?mode, "Muse command prepared");
        Ok(cmd)
    }

    /// Every directory and regular file under `root` (relative to `home`),
    /// in a stable order, minus the [`Self::is_excluded_from_export`] paths.
    /// Symlinks and special files (the runtime command sockets) are skipped:
    /// [`import_directory`] refuses them anyway.
    fn collect_export_entries(
        home: &Path,
        root: &Path,
        out: &mut Vec<(PathBuf, bool)>,
    ) -> std::io::Result<()> {
        let mut children: Vec<_> = std::fs::read_dir(root)?.collect::<Result<_, _>>()?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            let path = child.path();
            let relative = path.strip_prefix(home).unwrap_or(&path).to_path_buf();
            if Self::is_excluded_from_export(&relative) {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.is_dir() {
                out.push((relative, true));
                Self::collect_export_entries(home, &path, out)?;
            } else if metadata.is_file() {
                out.push((relative, false));
            }
        }
        Ok(())
    }

    /// What a session archive leaves out: the file-backend credential and its
    /// lock (credential portability is `ah credentials`' job, never a
    /// side effect of moving a session), and the live runtime directory
    /// (sockets and the registry of running processes, meaningless in
    /// another home).
    fn is_excluded_from_export(relative: &Path) -> bool {
        let config = Path::new(CONFIG_ROOT);
        relative == config.join("auth.json")
            || relative == config.join(".auth.json.lock")
            || relative.starts_with(Path::new(DATA_ROOT).join("runtime"))
    }

    /// True when every entry of the archive lies inside one of Muse's two
    /// roots (or is one of their parent directories). A session archive is
    /// imported into a HOME, so an entry elsewhere (`.ssh/…`) is refused
    /// before anything is written.
    fn archive_is_confined_to_muse_roots(archive: &Path) -> AgentResult<()> {
        let file = std::fs::File::open(archive).map_err(|e| {
            AgentError::SessionImportFailed(format!("Failed to open archive {archive:?}: {e}"))
        })?;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let entries = tar
            .entries()
            .map_err(|e| AgentError::SessionImportFailed(format!("Failed to read archive: {e}")))?;
        let roots = [Path::new(CONFIG_ROOT), Path::new(DATA_ROOT)];
        for entry in entries {
            let entry = entry
                .map_err(|e| AgentError::SessionImportFailed(format!("Bad archive entry: {e}")))?;
            let path = entry.path().map_err(|e| {
                AgentError::SessionImportFailed(format!("Bad archive entry path: {e}"))
            })?;
            let normal: PathBuf =
                path.components().filter(|c| !matches!(c, Component::CurDir)).collect();
            let allowed = normal.as_os_str().is_empty()
                || roots.iter().any(|root| normal.starts_with(root) || root.starts_with(&normal));
            if !allowed {
                return Err(AgentError::SessionImportFailed(format!(
                    "Muse session archive entry {path:?} is outside {CONFIG_ROOT} and {DATA_ROOT}"
                )));
            }
        }
        Ok(())
    }
}

impl Default for MuseAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for MuseAgent {
    fn name(&self) -> &'static str {
        "muse"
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
                    AgentError::VersionDetectionFailed(format!("`muse --version` failed: {e}"))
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
        let mode = MuseLaunchMode::for_config(&config);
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

    /// Refused: copying the operator's `auth.json` into another home is the
    /// credentials subsystem's decision (campaign M10), taken only after the
    /// operator confirms, because a refresh there may rotate the token their
    /// own session holds.
    async fn copy_credentials(&self, _src_home: &Path, _dst_home: &Path) -> AgentResult<()> {
        Err(AgentError::CredentialCopyFailed(
            "Muse credentials are not copied between homes; pass META_API_KEY or project an \
             account with `ah credentials`"
                .to_string(),
        ))
    }

    /// `META_API_KEY` from the process environment. The stored login
    /// (`auth.json` or the Keychain) is deliberately not consulted.
    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        Ok(crate::llm_credentials::exported_in_process_env(
            META_API_KEY,
        ))
    }

    /// Archive both XDG roots of `home_dir` into `<home>/muse-session.tar.gz`,
    /// with paths relative to the home, so [`Self::import_session`] restores
    /// them into another home as they were. See
    /// [`MuseAgent::is_excluded_from_export`] for what is left out.
    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let home = home_dir.to_path_buf();
        let archive = home.join(SESSION_ARCHIVE);
        let archive_out = archive.clone();
        tokio::task::spawn_blocking(move || -> AgentResult<()> {
            let mut entries = Vec::new();
            for root in [Self::config_root(&home), Self::data_root(&home)] {
                if root.is_dir() {
                    let relative = root.strip_prefix(&home).unwrap_or(&root).to_path_buf();
                    entries.push((relative, true));
                    Self::collect_export_entries(&home, &root, &mut entries).map_err(|e| {
                        AgentError::SessionExportFailed(format!("Failed to walk {root:?}: {e}"))
                    })?;
                }
            }
            if entries.is_empty() {
                return Err(AgentError::SessionExportFailed(format!(
                    "No Muse state under {home:?} ({CONFIG_ROOT}, {DATA_ROOT})"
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
            for (relative, is_dir) in entries {
                let source = home.join(&relative);
                let result = if is_dir {
                    builder.append_dir(&relative, &source)
                } else {
                    builder.append_path_with_name(&source, &relative)
                };
                result.map_err(|e| {
                    AgentError::SessionExportFailed(format!("Failed to archive {relative:?}: {e}"))
                })?;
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
        tokio::task::spawn_blocking(move || Self::archive_is_confined_to_muse_roots(&archive))
            .await
            .map_err(|e| AgentError::SessionImportFailed(format!("Import check failed: {e}")))??;
        import_directory(session_archive, home_dir).await
    }

    /// Normalize `muse exec` output.
    ///
    /// With `--json`, stdout is one runtime record per line; the run's result
    /// is its final `run.terminal.*` record (`completed` carries the reply in
    /// `payload.text`, `failed` and `cancelled` the cause in
    /// `payload.reason`). `run.output.delta` records repeat that text in
    /// pieces and every other record is lifecycle bookkeeping, so neither is
    /// surfaced. Without `--json` stdout is the reply as plain text.
    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();
        for line in output.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
                events.push(AgentEvent::Output {
                    content: line.to_string(),
                });
                continue;
            };
            let payload_type = record.get("payload_type").and_then(|v| v.as_str()).unwrap_or("");
            let Some(terminal) = payload_type.strip_prefix("run.terminal.") else {
                continue;
            };
            let field = |name: &str| {
                record
                    .pointer(&format!("/payload/{name}"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            if terminal == "completed" {
                events.push(AgentEvent::Output {
                    content: field("text"),
                });
            } else {
                let reason = field("reason");
                events.push(AgentEvent::Error {
                    message: if reason.is_empty() {
                        format!("Muse run ended {terminal}")
                    } else {
                        reason
                    },
                });
            }
        }
        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        Self::config_root(home)
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        Self::data_root(home)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }
}

/// Unit and real-binary tests.
///
/// Mocks: none. The real-binary tests run the installed `muse` (or the one
/// `AH_MUSE_BINARY` names) with its built-in deterministic `--provider echo`,
/// which answers `echo: <prompt>` offline with no account; the MCP test's
/// server is an invented stdio script, not a stand-in for anything Agent
/// Harbor ships. When no binary is available those tests record a tracked
/// skip (`ci_skip_tracker`) with the reason. Every run uses a throwaway HOME,
/// XDG roots, `TMPDIR`, `CODEX_HOME` and `CLAUDE_CONFIG_DIR`, the file
/// credential backend and telemetry off, and points `HTTPS_PROXY` /
/// `HTTP_PROXY` / `ALL_PROXY` at a local listener that must see no connection.
/// No real credential file is read and no token is printed.
///
/// On macOS a throwaway HOME does not confine Muse: 1.4.15 keeps its
/// session-name authority under the real account's `Library/Application
/// Support/Muse`, resolved from the password database rather than `$HOME`,
/// and nothing relocates it (specs/3rd-Party-Agents/Muse.md § "Outside
/// HOME-relative XDG paths"). Every real-binary launch therefore goes through
/// a Seatbelt wrapper (`crate::test_support::muse_seatbelt`) that denies all
/// reads and writes under that directory; the arguments and environment the
/// launcher builds are unchanged. Without `/usr/bin/sandbox-exec` those tests
/// record a tracked skip instead of running Muse unconfined.
#[cfg(all(test, feature = "muse"))]
mod tests {
    use super::*;
    use ah_domain_types::{AgentOutputConfig, AgentUiStyle};
    // Only the macOS-only Seatbelt tests run commands of their own.
    #[cfg(target_os = "macos")]
    use ah_process_output::ReliableOutput as _;
    use std::collections::{BTreeMap, HashMap};
    use std::time::{Duration, SystemTime};
    use tempfile::TempDir;

    /// A per-test log file holding the full output; a failure names it
    /// instead of printing it.
    struct TestLog {
        path: PathBuf,
    }

    impl TestLog {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-agents-muse-test-logs");
            std::fs::create_dir_all(&dir).expect("create the test log directory");
            let path = dir.join(format!("{test}-{}.log", std::process::id()));
            std::fs::write(&path, "").expect("create the test log");
            Self { path }
        }

        fn record(&self, section: &str, text: &str) {
            use std::io::Write as _;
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

    /// The real `muse`: `AH_MUSE_BINARY` when set, otherwise `PATH`.
    fn muse_binary() -> Option<PathBuf> {
        match std::env::var_os(MUSE_BINARY_OVERRIDE_ENV) {
            Some(pinned) if !pinned.is_empty() => Some(pinned.into()),
            _ => which::which(MUSE_BINARY).ok(),
        }
    }

    const NO_MUSE: &str = "`muse` (Muse Code) is not on PATH and AH_MUSE_BINARY is unset; this \
        test runs the real binary with its offline echo provider. Install it (llm-agents \
        `muse-code`); it joins the dev shell in milestones/Muse-Build-Integration.milestones.org \
        M12.";

    /// The binary a real-binary test launches: the real `muse`, behind the
    /// Seatbelt wrapper written into `dir` on macOS
    /// ([`crate::test_support::muse_seatbelt::confine_real_muse`]). `Err` is
    /// the reason for a tracked skip: no binary, or no way to confine it.
    fn launchable_muse(dir: &Path) -> Result<PathBuf, String> {
        let muse = muse_binary().ok_or_else(|| NO_MUSE.to_string())?;
        crate::test_support::muse_seatbelt::confine_real_muse(&muse, dir)
    }

    /// [`launchable_muse`], or a tracked skip of the calling test.
    macro_rules! launchable_muse_or_skip {
        ($dir:expr) => {
            match launchable_muse($dir) {
                Ok(muse) => muse,
                Err(reason) => ci_skip_tracker::skip_void!(reason.as_str()),
            }
        };
    }

    /// A throwaway HOME (with `TMPDIR` inside it) and a workspace beside it.
    struct Sandbox {
        root: TempDir,
    }

    impl Sandbox {
        fn new() -> Self {
            let root = TempDir::new().expect("create the test root");
            std::fs::create_dir_all(root.path().join("ws")).expect("create the workspace");
            Self { root }
        }

        fn home(&self, name: &str) -> PathBuf {
            let home = self.root.path().join(name);
            std::fs::create_dir_all(home.join("tmp")).expect("create the synthetic home");
            home
        }

        fn workspace(&self) -> PathBuf {
            self.root.path().join("ws")
        }
    }

    /// A local listener every proxy variable points at. Muse honours
    /// `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`, so any outbound request the
    /// echo provider made would arrive here.
    struct Tripwire {
        listener: std::net::TcpListener,
    }

    impl Tripwire {
        fn new() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the tripwire");
            listener.set_nonblocking(true).expect("non-blocking tripwire");
            Self { listener }
        }

        fn url(&self) -> String {
            format!(
                "http://{}",
                self.listener.local_addr().expect("tripwire address")
            )
        }

        fn was_contacted(&self) -> bool {
            self.listener.accept().is_ok()
        }
    }

    /// The launch configuration every real-binary test starts from: the echo
    /// provider through the operator's passthrough arguments, a throwaway
    /// `TMPDIR`, and the proxy tripwire.
    fn echo_config(
        home: &Path,
        work: &Path,
        prompt: &str,
        tripwire: &Tripwire,
    ) -> AgentLaunchConfig {
        let mut config = base_config(home, work)
            .prompt(prompt)
            .passthrough_args(vec!["--provider".to_string(), "echo".to_string()]);
        config.output_config.output_format = OutputFormat::Json;
        for proxy in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "ALL_PROXY",
            "https_proxy",
            "http_proxy",
        ] {
            config = config.env(proxy, tripwire.url());
        }
        config
            .env("NO_PROXY", "")
            .env("TMPDIR", home.join("tmp").to_string_lossy().into_owned())
    }

    fn base_config(home: &Path, work: &Path) -> AgentLaunchConfig {
        AgentLaunchConfig::new(home)
            .working_dir(work)
            .copy_credentials(false)
            .unrestricted(true)
            .interactive(false)
            .output_config(AgentOutputConfig {
                output_format: OutputFormat::Text,
                agent_ui_style: AgentUiStyle::Native,
                non_interactive: true,
            })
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

    /// Run a prepared command to completion; returns (success, stdout, stderr).
    async fn run(mut cmd: Command, log: &TestLog) -> (bool, String, String) {
        cmd.kill_on_drop(true);
        log.record("argv", &format!("{:?}", args(&cmd)));
        let child = cmd.spawn().unwrap_or_else(|e| log.fail(&format!("spawn muse: {e}")));
        let output =
            match tokio::time::timeout(Duration::from_secs(120), child.wait_with_output()).await {
                Ok(Ok(output)) => output,
                Ok(Err(e)) => log.fail(&format!("wait for muse: {e}")),
                Err(_) => log.fail("muse did not finish within 120 s"),
            };
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        log.record("status", &format!("{:?}", output.status));
        log.record("stdout", &stdout);
        log.record("stderr", &stderr);
        (output.status.success(), stdout, stderr)
    }

    /// The JSON records of an `exec --json` stdout.
    fn records(stdout: &str) -> Vec<serde_json::Value> {
        stdout.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    }

    fn session_id_of(records: &[serde_json::Value]) -> Option<String> {
        records.iter().find_map(|record| {
            (record.pointer("/stream/kind")?.as_str()? == "session")
                .then(|| record.pointer("/stream/id")?.as_str().map(str::to_string))
                .flatten()
        })
    }

    fn files_named(root: &Path, name: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if entry.file_name() == name {
                    found.push(path);
                }
            }
        }
        found
    }

    /// Names, kinds, sizes and mtimes (never contents) of everything under
    /// the real HOME's Muse locations, plus which of them exist.
    fn real_muse_snapshot(roots: &[PathBuf]) -> BTreeMap<PathBuf, Option<(bool, u64, SystemTime)>> {
        let mut snapshot = BTreeMap::new();
        for root in roots {
            let mut stack = vec![root.clone()];
            while let Some(path) = stack.pop() {
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    snapshot.insert(path, None);
                    continue;
                };
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                snapshot.insert(path.clone(), Some((meta.is_dir(), meta.len(), mtime)));
                if meta.is_dir() {
                    if let Ok(entries) = std::fs::read_dir(&path) {
                        stack.extend(entries.flatten().map(|entry| entry.path()));
                    }
                }
            }
        }
        snapshot
    }

    /// Where a real Muse would write for the developer running the tests.
    fn real_muse_roots() -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(home) = ah_core::resolve_real_user_home() {
            roots.push(home.join(".config/muse"));
            roots.push(home.join(".local/share/muse"));
            roots.push(home.join(".cache/muse"));
            roots.push(home.join("Library/Application Support/Muse"));
        }
        for var in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"] {
            if let Some(dir) = std::env::var_os(var).filter(|dir| !dir.is_empty()) {
                roots.push(PathBuf::from(dir).join("muse"));
            }
        }
        roots.sort();
        roots.dedup();
        roots
    }

    /// @spec specs/3rd-Party-Agents/Muse.md#version-detection
    #[test]
    fn test_muse_parse_version() {
        let full = MuseAgent::parse_version("Muse Code 1.4.8 (1.4.8-R6256.1)\n").unwrap();
        assert_eq!(full.version, "1.4.8");
        assert_eq!(full.commit.as_deref(), Some("1.4.8-R6256.1"));

        let bare = MuseAgent::parse_version("1.4.8").unwrap();
        assert_eq!(bare.version, "1.4.8");
        assert_eq!(bare.commit, None);

        let without_build = MuseAgent::parse_version("Muse Code 1.4.11").unwrap();
        assert_eq!(without_build.version, "1.4.11");

        for unrelated in [
            "",
            "zsh: command not found: muse",
            "Grok Build 0.2.73 (abc123)",
            "2.1.0 (Claude Code)",
            "Muse Code",
            "Muse Code 1.4",
        ] {
            assert!(
                MuseAgent::parse_version(unrelated).is_err(),
                "{unrelated:?} must not parse as a Muse version"
            );
        }
    }

    /// @spec specs/3rd-Party-Agents/Muse.md#task-start-up-commands
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_prepare_launch_modes() {
        let log = TestLog::new("test_muse_prepare_launch_modes");
        let root = TempDir::new().unwrap();
        let home = root.path().join("home");
        let work = root.path().join("ws");
        std::fs::create_dir_all(&work).unwrap();
        let agent = MuseAgent::with_binary("/opt/invented/muse");
        let config = || {
            base_config(&home, &work)
                .prompt("say hello")
                .model("muse-test")
                .api_server("http://127.0.0.1:4010/v1")
                .env("OPENAI_API_KEY", "invented-openai")
                .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
                .env("OPENROUTER_API_KEY", "invented-openrouter")
                .env("AH_TEST_KEPT", "kept")
                .passthrough_args(vec!["--reasoning-effort".into(), "low".into()])
        };

        // Variables every mode sets, and the foreign ones none passes.
        let check_env = |mode: &str, cmd: &Command| {
            let env = envs(cmd);
            log.record(&format!("{mode} env"), &format!("{env:?}"));
            let path = |rel: &str| Some(home.join(rel).to_string_lossy().into_owned());
            for (key, want) in [
                ("HOME", Some(home.to_string_lossy().into_owned())),
                ("XDG_CONFIG_HOME", path(".config")),
                ("XDG_DATA_HOME", path(".local/share")),
                ("XDG_CACHE_HOME", path(".cache")),
                ("CODEX_HOME", path(".codex")),
                ("CLAUDE_CONFIG_DIR", path(".claude")),
                ("TBH_CREDENTIAL_BACKEND", Some("file".into())),
                ("TBH_DISABLE_TELEMETRY", Some("1".into())),
                ("MUSE_DISABLE_APPROVAL_JUDGE", Some("1".into())),
                ("AH_TEST_KEPT", Some("kept".into())),
            ] {
                log.check(
                    env.get(key) == Some(&want),
                    &format!("{mode}: {key} must be {want:?}"),
                );
            }
            for stripped in ["OPENAI_API_KEY", "ANTHROPIC_BASE_URL", "OPENROUTER_API_KEY"] {
                log.check(
                    !matches!(env.get(stripped), Some(Some(_))),
                    &format!("{mode}: {stripped} must not reach Muse"),
                );
            }
            log.check(
                cmd.as_std().get_current_dir() == Some(work.as_path()),
                "cwd is the workspace",
            );
        };

        // TUI.
        let tui = agent
            .prepare_launch_mode(
                config().interactive(true),
                MuseLaunchMode::Tui { resume: None },
            )
            .await
            .unwrap();
        let expected_tui = [
            "--trust-workspace",
            "--approval-judge",
            "off",
            "--disable-sandbox",
            "--approval-mode",
            "never",
            "--model",
            "muse-test",
            "--base-url",
            "http://127.0.0.1:4010/v1",
            "--reasoning-effort",
            "low",
            "say hello",
        ];
        log.check(
            args(&tui) == expected_tui,
            &format!("TUI argv: {:?}", args(&tui)),
        );
        check_env("tui", &tui);

        // `prepare_launch` picks the TUI for an interactive launch and exec
        // otherwise.
        let mut interactive = config().interactive(true);
        interactive.output_config.non_interactive = false;
        log.check(
            MuseLaunchMode::for_config(&interactive) == MuseLaunchMode::Tui { resume: None },
            "an interactive launch is the TUI",
        );
        log.check(
            MuseLaunchMode::for_config(&config()) == MuseLaunchMode::Exec { session_id: None },
            "a non-interactive launch is exec",
        );

        // A restricted TUI keeps Muse's own sandbox and on-request approvals.
        let restricted = agent
            .prepare_launch_mode(
                config().interactive(true).unrestricted(false),
                MuseLaunchMode::Tui { resume: None },
            )
            .await
            .unwrap();
        let restricted_args = args(&restricted);
        log.check(
            !restricted_args
                .iter()
                .any(|a| a == "--disable-sandbox" || a == "--approval-mode"),
            &format!("restricted TUI argv: {restricted_args:?}"),
        );

        // SAC-M11: `agent-config.agent-sandbox` decides the sandbox when it
        // passes its flags, so the launcher passes no `--disable-sandbox`;
        // and other agents' personal context follows
        // `context.read-other-agents` alone (no `exec` switch of the
        // launcher's).
        let mut sandboxed = config();
        sandboxed.agent_config_args = vec![
            "--sandbox-network".to_string(),
            "restricted".to_string(),
            "-c".to_string(),
            "context.foreign_personal_rules=false".to_string(),
        ];
        let sandboxed = agent.prepare_launch(sandboxed).await.unwrap();
        let sandboxed_args = args(&sandboxed);
        log.check(
            !sandboxed_args.iter().any(|a| a == "--disable-sandbox")
                && sandboxed_args.windows(2).any(|w| w == ["--sandbox-network", "restricted"])
                && !sandboxed_args.iter().any(|a| a == "--no-foreign-personal-context")
                && sandboxed_args
                    .windows(2)
                    .any(|w| w == ["-c", "context.foreign_personal_rules=false"]),
            &format!("agent-sandbox exec argv: {sandboxed_args:?}"),
        );

        // exec, text and json.
        let exec_text = agent.prepare_launch(config()).await.unwrap();
        let expected_exec = |json: bool| {
            let mut v = vec!["exec"];
            if json {
                v.push("--json");
            }
            v.extend([
                "--trust-workspace",
                "--approval-judge",
                "off",
                "--disable-sandbox",
                "--approval-mode",
                "never",
                "--model",
                "muse-test",
                "--disable-reminders",
                "--base-url",
                "http://127.0.0.1:4010/v1",
                "--reasoning-effort",
                "low",
                "say hello",
            ]);
            v
        };
        log.check(
            args(&exec_text) == expected_exec(false),
            &format!("exec argv: {:?}", args(&exec_text)),
        );
        check_env("exec", &exec_text);
        for format in [OutputFormat::Json, OutputFormat::StreamJson] {
            let mut json = config();
            json.output_config.output_format = format;
            let cmd = agent.prepare_launch(json).await.unwrap();
            log.check(
                args(&cmd) == expected_exec(true),
                &format!("{format:?} argv: {:?}", args(&cmd)),
            );
        }

        // Resume: headless by id, and the TUI's `resume <ref>`.
        let resumed = agent
            .prepare_launch_mode(
                config(),
                MuseLaunchMode::Exec {
                    session_id: Some("01a168cd-0000-7000-8000-000000000001".into()),
                },
            )
            .await
            .unwrap();
        let resumed_args = args(&resumed);
        log.check(
            resumed_args
                .windows(2)
                .any(|w| w == ["--session-id", "01a168cd-0000-7000-8000-000000000001"])
                && resumed_args.last().map(String::as_str) == Some("say hello"),
            &format!("exec resume argv: {resumed_args:?}"),
        );
        let tui_resume = agent
            .prepare_launch_mode(
                config().interactive(true).prompt(""),
                MuseLaunchMode::Tui {
                    resume: Some("quiet-otter".into()),
                },
            )
            .await
            .unwrap();
        let tui_resume_args = args(&tui_resume);
        log.check(
            tui_resume_args.ends_with(&["resume".to_string(), "quiet-otter".to_string()]),
            &format!("TUI resume argv: {tui_resume_args:?}"),
        );
        log.check(
            agent
                .prepare_launch_mode(
                    config().interactive(true),
                    MuseLaunchMode::Tui {
                        resume: Some("quiet-otter".into()),
                    },
                )
                .await
                .is_err(),
            "a prompt with `resume` is refused, not dropped",
        );

        // serve: no --base-url (only the -c override), piped stdio.
        let serve = agent.prepare_launch_mode(config(), MuseLaunchMode::Serve).await.unwrap();
        let expected_serve = [
            "serve",
            "--trust-workspace",
            "--disable-sandbox",
            "--model",
            "muse-test",
            "-c",
            r#"endpoint_transport.base_url="http://127.0.0.1:4010/v1""#,
            "--reasoning-effort",
            "low",
        ];
        log.check(
            args(&serve) == expected_serve,
            &format!("serve argv: {:?}", args(&serve)),
        );
        check_env("serve", &serve);

        // A configured key reaches Muse as META_API_KEY.
        let keyed = agent.prepare_launch(config().api_key("invented-meta-key")).await.unwrap();
        log.check(
            envs(&keyed).get(META_API_KEY) == Some(&Some("invented-meta-key".into())),
            "a configured key is passed as META_API_KEY",
        );

        // Refusals: exec without a prompt, a seeded session file.
        log.check(
            agent.prepare_launch(config().prompt("  ")).await.is_err(),
            "exec needs a prompt",
        );
        log.check(
            agent
                .prepare_launch(config().resumed_session_file(Some(work.join("session.jsonl"))))
                .await
                .is_err(),
            "a seeded session file is refused until it can be carried",
        );

        // The isolated home got the seed settings, exactly.
        let settings = std::fs::read_to_string(home.join(".config/muse/settings.json")).unwrap();
        log.check(
            settings == SEED_SETTINGS_JSON,
            &format!("seeded settings.json: {settings}"),
        );

        // The prefix rule behind the stripping.
        for name in ["ANTHROPIC_API_KEY", "OPENAI_BASE_URL", "OPENROUTER_API_KEY"] {
            log.check(
                MuseAgent::is_stripped_env(name),
                &format!("{name} is stripped"),
            );
        }
        for name in [
            "META_API_KEY",
            "HOME",
            "XDG_DATA_HOME",
            "TBH_CREDENTIAL_BACKEND",
        ] {
            log.check(
                !MuseAgent::is_stripped_env(name),
                &format!("{name} is kept"),
            );
        }
    }

    /// The settings seed is only written into an isolated home and never
    /// replaces a settings.json already there.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn muse_seed_settings_keeps_an_existing_file() {
        let root = TempDir::new().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join(".config/muse")).unwrap();
        std::fs::write(
            home.join(".config/muse/settings.json"),
            r#"{"schema_version":1}"#,
        )
        .unwrap();
        MuseAgent::seed_settings(&base_config(&home, root.path())).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".config/muse/settings.json")).unwrap(),
            r#"{"schema_version":1}"#
        );
    }

    /// @spec specs/3rd-Party-Agents/Muse.md#where-are-chat-sessions-stored
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_synthetic_home_isolation_echo() {
        let sandbox = Sandbox::new();
        let muse = launchable_muse_or_skip!(sandbox.root.path());
        let log = TestLog::new("test_muse_synthetic_home_isolation_echo");
        log.record("launched binary", &muse.display().to_string());
        let home = sandbox.home("home");
        let tripwire = Tripwire::new();
        let real_roots = real_muse_roots();
        let before = real_muse_snapshot(&real_roots);
        log.record(
            "real roots",
            &format!("{real_roots:?} ({} entries)", before.len()),
        );

        let agent = MuseAgent::with_binary(muse.to_string_lossy());
        let config = echo_config(&home, &sandbox.workspace(), "isolation probe", &tripwire);
        let cmd = agent.prepare_launch(config).await.unwrap();
        let (ok, stdout, stderr) = run(cmd, &log).await;
        log.check(ok, "muse exec --provider echo must succeed");

        let records = records(&stdout);
        let terminal = records.last().cloned().unwrap_or_default();
        log.check(
            terminal["payload_type"] == "run.terminal.completed"
                && terminal["payload"]["text"] == "echo: isolation probe",
            "the run ends with the echo reply",
        );
        let session_id = session_id_of(&records).unwrap_or_else(|| log.fail("no session id"));

        // The session log is under the synthetic data root, in the session's
        // own directory.
        let logs = files_named(&home.join(".local/share/muse/sessions"), "session.jsonl");
        log.record("session logs", &format!("{logs:?}"));
        log.check(
            logs.iter()
                .any(|p| p.parent().and_then(Path::file_name) == Some(session_id.as_ref())),
            "session.jsonl appears under the synthetic XDG_DATA_HOME",
        );
        // The file backend was in force. The record is plain JSON in 1.4.8;
        // a record nested in a transaction frame is escaped, so both
        // spellings count.
        let log_text = logs
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap_or_default())
            .collect::<String>();
        log.check(
            log_text.contains(r#"credential_backend":"file""#)
                || log_text.contains(r#"credential_backend\":\"file"#),
            "session.opened.observed records the file credential backend",
        );
        log.check(
            !stderr.contains("unknown top-level member"),
            "the seeded settings.json has only known keys",
        );

        // Nothing of this run reached the real HOME, and no request left the
        // host. The developer's own Muse may be running while the tests do
        // (its data root then changes underneath us), so the data and cache
        // roots are checked by this run's session id, while the config root
        // and the session-name authority, which a running Muse leaves alone,
        // must gain no entry at all. Every change is in the log either way.
        // On macOS the authority's root is the real account's `Library/
        // Application Support/Muse`, which no environment relocates; the
        // Seatbelt wrapper denying it is what keeps this check green.
        let after = real_muse_snapshot(&real_roots);
        let changed: Vec<_> = after
            .iter()
            .filter(|(path, state)| before.get(*path) != Some(state))
            .map(|(path, _)| path.clone())
            .chain(before.keys().filter(|path| !after.contains_key(*path)).cloned())
            .collect();
        log.record("real HOME changes", &format!("{changed:?}"));
        log.check(
            !after.keys().any(|p| p.to_string_lossy().contains(&session_id)),
            "the session id appears nowhere under the real HOME",
        );
        let strict_roots: Vec<&PathBuf> = real_roots
            .iter()
            .filter(|root| {
                root.ends_with(".config/muse") || root.ends_with("Library/Application Support/Muse")
            })
            .collect();
        let created: Vec<&PathBuf> = after
            .iter()
            .filter(|(path, state)| {
                state.is_some()
                    && !matches!(before.get(*path), Some(Some(_)))
                    && strict_roots.iter().any(|root| path.starts_with(root))
            })
            .map(|(path, _)| path)
            .collect();
        log.check(
            created.is_empty(),
            &format!("the real Muse config root gained entries: {created:?}"),
        );
        log.check(
            !tripwire.was_contacted(),
            "no request may reach the proxy tripwire",
        );
    }

    /// @spec specs/3rd-Party-Agents/Muse.md#version-detection
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_detect_version_real_binary() {
        let scratch = TempDir::new().expect("create the wrapper directory");
        let muse = launchable_muse_or_skip!(scratch.path());
        let log = TestLog::new("test_muse_detect_version_real_binary");
        let version = MuseAgent::with_binary(muse.to_string_lossy())
            .detect_version()
            .await
            .unwrap_or_else(|e| log.fail(&format!("detect_version: {e}")));
        log.record("version", &format!("{version:?}"));
        log.check(
            semver::Version::parse(&version.version).is_ok(),
            &format!("{:?} must be a semver", version.version),
        );
        log.check(
            version
                .commit
                .as_deref()
                .is_some_and(|build| build.starts_with(&version.version)),
            "the build label starts with the version",
        );
    }

    /// @spec specs/3rd-Party-Agents/Muse.md#credentials
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_muse_credential_paths_and_api_key() {
        let root = TempDir::new().unwrap();
        let home = root.path().join("synthetic-home");
        let agent = MuseAgent::with_binary("muse");

        let paths = agent.credential_paths();
        assert_eq!(paths, vec![PathBuf::from(".config/muse/auth.json")]);
        for path in &paths {
            assert!(
                path.is_relative(),
                "{path:?} must be relative to the launch home"
            );
            let joined = home.join(path);
            assert!(joined.starts_with(agent.config_dir(&home)), "{joined:?}");
            if let Some(real) = ah_core::resolve_real_user_home() {
                assert!(
                    !joined.starts_with(&real) || home.starts_with(&real),
                    "{joined:?}"
                );
            }
        }
        assert_eq!(agent.config_dir(&home), home.join(".config/muse"));
        assert_eq!(agent.state_dir(&home), home.join(".local/share/muse"));
        assert!(
            agent.copy_credentials(&home, &root.path().join("other")).await.is_err(),
            "the stored login is never copied between homes"
        );

        use crate::test_support::EnvVarGuard;
        let with_key = {
            let _key = EnvVarGuard::set(META_API_KEY, "invented-meta-key");
            agent.get_user_api_key().await.unwrap()
        };
        let blank = {
            let _key = EnvVarGuard::set(META_API_KEY, "   ");
            agent.get_user_api_key().await.unwrap()
        };
        let unset = {
            let _key = EnvVarGuard::remove(META_API_KEY);
            agent.get_user_api_key().await.unwrap()
        };
        assert_eq!(with_key.as_deref(), Some("invented-meta-key"));
        assert_eq!(blank, None, "a blank key is no key");
        assert_eq!(unset, None);
    }

    /// @spec specs/3rd-Party-Agents/Muse.md#session-continuation-conversation-resume
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_session_export_import_roundtrip() {
        let sandbox = Sandbox::new();
        let muse = launchable_muse_or_skip!(sandbox.root.path());
        let log = TestLog::new("test_muse_session_export_import_roundtrip");
        let (home_a, home_b) = (sandbox.home("home-a"), sandbox.home("home-b"));
        let tripwire = Tripwire::new();
        let agent = MuseAgent::with_binary(muse.to_string_lossy());

        let first = agent
            .prepare_launch(echo_config(
                &home_a,
                &sandbox.workspace(),
                "first turn",
                &tripwire,
            ))
            .await
            .unwrap();
        let (ok, stdout, _) = run(first, &log).await;
        log.check(ok, "the first run succeeds");
        let session_id =
            session_id_of(&records(&stdout)).unwrap_or_else(|| log.fail("no session id"));

        // An invented credential file in the source home must not travel.
        std::fs::create_dir_all(home_a.join(".config/muse")).unwrap();
        std::fs::write(home_a.join(".config/muse/auth.json"), "{}").unwrap();

        let archive = agent.export_session(&home_a).await.unwrap();
        log.check(
            archive.starts_with(&home_a),
            "the archive is written into the source home",
        );
        agent.import_session(&archive, &home_b).await.unwrap();
        log.check(
            !home_b.join(".config/muse/auth.json").exists(),
            "auth.json is not exported",
        );
        log.check(
            home_b.join(".config/muse/settings.json").is_file(),
            "settings.json is carried",
        );

        let second = agent
            .prepare_launch_mode(
                echo_config(&home_b, &sandbox.workspace(), "second turn", &tripwire),
                MuseLaunchMode::Exec {
                    session_id: Some(session_id.clone()),
                },
            )
            .await
            .unwrap();
        let (ok, stdout, _) = run(second, &log).await;
        log.check(ok, "the resumed run in the fresh home succeeds");
        let resumed = records(&stdout);
        log.check(
            session_id_of(&resumed).as_deref() == Some(session_id.as_str()),
            "same session id",
        );
        log.check(
            resumed.last().is_some_and(|r| r["payload"]["text"] == "echo: second turn"),
            "the resumed run replies",
        );

        // The resumed log lives in the new home and continues the old one:
        // Muse writes `session.resumed` there (inside a transaction frame,
        // so the record is escaped JSON) and both turns are in it.
        let logs = files_named(&home_b.join(".local/share/muse/sessions"), "session.jsonl");
        let log_path = logs
            .iter()
            .find(|p| p.parent().and_then(Path::file_name) == Some(session_id.as_ref()))
            .unwrap_or_else(|| log.fail(&format!("no session log for {session_id} in {logs:?}")));
        let text = std::fs::read_to_string(log_path).unwrap();
        log.check(
            text.contains("session.resumed"),
            "session.resumed is recorded",
        );
        log.check(
            text.contains("echo: first turn") && text.contains("echo: second turn"),
            "the imported history and the new turn are one session",
        );

        // A hostile archive is refused before anything is written.
        let hostile = sandbox.root.path().join("hostile.tar.gz");
        {
            let file = std::fs::File::create(&hostile).unwrap();
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::default(),
            ));
            let mut header = tar::Header::new_gnu();
            header.set_size(2);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, ".ssh/authorized_keys", &b"x\n"[..]).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let home_c = sandbox.home("home-c");
        log.check(
            agent.import_session(&hostile, &home_c).await.is_err(),
            "entries outside Muse's roots are refused",
        );
        log.check(
            !home_c.join(".ssh").exists(),
            "nothing of a refused archive is written",
        );
        log.check(
            !tripwire.was_contacted(),
            "no request may reach the proxy tripwire",
        );
    }

    /// @spec specs/3rd-Party-Agents/Muse.md#how-to-run-the-agent-with-a-set-of-mcp-servers
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_mcp_servers_become_config_overrides() {
        let log = TestLog::new("test_muse_mcp_servers_become_config_overrides");
        let sandbox = Sandbox::new();
        let home = sandbox.home("home");
        let marker = |n: u8| sandbox.root.path().join(format!("mcp-{n}.marker"));
        let server_script = sandbox.root.path().join("invented-mcp-server.sh");
        // An invented MCP stdio server: it records that it started (and the
        // one environment value it was given), then answers `initialize` and
        // `tools/list` with canned results.
        std::fs::write(
            &server_script,
            r#"#!/bin/sh
marker="$1"
echo "started value=${INVENTED_MCP_VALUE:-unset}" >> "$marker"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"invented","version":"0.0.1"}}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id" ;;
    *) [ -n "$id" ] && printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&server_script, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let stdio_server =
            |name: &str, n: u8, env: Option<HashMap<String, String>>| McpServerConfig {
                name: name.to_string(),
                transport_type: McpTransportType::Stdio,
                command: Some(server_script.to_string_lossy().into_owned()),
                args: Some(vec![marker(n).to_string_lossy().into_owned()]),
                url: None,
                env,
                headers: None,
                timeout: Some(1000),
                tools: None,
            };
        let servers = vec![
            stdio_server(
                "invented-one",
                1,
                Some(HashMap::from([(
                    "INVENTED_MCP_VALUE".to_string(),
                    "invented-42".to_string(),
                )])),
            ),
            stdio_server("invented_two", 2, None),
        ];

        // The translation itself.
        let (overrides, env) = MuseAgent::mcp_config_overrides(&servers).unwrap();
        log.record("overrides", &format!("{overrides:?}\n{env:?}"));
        log.check(overrides.len() == 2, "one override per server");
        let entry = |value: &str, name: &str| -> serde_json::Value {
            let json = value
                .strip_prefix(&format!("mcpServers.{name}="))
                .unwrap_or_else(|| log.fail(&format!("{value} addresses mcpServers.{name}")));
            serde_json::from_str(json).unwrap()
        };
        let one = entry(&overrides[0], "invented-one");
        log.check(
            one["transport"] == "stdio" && one["command"] == servers[0].command.as_deref().unwrap(),
            "stdio entry",
        );
        log.check(
            one["env"]["INVENTED_MCP_VALUE"] == "${AH_MUSE_MCP_0_0}",
            "env values are ${VAR} leaves",
        );
        log.check(
            env == vec![("AH_MUSE_MCP_0_0".to_string(), "invented-42".to_string())],
            "the leaf's variable carries the value",
        );
        log.check(
            entry(&overrides[1], "invented_two").get("env").is_none(),
            "no env, no env key",
        );

        let http = McpServerConfig {
            name: "remote".into(),
            transport_type: McpTransportType::Http,
            command: None,
            args: None,
            url: Some("http://127.0.0.1:9/mcp".into()),
            env: None,
            headers: Some(HashMap::from([(
                "Authorization".to_string(),
                "Bearer invented".to_string(),
            )])),
            timeout: None,
            tools: None,
        };
        let (http_overrides, http_env) =
            MuseAgent::mcp_config_overrides(std::slice::from_ref(&http)).unwrap();
        let remote = entry(&http_overrides[0], "remote");
        log.check(
            remote["transport"] == "streamable_http"
                && remote["url"] == "http://127.0.0.1:9/mcp"
                && remote["headers"]["Authorization"] == "${AH_MUSE_MCP_0_0}"
                && http_env[0].1 == "Bearer invented",
            "HTTP servers use the settings spelling streamable_http with ${VAR} headers",
        );
        let sse = McpServerConfig {
            transport_type: McpTransportType::Sse,
            ..http.clone()
        };
        log.check(
            MuseAgent::mcp_config_overrides(&[sse]).is_err(),
            "SSE is refused, not dropped",
        );
        let dotted = McpServerConfig {
            name: "a.b".into(),
            ..http
        };
        log.check(
            MuseAgent::mcp_config_overrides(&[dotted]).is_err(),
            "a dotted name is refused",
        );

        // The real binary accepts both and starts the servers.
        let muse = launchable_muse_or_skip!(sandbox.root.path());
        if cfg!(windows) {
            ci_skip_tracker::skip_void!("the invented MCP server is a POSIX shell script");
        }
        let tripwire = Tripwire::new();
        let agent = MuseAgent::with_binary(muse.to_string_lossy());
        let config =
            echo_config(&home, &sandbox.workspace(), "mcp probe", &tripwire).mcp_servers(servers);
        let cmd = agent.prepare_launch(config).await.unwrap();
        let argv = args(&cmd);
        log.check(
            argv.iter().filter(|a| a.starts_with("mcpServers.")).count() == 2
                && argv
                    .windows(2)
                    .filter(|w| w[0] == "-c" && w[1].starts_with("mcpServers."))
                    .count()
                    == 2,
            &format!("two -c mcpServers.<name>= arguments: {argv:?}"),
        );
        let (ok, stdout, _) = run(cmd, &log).await;
        log.check(ok, "muse exec accepts both servers (a refused -c or a failed required server fails the run)");
        log.check(
            records(&stdout)
                .last()
                .is_some_and(|r| r["payload_type"] == "run.terminal.completed"),
            "the run completes",
        );
        let started = |n: u8| std::fs::read_to_string(marker(n)).unwrap_or_default();
        log.record("markers", &format!("{:?} / {:?}", started(1), started(2)));
        log.check(
            started(1).contains("started value=invented-42"),
            "server one started with its env value",
        );
        log.check(
            started(2).contains("started value=unset"),
            "server two started",
        );
        log.check(
            !tripwire.was_contacted(),
            "no request may reach the proxy tripwire",
        );
    }

    #[test]
    fn muse_parse_output_keeps_the_terminal_record() {
        let agent = MuseAgent::with_binary("muse");
        let stream = concat!(
            r#"{"payload_type":"run.lifecycle.started","payload":{"prompt":"hi"}}"#,
            "\n",
            r#"{"payload_type":"run.output.delta","payload":{"text":"echo: hi"}}"#,
            "\n",
            r#"{"payload_type":"run.terminal.completed","payload":{"terminal":"completed","text":"echo: hi","reason":null}}"#,
            "\n",
        );
        let events = agent.parse_output(stream.as_bytes()).unwrap();
        assert!(
            matches!(events.as_slice(), [AgentEvent::Output { content }] if content == "echo: hi"),
            "{events:?}"
        );

        let failed = r#"{"payload_type":"run.terminal.failed","payload":{"terminal":"failed","text":"","reason":"invented failure"}}"#;
        let events = agent.parse_output(failed.as_bytes()).unwrap();
        assert!(
            matches!(events.as_slice(), [AgentEvent::Error { message }] if message == "invented failure"),
            "{events:?}"
        );

        let plain = agent.parse_output(b"echo: hi\n").unwrap();
        assert!(
            matches!(plain.as_slice(), [AgentEvent::Output { content }] if content == "echo: hi")
        );
    }

    #[test]
    fn muse_agent_name_and_dirs() {
        let agent = MuseAgent::with_binary("muse");
        assert_eq!(agent.name(), "muse");
        let home = Path::new("/invented/home");
        assert_eq!(agent.config_dir(home), home.join(".config/muse"));
        assert_eq!(agent.state_dir(home), home.join(".local/share/muse"));
    }

    /// The AH snapshot plugin's bundle is a valid native plugin with one
    /// `PostToolUse` hook, its script runs the command with the payload
    /// drained and the output discarded, and the host-home form is a `-c`
    /// setting in the shape Muse 1.4.8 reads (spec Q9).
    #[test]
    fn muse_snapshot_plugin_bundle_and_host_home_override() {
        let manifest: serde_json::Value =
            serde_json::from_str(&MuseAgent::snapshot_plugin_manifest()).expect("JSON manifest");
        assert_eq!(manifest["name"], SNAPSHOT_PLUGIN_ID);
        assert_eq!(
            manifest["capabilities"]["hooks"],
            serde_json::json!([{
                "id": SNAPSHOT_HOOK_ID,
                "event": "PostToolUse",
                "command": ["sh", SNAPSHOT_HOOK_SCRIPT],
                "timeoutMs": 30_000
            }])
        );
        let script = MuseAgent::snapshot_hook_script("ah agent fs snapshot --label x");
        assert!(script.starts_with("#!/bin/sh\n"), "{script}");
        assert!(script.contains("\ncat >/dev/null\n"), "{script}");
        assert!(
            script
                .contains("\nah agent fs snapshot --label x </dev/null >/dev/null 2>&1 || true\n"),
            "{script}"
        );
        let config = AgentLaunchConfig::new("/invented/home")
            .env("AH_SNAPSHOT_PROVIDER", "git")
            .env("AH_BRANCH_EXEC_PATH", "/invented/branch path")
            .env("AH_UNRELATED", "kept out");
        let command = MuseAgent::snapshot_hook_command(&config, "snap");
        assert!(command.ends_with("; snap"), "{command}");
        assert!(command.contains("AH_SNAPSHOT_PROVIDER=git"), "{command}");
        assert!(
            command.contains("AH_BRANCH_EXEC_PATH='/invented/branch path'"),
            "{command}"
        );
        assert!(!command.contains("AH_UNRELATED"), "{command}");
        // Parsed, not compared as text. `serde_json` emits object keys in
        // insertion order when its `preserve_order` feature is enabled and
        // sorted otherwise, and Cargo unifies features across the packages a
        // build selects -- this workspace's lockfile resolves `indexmap` under
        // `serde_json`, so a whole-workspace build turns it on and a narrower
        // one need not. The same assertion therefore passed under
        // `-p ah-agents` and failed in the broad shard, on key order alone.
        // Muse parses this value, so neither order is more correct; only the
        // string comparison made the test depend on which shard ran it.
        let override_arg = MuseAgent::snapshot_hooks_config_override("snap");
        let (setting, value) =
            override_arg.split_once('=').expect("the override is a `key=value` setting");
        assert_eq!(setting, "hooks.PostToolUse");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(value).expect("the override's value is JSON"),
            serde_json::json!([{
                "matcher": ".*",
                "hooks": [{ "type": "command", "command": "snap || true" }]
            }])
        );
    }

    /// A launch in the caller's own home (`--home-isolation host`) gets the
    /// snapshot hook for that one process, as a `-c hooks.PostToolUse=…`
    /// setting, and writes nothing into that home: no plugin bundle, no
    /// `muse plugins install` (the binary here cannot run, so attempting it
    /// would fail the launch), no seeded or rewritten `settings.json`. A
    /// plugin installed into the operator's home would fire in every later
    /// Muse session there. The stand-in real home is set through `HOME` and
    /// `_AH_TEST_HOME`.
    ///
    /// @spec specs/3rd-Party-Agents/Muse.md#support-for-custom-hooks
    #[tokio::test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[serial_test::serial(env)]
    async fn host_home_launch_passes_the_snapshot_hook_per_process_and_writes_nothing() {
        use crate::test_support::EnvVarGuard;

        fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
            let mut out = Vec::new();
            let mut pending = vec![root.to_path_buf()];
            while let Some(dir) = pending.pop() {
                for entry in std::fs::read_dir(&dir).expect("read the stand-in home") {
                    let path = entry.expect("entry").path();
                    let relative = path.strip_prefix(root).expect("below root");
                    let relative = relative.to_string_lossy().into_owned();
                    if path.is_dir() {
                        out.push((format!("{relative}/"), Vec::new()));
                        pending.push(path);
                    } else {
                        out.push((relative, std::fs::read(&path).expect("read a file")));
                    }
                }
            }
            out.sort();
            out
        }

        for seeded in [true, false] {
            let real_home = TempDir::new().expect("temp home");
            let work = TempDir::new().expect("temp workspace");
            if seeded {
                let config_root = real_home.path().join(".config/muse");
                std::fs::create_dir_all(&config_root).expect("create the config root");
                std::fs::write(config_root.join("settings.json"), "{\"invented\":true}\n")
                    .expect("seed the operator's settings");
            }
            let _home = EnvVarGuard::set_home(real_home.path());
            let _recorder = EnvVarGuard::remove("AH_RECORDER_IPC_SOCKET");
            let before = tree(real_home.path());

            let config = base_config(real_home.path(), work.path())
                .prompt("Invented host-home prompt")
                .snapshot_cmd("ah agent fs snapshot");
            assert!(
                !config.uses_isolated_home(),
                "the stand-in must be the caller's home"
            );
            let cmd = MuseAgent::with_binary("/nonexistent/invented-muse")
                .prepare_launch(config)
                .await
                .expect("a host-home launch runs no muse subcommand while preparing");

            assert_eq!(
                tree(real_home.path()),
                before,
                "a host-home Muse launch wrote into the caller's home (seeded: {seeded})"
            );
            let args = args(&cmd);
            let at = args
                .iter()
                .position(|arg| arg.starts_with("hooks.PostToolUse="))
                .unwrap_or_else(|| panic!("no per-process hook setting: {args:?}"));
            assert_eq!(args[at - 1], "-c", "{args:?}");
            assert!(args[at].contains("ah agent fs snapshot"), "{}", args[at]);
            assert!(!args.iter().any(|arg| arg == "plugins"), "{args:?}");
        }
    }

    /// The scenario test server (`llm-api-proxy test-server --agent-type
    /// muse`), killed when dropped.
    struct ScenarioMock {
        child: std::process::Child,
        port: u16,
    }

    impl ScenarioMock {
        fn start(scenario: &Path, dir: &Path, log: &TestLog) -> Self {
            let log_path = dir.join("llm-api-proxy.log");
            let output = std::fs::File::create(&log_path).expect("mock log file");
            let mut command = std::process::Command::new(crate::test_utils::llm_api_proxy_bin());
            for (name, _) in std::env::vars_os() {
                if let Some(name) = name.to_str() {
                    if ["AH_", "ANTHROPIC_", "OPENAI_", "META_", "MUSE_"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
                    {
                        command.env_remove(name);
                    }
                }
            }
            let mut child = command
                .args(["test-server", "--port", "0", "--agent-type", "muse"])
                .args(["--agent-version", "1.4.8", "--scenario-file"])
                .arg(scenario)
                .stdout(output.try_clone().expect("clone the mock log"))
                .stderr(output)
                .spawn()
                .unwrap_or_else(|e| log.fail(&format!("start llm-api-proxy test-server: {e}")));
            let started = std::time::Instant::now();
            let port = loop {
                let announced = std::fs::read_to_string(&log_path).unwrap_or_default();
                if let Some(port) = announced.lines().find_map(|line| {
                    line.split("Server listening on port ")
                        .nth(1)
                        .and_then(|port| port.trim().parse::<u16>().ok())
                }) {
                    break port;
                }
                if child.try_wait().ok().flatten().is_some() || started.elapsed().as_secs() > 60 {
                    let _ = child.kill();
                    log.record("llm-api-proxy output", &announced);
                    log.fail("llm-api-proxy test-server did not announce its port");
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            Self { child, port }
        }

        fn base_url(&self) -> String {
            format!("http://127.0.0.1:{}/v1", self.port)
        }
    }

    impl Drop for ScenarioMock {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// The Muse M5 verification test `test_muse_snapshot_hook_fires_after_tool_use`.
    ///
    /// A non-interactive launch with a snapshot command installs and approves
    /// the AH plugin in the synthetic home through the real binary's own
    /// `muse plugins` commands, and the real `muse exec`, against the
    /// scenario LLM mock (`tests/scenarios/e2e/muse-simple-message.yaml`: one
    /// scripted `read_file` call), runs the snapshot command exactly once,
    /// after that call. The session log records the plugin's one hook run;
    /// the seeded `settings.json` keeps its key beside the hook's trust
    /// record; nothing reaches the proxy tripwire. Only the LLM is mocked.
    ///
    /// @spec specs/3rd-Party-Agents/Muse.md#support-for-custom-hooks
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_snapshot_hook_fires_after_tool_use() {
        let sandbox = Sandbox::new();
        let binary = launchable_muse_or_skip!(sandbox.root.path());
        let log = TestLog::new("test_muse_snapshot_hook_fires_after_tool_use");
        let home = sandbox.home("home");
        let work = sandbox.workspace();
        std::fs::write(work.join("notes.txt"), "The code word is periwinkle.\n")
            .expect("write the scenario's file");
        let snapshot_log = sandbox.root.path().join("snapshots.log");
        let snapshot_script = sandbox.root.path().join("snapshot.sh");
        std::fs::write(
            &snapshot_script,
            format!(
                "#!/bin/sh\necho \"snapshot $*\" >> '{}'\n",
                snapshot_log.display()
            ),
        )
        .expect("write the invented snapshot command");

        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mock = ScenarioMock::start(
            &repo.join("tests/scenarios/e2e/muse-simple-message.yaml"),
            sandbox.root.path(),
            &log,
        );
        let tripwire = Tripwire::new();
        let mut config = base_config(&home, &work)
            .prompt("Read notes.txt and tell me the code word it contains")
            .api_server(mock.base_url())
            .snapshot_cmd(format!("sh {}", snapshot_script.display()))
            .env("META_API_KEY", "invented-meta-key-for-the-hook-test")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TMPDIR", home.join("tmp").to_string_lossy().into_owned());
        for proxy in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "ALL_PROXY",
            "https_proxy",
            "http_proxy",
        ] {
            config = config.env(proxy, tripwire.url());
        }
        // Muse 1.4.8 inspects a finished hook's process with the first `ps`
        // on PATH; with nixpkgs' `procps` there (this repository's dev shell
        // puts it there) every hook run is reported `timed_out` after its
        // whole timeout although the hook finished (specs/3rd-Party-Agents/Muse.md
        // #known-issues-and-quirks; the launch-environment fix is an open
        // deliverable of milestone M14 in
        // milestones/Muse-Build-Integration.milestones.org).
        // The run is otherwise the same, so the test gives Muse the PATH
        // without that directory.
        let path = std::env::var("PATH").unwrap_or_default();
        let path: Vec<&str> = path.split(':').filter(|dir| !dir.contains("-procps-")).collect();
        config = config.env("PATH", path.join(":"));
        config.output_config.output_format = OutputFormat::Json;

        let agent = MuseAgent::with_binary(binary.to_string_lossy());
        let cmd = agent
            .prepare_launch(config)
            .await
            .unwrap_or_else(|e| log.fail(&format!("prepare the launch: {e}")));
        let (ok, stdout, stderr) = run(cmd, &log).await;
        log.check(ok, "muse exec must succeed against the mock");
        log.check(
            stdout.contains("The code word in notes.txt is periwinkle."),
            "the scripted reply",
        );
        log.check(
            !stderr.contains("invented-meta-key"),
            "the key is never printed",
        );

        let snapshots = std::fs::read_to_string(&snapshot_log).unwrap_or_default();
        log.record("snapshot invocations", &snapshots);
        log.check(
            snapshots.lines().count() == 1,
            &format!(
                "exactly one snapshot invocation expected, got {:?}",
                snapshots
            ),
        );

        let sessions = files_named(&home.join(".local/share/muse/sessions"), "session.jsonl");
        log.check(
            sessions.len() == 1,
            &format!("one session log: {sessions:?}"),
        );
        let session = std::fs::read_to_string(&sessions[0]).expect("read the session log");
        let hook_key = format!("plugin:{SNAPSHOT_PLUGIN_ID}:{SNAPSHOT_HOOK_ID}");
        let terminal: Vec<_> =
            session.lines().filter(|line| line.contains("\"hook_run_terminal\"")).collect();
        log.check(
            terminal.len() == 1
                && terminal[0].contains(&hook_key)
                && terminal[0].contains("\"status\":\"completed\""),
            &format!("one completed {hook_key} hook run: {terminal:?}"),
        );

        let settings: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".config/muse/settings.json"))
                .expect("read settings.json"),
        )
        .expect("settings.json is JSON");
        log.check(
            settings["tui"]["foreign_context_notice_shown"] == true
                && settings["runtime_capabilities"]
                    [format!("plugin:{SNAPSHOT_PLUGIN_ID}:hook:{SNAPSHOT_HOOK_ID}")]["enabled"]
                    == true,
            &format!("seeded key and hook trust both in settings.json: {settings}"),
        );
        log.check(
            !tripwire.was_contacted(),
            "no request may reach the proxy tripwire",
        );
    }

    /// The Seatbelt profile and wrapper spell awkward paths exactly: the SBPL
    /// literal escapes `\` and `"`, a control character or a relative path is
    /// refused, and every word of the wrapper's `exec` line reads back, under
    /// POSIX shell quoting, as the word it was built from. Elsewhere than on
    /// macOS the real binary is launched as it is.
    ///
    /// @spec specs/3rd-Party-Agents/Muse.md#where-are-chat-sessions-stored
    #[test]
    fn test_muse_seatbelt_wrapper_escapes_awkward_paths() {
        use crate::test_support::muse_seatbelt::{
            SANDBOX_EXEC, sbpl_string_literal, seatbelt_profile, seatbelt_wrapper_script,
        };
        let log = TestLog::new("test_muse_seatbelt_wrapper_escapes_awkward_paths");
        let awkward = Path::new(r#"/tmp/it's "odd" \ dir/Library/Application Support/Muse"#);
        let literal = sbpl_string_literal(awkward).unwrap();
        log.record("literal", &literal);
        log.check(
            literal == r#""/tmp/it's \"odd\" \\ dir/Library/Application Support/Muse""#,
            &format!("the SBPL literal escapes \\ and \": {literal}"),
        );
        log.check(
            sbpl_string_literal(Path::new("/tmp/new\nline")).is_err(),
            "a newline is refused",
        );
        log.check(
            seatbelt_profile(Path::new("relative/Muse")).is_err(),
            "a relative path is refused",
        );

        let profile = seatbelt_profile(awkward).unwrap();
        log.check(
            profile.contains(&format!(
                "(deny file-read* file-write* (subpath {literal}))"
            )),
            &format!("the profile denies the literal: {profile}"),
        );
        let real = Path::new(r#"/opt/invented 'muse' "bin"/muse"#);
        let script = seatbelt_wrapper_script(real, awkward).unwrap();
        log.record("script", &script);
        // The profile is multi-line, so the `exec` command runs from its
        // `exec ` to the end of the script, not to the end of that line.
        let exec_line = script
            .find("\nexec ")
            .map(|start| script[start + 1..].trim_end())
            .unwrap_or_else(|| log.fail("the wrapper has an exec line"));
        let words = shell_words::split(exec_line)
            .unwrap_or_else(|e| log.fail(&format!("the exec line is valid shell: {e}")));
        log.check(
            words
                == [
                    "exec",
                    SANDBOX_EXEC,
                    "-p",
                    profile.as_str(),
                    real.to_str().unwrap(),
                    "$@",
                ],
            &format!("the exec line reads back word for word: {words:?}"),
        );

        #[cfg(not(target_os = "macos"))]
        {
            let confined = crate::test_support::muse_seatbelt::confine_real_muse(
                real,
                Path::new("/nonexistent"),
            );
            log.check(
                confined.as_deref() == Ok(real),
                &format!("the real binary is launched as it is: {confined:?}"),
            );
        }
    }

    /// The generated profile does what the real-binary tests rely on, checked
    /// with `/usr/bin/sandbox-exec` against a synthetic home (no real Muse
    /// data is involved) under a directory whose name needs every escape:
    /// nothing at or under the denied `Library/Application Support/Muse` can
    /// be read, written or created, a sibling outside it still can, and the
    /// wrapper passes its arguments through to the binary it confines.
    ///
    /// @spec specs/3rd-Party-Agents/Muse.md#where-are-chat-sessions-stored
    #[cfg(target_os = "macos")]
    #[test]
    fn test_muse_seatbelt_profile_denies_the_muse_account_dir() {
        use crate::test_support::muse_seatbelt::{
            SANDBOX_EXEC, denied_muse_dir, seatbelt_profile, write_seatbelt_wrapper,
        };
        if !Path::new(SANDBOX_EXEC).is_file() {
            ci_skip_tracker::skip_void!("/usr/bin/sandbox-exec is missing on this macOS host");
        }
        let log = TestLog::new("test_muse_seatbelt_profile_denies_the_muse_account_dir");
        let root = TempDir::new().unwrap();
        let base = root.path().join(r#"it's "odd" \ dir"#);
        let home = base.join("home");
        let denied = denied_muse_dir(&home);
        let authority = denied.join("session-name-authority");
        std::fs::create_dir_all(&authority).unwrap();
        let secret = authority.join("invented.json");
        std::fs::write(&secret, "{\"invented\":true}\n").unwrap();
        let outside = home.join("outside.txt");
        std::fs::write(&outside, "readable\n").unwrap();
        let fresh_home = base.join("fresh-home");
        std::fs::create_dir_all(&fresh_home).unwrap();
        let fresh_denied = denied_muse_dir(&fresh_home);
        log.check(
            denied.starts_with(std::fs::canonicalize(root.path()).unwrap()),
            &format!(
                "the denied directory is a resolved path: {}",
                denied.display()
            ),
        );

        let profile = seatbelt_profile(&denied).unwrap();
        let fresh_profile = seatbelt_profile(&fresh_denied).unwrap();
        log.record("profile", &profile);
        let confined = |profile: &str, program: &str, args: &[&std::ffi::OsStr]| {
            let output = std::process::Command::new(SANDBOX_EXEC)
                .arg("-p")
                .arg(profile)
                .arg(program)
                .args(args)
                .reliable_output()
                .unwrap_or_else(|e| log.fail(&format!("run {SANDBOX_EXEC}: {e}")));
            log.record(
                &format!("{program} {args:?}"),
                &format!(
                    "{:?}\n{}{}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ),
            );
            output
        };
        let write = |path: &Path| -> Vec<std::ffi::OsString> {
            vec![
                "-c".into(),
                "echo x > \"$1\"".into(),
                "sh".into(),
                path.into(),
            ]
        };
        fn os(args: &[std::ffi::OsString]) -> Vec<&std::ffi::OsStr> {
            args.iter().map(|a| a.as_os_str()).collect()
        }

        log.check(
            !confined(&profile, "/bin/cat", &[secret.as_os_str()]).status.success(),
            "a file under the denied directory cannot be read",
        );
        log.check(
            !confined(&profile, "/bin/ls", &[denied.as_os_str()]).status.success(),
            "the denied directory cannot be listed",
        );
        let new_file = authority.join("new.json");
        log.check(
            !confined(&profile, "/bin/sh", &os(&write(&new_file))).status.success()
                && !new_file.exists(),
            "no file can be created under the denied directory",
        );
        log.check(
            !confined(&profile, "/bin/sh", &os(&write(&secret))).status.success()
                && std::fs::read_to_string(&secret).unwrap() == "{\"invented\":true}\n",
            "a file under the denied directory cannot be overwritten",
        );
        log.check(
            !confined(
                &fresh_profile,
                "/bin/mkdir",
                &["-p".as_ref(), fresh_denied.as_os_str()],
            )
            .status
            .success()
                && !fresh_denied.exists(),
            "the denied directory itself cannot be created",
        );
        let read = confined(&profile, "/bin/cat", &[outside.as_os_str()]);
        log.check(
            read.status.success() && read.stdout == b"readable\n",
            "a sibling outside the denied directory is still readable",
        );
        let sibling = home.join("written.txt");
        log.check(
            confined(&profile, "/bin/sh", &os(&write(&sibling))).status.success()
                && sibling.is_file(),
            "a sibling outside the denied directory is still writable",
        );

        // The wrapper confines the binary it names and passes every argument
        // through intact.
        let fake = base.join("invented muse.sh");
        std::fs::write(
            &fake,
            "#!/bin/sh\nfor arg in \"$@\"; do printf '[%s]\\n' \"$arg\"; done\nexec /bin/cat \"$1\"\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let wrapper = write_seatbelt_wrapper(&fake, &denied, &base)
            .unwrap_or_else(|e| log.fail(&format!("write the wrapper: {e}")));
        let through = |args: &[&std::ffi::OsStr]| {
            let output = std::process::Command::new(&wrapper)
                .args(args)
                .reliable_output()
                .unwrap_or_else(|e| log.fail(&format!("run the wrapper: {e}")));
            log.record(
                &format!("wrapper {args:?}"),
                &format!(
                    "{:?}\n{}{}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ),
            );
            output
        };
        let allowed = through(&[outside.as_os_str(), "two words \"'\\".as_ref()]);
        let stdout = String::from_utf8_lossy(&allowed.stdout);
        log.check(
            allowed.status.success()
                && stdout.contains("[two words \"'\\]\n")
                && stdout.ends_with("readable\n"),
            &format!("the wrapped binary runs with its arguments intact: {stdout:?}"),
        );
        log.check(
            !through(&[secret.as_os_str()]).status.success(),
            "the wrapped binary cannot read under the denied directory",
        );
    }

    /// A launch into an Agent Harbor-managed home writes `settings.json` and
    /// the snapshot plugin's bundle into it. The managed home is shared by
    /// the agent's sessions and writable by the agent, so an earlier session
    /// can leave a symbolic link there, and the launcher, which runs outside
    /// the agent's sandbox, wrote wherever the link pointed: the seed
    /// settings into a directory of the operator's (a link at
    /// `~/.config/muse`) or into the file a dangling link at `settings.json`
    /// names, the plugin bundle into a directory of theirs (a link at
    /// `~/.ah`), and the hook script over a file of theirs (a link at the
    /// script). The launch is refused, and the link's target is left byte
    /// for byte as it was (and not created).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn muse_refuses_a_link_planted_in_a_managed_home() {
        // A file of the operator's, beside what the planted links name.
        const OUTSIDE: &str = "# the operator's own shell profile\n";

        fn entries(dir: &Path) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }

        // Where the link is planted (below the managed home), the name in the
        // outside directory it points at (`None`: the directory itself), and
        // whether the launch takes snapshots, which writes the plugin bundle.
        for (planted, name, snapshots) in [
            (".config/muse", None, false),
            (".config/muse/settings.json", Some("absent.json"), false),
            (".ah", None, true),
            (
                ".ah/muse-plugins/ah-snapshot/hooks/post-tool-use.sh",
                Some("profile.sh"),
                true,
            ),
        ] {
            let root = TempDir::new().unwrap();
            let home = root.path().join("home");
            let work = root.path().join("ws");
            let outside = root.path().join("outside");
            std::fs::create_dir_all(&work).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("profile.sh"), OUTSIDE).unwrap();
            let target = match name {
                Some(name) => outside.join(name),
                None => outside.clone(),
            };
            let link = home.join(planted);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let mut config = base_config(&home, &work).prompt("Invented prompt");
            if snapshots {
                config = config.snapshot_cmd("ah agent fs snapshot");
            }
            assert!(
                config.uses_isolated_home(),
                "the temp home must stand for a managed home"
            );
            let result = MuseAgent::with_binary("/nonexistent/invented-muse")
                .prepare_launch(config)
                .await;

            assert_eq!(
                entries(&outside),
                ["profile.sh"],
                "the launch created files behind a link planted at ~/{planted}"
            );
            assert_eq!(
                std::fs::read_to_string(outside.join("profile.sh")).unwrap(),
                OUTSIDE,
                "the launch rewrote the file a link planted at ~/{planted} names"
            );
            let error = result.expect_err("a launch through a planted link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "the refusal of the link at ~/{planted} must name it: {error}"
            );
        }
    }
}
