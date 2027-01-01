// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Root configuration struct and loading infrastructure for Agent Harbor CLI.
//!
//! This module provides the main `Config` struct that composes all subsystem
//! configurations using Serde flattening. Configuration is loaded once at
//! application startup and distributed to subsystems as typed objects.

use ah_config_types::ask::AskConfig;
use ah_config_types::branch::BranchConfig;
use ah_config_types::bundles::BundlesConfig;
use ah_config_types::command_execution::CommandExecutionConfig;
use ah_config_types::extensions::ExtensionsConfig;
use ah_config_types::milestones::MilestonesConfig;
use ah_config_types::network::NetworkAccessConfig;
use ah_config_types::rendezvous::RendezvousConfig;
use ah_config_types::repositories::RepositoriesConfig;
use ah_config_types::research::ResearchConfig;
use ah_config_types::sandbox::SandboxConfig;
use ah_config_types::secret_shielding::SecretShieldingConfig;
use ah_config_types::starting_point::StartingPointConfig;
use ah_config_types::sudo::SudoConfig;
use ah_core::task_config::TaskConfig;
use ah_core::workspace::Workspace;
use ah_core::workspace_source::{SourceOutcome, WorkspaceSource};
use ah_fs_snapshots::fs_snapshots_config::FsSnapshotsConfig;
use ah_logging::logging_config::LoggingConfig;
use ah_rest_client::network_config::NetworkConfig;
use ah_tui::tui_config::TuiConfig;
use anyhow::Result;
use config_core::workspace_file::EnrolledSource;
use config_core::{FileLayerPolicy, InjectedLayer, load_all_with_workspace_file, paths};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Root configuration struct that composes all subsystem configurations.
/// Uses Serde flattening to merge subsystem configs into the final JSON structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    // Startup configuration - early decisions made at app launch
    #[serde(flatten)]
    pub startup: StartupConfig,

    // TUI-specific configuration
    #[serde(flatten)]
    pub tui: TuiConfig,

    // Repository/project configuration
    pub repo: Option<RepoConfig>,

    /// Multi-repository catalog/discovery configuration.
    pub repositories: Option<RepositoriesConfig>,

    // Browser automation configuration
    #[serde(flatten)]
    pub browser_automation: BrowserAutomationConfig,

    // Filesystem/snapshot configuration
    #[serde(flatten)]
    pub fs_snapshots: FsSnapshotsConfig,

    /// Mechanism used to intercept tool-command `execve`s from a static
    /// (LD_PRELOAD-immune) agent under remote command routing
    /// (`static-syscall-interception-method` top-level key).
    ///
    /// Precedence-participating with **no default here**: `None` when no layer
    /// set it. The default (`supervisor`) is applied after all layers merge, in
    /// `ah-cli`, then exported to the launched agent/proxy child environment as
    /// `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`. See
    /// `specs/Configuration.md` §"Filesystem Snapshots" neighbors and the
    /// dedicated key description.
    #[serde(
        rename = "static-syscall-interception-method",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub static_syscall_interception_method:
        Option<ah_domain_types::StaticSyscallInterceptionMethod>,

    /// M13 — the OS account agent sessions are spawned as
    /// (`agent-session-user` top-level key, `AH_AGENT_SESSION_USER`).
    ///
    /// Precedence-participating with **no default here**, exactly like
    /// `static-syscall-interception-method`: `None` means "no layer set it",
    /// which is the signal for
    /// [`crate::server::session_identity::resolve_session_identity`] to fall
    /// through to source 2 (the local requester) and then source 3 (the
    /// workspace owner). A value here is source 1 and wins outright.
    ///
    /// Deliberately settable at every scope — system-wide for a fleet, or
    /// narrowed to one workspace/repo — because M13's decided resolution
    /// makes configuration the most authoritative source.
    #[serde(
        rename = "agent-session-user",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_session_user: Option<String>,

    /// Where `--server <NAME|URL>` is resolved from: the user configuration
    /// holding the `[servers.<name>]` catalog, and the credentials directory
    /// holding the session store (Self-Hosted-Fleet.md §3.5). Not a
    /// configuration key: recorded by the resolution that produced this
    /// `Config`, so a command that receives only the typed configuration
    /// resolves servers exactly as `ah login` does. `None` for a `Config`
    /// built some other way (tests), which falls back to discovery.
    #[serde(skip)]
    pub server_access: Option<crate::server_access::ServerAccessContext>,

    // Network configuration
    #[serde(flatten)]
    pub network: NetworkConfig,

    // Task/execution configuration
    #[serde(flatten)]
    pub task: TaskConfig,

    // Logging configuration
    #[serde(flatten)]
    pub logging: LoggingConfig,

    /// Sandbox configuration for Linux local sandboxing.
    /// See specs/Sandboxing/Local-Sandboxing-on-Linux.md
    pub sandbox: Option<SandboxConfig>,

    /// Outbound Secret Shielding manifest (`[secret-shielding]`).
    /// See specs/Outbound-Secret-Shielding.md
    #[serde(rename = "secret-shielding")]
    pub secret_shielding: Option<SecretShieldingConfig>,

    /// Active Proxy options (`[active-proxy]`); today the asynchronous
    /// question rewrite. See specs/Active-Proxy.md.
    #[serde(default, rename = "active-proxy")]
    pub active_proxy: Option<ah_config_types::active_proxy::ActiveProxyConfig>,

    /// Named LLM provider presets (`[[llm-provider]]`), usable as `--llm-api`
    /// aliases (e.g. `--llm-api local`). See specs/Configuration.md.
    #[serde(default, rename = "llm-provider")]
    pub llm_provider: Vec<ah_config_types::llm_provider::LlmProviderPreset>,

    /// Sudo-broker configuration (scoped, audited on-the-fly privileged access).
    /// See specs/Sandboxing/Sudo-Broker.md
    pub sudo: Option<SudoConfig>,

    /// Egress-broker configuration (`[network]`) — scoped, audited, human-approved
    /// on-the-fly network-domain grants. Security-critical (monotonic policy
    /// floor). See specs/Sandboxing/Egress-Broker.md
    ///
    /// Bound to the `[network]` TOML table; the Rust field is `network_access`
    /// because the flattened REST `network` field already owns the identifier.
    #[serde(rename = "network", default, skip_serializing_if = "Option::is_none")]
    pub network_access: Option<NetworkAccessConfig>,

    /// Milestone-driven execution policy (`[milestones]`).
    ///
    /// Carries the operator's `:complexity:` ⇒ tier mapping (M19). Absent means
    /// no tier is chosen from complexity, which is deliberately NOT the same as
    /// a built-in default — see [`MilestonesConfig`].
    pub milestones: Option<MilestonesConfig>,

    /// Research/ask-expert configuration.
    /// See `ah agent ask-expert --help` for usage details.
    pub research: Option<ResearchConfig>,

    /// Ask command configuration.
    /// See `ah ask --help` for usage details.
    pub ask: Option<AskConfig>,

    /// Rendezvous directory configuration for cross-machine AgentHarborFS imports.
    pub rendezvous: Option<RendezvousConfig>,

    /// The remote LLM proxy agent launches route through (`[llm-proxy]`:
    /// `url`, `server`, `ca-sha256`). Whether a launch uses it is
    /// [`ah_config_types::llm_proxy::select_llm_proxy_mode`] (decision Q5 of
    /// `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`). See
    /// `specs/Remote-LLM-Proxy-Launch.md` § "Client side".
    #[serde(default, rename = "llm-proxy", skip_serializing_if = "Option::is_none")]
    pub llm_proxy: Option<ah_config_types::llm_proxy::LlmProxyConfig>,

    /// Starting-point configuration for session workspace persistence.
    ///
    /// Controls how starting points are selected, created, and cached.
    /// See `ah starting-points --help` for usage details.
    #[serde(rename = "starting-point")]
    pub starting_point: Option<StartingPointConfig>,

    /// AH-Lib standard library configuration.
    ///
    /// Controls paths for the ah-lib runtime asset directory containing review
    /// agent prompts, skill files, agent system prompts, and workflow commands.
    #[serde(rename = "ah-lib")]
    pub ah_lib_config: Option<AhLibConfig>,

    /// Default SSH remote-session target/auth for `ah task --remote`.
    ///
    /// Mirrors the `--remote*` flags for non-interactive use. See
    /// `specs/SSH-Remote-Sessions.md`.
    pub remote: Option<RemoteConfig>,

    /// Manager Agent autonomy surface (`[manager]` section).
    ///
    /// `auto-answer`, the user-facing surface over the Manager's internal
    /// `ConsentBoundary`, and `auto-answer-timing`, when it evaluates. See
    /// `specs/Configuration.md` §"[manager] Section" and
    /// `specs/Agent-Question-Automation.md` §"Answering Policy".
    pub manager: Option<ManagerConfig>,

    /// Three-part context and campaign Manager settings.
    #[serde(default)]
    pub manager_agent: Option<ah_config_types::llm_policy::ManagerAgentConfig>,
    /// Server-started fleet Manager settings.
    #[serde(default)]
    pub fleet_manager: Option<ah_config_types::manager::FleetManagerConfig>,

    /// Named bundle declarations (`[bundles.<name>]` sections).
    ///
    /// Participates in normal precedence layering — a repo-scope bundle can be
    /// overridden by name in a user- or repo-user-scope file. See
    /// `specs/Configuration.md` §"[bundles.*] Sections" and
    /// `ah bundle --help` for usage details.
    pub bundles: Option<BundlesConfig>,

    /// Default Extension set and install-trust declarations (`[extensions]`
    /// section). The retired `[extras]` spelling is deliberately not an alias.
    ///
    /// `[extensions] default = [...]` lists the default Extras (as `name[@version]`
    /// references) for the scope. Precedence-participating with **no default
    /// here**; the effective set is composed after the layers merge and — because
    /// Extra grants are security-critical — under the monotonic policy floor (a
    /// lower-trust scope may remove/narrow freely but may only add privileged
    /// Extras within the user/org floor). The repo-scope `.agents/config.toml`
    /// default is inherited by every workspace including the repo. See
    /// `specs/Extensions.md` §"Layering, Defaults & Per-Task Overrides" and
    /// `specs/Configuration.md` §"Security-critical keys and the monotonic
    /// policy floor", and [`crate::extensions_resolve`].
    pub extensions: Option<ExtensionsConfig>,

    /// Branch/workspace lifecycle hooks (`[branch]` section).
    ///
    /// `pre-create` runs on the host before allocation; `post-create` runs
    /// inside the new branch after allocation. These keys run arbitrary code and
    /// are trust-tiered/consent-gated in `rest_branch_cmd`. See
    /// `specs/Configuration.md` §"[branch] Section".
    pub branch: Option<BranchConfig>,
}

/// Manager Agent autonomy configuration (`[manager]` section).
///
/// The `auto-answer` key controls which classes of interaction Agent Harbor
/// answers automatically (via the Manager) instead of asking a human. It
/// participates in the standard precedence chain (CLI flag > `AH_AUTO_ANSWER`
/// env > repo-user > repo > user > system) and is compiled into the Manager's
/// `ConsentBoundary`. There is intentionally **no default here**: the default
/// set is engine-derived and applied after the layers merge (see
/// [`crate::auto_answer::resolve_auto_answer`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ManagerConfig {
    /// The resolved set of categories Agent Harbor may auto-answer.
    ///
    /// TOML: `[manager] auto-answer = ["questions", "permissions"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,

    /// When the Manager evaluates a waiting item (`elapsed`,
    /// `cache-deadline` or `earliest`).
    ///
    /// TOML: `[manager] auto-answer-timing = "cache-deadline"`. A plain
    /// string, so a misspelled mode reaches
    /// [`crate::auto_answer_timing::resolve_auto_answer_timing`], which names
    /// the layer, instead of failing the whole document's deserialization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_answer_timing: Option<String>,
}

/// Default remote-session configuration for `ah task --remote`.
///
/// Each field mirrors a CLI flag; the flag takes precedence when both are set.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RemoteConfig {
    /// Default remote target `user@host[:port]` (mirrors `--remote`).
    pub target: Option<String>,
    /// Default SSH key-file path (mirrors `--remote-key`).
    pub key: Option<String>,
    /// Default auth method: `key`, `password`, or `agent`.
    pub auth: Option<String>,
    /// Default remote OS: `linux`, `macos`, or `windows` (mirrors `--remote-os`).
    pub os: Option<String>,
    /// Default remote working directory (mirrors `--remote-workdir`).
    pub workdir: Option<String>,
}

/// Configuration for the ah-lib standard library paths.
///
/// These paths can also be set via the `--ah-lib` and `--ah-lib-overlay` CLI flags.
/// CLI flags take precedence over config file values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AhLibConfig {
    /// Full replacement path for the built-in ah-lib directory.
    ///
    /// When set, this directory completely replaces the embedded ah-lib.
    /// Equivalent to the `--ah-lib` CLI flag.
    pub path: Option<String>,

    /// Overlay path on top of the built-in (or replaced) ah-lib.
    ///
    /// Files found in this directory take precedence over the base ah-lib.
    /// Other files fall back to the base. Equivalent to `--ah-lib-overlay`.
    #[serde(rename = "overlay-path")]
    pub overlay_path: Option<String>,
}

/// Startup configuration - decisions made before UI initialization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartupConfig {
    /// Default UI to launch (tui/webui)
    pub ui: Option<String>,
    /// Remote server name/URL (determines local vs remote mode)
    #[serde(rename = "remote-server")]
    pub remote_server: Option<String>,
}

/// Repository/project configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RepoConfig {
    /// Supported agents configuration
    pub supported_agents: Option<String>,
    /// Repository initialization settings
    pub init: Option<RepoInitConfig>,
}

/// Repository initialization configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RepoInitConfig {
    /// VCS type for repo initialization
    pub vcs: Option<String>,
    /// Development environment for repo initialization
    pub devenv: Option<String>,
    /// Devcontainer enablement
    pub devcontainer: Option<bool>,
    /// Direnv enablement
    pub direnv: Option<bool>,
    /// Task runner for repo initialization
    pub task_runner: Option<String>,
}

/// Browser automation configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserAutomationConfig {
    /// Enable/disable browser automation
    #[serde(rename = "browser-automation")]
    pub enabled: Option<bool>,
    /// Browser profile name
    #[serde(rename = "browser-profile")]
    pub profile: Option<String>,
    /// ChatGPT username
    #[serde(rename = "chatgpt-username")]
    pub chatgpt_username: Option<String>,
    /// Codex workspace identifier
    #[serde(rename = "codex-workspace")]
    pub codex_workspace: Option<String>,
}

/// Configuration loading result with provenance information
pub struct ConfigResult {
    pub config: Config,
    pub provenance: config_core::provenance::Provenance,
    /// Raw resolved JSON used to derive subsystem configs (including credentials)
    pub resolved_json: serde_json::Value,
    /// Resolved config file paths (system/user/repo...) to reconstruct base dirs
    pub paths: config_core::paths::Paths,
    /// Cross-layer conflicts surfaced during resolution — currently a database
    /// repo layer value shadowing a differing in-tree repo value (CFG3). Empty
    /// for a purely local/OSS run with no injected database layers. Consumed by
    /// the UI and `ah config <key> --explain`.
    pub conflicts: Vec<config_core::ConflictRecord>,
    /// The `command-execution-shell*` key family (see
    /// [`ah_config_types::command_execution`]).
    ///
    /// These are flat top-level keys rather than a section, so they are read
    /// from the merged document instead of being deserialized into [`Config`] —
    /// a `#[serde(flatten)]` catch-all at the root would swallow every other
    /// key. Reading them here also means a malformed or misspelled key fails
    /// **configuration loading**, not the build that would later have silently
    /// run under the wrong interpreter.
    pub command_execution: CommandExecutionConfig,
    /// Layers that were present and could not contribute (TPWI **M17 residual 3**).
    ///
    /// Empty for a healthy tree. Non-empty means a file exists at a configuration
    /// path and did not become a layer — because it could not be read, or because it
    /// did not validate. Two consumers, and they want different things from it:
    /// `ah config --explain-security` reports it so the audit surface does not lie
    /// about a repository whose config was silently discarded, and the third-party
    /// launch gate **refuses**, because under a grant the policy floor cannot certify
    /// a configuration it never saw.
    pub layer_errors: Vec<config_core::LayerLoadError>,
    /// The policy floor's **clamped** values for the keys consumers read (TPWI **M19**,
    /// closing **M17 residual 1** and **M18 residual 2**).
    ///
    /// [`Self::config`]'s `sandbox` section has already had the floor's effective values
    /// substituted into it by the time this struct exists, so a consumer reading
    /// `config.sandbox()` gets the clamped lists and booleans with no edit of its own.
    /// This field carries the rest of the floor's verdicts — the credential-projection one
    /// in particular, which has no field in [`Config`] to be substituted into — plus the
    /// report of what was changed, so a caller can tell a clamped session from an
    /// unconstrained one.
    pub clamped_keys: crate::security_floor::ClampedConsumerKeys,
    /// What the substitution changed in `config.sandbox`.
    pub sandbox_clamp: crate::security_floor::SandboxClampReport,
    /// Every layer of this resolution, lowest precedence first, with its scope,
    /// trust tier and origin: the input of the catalogs that merge named
    /// entries across layers (`[sandbox-profiles]`, `[execution-profiles]`).
    pub effective: ah_config_types::sandbox_profiles::EffectiveConfig,
    /// The workspace this resolution ran in and its configuration source — the
    /// one `.agents/workspace.toml` merged at the workspace-file scope, or why
    /// none was. `None` outside any workspace. Reported by `ah config --explain`
    /// and `ah workspace show`.
    pub workspace: Option<WorkspaceResolution>,
    /// The DB workspace layer merged at the DB workspace scope, keyed by the
    /// workspace's enrolled identity: where it came from (this machine's
    /// database, or the server sessions would run on) and what came of reading
    /// it. `None` when the workspace has no enrolled identity.
    pub db_workspace: Option<crate::workspace_db_layer::DbWorkspaceLayer>,
    /// What this resolution merged at [`config_core::Scope::BuiltIn`]: the
    /// built-in Extensions whose declared default enablement it holds, as
    /// `(name, "ah-lib://extensions/<name> (<tier>)")` in name order. Empty
    /// when none contributes. Reported by `ah config --explain`.
    pub builtin_defaults: Vec<(String, String)>,
}

impl ConfigResult {
    /// This resolution with what came of its DB workspace layer. One that was
    /// not read may hold a pin, so it binds like an unreadable file.
    fn with_db_workspace(
        mut self,
        layer: Option<crate::workspace_db_layer::DbWorkspaceLayer>,
    ) -> Self {
        if let Some(source) = layer.as_ref().and_then(|layer| layer.unread()) {
            self.effective.bind(source);
        }
        self.db_workspace = layer;
        self
    }
}

/// The fragment label of the built-in defaults layer.
const BUILTIN_DEFAULTS_FRAGMENT: &str = "built-in defaults (ah-lib)";

/// The built-in defaults layer for a resolution already made without it
/// (`specs/Configuration.md` § "Configuration Layers and Precedence", layer
/// 14): the built-in Extensions' default enablement (`specs/Extensions.md`
/// §"Built-in Extensions"), from the ah-lib chain that resolution's trusted
/// layers select; an Extension installed in the store under a built-in's
/// name shadows it. The model tiers are not configuration defaults: an
/// unconfigured tier comes from ah-lib's world data when it is used
/// (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
/// reasoning effort).
fn builtin_defaults_layer(first: &ConfigResult) -> Option<(InjectedLayer, Vec<(String, String)>)> {
    let ah_lib = crate::extensions_resolve::builtin_ah_lib(&first.resolved_json, &first.provenance);
    let catalog = ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib);
    for problem in catalog.problems() {
        tracing::warn!(target: "ah::extensions", "{problem}");
    }
    // `extensions_store_roots` needs a configuration directory; without one
    // nothing is installed, so nothing shadows a built-in.
    let roots = if ah_core::ah_base_config_dir().is_some() {
        ah_extensions::store::extensions_store_roots()
    } else {
        Vec::new()
    };
    let installed = ah_extensions::store::DirExtensionStore::new(roots);
    let mut document = serde_json::Map::new();
    let mut contributed: Vec<(String, String)> = Vec::new();
    if let Some(layer) = catalog.default_enablement_layer(&installed) {
        contributed.extend(
            layer
                .json
                .get("extensions")
                .and_then(|e| e.as_object())
                .map(|names| {
                    names
                        .keys()
                        .filter_map(|name| catalog.get(name))
                        .map(|entry| {
                            (
                                entry.name.clone(),
                                format!("{} ({})", entry.reference(), entry.tier.label()),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        );
        if let serde_json::Value::Object(extensions) = layer.json {
            document.extend(extensions);
        }
    }
    if document.is_empty() {
        return None;
    }
    let layer = InjectedLayer::with_fragment(
        config_core::Scope::BuiltIn,
        serde_json::Value::Object(document),
        BUILTIN_DEFAULTS_FRAGMENT,
    );
    Some((layer, contributed))
}

/// The workspace a configuration resolution ran in, and its selected
/// configuration source.
#[derive(Debug, Clone)]
pub struct WorkspaceResolution {
    /// The detected workspace.
    pub workspace: Workspace,
    /// Its configuration source, and the layer read from it.
    pub source: WorkspaceSource,
    /// Whether this machine has an enrollment record of it that could not be
    /// read or interpreted. The workspace file is untrusted then, without the
    /// pins it has at its enrolled revision.
    pub enrollment_unread: bool,
}

impl WorkspaceResolution {
    /// Detect the workspace at `start` and resolve its configuration source,
    /// judging the loaded revision against `enrolled`.
    ///
    /// `enrolled` must come from the workspace's enrollment record, never from a
    /// file inside the checkout (see `config_core::workspace_file`). Production
    /// callers use [`Self::detect`], which reads that record; this form exists so
    /// the trust rule can be exercised against an explicit enrollment.
    pub fn resolve(start: &Path, enrolled: Option<&EnrolledSource>) -> Option<Self> {
        let workspace = ah_core::workspace::detect_workspace(start)?;
        let source = ah_core::workspace_source::resolve_workspace_source(&workspace, enrolled);
        Some(Self {
            workspace,
            source,
            enrollment_unread: false,
        })
    }

    /// Detect the workspace at `start` and resolve its configuration source
    /// against the workspace's enrollment record.
    pub fn detect(start: &Path) -> Option<Self> {
        let workspace = ah_core::workspace::detect_workspace(start)?;
        let record = enrollment_record(&workspace);
        let enrollment_unread = record.is_err();
        let enrolled = record.unwrap_or_default();
        let source =
            ah_core::workspace_source::resolve_workspace_source(&workspace, enrolled.as_ref());
        Some(Self {
            workspace,
            source,
            enrollment_unread,
        })
    }
}

/// The enrolled source recorded for `workspace`.
///
/// This is the one place configuration resolution learns about enrollment: the
/// local enrollment record of the workspace's `.ah-workspace` identity
/// ([`crate::workspace_enrollment::local_enrollment`]), written by
/// `ah workspace enroll`/`register`/`unenroll` and never by anything inside the
/// checkout. A workspace without a record, or with a revoked one, gets `None`,
/// and every workspace-file revision of it is untrusted. So is it where the
/// record cannot be read or interpreted, which is an error here.
fn enrollment_record(workspace: &Workspace) -> Result<Option<EnrolledSource>> {
    crate::workspace_enrollment::local_enrollment(workspace)
}

/// Report, once per process per message, a workspace configuration source
/// that could not be read.
///
/// Standard error for the reason [`config_core::warn_about_unloaded_layers`]
/// gives: configuration is resolved before logging exists. A source that does
/// not resolve loads nothing, so a user relying on it has to be told.
fn warn_about_workspace_source(source: &WorkspaceSource) {
    use std::io::Write as _;
    static REPORTED: std::sync::Mutex<Option<std::collections::BTreeSet<String>>> =
        std::sync::Mutex::new(None);
    let SourceOutcome::Failed(reason) = &source.outcome else {
        return;
    };
    let message = format!(
        "warning: the workspace configuration source ({} source, {}) was not loaded: {reason}",
        source.kind, source.origin
    );
    let fresh = {
        let mut guard = match REPORTED.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get_or_insert_with(Default::default).insert(message.clone())
    };
    if fresh {
        // A closed stderr must not fail configuration loading.
        let _ = writeln!(std::io::stderr().lock(), "{message}");
    }
}

/// Where the "file left behind" notice records that it was shown:
/// `<local data dir>/agent-harbor/notices`. Data directories keep their
/// per-platform location whatever `user-config-location` says
/// (`specs/Configuration.md`), so the record does not move with the switch.
fn stranded_notice_marker_dir() -> Option<PathBuf> {
    ah_core::user_home::resolve_effective_local_data_dir()
        .map(|dir| dir.join("agent-harbor").join("notices"))
}

/// The one-time notice of `specs/Configuration.md` §"Choosing the user
/// configuration location": when `user-config-location` moved the user file
/// and the old per-platform file exists and is non-empty, name it once, so a
/// value left behind there is not silently lost.
///
/// "Once" is recorded per (old file, resolved file) pair by a marker file in
/// `marker_dir`; without a usable marker directory the notice falls back to
/// once per process. Standard error, because configuration is resolved before
/// logging exists.
fn notice_stranded_platform_config(
    paths: &config_core::paths::Paths,
    marker_dir: Option<&std::path::Path>,
) {
    static SHOWN_THIS_PROCESS: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if SHOWN_THIS_PROCESS.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if write_stranded_notice(paths, marker_dir, &mut std::io::stderr().lock()) {
        SHOWN_THIS_PROCESS.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// [`notice_stranded_platform_config`] without the per-process guard: writes
/// the notice to `sink` unless the marker records that it was already shown,
/// records the marker, and returns whether it wrote.
fn write_stranded_notice(
    paths: &config_core::paths::Paths,
    marker_dir: Option<&std::path::Path>,
    sink: &mut dyn std::io::Write,
) -> bool {
    use sha2::Digest as _;

    let (_, reason) = config_core::paths::resolve_user_config_path_with_reason(&paths.system);
    let Some(stranded) = config_core::paths::stranded_platform_user_config(&paths.user, &reason)
    else {
        return false;
    };

    let mut hasher = sha2::Sha256::new();
    hasher.update(stranded.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    hasher.update(paths.user.as_os_str().as_encoded_bytes());
    let marker = marker_dir.map(|dir| {
        dir.join(format!(
            "user-config-location-{}",
            hex::encode(hasher.finalize())
        ))
    });
    if marker.as_deref().is_some_and(std::path::Path::exists) {
        return false;
    }

    // A closed stderr must not fail configuration loading.
    let _ = writeln!(
        sink,
        "notice: the user configuration file is now {} ({reason}); {} still holds settings \
         and is no longer read. Move what you need into the new file. \
         (`ah config --explain` shows this again.)",
        paths.user.display(),
        stranded.display()
    );
    if let Some(marker) = marker {
        // Best effort: an unwritable marker only means the notice may repeat.
        let _ = marker
            .parent()
            .map(std::fs::create_dir_all)
            .transpose()
            .and_then(|_| std::fs::write(&marker, stranded.as_os_str().as_encoded_bytes()));
    }
    true
}

/// Load and merge configuration from all sources (system, user, repo, repo-user, env, CLI)
pub fn load_config(
    repo_path: Option<&str>,
    cli_config: Option<&str>,
    cli_overrides: Option<&serde_json::Value>,
) -> Result<ConfigResult> {
    load_config_with_injected(repo_path, cli_config, cli_overrides, &[])
}

/// Load and merge configuration including caller-supplied **injected database
/// layers** (CFG3).
///
/// config-core stays IO-free: the caller assembles the org/team, workspace, and
/// repo database layers from the `ah-local-db` fragments store
/// (`ConfigFragmentsStore::list_fragments` → one `InjectedLayer` per fragment,
/// tagged with its `config_core::Scope` and carrying its `enforced` pins) and
/// passes them here. They merge at their CFG1 precedence positions, and any
/// database-repo vs in-tree-repo conflict is returned in
/// [`ConfigResult::conflicts`]. `load_config` is the file/env/CLI-only case
/// (`injected = &[]`), preserved for the many existing callers.
///
/// The workspace is detected from `repo_path` when one is given, otherwise from
/// the process working directory, and its selected source's workspace file is
/// merged at the workspace-file scope.
///
/// A process launched for a task (one the daemon named its task configuration
/// inputs, [`launch_task_configuration`]) resolves from those inputs instead,
/// whatever `repo_path` says: every configuration of the task is the one the
/// daemon resolved (`specs/Configuration.md` § "Per-task resolution").
pub fn load_config_with_injected(
    repo_path: Option<&str>,
    cli_config: Option<&str>,
    cli_overrides: Option<&serde_json::Value>,
    injected: &[InjectedLayer],
) -> Result<ConfigResult> {
    if let Some(task) = launch_task_configuration() {
        let inputs = task.as_ref().as_ref().map_err(|reason| {
            anyhow::anyhow!(
                "the task configuration this launch was handed ({}) cannot be read: {reason}",
                ah_rest_server::task_config::TASK_CONFIG_ENV
            )
        })?;
        return load_task_config(inputs, cli_config, cli_overrides, injected);
    }
    let start = match repo_path {
        Some(path) => Some(PathBuf::from(path)),
        None => std::env::current_dir().ok(),
    };
    let workspace = start.as_deref().and_then(WorkspaceResolution::detect);
    load_config_in_workspace(repo_path, cli_config, cli_overrides, injected, workspace)
}

/// The configuration of the host's own layers — the built-in defaults, the
/// system, managed and user files, and the process's environment — with no
/// workspace, no repository and no database layer: what a process shared by
/// every repository on the host (the daemon) reads its own settings from, so
/// that the directory it happened to be started in decides nothing
/// (`specs/Configuration.md` § "Key scopes"). Every daemon reader of a
/// `host` key uses it. A `host` key's value from the environment is taken
/// only where its declaration admits process input
/// (`ah_config_types::key_scopes`); the loader removes the rest.
/// [`load_config`] would detect a workspace from the working directory.
pub fn load_host_config() -> Result<ConfigResult> {
    load_config_in_workspace(None, None, None, &[], None)
}

/// The task configuration inputs this process was launched with: the file the
/// daemon named in [`ah_rest_server::task_config::TASK_CONFIG_ENV`], read once
/// per named file and kept, so a running task keeps the resolution it
/// launched with after the launch scrubs the variable
/// (`agent::start::INTERNAL_ENV_VARS`). `None` when the process was named
/// none; `Some(Err)` when the named file cannot be read, which no resolution
/// of the task may then paper over by rediscovering its layers.
pub(crate) fn launch_task_configuration() -> Option<
    std::sync::Arc<std::result::Result<ah_rest_server::task_config::TaskConfigInputs, String>>,
> {
    type Launched = (
        std::ffi::OsString,
        std::sync::Arc<std::result::Result<ah_rest_server::task_config::TaskConfigInputs, String>>,
    );
    static LAUNCHED: std::sync::Mutex<Option<Launched>> = std::sync::Mutex::new(None);
    let named = std::env::var_os(ah_rest_server::task_config::TASK_CONFIG_ENV);
    let mut launched = match LAUNCHED.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    match named {
        Some(path) => {
            if let Some((read, inputs)) = launched.as_ref() {
                if *read == path {
                    return Some(std::sync::Arc::clone(inputs));
                }
            }
            let inputs = std::sync::Arc::new(
                ah_rest_server::task_config::read_task_config_file(Path::new(&path))
                    .map_err(|error| format!("{error:#}")),
            );
            *launched = Some((path, std::sync::Arc::clone(&inputs)));
            Some(inputs)
        }
        None => launched.as_ref().map(|(_, inputs)| std::sync::Arc::clone(inputs)),
    }
}

/// The configuration of the task whose inputs are `inputs`, resolved with
/// the resolver the daemon uses
/// ([`ah_rest_server::task_config::resolve_task_configuration`]), with this
/// invocation's `--config` file and flags, `injected` layers, and the
/// built-in Extensions' default-enablement layer this process's Extension
/// resolution adds over it.
pub fn load_task_config(
    inputs: &ah_rest_server::task_config::TaskConfigInputs,
    cli_config: Option<&str>,
    cli_overrides: Option<&serde_json::Value>,
    injected: &[InjectedLayer],
) -> Result<ConfigResult> {
    let first = resolve_task_layers(inputs, cli_config, cli_overrides, injected)?;
    let Some((layer, contributed)) = builtin_defaults_layer(&first) else {
        return Ok(first);
    };
    let mut layers = injected.to_vec();
    layers.push(layer);
    let second = resolve_task_layers(inputs, cli_config, cli_overrides, &layers)?;
    Ok(ConfigResult {
        builtin_defaults: contributed,
        ..second
    })
}

/// One resolution of a task's layers: [`load_task_config`] without the
/// built-in layer.
fn resolve_task_layers(
    inputs: &ah_rest_server::task_config::TaskConfigInputs,
    cli_config: Option<&str>,
    cli_overrides: Option<&serde_json::Value>,
    injected: &[InjectedLayer],
) -> Result<ConfigResult> {
    let task = ah_rest_server::task_config::resolve_task_configuration(
        inputs,
        cli_overrides,
        cli_config.map(Path::new),
        injected,
    )?;
    let workspace = match (task.workspace, task.source) {
        (Some(workspace), Some(source)) => Some(WorkspaceResolution {
            workspace,
            source,
            // The daemon read the record, and resolves no task without it.
            enrollment_unread: false,
        }),
        _ => None,
    };
    if let Some(resolution) = &workspace {
        warn_about_workspace_source(&resolution.source);
    }
    config_result_from_resolved(task.resolved, task.paths, workspace)
}

/// [`load_config_with_injected`] in an already-resolved workspace.
///
/// The one resolution path. The workspace file of the selected source — and only
/// that source's — is merged at the workspace-file scope, with the trust tier its
/// loaded revision earned when `workspace` was resolved.
///
/// An enrolled workspace's **DB workspace layer** is merged too, keyed by its
/// identity ([`crate::workspace_db_layer`]). Which server supplies it is
/// itself configuration, so the layers are first resolved without it; the
/// layer is then selected from that resolution and everything resolved again
/// with it — and with the workspace re-resolved when the server's answer
/// changed this machine's enrollment record.
pub fn load_config_in_workspace(
    repo_path: Option<&str>,
    cli_config: Option<&str>,
    cli_overrides: Option<&serde_json::Value>,
    injected: &[InjectedLayer],
    workspace: Option<WorkspaceResolution>,
) -> Result<ConfigResult> {
    let first = resolve_layers(
        repo_path,
        cli_config,
        cli_overrides,
        injected,
        workspace.clone(),
    )?;
    // The built-in Extensions' default enablement (Enabled-Practices EP1) is a
    // layer of its own, below every configured scope. Which ah-lib supplies
    // the built-ins is configuration too, so it is chosen from `first`.
    let builtin = builtin_defaults_layer(&first);
    let selection = crate::workspace_db_layer::select(&first);
    let db_changes = selection
        .as_ref()
        .is_some_and(|selection| !selection.injected.is_empty() || selection.workspace.is_some());
    if builtin.is_none() && !db_changes {
        return Ok(first.with_db_workspace(selection.map(|selection| selection.layer)));
    }
    let mut layers = injected.to_vec();
    let mut builtin_defaults = Vec::new();
    if let Some((layer, contributed)) = builtin {
        layers.push(layer);
        builtin_defaults = contributed;
    }
    let (db_workspace, workspace) = match selection {
        Some(selection) => {
            layers.extend(selection.injected);
            (Some(selection.layer), selection.workspace.or(workspace))
        }
        None => (None, workspace),
    };
    let second = resolve_layers(repo_path, cli_config, cli_overrides, &layers, workspace)?;
    Ok(ConfigResult {
        builtin_defaults,
        ..second
    }
    .with_db_workspace(db_workspace))
}

/// One resolution of every layer: [`load_config_in_workspace`] without the DB
/// workspace layer selection.
fn resolve_layers(
    repo_path: Option<&str>,
    cli_config: Option<&str>,
    cli_overrides: Option<&serde_json::Value>,
    injected: &[InjectedLayer],
    workspace: Option<WorkspaceResolution>,
) -> Result<ConfigResult> {
    // Discover configuration file paths
    let repo_path_buf = repo_path.map(PathBuf::from);
    let repo_path_ref = repo_path_buf.as_deref();
    let mut paths = paths::discover_paths(repo_path_ref);

    // Override CLI config if specified
    if let Some(config_path) = cli_config {
        paths.cli_config = Some(PathBuf::from(config_path));
    }

    // A per-platform user file left behind by a `user-config-location` switch
    // is never read again; say so once rather than lose it silently.
    notice_stranded_platform_config(&paths, stranded_notice_marker_dir().as_deref());

    // The workspace's one configuration source.
    if let Some(resolution) = &workspace {
        warn_about_workspace_source(&resolution.source);
    }
    let workspace_file = workspace.as_ref().and_then(|resolution| resolution.source.layer());

    // Load and merge all configuration layers, including the injected DB layers
    // and the workspace file.
    let resolved = load_all_with_workspace_file(
        &paths,
        cli_overrides,
        injected,
        workspace_file,
        FileLayerPolicy::IgnoreInvalid,
    )?;
    config_result_from_resolved(resolved, paths, workspace)
}

/// The typed configuration of a resolution: the knobs reconciled, the
/// security floor's clamped values substituted, and the layers kept for the
/// catalogs that merge across them. Shared by a resolution of discovered
/// layers ([`resolve_layers`]) and of a task's ([`resolve_task_layers`]).
fn config_result_from_resolved(
    mut resolved: config_core::Resolved,
    paths: paths::Paths,
    workspace: Option<WorkspaceResolution>,
) -> Result<ConfigResult> {
    // Reconcile the `auto-answer` knob's env/CLI surface with its config-file
    // surface. The env var is `AH_AUTO_ANSWER` (and the CLI overlay writes
    // `auto-answer`), which land as the *top-level* `auto-answer` key, whereas
    // the TOML surface is `[manager] auto-answer` (nested under `manager`). The
    // env/CLI layers sit ABOVE the config file in the precedence chain, so a
    // top-level `auto-answer` (when present) overrides `manager.auto-answer`.
    reconcile_auto_answer_key(&mut resolved.json);

    // The policy floor's value of every security-critical key that a layer sets goes into
    // the merged document, before anything is read from it. What is left for the typed
    // sections (below) is what a grant requires of a key that no layer sets.
    let floor = crate::security_floor::evaluate(
        &resolved.provenance,
        ah_config_types::policy_floor::SessionPolicy::from_env(),
    );
    config_core::applied_floor::apply_floor_to_document(
        &mut resolved.json,
        &mut resolved.provenance,
        &floor,
    );

    // Read the flat `command-execution-shell*` family off the merged document.
    // A misspelled OS suffix is fatal here rather than silently inert -- see
    // `ConfigResult::command_execution`. An untrusted layer with one is not in
    // the merged document (`config_core`, `protected_tables`).
    let command_execution = command_execution_from_resolved(&resolved.json)?;

    // Extract typed configuration from the merged JSON
    let mut config: Config = serde_json::from_value(resolved.json.clone())?;
    // Self-Hosted-Fleet M5: where `--server <NAME|URL>` is resolved from, for
    // commands that receive only the typed `Config`.
    config.server_access = Some(crate::server_access::ServerAccessContext::from_resolution(
        &paths,
        &resolved.json,
        &resolved.provenance,
    ));

    // ---- TPWI M19: substitute the floor's CLAMPED values back, ONCE, here ----
    //
    // This is **M17 residual 1 and M18 residual 2, fixed in the resolution path rather
    // than at the consumers.** M17 landed the monotonic lattice and enforced it in two of
    // the three places it is needed — the launch gate refuses and
    // `ah config --explain-security` reports — but nothing substituted the constrained
    // value back into the merged document every consumer reads. So a repo's
    // `rw-paths = ["~/.ssh"]` was *reported* as clamped and still reached sandbox
    // construction unclamped, and a granted session that merely *omitted*
    // `credentials.native-projection` got the pin computed and not applied.
    //
    // Doing it here rather than at `SandboxRunArgs::build_effective_config` and at
    // `ah-agents`'s projection paths is deliberate and is what the ledger asks for: the
    // sandbox keys are read from `config.sandbox()` in a dozen places, and a fix at the
    // consumers leaves the next consumer unclamped. By the time anything holds a
    // `ConfigResult`, the substitution has happened.
    //
    // `SessionPolicy::from_env()` is the same read `--explain-security` performs, so the
    // report and the substitution cannot disagree about whether a grant is present.
    let clamped_keys = crate::security_floor::ClampedConsumerKeys::resolve(
        &resolved.provenance,
        ah_config_types::policy_floor::SessionPolicy::from_env(),
    );
    // `get_or_insert_with` rather than `if let Some(..)`: a configuration with **no**
    // `[sandbox]` section at all is exactly the "config omits the key" case the grant
    // floor pins, and skipping the substitution when the section is absent would leave
    // that case — the one the residual names — unfixed. The section is created only when
    // the floor actually decided something, so a non-grant session with no sandbox
    // configuration still ends up with `sandbox: None` and unchanged behaviour.
    let sandbox_clamp = {
        let mut probe = config.sandbox.clone().unwrap_or_default();
        let report = clamped_keys.apply_to_sandbox(&mut probe);
        // `!report.is_empty()` rather than `!report.clamped_keys.is_empty()`: a **refused**
        // key is also substituted (with the lattice's safe value, where one exists), and
        // gating the write-back on the clamp list alone discarded exactly that case — it is
        // what left a granted session's refused `rw-paths = ["~/.ssh"]` standing in the
        // typed configuration.
        if !report.is_empty() {
            config.sandbox = Some(probe);
        }
        report
    };

    // The layers themselves, for the catalogs that merge named entries across
    // them (sandbox profiles, execution profiles), taken before `resolved` is
    // consumed.
    let mut effective = resolved.sandbox_effective_config();
    // A workspace source that could not be read has no layer whose error the
    // loader reports.
    if let Some(source) = workspace
        .as_ref()
        .map(|resolution| &resolution.source)
        .filter(|source| matches!(source.outcome, SourceOutcome::Failed(_)))
    {
        effective.bind(
            ah_config_types::sandbox_profiles::BindingSource::Unreadable {
                scope: config_core::Scope::WorkspaceFile.policy_tag().to_string(),
                origin: format!("{} source, {}", source.kind, source.origin),
            },
        );
    }
    if let Some(resolution) = workspace.as_ref().filter(|resolution| resolution.enrollment_unread) {
        effective.bind(
            ah_config_types::sandbox_profiles::BindingSource::Unreadable {
                scope: config_core::Scope::WorkspaceFile.policy_tag().to_string(),
                origin: format!(
                    "this machine's enrollment record of {}",
                    resolution.workspace.id
                ),
            },
        );
    }
    Ok(ConfigResult {
        config,
        provenance: resolved.provenance,
        resolved_json: resolved.json,
        paths,
        conflicts: resolved.conflicts,
        command_execution,
        layer_errors: resolved.layer_errors,
        clamped_keys,
        sandbox_clamp,
        workspace,
        db_workspace: None,
        builtin_defaults: Vec::new(),
        effective,
    })
}

/// Read the `command-execution-shell*` key family out of a merged
/// configuration document.
///
/// Separated from [`load_config_with_injected`] so the extraction — including
/// its loud rejection of an unrecognised OS suffix — can be exercised against a
/// document assembled from real layered TOML files without the test having to
/// touch the developer's actual config locations.
pub fn command_execution_from_resolved(
    resolved_json: &serde_json::Value,
) -> Result<CommandExecutionConfig> {
    match resolved_json.as_object() {
        // `from_root_entries` is generic over the value type rather than tied to
        // `serde_json`, so `ah-config-types` needs no format-crate dependency —
        // see its doc comment for why that boundary matters.
        Some(root) => Ok(CommandExecutionConfig::from_root_entries(root.clone())?),
        None => Ok(CommandExecutionConfig::default()),
    }
}

/// Resolve the interpreter for a user-supplied **command string** from an
/// already-merged [`CommandExecutionConfig`].
///
/// Every command-string site in the CLI funnels through here so the running
/// host, the `%ComSpec%` lookup, and the `command-execution-shell*` precedence
/// are decided in exactly one place — the drift this replaces is documented on
/// [`ah_starting_point::build_shell`]. Callers that do not already hold a merged
/// configuration (library entry points, helper binaries) use
/// [`ah_starting_point::BuildShell::resolve`], which reads the same keys from
/// the environment overlay.
pub fn command_shell(command_execution: &CommandExecutionConfig) -> ah_starting_point::BuildShell {
    ah_starting_point::BuildShell::resolve_with_config(
        ah_starting_point::ShellHost::current(),
        command_execution,
        // Read at resolution time rather than captured at startup: `%ComSpec%`
        // is the system's own name for `cmd.exe` and a scrubbed environment
        // falls back to the well-known name inside `BuildShell`.
        std::env::var_os("ComSpec").as_deref(),
    )
}

/// The interpreter of a command string, and the layer that sets it.
#[derive(Clone, Debug)]
pub struct CommandShell {
    /// The interpreter.
    pub shell: ah_starting_point::BuildShell,
    /// The scope of the `command-execution-shell*` key that gives it; `None`
    /// for the platform's default.
    pub set_by: Option<ah_config_types::policy_floor::ScopeRef>,
}

/// The interpreter of a command string that a layer of tier `command` sets, in
/// `session`.
///
/// The string of an untrusted layer runs under the interpreter of the merged
/// configuration. A string of the user or an administrator runs under the one
/// they set: an untrusted layer's keys are passed over, and under a third-party
/// grant the environment's and the command line's, too. Among the layers that
/// are left, the precedence of the layers and "the running OS's key before the
/// general one" hold as they do for the merged configuration. When none of them
/// sets a key, the platform's default counts.
///
/// # Errors
///
/// When a key of the layers that are left names no interpreter.
pub fn command_shell_for(
    config: &ConfigResult,
    command: ah_config_types::policy_floor::ConfigScopeTier,
    session: ah_config_types::policy_floor::SessionPolicy,
) -> Result<CommandShell> {
    use ah_config_types::command_execution::{
        COMMAND_EXECUTION_SHELL_KEY, COMMAND_EXECUTION_SHELL_OS_PREFIX,
    };
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_config_types::session_trust::ThirdPartyGrantPresence;
    use config_core::Scope;

    let provenance = &config.provenance;
    if command == ConfigScopeTier::Untrusted {
        // A key with no recorded origin counts as a repository's.
        let set_by = config.command_execution.key_for_os(std::env::consts::OS).map(|key| {
            let scope = provenance.winner.get(&key).copied().unwrap_or(Scope::Repo);
            provenance.policy_scope_ref(scope)
        });
        return Ok(CommandShell {
            shell: command_shell(&config.command_execution),
            set_by,
        });
    }

    let counts = |tier: ConfigScopeTier| match tier {
        ConfigScopeTier::Configured => true,
        ConfigScopeTier::InvokingUser => session.grant == ThirdPartyGrantPresence::Absent,
        ConfigScopeTier::Untrusted => false,
    };
    let is_shell_key = |key: &str| {
        key == COMMAND_EXECUTION_SHELL_KEY || key.starts_with(COMMAND_EXECUTION_SHELL_OS_PREFIX)
    };
    // The values that only the pin of a layer that does not count keeps out of
    // the layers' documents.
    let kept_out: Vec<(&String, &Scope, &serde_json::Value)> = provenance
        .dropped
        .iter()
        .filter(|(key, _)| {
            is_shell_key(key.as_str())
                && provenance
                    .pinned_by
                    .get(*key)
                    .is_some_and(|scope| !counts(provenance.trust_tier(*scope)))
        })
        .flat_map(|(key, values)| values.iter().map(move |(scope, value)| (key, scope, value)))
        .collect();

    let mut keys: std::collections::BTreeMap<String, (serde_json::Value, ScopeRef)> =
        Default::default();
    // Lowest precedence first, so a later layer's value replaces an earlier one's.
    for layer in config.effective.layers() {
        if !counts(layer.scope.tier) {
            continue;
        }
        let document = layer
            .document
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, value)| is_shell_key(key.as_str()) && !value.is_null());
        let masked = kept_out
            .iter()
            .filter(|(_, scope, _)| scope.policy_tag() == layer.scope.tag)
            .map(|(key, _, value)| (*key, *value));
        for (key, value) in document.chain(masked) {
            keys.insert(key.clone(), (value.clone(), layer.scope.clone()));
        }
    }
    let command_execution = CommandExecutionConfig::from_root_entries(
        keys.iter().map(|(key, (value, _))| (key.clone(), value.clone())),
    )?;
    let set_by = command_execution
        .key_for_os(std::env::consts::OS)
        .and_then(|key| keys.get(&key))
        .map(|(_, scope)| scope.clone());
    Ok(CommandShell {
        shell: command_shell(&command_execution),
        set_by,
    })
}

/// Fold a top-level `auto-answer` key (produced by the `AH_AUTO_ANSWER` env
/// var / the CLI overlay) into `manager.auto-answer`, so the single
/// `--auto-answer` knob resolves through one nested config path regardless of
/// which surface set it. The top-level value wins because env/CLI outrank the
/// config file in the precedence chain. The top-level key is then removed so it
/// does not leak into the deserialized `Config` (whose subsystems ignore it).
fn reconcile_auto_answer_key(json: &mut serde_json::Value) {
    let serde_json::Value::Object(root) = json else {
        return;
    };
    if let Some(top) = root.remove("auto-answer") {
        let manager = root
            .entry("manager".to_string())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if let serde_json::Value::Object(manager_obj) = manager {
            manager_obj.insert("auto-answer".to_string(), top);
        }
    }
}

/// The keys under `section` (the section itself included) whose value a layer
/// other than the host's own (built-in defaults, system, managed and user
/// files) supplied, as the merged configuration's provenance records them.
///
/// A consumer of a setting that chooses what runs uses this to take the
/// setting only from the host, in addition to the key scopes that already keep
/// the other layers out (`specs/Configuration.md` § Key scopes).
pub(crate) fn keys_set_outside_host_layers<'a>(
    provenance: &'a config_core::provenance::Provenance,
    section: &str,
) -> Vec<&'a String> {
    let nested = format!("{section}.");
    provenance
        .winner
        .iter()
        .filter(|(key, _)| key.as_str() == section || key.starts_with(&nested))
        .filter(|(_, scope)| scope.layer_class() != ah_config_types::key_scopes::LayerClass::Host)
        .map(|(key, _)| key)
        .collect()
}

/// Extract subsystem configuration objects from the root config
impl Config {
    /// Get startup configuration
    pub fn startup(&self) -> &StartupConfig {
        &self.startup
    }

    /// Get TUI configuration
    pub fn tui(&self) -> &TuiConfig {
        &self.tui
    }

    /// The interface language's configuration, as the TUI's localizer takes
    /// it (specs/Localization.md § Locale negotiation and fallback): the
    /// `locale` key and the `l10n.dir` directory of the `files` provider.
    pub fn interface_locale(&self) -> (Option<String>, Option<PathBuf>) {
        let tui = self.tui();
        let dir = tui.l10n.as_ref().and_then(|l10n| l10n.dir.as_ref()).map(PathBuf::from);
        (tui.locale.clone(), dir)
    }

    /// Get Manager Agent configuration (`[manager]` section), if present.
    pub fn manager(&self) -> Option<&ManagerConfig> {
        self.manager.as_ref()
    }

    /// Three-part context and persistent campaign Manager settings.
    pub fn manager_agent(&self) -> Option<&ah_config_types::llm_policy::ManagerAgentConfig> {
        self.manager_agent.as_ref()
    }

    /// Server-started fleet Manager settings.
    pub fn fleet_manager(&self) -> Option<&ah_config_types::manager::FleetManagerConfig> {
        self.fleet_manager.as_ref()
    }

    /// The `manager.auto-answer` set from the merged config, if any layer set
    /// it. This is the config-file/env value that feeds the CLI-flag override
    /// in [`crate::auto_answer::resolve_auto_answer`].
    pub fn auto_answer(&self) -> Option<Vec<ah_domain_types::AutoAnswerCategory>> {
        self.manager.as_ref().and_then(|m| m.auto_answer.clone())
    }

    /// Get repository configuration
    pub fn repo(&self) -> Option<&RepoConfig> {
        self.repo.as_ref()
    }

    /// Get multi-repository discovery configuration
    pub fn repositories(&self) -> Option<&RepositoriesConfig> {
        self.repositories.as_ref()
    }

    /// Get browser automation configuration
    pub fn browser_automation(&self) -> &BrowserAutomationConfig {
        &self.browser_automation
    }

    /// Get filesystem snapshots configuration
    pub fn fs_snapshots(&self) -> &FsSnapshotsConfig {
        &self.fs_snapshots
    }

    /// The `static-syscall-interception-method` value from the merged config, if
    /// any layer (CLI/env/repo/user/system) set it. `None` means "no layer set
    /// it" — the caller applies the `supervisor` default
    /// ([`ah_domain_types::DEFAULT_STATIC_SYSCALL_INTERCEPTION_METHOD`]).
    pub fn static_syscall_interception_method(
        &self,
    ) -> Option<ah_domain_types::StaticSyscallInterceptionMethod> {
        self.static_syscall_interception_method
    }

    /// M13 — the `agent-session-user` value from the merged config, if any
    /// layer set it.
    ///
    /// `None` means no layer pinned the identity, which is what makes the
    /// resolver fall through to the local requester and then to the
    /// workspace owner. Empty and whitespace-only values are normalized to
    /// `None` so an `agent-session-user = ""` in a lower layer cannot be
    /// mistaken for an explicit pin.
    pub fn agent_session_user(&self) -> Option<&str> {
        self.agent_session_user
            .as_deref()
            .map(str::trim)
            .filter(|user| !user.is_empty())
    }

    /// Get network configuration
    pub fn network(&self) -> &NetworkConfig {
        &self.network
    }

    /// Get task configuration
    pub fn task(&self) -> &TaskConfig {
        &self.task
    }

    /// Get logging configuration
    pub fn logging(&self) -> &LoggingConfig {
        &self.logging
    }

    /// Get sandbox configuration
    pub fn sandbox(&self) -> Option<&SandboxConfig> {
        self.sandbox.as_ref()
    }

    /// Get the layered Outbound Secret Shielding configuration
    /// (`[secret-shielding]`), merged across the user/project/org layers by
    /// `config-core`.
    pub fn secret_shielding(&self) -> Option<&SecretShieldingConfig> {
        self.secret_shielding.as_ref()
    }

    /// The layered `[active-proxy.rewrite-sync-questions]` table.
    pub fn rewrite_sync_questions(
        &self,
    ) -> Option<&ah_config_types::active_proxy::RewriteSyncQuestionsConfig> {
        self.active_proxy.as_ref()?.rewrite_sync_questions.as_ref()
    }

    /// Named `[[llm-provider]]` presets, usable as `--llm-api` aliases.
    pub fn llm_provider(&self) -> &[ah_config_types::llm_provider::LlmProviderPreset] {
        &self.llm_provider
    }

    /// Get sudo-broker configuration
    pub fn sudo(&self) -> Option<&SudoConfig> {
        self.sudo.as_ref()
    }

    /// Get egress-broker (network domain) configuration (`[network]` section).
    pub fn network_access(&self) -> Option<&NetworkAccessConfig> {
        self.network_access.as_ref()
    }

    /// Get milestone execution policy (`[milestones]` section).
    pub fn milestones(&self) -> Option<&MilestonesConfig> {
        self.milestones.as_ref()
    }

    /// Get research/ask-expert configuration
    pub fn research(&self) -> Option<&ResearchConfig> {
        self.research.as_ref()
    }

    /// Get ask command configuration
    pub fn ask(&self) -> Option<&AskConfig> {
        self.ask.as_ref()
    }

    /// Get rendezvous directory configuration.
    pub fn rendezvous(&self) -> Option<&RendezvousConfig> {
        self.rendezvous.as_ref()
    }

    /// The `[llm-proxy]` section, if configured.
    pub fn llm_proxy(&self) -> Option<&ah_config_types::llm_proxy::LlmProxyConfig> {
        self.llm_proxy.as_ref()
    }

    /// Get starting-point configuration
    pub fn starting_point(&self) -> Option<&StartingPointConfig> {
        self.starting_point.as_ref()
    }

    /// Get named bundle declarations (`[bundles.*]` sections).
    pub fn bundles(&self) -> Option<&BundlesConfig> {
        self.bundles.as_ref()
    }

    /// Get the `[extensions]` configuration section, if present.
    pub fn extensions(&self) -> Option<&ExtensionsConfig> {
        self.extensions.as_ref()
    }

    /// The `[extensions] default` set from the merged config, if any layer set it.
    ///
    /// This is the raw layered value (as `name[@version]` reference strings)
    /// that feeds the monotonic-floor composition and the `--with`/`--without`
    /// launch override in [`crate::extensions_resolve`]. For per-scope visibility
    /// (needed by the floor, since arrays merge wholesale) use
    /// [`crate::extensions_resolve::layered_default_contributions`] on the
    /// provenance instead.
    pub fn extensions_default(&self) -> Option<Vec<String>> {
        self.extensions.as_ref().and_then(|e| e.default.clone())
    }

    /// Get branch/workspace lifecycle-hook configuration (`[branch]` section).
    pub fn branch(&self) -> Option<&BranchConfig> {
        self.branch.as_ref()
    }
}

/// Derive the base configuration directory used for credentials and other
/// subsystems that rely on the resolved config location rather than a specific
/// file. This is typically the parent directory of the user config file.
pub fn base_config_dir(paths: &config_core::paths::Paths) -> std::path::PathBuf {
    paths.user.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf()
}

#[cfg(test)]
#[path = "task_config_tests.rs"]
mod task_config_tests;

#[cfg(test)]
mod tests {
    /// These tests aim to verify the correctness of our implementation
    /// against the specification in `specs/Configuration.md`.
    use super::*;
    use ah_logging::CliLogLevel;
    use config_core::load_all;

    fn logging_args() -> ah_logging::CliLoggingArgs {
        ah_logging::CliLoggingArgs::default()
    }

    fn logging_with_level(level: ah_logging::CliLogLevel) -> ah_logging::CliLoggingArgs {
        ah_logging::CliLoggingArgs {
            log_level: Some(level),
            ..Default::default()
        }
    }

    fn logging_with_all_cli_file_options() -> ah_logging::CliLoggingArgs {
        ah_logging::CliLoggingArgs {
            log_level: Some(ah_logging::CliLogLevel::Debug),
            log_format: Some(ah_logging::LogFormat::Json),
            log_dir: Some("/tmp/ah-logs".to_string()),
            log_file: Some("agent-harbor-test.log".to_string()),
        }
    }

    /// A workspace's configuration file that does not parse counts as unread: at
    /// the revision its enrollment accepted, at another one, and without an
    /// enrollment.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_broken_workspace_file_counts_at_every_revision() {
        use ah_config_types::sandbox_profiles::BindingSource;
        use config_core::Scope;
        use config_core::workspace_file::{
            LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
        };
        use std::fs;

        let _env = crate::test_env::EnvSnapshot::take();
        let _profile = crate::test_env::TestUserProfile::enter();
        let root = tempfile::tempdir().expect("workspace root");
        let file = root.path().join(WORKSPACE_FILE_PATH);
        fs::create_dir_all(file.parent().expect("a folder")).expect("create the folder");
        fs::write(&file, "editor = [unterminated").expect("write the workspace file");
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=test-user",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "workspace file",
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(root.path())
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        }
        let resolve = |revision: Option<SourceRevision>| {
            let enrolled = revision.map(|revision| EnrolledSource {
                locator: SourceLocator {
                    repository: ".".to_string(),
                    path: WORKSPACE_FILE_PATH.to_string(),
                },
                revision,
            });
            WorkspaceResolution::resolve(root.path(), enrolled.as_ref())
                .expect("the workspace is detected")
        };
        let counts = |revision: Option<SourceRevision>| {
            let config = load_config_in_workspace(None, None, None, &[], Some(resolve(revision)))
                .expect("a broken workspace file is no error");
            config.effective.binding().iter().any(|source| {
                matches!(source, BindingSource::Unreadable { scope, .. }
                    if scope == Scope::WorkspaceFile.policy_tag())
            })
        };
        let committed = match resolve(None).source.layer().map(|layer| &layer.loaded_revision) {
            Some(LoadedRevision::Commit(revision)) => revision.clone(),
            other => panic!("the workspace file is committed: {other:?}"),
        };
        let another = SourceRevision::parse(&"1".repeat(40)).expect("a commit id");
        for (what, revision) in [
            ("at its enrolled revision", Some(committed)),
            ("at another revision", Some(another)),
            ("without an enrollment", None),
        ] {
            assert!(counts(revision), "a broken workspace file counts {what}");
        }
    }

    /// An enrollment record that is there and cannot be read counts, by itself:
    /// the workspace file has lost the pins of its enrolled revision. A
    /// workspace without a record is known to be unenrolled.
    #[test]
    #[serial_test::serial(env)]
    fn test_an_enrollment_record_that_cannot_be_read_counts() {
        use ah_config_types::sandbox_profiles::BindingSource;
        use std::fs;

        let _env = crate::test_env::EnvSnapshot::take();
        let profile = crate::test_env::TestUserProfile::enter();
        let root = tempfile::tempdir().expect("workspace root");
        fs::write(
            root.path().join(".ah-workspace"),
            "id = \"ws_01J0000000000000000000000A\"\n",
        )
        .expect("write the marker");
        let counts = || {
            let workspace =
                WorkspaceResolution::detect(root.path()).expect("the workspace is detected");
            let config = load_config_in_workspace(None, None, None, &[], Some(workspace))
                .expect("an unread record is no error");
            config.effective.binding().iter().any(|source| {
                matches!(source, BindingSource::Unreadable { origin, .. }
                    if origin.contains("enrollment record"))
            })
        };
        assert!(!counts(), "without a record nothing is unread");
        // A SQLite header, so that no key is looked for, and no database.
        let mut broken = b"SQLite format 3\0".to_vec();
        broken.resize(4096, b'x');
        fs::write(profile.path().join("ah-home").join("daemon.sqlite"), broken)
            .expect("write the broken database");
        assert!(
            counts(),
            "the first read of an enrollment record counts when it fails"
        );
    }

    /// Tests Config struct deserializes from JSON with all fields.
    #[test]
    #[serial_test::serial(env)]
    fn test_config_deserialization() {
        let json = serde_json::json!({
            "ui": "tui",
            "remote-server": "https://example.com",
            "multiplexer": "tmux",
            "editor": "vim",
            "tui-font-style": "nerdfont",
            "tui-font": "Fira Code",
            "repo": {
                "supported-agents": "all",
                "init": {
                    "vcs": "git"
                }
            },
            "browser-automation": true,
            "browser-profile": "work",
            "fs-snapshots": "auto",
            "working-copy": "cow-overlay",
            "service-base-url": "https://ah.example.com",
            "notifications": true,
            "log-level": "info"
        });

        let config: Config = serde_json::from_value(json).unwrap();

        assert_eq!(config.startup.ui.as_deref(), Some("tui"));
        assert_eq!(
            config.startup.remote_server.as_deref(),
            Some("https://example.com")
        );
        assert_eq!(config.tui.multiplexer.as_deref(), Some("tmux"));
        assert_eq!(
            config.repo.as_ref().unwrap().supported_agents.as_deref(),
            Some("all")
        );
        assert_eq!(config.browser_automation.enabled, Some(true));
        assert_eq!(config.fs_snapshots.provider.as_deref(), Some("auto"));
        assert_eq!(config.logging.level, Some(CliLogLevel::Info));
    }

    /// The interface language's configuration reaches the TUI's localizer:
    /// the `locale` key and `l10n.dir` (specs/Localization.md § TUI), unset
    /// when the configuration has neither.
    #[test]
    fn interface_locale_reads_locale_and_l10n_dir() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "locale": "de",
            "l10n": { "dir": "/srv/ah-l10n" }
        }))
        .unwrap();
        assert_eq!(
            config.interface_locale(),
            (Some("de".to_string()), Some(PathBuf::from("/srv/ah-l10n")))
        );
        let config: Config = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(config.interface_locale(), (None, None));
    }

    /// Tests Config subsystem accessor methods return correct values.
    #[test]
    #[serial_test::serial(env)]
    fn test_config_subsystem_access() {
        let config = Config {
            startup: StartupConfig {
                ui: Some("webui".to_string()),
                remote_server: Some("https://test.com".to_string()),
            },
            tui: TuiConfig {
                multiplexer: Some("screen".to_string()),
                ..TuiConfig::default()
            },
            repo: Some(RepoConfig {
                supported_agents: Some("all".to_string()),
                init: Some(RepoInitConfig {
                    vcs: Some("git".to_string()),
                    devenv: Some("nix".to_string()),
                    devcontainer: Some(true),
                    direnv: Some(false),
                    task_runner: Some("just".to_string()),
                }),
            }),
            repositories: None,
            browser_automation: BrowserAutomationConfig {
                enabled: Some(true),
                profile: Some("work".to_string()),
                chatgpt_username: Some("user@example.com".to_string()),
                codex_workspace: Some("main".to_string()),
            },
            fs_snapshots: FsSnapshotsConfig {
                provider: Some("zfs".to_string()),
                working_copy: Some("worktree".to_string()),
            },
            static_syscall_interception_method: None,
            agent_session_user: None,
            server_access: None,
            network: NetworkConfig {
                service_base_url: Some("https://service.example.com".to_string()),
            },
            task: TaskConfig {
                notifications: Some(true),
                task_editor_use_vcs_comment_string: Some(true),
                task_template: Some("/path/to/template".to_string()),
                output_format: Some("text".to_string()),
                agent_ui_style: Some("native".to_string()),
                record_output: Some(false),
                task_executor: None,
                nodejs_interpreter: None,
            },
            logging: LoggingConfig {
                level: Some(CliLogLevel::Debug),
                ..LoggingConfig::default()
            },
            sandbox: None,
            secret_shielding: None,
            active_proxy: None,
            llm_provider: Vec::new(),
            sudo: None,
            network_access: None,
            milestones: None,
            research: Some(ResearchConfig {
                service: Some(ah_config_types::research::ResearchService::Claude),
                browser_profile: Some("research-profile".to_string()),
                timeout: Some(600),
                stream: Some(true),
                browser_executable: None,
                deep_research: None,
                service_preference: None,
                agent_preference: None,
                output_dir: None,
                filename_template: None,
                allow_login: None,
                thinking_level: None,
            }),
            ask: None,
            rendezvous: None,
            llm_proxy: None,
            starting_point: None,
            ah_lib_config: None,
            remote: None,
            manager: None,
            manager_agent: None,
            fleet_manager: None,
            bundles: None,
            extensions: None,
            branch: None,
        };

        // Test subsystem access methods
        assert_eq!(config.startup().ui.as_deref(), Some("webui"));
        assert_eq!(
            config.startup().remote_server.as_deref(),
            Some("https://test.com")
        );
        assert_eq!(config.tui().multiplexer.as_deref(), Some("screen"));
        assert_eq!(
            config.repo().unwrap().supported_agents.as_deref(),
            Some("all")
        );
        assert!(config.repositories().is_none());
        assert_eq!(config.browser_automation().enabled, Some(true));
        assert_eq!(config.fs_snapshots().provider.as_deref(), Some("zfs"));
        assert_eq!(
            config.network().service_base_url.as_deref(),
            Some("https://service.example.com")
        );
        assert_eq!(config.task().notifications, Some(true));
        assert_eq!(config.logging().level, Some(CliLogLevel::Debug));
        // Test research accessor
        let research = config.research().unwrap();
        assert_eq!(
            research.service,
            Some(ah_config_types::research::ResearchService::Claude)
        );
        assert_eq!(
            research.browser_profile.as_deref(),
            Some("research-profile")
        );
        assert_eq!(research.timeout, Some(600));
        assert_eq!(research.stream, Some(true));
        assert!(config.rendezvous().is_none());
    }

    /// Tests TOML config loading with system/user/repo precedence order.
    #[test]
    #[serial_test::serial(env)]
    fn test_config_toml_loading_and_precedence() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();
        let repo_dir = temp_dir.path().join("test-repo");
        fs::create_dir(&repo_dir).unwrap();

        // Create system-level config
        let system_config = r#"
ui = "tui"
multiplexer = "screen"
log-level = "warn"
"#;
        let system_path = temp_dir.path().join("system-config.toml");
        fs::write(&system_path, system_config).unwrap();

        // Create user-level config (should override system)
        let user_config = r#"
ui = "webui"
multiplexer = "tmux"
editor = "vim"
log-level = "info"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        // Create repo-level config (should override user for repo-specific settings)
        let repo_config = r#"
repo.supported-agents = "all"
repo.init.vcs = "git"
multiplexer = "zellij"
editor = "nano"
"#;
        let repo_config_path = repo_dir.join(".agents").join("config.toml");
        fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
        fs::write(&repo_config_path, repo_config).unwrap();

        // Create repo-user-level config (highest precedence for repo settings)
        let repo_user_config = r#"
editor = "helix"
log-level = "debug"
"#;
        let repo_user_config_path = repo_dir.join(".agents").join("config.user.toml");
        fs::write(&repo_user_config_path, repo_user_config).unwrap();

        // Create mock paths that point to our temp files
        let mock_paths = config_core::paths::Paths {
            system: system_path.clone(),
            user: user_path.clone(),
            repo: Some(repo_config_path.clone()),
            repo_user: Some(repo_user_config_path.clone()),
            cli_config: None,
        };

        // Load configuration without environment variables or CLI flags
        let resolved = load_all(&mock_paths, None).unwrap();

        // Extract typed config
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        // Verify precedence: repo-user > repo > user > system

        // UI: user "webui" should override system "tui" (no repo override)
        assert_eq!(config.startup.ui.as_deref(), Some("webui"));

        // Terminal multiplexer: repo "zellij" should override user "tmux"
        assert_eq!(config.tui.multiplexer.as_deref(), Some("zellij"));

        // Editor: repo-user "helix" should override repo "nano" and user "vim"
        assert_eq!(config.tui.editor.as_deref(), Some("helix"));

        // Log level: repo-user "debug" should override user "info" and system "warn"
        assert_eq!(config.logging.level, Some(CliLogLevel::Debug));

        // Repo config should be loaded (nested structure)
        assert!(config.repo.is_some());
        let repo_config = config.repo.as_ref().unwrap();
        assert_eq!(repo_config.supported_agents.as_deref(), Some("all"));
        assert!(repo_config.init.is_some());
        let init_config = repo_config.init.as_ref().unwrap();
        assert_eq!(init_config.vcs.as_deref(), Some("git"));
    }

    /// Tests admin-enforced config keys cannot be overridden by user.
    #[test]
    #[serial_test::serial(env)]
    fn test_admin_enforcement() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();
        let repo_dir = temp_dir.path().join("test-repo");
        fs::create_dir(&repo_dir).unwrap();

        // Create system-level config with enforced keys
        let system_config = r#"
# Enforced keys that cannot be overridden by lower scopes
enforced = ["remote-server", "log-level"]

remote-server = "admin-server"
log-level = "warn"
ui = "tui"
"#;
        let system_path = temp_dir.path().join("system-config.toml");
        fs::write(&system_path, system_config).unwrap();

        // Create user-level config that tries to override enforced keys
        let user_config = r#"
remote-server = "user-server"  # This should be masked/ignored
log-level = "debug"            # This should be masked/ignored
ui = "webui"                   # This can be overridden
editor = "vim"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        // Create repo-level config that also tries to override
        let repo_config = r#"
remote-server = "repo-server"  # This should be masked/ignored
ui = "tui"                     # This can be overridden
multiplexer = "tmux"
"#;
        let repo_config_path = repo_dir.join(".agents").join("config.toml");
        fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
        fs::write(&repo_config_path, repo_config).unwrap();

        // Create mock paths
        let mock_paths = config_core::paths::Paths {
            system: system_path.clone(),
            user: user_path.clone(),
            repo: Some(repo_config_path.clone()),
            repo_user: None,
            cli_config: None,
        };

        // Load configuration
        let resolved = load_all(&mock_paths, None).unwrap();

        // Verify enforcement behavior
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        // Enforced keys should retain system values
        assert_eq!(
            config.startup.remote_server.as_deref(),
            Some("admin-server")
        );
        assert_eq!(config.logging.level, Some(CliLogLevel::Warn));

        // Non-enforced keys should be overridden by lower scopes
        assert_eq!(config.startup.ui.as_deref(), Some("tui")); // repo overrides user
        assert_eq!(config.tui.multiplexer.as_deref(), Some("tmux")); // from repo
        assert_eq!(config.tui.editor.as_deref(), Some("vim")); // from user

        // Verify provenance marks enforced keys
        assert!(resolved.provenance.enforced.contains("remote-server"));
        assert!(resolved.provenance.enforced.contains("log-level"));
        assert!(!resolved.provenance.enforced.contains("ui"));
    }

    /// Tests provenance tracks which scope each config value came from.
    #[test]
    #[serial_test::serial(env)]
    fn test_provenance_tracking() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();
        let repo_dir = temp_dir.path().join("test-repo");
        fs::create_dir(&repo_dir).unwrap();

        // Create system-level config
        let system_config = r#"
ui = "tui"
log-level = "warn"
"#;
        let system_path = temp_dir.path().join("system-config.toml");
        fs::write(&system_path, system_config).unwrap();

        // Create user-level config (overrides system)
        let user_config = r#"
ui = "webui"
editor = "vim"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        // Create repo-level config (overrides user for some keys)
        let repo_config = r#"
multiplexer = "tmux"
editor = "nano"  # overrides user
"#;
        let repo_config_path = repo_dir.join(".agents").join("config.toml");
        fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
        fs::write(&repo_config_path, repo_config).unwrap();

        // Create repo-user-level config (highest precedence)
        let repo_user_config = r#"
editor = "helix"  # overrides repo
log-level = "debug"  # overrides system
"#;
        let repo_user_config_path = repo_dir.join(".agents").join("config.user.toml");
        fs::write(&repo_user_config_path, repo_user_config).unwrap();

        // Set environment variables (override repo-user)
        unsafe { std::env::set_var("AH_UI", "tui") };
        unsafe { std::env::set_var("AH_MULTIPLEXER", "screen") };

        // Create mock paths
        let mock_paths = config_core::paths::Paths {
            system: system_path.clone(),
            user: user_path.clone(),
            repo: Some(repo_config_path.clone()),
            repo_user: Some(repo_user_config_path.clone()),
            cli_config: None,
        };

        // Load configuration
        let resolved = load_all(&mock_paths, None).unwrap();

        // Verify provenance tracking for key progression
        use config_core::Scope::*;

        // UI: set in system -> user -> env (env wins)
        assert_eq!(resolved.provenance.winner["ui"], Env);
        let ui_changes = &resolved.provenance.changes["ui"];
        assert_eq!(ui_changes.len(), 3);
        assert_eq!(ui_changes[0], (System, serde_json::json!("tui")));
        assert_eq!(ui_changes[1], (User, serde_json::json!("webui")));
        assert_eq!(ui_changes[2], (Env, serde_json::json!("tui")));

        // Editor: set in user -> repo -> repo-user (repo-user wins)
        assert_eq!(resolved.provenance.winner["editor"], RepoUser);
        let editor_changes = &resolved.provenance.changes["editor"];
        assert_eq!(editor_changes.len(), 3);
        assert_eq!(editor_changes[0], (User, serde_json::json!("vim")));
        assert_eq!(editor_changes[1], (Repo, serde_json::json!("nano")));
        assert_eq!(editor_changes[2], (RepoUser, serde_json::json!("helix")));

        // Terminal multiplexer: set in repo -> env (env wins)
        assert_eq!(resolved.provenance.winner["multiplexer"], Env);
        let tmux_changes = &resolved.provenance.changes["multiplexer"];
        assert_eq!(tmux_changes.len(), 2);
        assert_eq!(tmux_changes[0], (Repo, serde_json::json!("tmux")));
        assert_eq!(tmux_changes[1], (Env, serde_json::json!("screen")));

        // Log level: set in system -> repo-user (repo-user wins)
        assert_eq!(resolved.provenance.winner["log-level"], RepoUser);
        let log_changes = &resolved.provenance.changes["log-level"];
        assert_eq!(log_changes.len(), 2);
        assert_eq!(log_changes[0], (System, serde_json::json!("warn")));
        assert_eq!(log_changes[1], (RepoUser, serde_json::json!("debug")));

        // Verify final configuration values
        let config: Config = serde_json::from_value(resolved.json).unwrap();
        assert_eq!(config.startup.ui.as_deref(), Some("tui")); // env wins
        assert_eq!(config.tui.editor.as_deref(), Some("helix")); // repo-user wins
        assert_eq!(config.tui.multiplexer.as_deref(), Some("screen")); // env wins
        assert_eq!(config.logging.level, Some(CliLogLevel::Debug)); // repo-user wins

        // Clean up environment variables
        unsafe { std::env::remove_var("AH_UI") };
        unsafe { std::env::remove_var("AH_MULTIPLEXER") };
    }

    /// Tests CLI args serialize to JSON overrides when options provided.
    #[test]
    #[serial_test::serial(env)]
    fn test_cli_serialization_with_provided_options() {
        use crate::{Cli, Commands};

        // Test with all config-relevant options provided
        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_with_level(ah_logging::CliLogLevel::Debug),
            repo: None,
            fs_snapshots: Some(crate::tui::FsSnapshotsType::Git),
            static_syscall_interception_method: None,
            experimental_features: Some(vec![ah_domain_types::ExperimentalFeature::Gemini]),
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Config {
                subcommand: Some(crate::config_commands::ConfigCommands::Show {
                    key: None,
                    show_origin: false,
                }),
                key: None,
                value: None,
                delete: false,
                show_origin: false,
                user: false,
                explain_security: false,
                explain: false,
            }),
        };

        let json = cli.to_json_overrides();
        let expected = serde_json::json!({
            "log-level": "debug",
            "fs-snapshots": "git",
            "experimental-features": ["gemini"]
        });

        assert_eq!(json, expected);
    }

    /// Tests CLI args serialize to empty JSON when no options provided.
    #[test]
    #[serial_test::serial(env)]
    fn test_cli_serialization_with_no_options() {
        use crate::{Cli, Commands};

        // Test with no config-relevant options provided
        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_args(),
            repo: None,
            fs_snapshots: None,
            static_syscall_interception_method: None,
            experimental_features: None,
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Config {
                subcommand: Some(crate::config_commands::ConfigCommands::Show {
                    key: None,
                    show_origin: false,
                }),
                key: None,
                value: None,
                delete: false,
                show_origin: false,
                user: false,
                explain_security: false,
                explain: false,
            }),
        };

        let json = cli.to_json_overrides();
        let expected = serde_json::json!({}); // Empty object when no options provided

        assert_eq!(json, expected);
    }

    /// Tests CLI args serialize only provided options, skips None values.
    #[test]
    #[serial_test::serial(env)]
    fn test_cli_serialization_with_partial_options() {
        use crate::{Cli, Commands};

        // Test with only some options provided
        let cli = Cli {
            api_base_url: None,
            config: Some("config.toml".to_string()), // This should be skipped
            logging: logging_with_level(ah_logging::CliLogLevel::Info),
            repo: Some("/path/to/repo".to_string()), // This should be skipped
            fs_snapshots: None,                      // Not provided
            static_syscall_interception_method: None,
            experimental_features: Some(vec![]), // Empty vec provided
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Config {
                subcommand: Some(crate::config_commands::ConfigCommands::Show {
                    key: None,
                    show_origin: false,
                }),
                key: None,
                value: None,
                delete: false,
                show_origin: false,
                user: false,
                explain_security: false,
                explain: false,
            }),
        };

        let json = cli.to_json_overrides();
        let expected = serde_json::json!({
            "log-level": "info"
            // fs-snapshots and experimental-features not included since None/empty
        });

        assert_eq!(json, expected);
    }

    /// Tests CLI logging file options are serialized as config overrides.
    #[test]
    #[serial_test::serial(env)]
    fn test_cli_serialization_with_logging_file_options() {
        use crate::{Cli, Commands};

        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_with_all_cli_file_options(),
            repo: None,
            fs_snapshots: None,
            static_syscall_interception_method: None,
            experimental_features: None,
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Config {
                subcommand: Some(crate::config_commands::ConfigCommands::Show {
                    key: None,
                    show_origin: false,
                }),
                key: None,
                value: None,
                delete: false,
                show_origin: false,
                user: false,
                explain_security: false,
                explain: false,
            }),
        };

        let json = cli.to_json_overrides();
        let expected = serde_json::json!({
            "log-level": "debug",
            "log-format": "json",
            "log-dir": "/tmp/ah-logs",
            "log-file": "agent-harbor-test.log"
        });

        assert_eq!(json, expected);
    }

    /// Tests full config precedence: system < user < repo < env < CLI.
    #[test]
    #[serial_test::serial(env)]
    fn test_multi_layer_config_precedence_with_cli() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();
        let repo_dir = temp_dir.path().join("test-repo");
        fs::create_dir(&repo_dir).unwrap();

        // Create system-level config
        let system_config = r#"
ui = "tui"
log-level = "warn"
fs-snapshots = "zfs"
"#;
        let system_path = temp_dir.path().join("system-config.toml");
        fs::write(&system_path, system_config).unwrap();

        // Create user-level config (should override system)
        let user_config = r#"
ui = "webui"
log-level = "info"
multiplexer = "tmux"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        // Create repo-level config (should override user)
        let repo_config = r#"
repo.supported-agents = "all"
log-level = "debug"
editor = "vim"
"#;
        let repo_config_path = repo_dir.join(".agents").join("config.toml");
        fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
        fs::write(&repo_config_path, repo_config).unwrap();

        // Set environment variables (should override repo)
        unsafe { std::env::set_var("AH_UI", "tui") };
        unsafe { std::env::set_var("AH_LOG_LEVEL", "error") };
        unsafe { std::env::set_var("AH_FS_SNAPSHOTS", "git") };

        // Create mock paths
        let mock_paths = config_core::paths::Paths {
            system: system_path.clone(),
            user: user_path.clone(),
            repo: Some(repo_config_path.clone()),
            repo_user: None,
            cli_config: None,
        };

        // Test CLI overrides (highest precedence)
        let cli_overrides = serde_json::json!({
            "log-level": "trace",  // Should override env
            "fs-snapshots": "auto" // Should override env
        });

        // Load configuration with CLI overrides
        let resolved = load_all(&mock_paths, Some(&cli_overrides)).unwrap();
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        // Verify precedence: system < user < repo < env < cli
        assert_eq!(config.startup.ui.as_deref(), Some("tui")); // CLI overrides env
        assert_eq!(config.logging.level, Some(CliLogLevel::Trace)); // CLI overrides env
        assert_eq!(config.fs_snapshots.provider.as_deref(), Some("auto")); // CLI overrides env
        assert_eq!(config.tui.multiplexer.as_deref(), Some("tmux")); // User overrides system
        assert_eq!(config.tui.editor.as_deref(), Some("vim")); // Repo overrides user

        // Clean up environment variables
        unsafe { std::env::remove_var("AH_UI") };
        unsafe { std::env::remove_var("AH_LOG_LEVEL") };
        unsafe { std::env::remove_var("AH_FS_SNAPSHOTS") };
    }

    /// Tests CLI overrides take precedence over environment variables.
    #[test]
    #[serial_test::serial(env)]
    fn test_environment_variable_overrides_with_cli() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();

        // Create system-level config
        let system_config = r#"
log-level = "warn"
fs-snapshots = "zfs"
"#;
        let system_path = temp_dir.path().join("system-config.toml");
        fs::write(&system_path, system_config).unwrap();

        // Set environment variables
        unsafe { std::env::set_var("AH_LOG_LEVEL", "info") };
        unsafe { std::env::set_var("AH_FS_SNAPSHOTS", "btrfs") };

        // Create mock paths
        let mock_paths = config_core::paths::Paths {
            system: system_path.clone(),
            user: Default::default(),
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        // Test CLI overrides environment variables
        let cli_overrides = serde_json::json!({
            "log-level": "debug",
            "experimental-features": ["codex"]
        });

        let resolved = load_all(&mock_paths, Some(&cli_overrides)).unwrap();
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        // CLI should override environment
        assert_eq!(config.logging.level, Some(CliLogLevel::Debug));
        // Environment should override system
        assert_eq!(config.fs_snapshots.provider.as_deref(), Some("btrfs"));
        // CLI should add new values
        // Note: experimental_features not yet stored in config

        // Clean up
        unsafe { std::env::remove_var("AH_LOG_LEVEL") };
        unsafe { std::env::remove_var("AH_FS_SNAPSHOTS") };
    }

    /// Verifies that `[general].multiplexer` written by `ah onboard` is
    /// correctly hoisted to root level and populates `TuiConfig.multiplexer`.
    ///
    /// This is a regression test for the bug where the onboarding wizard
    /// wrote `multiplexer` under a `[general]` TOML section, but the config
    /// system only understood root-level keys — resulting in the configured
    /// multiplexer being silently ignored.
    #[test]
    #[serial_test::serial(env)]
    fn test_general_section_multiplexer_loaded_into_tui_config() {
        use std::fs;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();

        // Simulate a config file written by `ah onboard`.
        let user_config = r#"
ui = "tui"

[general]
multiplexer = "zellij"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        let mock_paths = config_core::paths::Paths {
            system: Default::default(),
            user: user_path,
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&mock_paths, None).unwrap();
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        assert_eq!(
            config.tui.multiplexer.as_deref(),
            Some("zellij"),
            "[general].multiplexer should be hoisted and loaded into TuiConfig"
        );
    }

    /// Verifies that a root-level `multiplexer` key takes precedence over one
    /// placed under `[general]` (in case both exist in the same file).
    #[test]
    #[serial_test::serial(env)]
    fn test_root_multiplexer_overrides_general_section() {
        use std::fs;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();

        let user_config = r#"
multiplexer = "tmux"

[general]
multiplexer = "zellij"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        let mock_paths = config_core::paths::Paths {
            system: Default::default(),
            user: user_path,
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&mock_paths, None).unwrap();
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        assert_eq!(
            config.tui.multiplexer.as_deref(),
            Some("tmux"),
            "root-level multiplexer should take precedence over [general]"
        );
    }

    /// Tests partial CLI overrides preserve non-overridden config values.
    #[test]
    #[serial_test::serial(env)]
    fn test_cli_partial_override_behavior() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();

        // Create user config with multiple settings
        let user_config = r#"
log-level = "info"
fs-snapshots = "zfs"
multiplexer = "screen"
editor = "nano"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        // Create mock paths
        let mock_paths = config_core::paths::Paths {
            system: Default::default(),
            user: user_path.clone(),
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        // Test partial CLI override - only override some settings
        let cli_overrides = serde_json::json!({
            "log-level": "debug"  // Only override log level
            // Don't override fs-snapshots, multiplexer, or editor
        });

        let resolved = load_all(&mock_paths, Some(&cli_overrides)).unwrap();
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        // CLI override should take effect
        assert_eq!(config.logging.level, Some(CliLogLevel::Debug));
        // Other settings should remain from user config
        assert_eq!(config.fs_snapshots.provider.as_deref(), Some("zfs"));
        assert_eq!(config.tui.multiplexer.as_deref(), Some("screen"));
        assert_eq!(config.tui.editor.as_deref(), Some("nano"));
    }

    /// Tests CLI override with empty array replaces existing array values.
    #[test]
    #[serial_test::serial(env)]
    fn test_cli_override_with_empty_values() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();

        // Create user config
        let user_config = r#"
experimental-features = ["codex", "claude"]
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        // Create mock paths
        let mock_paths = config_core::paths::Paths {
            system: Default::default(),
            user: user_path.clone(),
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        // Test CLI override with empty experimental features
        let cli_overrides = serde_json::json!({
            "experimental-features": []  // Explicitly set to empty
        });

        let resolved = load_all(&mock_paths, Some(&cli_overrides)).unwrap();
        let _config: Config = serde_json::from_value(resolved.json).unwrap();

        // CLI should override with empty array
        // Note: experimental_features not yet stored in config
    }

    /// Tests full CLI-to-config integration pipeline end-to-end.
    #[test]
    #[serial_test::serial(env)]
    fn test_full_integration_cli_to_config() {
        let _env = crate::test_env::EnvSnapshot::take();
        use crate::{Cli, Commands};
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().unwrap();
        let repo_dir = temp_dir.path().join("test-repo");
        fs::create_dir(&repo_dir).unwrap();

        // Create system config
        let system_config = r#"
ui = "tui"
log-level = "warn"
"#;
        let system_path = temp_dir.path().join("system-config.toml");
        fs::write(&system_path, system_config).unwrap();

        // Create user config
        let user_config = r#"
ui = "webui"
multiplexer = "tmux"
"#;
        let user_path = temp_dir.path().join("user-config.toml");
        fs::write(&user_path, user_config).unwrap();

        // Create repo config
        let repo_config = r#"
repo.supported-agents = "all"
editor = "vim"
"#;
        let repo_config_path = repo_dir.join(".agents").join("config.toml");
        fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
        fs::write(&repo_config_path, repo_config).unwrap();

        // Set environment variable
        unsafe { std::env::set_var("AH_LOG_LEVEL", "info") };

        // Create CLI with some overrides
        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_with_level(ah_logging::CliLogLevel::Debug), // Should override env
            repo: Some(repo_dir.to_string_lossy().to_string()),
            fs_snapshots: Some(crate::tui::FsSnapshotsType::Git), // Should add new setting
            static_syscall_interception_method: None,
            experimental_features: None,
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Config {
                subcommand: Some(crate::config_commands::ConfigCommands::Show {
                    key: None,
                    show_origin: false,
                }),
                key: None,
                value: None,
                delete: false,
                show_origin: false,
                user: false,
                explain_security: false,
                explain: false,
            }),
        };

        // Test the full pipeline: CLI → JSON → Config loading → Final config
        let cli_json = cli.to_json_overrides();
        let expected_cli_json = serde_json::json!({
            "log-level": "debug",
            "fs-snapshots": "git"
        });
        assert_eq!(cli_json, expected_cli_json);

        // Load config with CLI overrides
        let mock_paths = config_core::paths::Paths {
            system: system_path.clone(),
            user: user_path.clone(),
            repo: Some(repo_config_path.clone()),
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&mock_paths, Some(&cli_json)).unwrap();
        let config: Config = serde_json::from_value(resolved.json).unwrap();

        // Verify final precedence:
        // system < user < repo < env < cli
        assert_eq!(config.startup.ui.as_deref(), Some("webui")); // User overrides system
        assert_eq!(config.logging.level, Some(CliLogLevel::Debug)); // CLI overrides env
        assert_eq!(config.fs_snapshots.provider.as_deref(), Some("git")); // CLI adds new
        assert_eq!(config.tui.multiplexer.as_deref(), Some("tmux")); // User config
        assert_eq!(config.tui.editor.as_deref(), Some("vim")); // Repo config
        assert!(config.repo.is_some());
        assert_eq!(
            config.repo.as_ref().unwrap().supported_agents.as_deref(),
            Some("all")
        );

        // Clean up
        unsafe { std::env::remove_var("AH_LOG_LEVEL") };
    }

    /// Tests subcommand overrides produce correct JSON structure.
    #[test]
    #[serial_test::serial(env)]
    fn test_subcommand_override_structure() {
        use crate::{Cli, Commands};

        // Test that the framework is ready for subcommand overrides
        // When repo commands are implemented, this test can be expanded

        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_with_level(ah_logging::CliLogLevel::Info),
            repo: None,
            fs_snapshots: None,
            static_syscall_interception_method: None,
            experimental_features: None,
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Config {
                subcommand: Some(crate::config_commands::ConfigCommands::Show {
                    key: None,
                    show_origin: false,
                }),
                key: None,
                value: None,
                delete: false,
                show_origin: false,
                user: false,
                explain_security: false,
                explain: false,
            }),
        };

        let json = cli.to_json_overrides();

        // Should only contain global options that were explicitly provided
        let expected = serde_json::json!({
            "log-level": "info"
        });

        assert_eq!(json, expected);

        // When subcommands with config options are implemented, the JSON should include
        // nested structures like:
        // {
        //   "log-level": "info",
        //   "repo": {
        //     "init": {
        //       "vcs": "git",
        //       "devenv": "nix"
        //     }
        //   }
        // }
    }

    /// Tests TUI subcommand options serialize to nested JSON config.
    #[test]
    #[serial_test::serial(env)]
    fn test_tui_subcommand_overrides() {
        use crate::tui::{TerminalMultiplexer, TuiArgs};
        use crate::{Cli, Commands};

        // Test TUI subcommand with configuration options
        let tui_args = TuiArgs {
            remote_server: Some("https://ah.example.com".to_string()),
            api_key: Some("test-key".to_string()),
            bearer_token: None,
            multiplexer: Some(TerminalMultiplexer::Tmux),
            name: None,
            primary: false,
            subcommand: None,
        };

        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_with_level(ah_logging::CliLogLevel::Debug),
            repo: None,
            fs_snapshots: None,
            static_syscall_interception_method: None,
            experimental_features: None,
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Tui(tui_args)),
        };

        let json = cli.to_json_overrides();

        // Should contain global options plus nested TUI config
        let expected = serde_json::json!({
            "log-level": "debug",
            "tui": {
                "remote-server": "https://ah.example.com",
                "api-key": "test-key",
                "multiplexer": "tmux"
            }
        });

        assert_eq!(json, expected);
    }

    /// Tests health subcommand options serialize to nested JSON config.
    #[test]
    #[serial_test::serial(env)]
    fn test_health_subcommand_overrides() {
        use crate::health::HealthArgs;
        use crate::{Cli, Commands};

        // Test Health subcommand with supported_agents option
        let health_args = HealthArgs {
            self_test: false,
            supported_agents: Some(vec!["codex".to_string(), "claude".to_string()]),
            json: false,
            check_agent_credentials: crate::health::AgentCredentialCheck::Check,
            path: None,
            skip_fs: false,
            skip_browser_profiles: false,
            starting_points: false,
            fuse_preflight: false,
            caches: false,
            proxy_state_dir: None,
            skip_desktop: false,
            checks: None,
            command: None,
        };

        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_with_level(ah_logging::CliLogLevel::Info),
            repo: None,
            fs_snapshots: None,
            static_syscall_interception_method: None,
            experimental_features: None,
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Health(health_args)),
        };

        let json = cli.to_json_overrides();

        // Should contain global options plus nested health config
        let expected = serde_json::json!({
            "log-level": "info",
            "health": {
                "supported-agents": ["codex", "claude"]
            }
        });

        assert_eq!(json, expected);
    }

    /// Tests subcommand with no options omits nested section from JSON.
    #[test]
    #[serial_test::serial(env)]
    fn test_subcommand_with_no_config_options() {
        use crate::tui::TuiArgs;
        use crate::{Cli, Commands};

        // Test TUI subcommand with no configuration options provided
        let tui_args = TuiArgs {
            remote_server: None,
            api_key: None,
            bearer_token: None,
            multiplexer: None,
            name: None,
            primary: false,
            subcommand: None,
        };

        let cli = Cli {
            api_base_url: None,
            config: None,
            logging: logging_with_level(ah_logging::CliLogLevel::Warn),
            repo: None,
            fs_snapshots: None,
            static_syscall_interception_method: None,
            experimental_features: None,
            non_interactive: false,
            json: false,
            ah_lib: None,
            ah_lib_overlay: None,
            self_digest: false,
            command: Some(Commands::Tui(tui_args)),
        };

        let json = cli.to_json_overrides();

        // Should only contain global options, no TUI section
        let expected = serde_json::json!({
            "log-level": "warn"
        });

        assert_eq!(json, expected);
    }

    /// M5 (Agent-Question-Automation): the `--auto-answer` knob resolves through
    /// the full precedence chain (CLI > env-shaped top-level > config `[manager]
    /// auto-answer`) and, when unset by every layer, falls back to the
    /// engine-derived default (all for agent-harbor/manager-harness, none for
    /// native) applied AFTER engine resolution.
    #[test]
    #[serial_test::serial(env)]
    fn test_auto_answer_precedence_and_engine_default() {
        use crate::auto_answer::resolve_auto_answer;
        use ah_domain_types::{AutoAnswerCategory as Cat, TaskExecutorEngine as Eng};

        // ---- Layer 1: the config-file surface deserializes from nested TOML. --
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "manager": { "auto-answer": ["questions", "permissions"] }
        }))
        .unwrap();
        assert_eq!(
            cfg.auto_answer(),
            Some(vec![Cat::Questions, Cat::Permissions]),
            "[manager] auto-answer deserializes into the manager config"
        );

        // ---- Reconciliation: a top-level `auto-answer` (as produced by the ----
        // AH_AUTO_ANSWER env layer / the CLI overlay) is folded into
        // `manager.auto-answer`, and — since env/CLI outrank the config file —
        // it WINS over a nested config value.
        let mut merged = serde_json::json!({
            "auto-answer": ["all"],                                   // env/CLI layer
            "manager": { "auto-answer": ["questions"] }               // config file
        });
        reconcile_auto_answer_key(&mut merged);
        let reconciled: Config = serde_json::from_value(merged).unwrap();
        assert_eq!(
            reconciled.auto_answer(),
            Some(vec![Cat::All]),
            "env/CLI top-level auto-answer overrides the config-file [manager] value"
        );

        // ---- Precedence at the resolver: an explicit set (already merged by ----
        // the precedence engine) always wins over the engine default …
        assert_eq!(
            resolve_auto_answer(reconciled.auto_answer(), Eng::Native),
            vec![Cat::All],
            "an explicit set wins over the native engine default"
        );

        // … and the config-file value survives when no higher layer set it.
        assert_eq!(
            resolve_auto_answer(cfg.auto_answer(), Eng::AgentHarbor),
            vec![Cat::Questions, Cat::Permissions],
            "the config-file value survives when CLI/env are absent"
        );

        // ---- Engine-derived default: applied only when NO layer set the knob. -
        assert_eq!(
            resolve_auto_answer(None, Eng::AgentHarbor),
            vec![Cat::All],
            "agent-harbor default is all"
        );
        assert_eq!(
            resolve_auto_answer(None, Eng::ManagerHarness),
            vec![Cat::All],
            "manager-harness default is all"
        );
        assert_eq!(
            resolve_auto_answer(None, Eng::Native),
            vec![Cat::None],
            "native default is none"
        );

        // A config with no [manager] section leaves the knob unset → engine
        // default governs.
        let empty: Config = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(empty.auto_answer(), None);
        assert_eq!(
            resolve_auto_answer(empty.auto_answer(), Eng::AgentHarbor),
            vec![Cat::All]
        );
    }

    /// The `static-syscall-interception-method` knob resolves through the
    /// standard precedence chain (CLI flag > env > repo-user > repo > user >
    /// system), and an unset knob falls back to the `supervisor` default. This
    /// mirrors the other precedence-participating flags (`--auto-answer`,
    /// `--log-level`). The unwrap-with-default at the call site is what `main.rs`
    /// exports as `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`.
    #[test]
    #[serial_test::serial(env)]
    fn test_static_syscall_interception_method_precedence_and_default() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_domain_types::{
            DEFAULT_STATIC_SYSCALL_INTERCEPTION_METHOD, StaticSyscallInterceptionMethod,
        };
        use std::fs;
        use tempfile::TempDir;

        // Helper: resolve as `main.rs` does — the merged config value, or the
        // shipped `supervisor` default when no layer set the knob.
        fn effective(config: &Config) -> StaticSyscallInterceptionMethod {
            config
                .static_syscall_interception_method()
                .unwrap_or(DEFAULT_STATIC_SYSCALL_INTERCEPTION_METHOD)
        }

        let temp_dir = TempDir::new().unwrap();

        // --- Default: no layer sets the knob → supervisor ---------------------
        {
            let system_path = temp_dir.path().join("default-system.toml");
            fs::write(&system_path, "ui = \"tui\"\n").unwrap();
            let paths = config_core::paths::Paths {
                system: system_path,
                user: Default::default(),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let resolved = load_all(&paths, None).unwrap();
            let config: Config = serde_json::from_value(resolved.json).unwrap();
            assert_eq!(config.static_syscall_interception_method(), None);
            assert_eq!(
                effective(&config),
                StaticSyscallInterceptionMethod::Supervisor
            );
        }

        // --- TOML (system scope) selects hybrid -------------------------------
        {
            let system_path = temp_dir.path().join("toml-system.toml");
            fs::write(
                &system_path,
                "static-syscall-interception-method = \"hybrid\"\n",
            )
            .unwrap();
            let paths = config_core::paths::Paths {
                system: system_path,
                user: Default::default(),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let resolved = load_all(&paths, None).unwrap();
            let config: Config = serde_json::from_value(resolved.json).unwrap();
            assert_eq!(
                config.static_syscall_interception_method(),
                Some(StaticSyscallInterceptionMethod::Hybrid)
            );
            assert_eq!(effective(&config), StaticSyscallInterceptionMethod::Hybrid);
        }

        // --- ENV overrides a system-scope supervisor -> hybrid ----------------
        {
            let system_path = temp_dir.path().join("env-system.toml");
            fs::write(
                &system_path,
                "static-syscall-interception-method = \"supervisor\"\n",
            )
            .unwrap();
            unsafe {
                std::env::set_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD", "hybrid");
            }
            let paths = config_core::paths::Paths {
                system: system_path,
                user: Default::default(),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let resolved = load_all(&paths, None).unwrap();
            let config: Config = serde_json::from_value(resolved.json).unwrap();
            assert_eq!(
                config.static_syscall_interception_method(),
                Some(StaticSyscallInterceptionMethod::Hybrid)
            );
            unsafe {
                std::env::remove_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD");
            }
        }

        // --- CLI flag override outranks env (env=supervisor, CLI=hybrid) ------
        {
            let system_path = temp_dir.path().join("cli-system.toml");
            fs::write(&system_path, "ui = \"tui\"\n").unwrap();
            unsafe {
                std::env::set_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD", "supervisor");
            }
            let paths = config_core::paths::Paths {
                system: system_path,
                user: Default::default(),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            // `to_json_overlay` for the CLI flag lands as the top-level key.
            let cli_overrides = serde_json::json!({
                "static-syscall-interception-method": "hybrid"
            });
            let resolved = load_all(&paths, Some(&cli_overrides)).unwrap();
            let config: Config = serde_json::from_value(resolved.json).unwrap();
            assert_eq!(
                config.static_syscall_interception_method(),
                Some(StaticSyscallInterceptionMethod::Hybrid)
            );
            assert_eq!(effective(&config), StaticSyscallInterceptionMethod::Hybrid);
            unsafe {
                std::env::remove_var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD");
            }
        }
    }

    /// M13 — `agent-session-user` is identity source **1**, the most
    /// authoritative of the three, so the layer precedence it resolves
    /// through is load-bearing rather than cosmetic: it is what lets a
    /// fleet pin the identity system-wide while one workspace narrows it.
    ///
    /// Four claims:
    ///
    /// * unset at every layer → `None`, which is the signal that makes
    ///   the resolver fall through to sources 2 and 3;
    /// * a system-scope value is read;
    /// * a **repo**-scope value does not replace the system-wide one: it
    ///   counts only where no trusted scope sets the key;
    /// * `AH_AGENT_SESSION_USER` outranks both, and a blank value is not
    ///   mistaken for an explicit pin.
    #[test]
    #[serial_test::serial(env)]
    fn test_agent_session_user_precedence_system_repo_and_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::fs;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();
        let system_path = temp_dir.path().join("system.toml");
        let repo_path = temp_dir.path().join("repo.toml");

        let paths_system_only = |system: &std::path::Path| config_core::paths::Paths {
            system: system.to_path_buf(),
            user: Default::default(),
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        // The policy floor decides the key after the layers are merged, so each value is
        // read the way every command reads it.
        let load = |paths: &config_core::paths::Paths| {
            let resolved = load_all(paths, None).unwrap();
            config_result_from_resolved(resolved, paths.clone(), None).unwrap().config
        };

        // --- Unset everywhere → None (fall through to sources 2 and 3) -------
        fs::write(&system_path, "ui = \"tui\"\n").unwrap();
        let config = load(&paths_system_only(&system_path));
        assert_eq!(
            config.agent_session_user(),
            None,
            "an unset key must stay unset so the resolver can fall through"
        );

        // --- System scope is read --------------------------------------------
        fs::write(&system_path, "agent-session-user = \"fleet-agent\"\n").unwrap();
        let config = load(&paths_system_only(&system_path));
        assert_eq!(config.agent_session_user(), Some("fleet-agent"));

        // --- Repo scope does not replace the system-wide value ---------------
        fs::write(&repo_path, "agent-session-user = \"repo-agent\"\n").unwrap();
        let paths = config_core::paths::Paths {
            system: system_path.clone(),
            user: Default::default(),
            repo: Some(repo_path.clone()),
            repo_user: None,
            cli_config: None,
        };
        let config = load(&paths);
        assert_eq!(
            config.agent_session_user(),
            Some("fleet-agent"),
            "a repo-scoped value must not replace the system-wide one"
        );

        // --- ENV outranks both ------------------------------------------------
        unsafe {
            std::env::set_var("AH_AGENT_SESSION_USER", "env-agent");
        }
        let config = load(&paths);
        assert_eq!(config.agent_session_user(), Some("env-agent"));

        // --- A blank value is not a pin ---------------------------------------
        unsafe {
            std::env::set_var("AH_AGENT_SESSION_USER", "   ");
        }
        let config = load(&paths);
        assert_eq!(
            config.agent_session_user(),
            None,
            "a blank value must not be mistaken for an explicit identity pin"
        );
        unsafe {
            std::env::remove_var("AH_AGENT_SESSION_USER");
        }
    }

    /// Build a `Paths` whose every layer is a file under `dir`.
    ///
    /// Keeps the `command-execution-shell` tests off the developer's real
    /// config locations, which they must never read or write.
    fn layered_paths(
        dir: &std::path::Path,
        system: &str,
        user: &str,
        repo: &str,
        repo_user: &str,
    ) -> config_core::paths::Paths {
        use std::fs;
        let write = |name: &str, body: &str| {
            let path = dir.join(name);
            fs::write(&path, body).unwrap();
            path
        };
        config_core::paths::Paths {
            system: write("system.toml", system),
            user: write("user.toml", user),
            repo: Some(write("repo.toml", repo)),
            repo_user: Some(write("repo-user.toml", repo_user)),
            cli_config: None,
        }
    }

    /// The `command-execution-shell*` family composes with the ordinary scope
    /// precedence: every layer merges per key first, and only then does the
    /// OS-specific key beat the OS-agnostic one.
    ///
    /// This is the property that makes the feature usable at all — a project
    /// commits `command-execution-shell-windows` to its repo config and it must
    /// win over a user-scope `command-execution-shell` on Windows while leaving
    /// Linux on the user-scope value.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_execution_shell_layering_and_os_precedence() {
        use ah_config_types::command_execution::ShellSpec;
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let paths = layered_paths(
            dir.path(),
            "command-execution-shell = \"sh -c\"",
            "command-execution-shell = \"bash -lc\"",
            // A TOML literal string ('...') so the Windows path's backslashes
            // are not escape sequences.
            "command-execution-shell-windows = ['C:\\Program Files\\Git\\bin\\sh.exe', '-c']",
            "",
        );

        let resolved = load_all(&paths, None).unwrap();
        let command_execution = command_execution_from_resolved(&resolved.json).unwrap();

        // Higher-precedence user scope wins the OS-agnostic key.
        assert_eq!(
            command_execution.shell_for_os("linux").and_then(ShellSpec::argv),
            Some(vec!["bash", "-lc"]),
            "the user layer must override the system layer for the same key"
        );
        // The OS-specific key wins on its own OS.
        assert_eq!(
            command_execution.shell_for_os("windows").and_then(ShellSpec::argv),
            Some(vec![r"C:\Program Files\Git\bin\sh.exe", "-c"]),
            "command-execution-shell-windows must beat command-execution-shell on Windows"
        );
        assert_eq!(
            command_execution.key_for_os("windows").as_deref(),
            Some("command-execution-shell-windows")
        );
    }

    /// A misspelled OS suffix in the user's own file must fail configuration
    /// loading rather than being a key that silently never applies.
    ///
    /// `command-execution-shell-win` reads as if it configures Windows. Without
    /// this check it is merged, ignored, and leaves the user debugging a build
    /// that still ran under `cmd.exe`.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_execution_shell_rejects_unknown_os_suffix() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let paths = layered_paths(
            dir.path(),
            "",
            "command-execution-shell-win = \"sh -c\"",
            "",
            "",
        );

        let resolved = load_all(&paths, None).unwrap();
        let error = command_execution_from_resolved(&resolved.json)
            .expect_err("a misspelled OS suffix must fail configuration loading");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("command-execution-shell-win"),
            "the error must name the offending key: {rendered}"
        );
        assert!(
            rendered.contains("windows"),
            "the error must list the accepted OS identifiers: {rendered}"
        );
    }

    /// A document with none of the keys resolves to an empty family, which is
    /// what leaves the built-in platform default in place.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_execution_shell_absent_leaves_platform_default() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let paths = layered_paths(dir.path(), "ui = \"tui\"", "", "", "");
        let resolved = load_all(&paths, None).unwrap();
        assert!(command_execution_from_resolved(&resolved.json).unwrap().is_empty());
    }

    /// [`command_shell_for`]: whose interpreter runs the string of a trusted
    /// layer and of a repository, and which layer is named for it.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_shell_for_the_layer_of_a_command() {
        use ah_config_types::policy_floor::{ConfigScopeTier, SessionPolicy};
        const VARIABLE: &str = "AH_COMMAND_EXECUTION_SHELL";
        let _env = crate::test_env::EnvSnapshot::take();
        let load = |system: &str, user: &str, repo: &str, variable: Option<&str>| {
            unsafe {
                match variable {
                    Some(value) => std::env::set_var(VARIABLE, value),
                    None => std::env::remove_var(VARIABLE),
                }
            }
            let dir = tempfile::tempdir().unwrap();
            let paths = layered_paths(dir.path(), system, user, repo, "");
            let resolved = load_all(&paths, None).unwrap();
            config_result_from_resolved(resolved, paths, None).unwrap()
        };
        let of = |config: &ConfigResult, command: ConfigScopeTier, session: SessionPolicy| {
            let found = command_shell_for(config, command, session).unwrap();
            (
                found.shell.program().to_string_lossy().into_owned(),
                found.set_by.map(|scope| scope.tag),
            )
        };
        let from = |program: &str, scope: &str| (program.to_string(), Some(scope.to_string()));
        let default = (
            command_shell(&Default::default()).program().to_string_lossy().into_owned(),
            None,
        );
        let any = "command-execution-shell";
        let os = format!("command-execution-shell-{}", std::env::consts::OS);
        let system = format!("{os} = \"system-sh -c\"");
        let user = format!("{any} = \"user-sh -c\"");
        let repo = format!("{any} = \"repo-sh -c\"");
        let repo_os = format!("{os} = \"repo-sh -c\"");
        let repo_pin = format!("{repo}\nenforced = [\"{any}\"]");

        for (system, user, repo, trusted, repositorys) in [
            ("", "", "", default.clone(), default.clone()),
            ("", "", &*repo, default.clone(), from("repo-sh", "repo")),
            (
                "",
                &*user,
                &*repo,
                from("user-sh", "user"),
                from("repo-sh", "repo"),
            ),
            (
                "",
                &*user,
                &*repo_os,
                from("user-sh", "user"),
                from("repo-sh", "repo"),
            ),
            (
                "",
                &*user,
                "",
                from("user-sh", "user"),
                from("user-sh", "user"),
            ),
            (
                &*system,
                &*user,
                &*repo,
                from("system-sh", "system"),
                from("system-sh", "system"),
            ),
        ] {
            let config = load(system, user, repo, None);
            for session in [SessionPolicy::UNRESTRICTED, SessionPolicy::THIRD_PARTY] {
                for command in [ConfigScopeTier::Configured, ConfigScopeTier::InvokingUser] {
                    assert_eq!(of(&config, command, session), trusted, "{user} {repo}");
                }
                let untrusted = of(&config, ConfigScopeTier::Untrusted, session);
                assert_eq!(untrusted, repositorys, "{user} {repo}");
            }
        }

        // The variable is the user's own, and no word of a grant's session. A
        // repository's pin takes neither from the user's strings.
        for repo in [&*repo, &*repo_pin] {
            let config = load("", &user, repo, Some("env-sh -c"));
            let own = of(
                &config,
                ConfigScopeTier::Configured,
                SessionPolicy::UNRESTRICTED,
            );
            assert_eq!(own, from("env-sh", "environment"), "{repo}");
            let granted = of(
                &config,
                ConfigScopeTier::Configured,
                SessionPolicy::THIRD_PARTY,
            );
            assert_eq!(granted, from("user-sh", "user"), "{repo}");
        }

        // A key that no layer is recorded for.
        let mut config = load("", "", &repo, None);
        config.provenance = Default::default();
        config.effective = Default::default();
        let session = SessionPolicy::UNRESTRICTED;
        assert_eq!(of(&config, ConfigScopeTier::Configured, session), default);
        let untrusted = command_shell_for(&config, ConfigScopeTier::Untrusted, session).unwrap();
        assert_eq!(
            untrusted.set_by.map(|scope| scope.tier),
            Some(ConfigScopeTier::Untrusted)
        );
    }

    /// Self-Hosted-Fleet M8 (`specs/Configuration.md`, "Choosing the user
    /// configuration location"): when `user-config-location` moves the user
    /// file and the old per-platform file still holds settings, a notice names
    /// it — once. A second load with the marker recorded stays quiet, and a
    /// load without a switch never prints it.
    #[test]
    #[serial_test::serial(env)]
    fn test_user_config_location_notice_names_the_file_left_behind_once() {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let xdg = dir.path().join("xdg");
        let resolved = dir.path().join("dotfiles").join("config.toml");
        // Every variable the per-platform default reads goes into the
        // temporary directory, `APPDATA` included: on Windows that default is
        // `%APPDATA%\agent-harbor\config.toml` unless a `$HOME/.config` file
        // exists, so with `HOME` alone this test wrote the developer's real
        // file (FSA2w, eli-pc).
        let saved: Vec<_> = [
            "AH_HOME",
            "AH_USER_CONFIG_LOCATION",
            "HOME",
            "XDG_CONFIG_HOME",
            "APPDATA",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        std::env::remove_var("AH_HOME");
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", &xdg);
        std::env::set_var("APPDATA", dir.path().join("appdata"));
        std::env::set_var("AH_USER_CONFIG_LOCATION", &resolved);

        let left_behind = config_core::paths::platform_user_config_path();
        // The guard: the file this test writes must be its own.
        assert!(
            left_behind.starts_with(dir.path()),
            "the per-platform user file {} is outside the test's directory",
            left_behind.display()
        );
        std::fs::create_dir_all(left_behind.parent().unwrap()).unwrap();
        std::fs::write(&left_behind, "ui = \"tui\"\n").unwrap();

        let paths = config_core::paths::Paths {
            system: dir.path().join("no-system.toml"),
            user: config_core::paths::resolve_user_config_path(&dir.path().join("no-system.toml")),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        assert_eq!(paths.user, resolved);
        let markers = dir.path().join("notices");

        let mut first = Vec::new();
        assert!(write_stranded_notice(&paths, Some(&markers), &mut first));
        let text = String::from_utf8(first).unwrap();
        assert!(text.contains(&left_behind.display().to_string()), "{text}");
        assert!(text.contains(&resolved.display().to_string()), "{text}");

        let mut second = Vec::new();
        assert!(
            !write_stranded_notice(&paths, Some(&markers), &mut second),
            "the notice is one-time: {}",
            String::from_utf8_lossy(&second)
        );

        // Without the switch (platform default) nothing is reported.
        std::env::remove_var("AH_USER_CONFIG_LOCATION");
        let default_paths = config_core::paths::Paths {
            user: config_core::paths::platform_user_config_path(),
            ..paths.clone()
        };
        let mut none = Vec::new();
        assert!(!write_stranded_notice(
            &default_paths,
            Some(&dir.path().join("fresh")),
            &mut none
        ));
        assert!(none.is_empty());

        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    mod otel_presets {
        //! OpenTelemetry-Observability-Export M4: the turnkey vendor presets
        //! on the wire.
        //!
        //! Each preset's `[telemetry.otel]` table is read from a real user
        //! configuration file (a trusted layer: OpenTelemetry M6 honours the
        //! export settings only from trusted layers) through the layered
        //! loader, its
        //! credentials from an explicit environment, and a synthetic campaign
        //! trace (`ah.campaign` -> `ah.session` -> `gen_ai.chat`, plus the
        //! token and cost metrics measured inside the LLM span) runs through
        //! the real exporter, shield and vendor mapping.
        //!
        //! Mocks, and why: `ah_otel::test_support::OtlpHttpReceiver` and
        //! `OtlpGrpcReceiver`, in-process OTLP/HTTP and OTLP/gRPC collectors
        //! (the two the milestone allows). The assertions are about the exact
        //! headers, gRPC metadata, spans and metric exemplars a vendor's
        //! endpoint would receive, and tests never contact a vendor.
        use std::sync::Arc;
        use std::time::Duration;

        use ah_config_types::telemetry::OtelConfig;
        use ah_otel::proto::tonic::trace::v1::Span;
        use ah_otel::test_support::{
            OtlpGrpcReceiver, OtlpHttpReceiver, exemplars_of, span_attribute, span_string_attribute,
        };
        use ah_otel::{ContentPolicy, KnownValueScanner, TelemetryEmitter, TelemetryShield};

        /// The table the user's own configuration file resolves to through
        /// the layered loader.
        fn table_from_user(toml_text: &str) -> OtelConfig {
            crate::telemetry::otel_table_from_resolved(
                &crate::telemetry::tests::resolve_user_config(toml_text),
            )
            .expect("a valid table")
            .expect("[telemetry.otel] is set")
        }

        type Lookup = Box<dyn Fn(&str) -> Option<String>>;

        fn lookup(pairs: &[(&str, &str)]) -> Lookup {
            let pairs: Vec<(String, String)> =
                pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            Box::new(move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
        }

        /// Run the synthetic campaign trace through `table`'s exporter;
        /// returns the LLM span's context.
        async fn export_synthetic_trace(
            table: &OtelConfig,
            env: &dyn Fn(&str) -> Option<String>,
        ) -> ah_otel::TraceContext {
            let pipeline = ah_otel::launch::start_pipeline(table, "ah-cli", env)
                .expect("the preset resolves")
                .expect("enabled");
            let canary = crate::telemetry::canary_secret();
            let shield = TelemetryShield::ready(vec![Arc::new(
                KnownValueScanner::new([(canary.clone(), "[REDACTED]".to_string())]).unwrap(),
            )]);
            let emitter = TelemetryEmitter::new(
                Arc::clone(&pipeline),
                shield,
                ContentPolicy::from_config(table),
            );
            let (context, _) = crate::telemetry::emit_synthetic_campaign_trace(&emitter, &canary);
            assert!(pipeline.flush(Duration::from_secs(20)).await, "flush");
            let stats = pipeline.stats();
            assert_eq!(stats.dropped_total(ah_otel::Signal::Spans), 0, "{stats:?}");
            assert!(stats.exported_spans >= 3, "{stats:?}");
            context
        }

        fn chat(spans: &[Span]) -> &Span {
            spans
                .iter()
                .find(|s| s.name.starts_with("chat "))
                .expect("the gen_ai.chat span")
        }

        fn string_array(span: &Span, key: &str) -> Vec<String> {
            use ah_otel::proto::tonic::common::v1::any_value::Value;
            match span_attribute(span, key) {
                Some(Value::ArrayValue(array)) => array
                    .values
                    .iter()
                    .filter_map(|v| match &v.value {
                        Some(Value::StringValue(s)) => Some(s.clone()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            }
        }

        fn double(span: &Span, key: &str) -> Option<f64> {
            use ah_otel::proto::tonic::common::v1::any_value::Value;
            match span_attribute(span, key) {
                Some(Value::DoubleValue(d)) => Some(*d),
                _ => None,
            }
        }

        fn header(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
            headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
        }

        fn assert_exemplars_name(
            requests: &[ah_otel::proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest],
            context: &ah_otel::TraceContext,
        ) {
            for metric in ["gen_ai.client.token.usage", "ah.llm.cost.usd"] {
                let exemplars = exemplars_of(requests, metric);
                assert!(!exemplars.is_empty(), "{metric} carries no exemplar");
                for exemplar in exemplars {
                    assert_eq!(
                        exemplar.trace_id,
                        context.trace_id.to_bytes().to_vec(),
                        "{metric}"
                    );
                    assert_eq!(
                        exemplar.span_id,
                        context.span_id.to_bytes().to_vec(),
                        "{metric}"
                    );
                }
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn test_otel_vendor_presets_langfuse_datadog_grafana_honeycomb_wire_format() {
            let status = tempfile::tempdir().unwrap();
            let status_dir = status.path().to_string_lossy().into_owned();
            let status_env = ("AH_TELEMETRY_STATUS_DIR", status_dir.as_str());

            // --- Langfuse: OTLP/HTTP under `LANGFUSE_HOST`, Basic auth ---------
            let langfuse = OtlpHttpReceiver::start().await;
            let table = table_from_user(
                "[telemetry.otel]\nenabled = true\npreset = \"langfuse\"\n\
                 public_key_env = \"LANGFUSE_PUBLIC_KEY\"\nsecret_key_env = \"LANGFUSE_SECRET_KEY\"\n\
                 include_prompts = true\nscheduled_delay_ms = 50\n",
            );
            let env = lookup(&[
                ("LANGFUSE_PUBLIC_KEY", "pk-lf-wire"),
                ("LANGFUSE_SECRET_KEY", "sk-lf-wire"),
                ("LANGFUSE_HOST", langfuse.endpoint()),
                status_env,
            ]);
            let context = export_synthetic_trace(&table, &env).await;
            let paths = langfuse.request_paths();
            assert!(
                paths.iter().any(|p| p == "/api/public/otel/v1/traces"),
                "{paths:?}"
            );
            for headers in langfuse.trace_request_headers() {
                // base64("pk-lf-wire:sk-lf-wire")
                assert_eq!(
                    header(&headers, "authorization").as_deref(),
                    Some("Basic cGstbGYtd2lyZTpzay1sZi13aXJl")
                );
            }
            let spans = langfuse.spans();
            let llm = chat(&spans);
            let campaign = span_string_attribute(llm, "ah.campaign_id").unwrap().to_string();
            assert_eq!(
                span_string_attribute(llm, "langfuse.session.id"),
                Some(campaign.as_str())
            );
            assert_eq!(double(llm, "langfuse.cost.total"), Some(0.00864));
            let tags = string_array(llm, "langfuse.trace.tags");
            assert!(tags.contains(&"implementer".to_string()) && tags.contains(&"M4".to_string()));
            // The Generation's input: shielded like the event it copies.
            let input = span_string_attribute(llm, "langfuse.observation.input").unwrap();
            assert!(
                input.contains("[REDACTED]") && !input.contains("ghp_ahcanary"),
                "{input}"
            );
            for span in &spans {
                assert_eq!(span.trace_id, context.trace_id.to_bytes().to_vec());
            }
            // Exemplars are the Grafana preset's, not Langfuse's.
            let metrics = langfuse.metrics_requests();
            assert!(exemplars_of(&metrics, "gen_ai.client.token.usage").is_empty());

            // --- Datadog: direct intake key, LLM Observability mappings -------
            for grpc in [false, true] {
                let (endpoint, http, rpc) = if grpc {
                    let receiver = OtlpGrpcReceiver::start().await;
                    (receiver.endpoint().to_string(), None, Some(receiver))
                } else {
                    let receiver = OtlpHttpReceiver::start().await;
                    (receiver.endpoint().to_string(), Some(receiver), None)
                };
                let protocol = if grpc { "otlp-grpc" } else { "otlp-http" };
                let table = table_from_user(&format!(
                    "[telemetry.otel]\nenabled = true\npreset = \"datadog\"\nprotocol = \"{protocol}\"\n\
                     endpoint = \"{endpoint}\"\napi_key_env = \"DD_API_KEY\"\n\
                     service_name = \"ah-wire-test\"\nscheduled_delay_ms = 50\n"
                ));
                let env = lookup(&[("DD_API_KEY", "dd-wire-key"), status_env]);
                export_synthetic_trace(&table, &env).await;
                let spans = match (&http, &rpc) {
                    (Some(http), _) => {
                        for headers in http.trace_request_headers() {
                            assert_eq!(
                                header(&headers, "dd-api-key").as_deref(),
                                Some("dd-wire-key")
                            );
                        }
                        http.spans()
                    }
                    (_, Some(rpc)) => {
                        for request in rpc.trace_requests() {
                            assert_eq!(
                                request.metadata.get("dd-api-key").map(String::as_str),
                                Some("dd-wire-key")
                            );
                        }
                        rpc.spans()
                    }
                    _ => unreachable!(),
                };
                let llm = chat(&spans);
                let campaign = span_string_attribute(llm, "ah.campaign_id").unwrap();
                assert_eq!(
                    span_string_attribute(llm, "dd.llmobs.ml_app"),
                    Some("ah-wire-test")
                );
                assert_eq!(span_string_attribute(llm, "dd.session_id"), Some(campaign));
                assert_eq!(
                    span_string_attribute(llm, "dd.llmobs.agent_role"),
                    Some("implementer")
                );
                assert_eq!(
                    span_string_attribute(llm, "gen_ai.system"),
                    Some("anthropic")
                );
            }

            // --- Grafana: OTLP/gRPC with `X-Scope-OrgID`, trace exemplars -----
            let grafana = OtlpGrpcReceiver::start().await;
            let table = table_from_user(&format!(
                "[telemetry.otel]\nenabled = true\npreset = \"grafana\"\nendpoint = \"{}\"\n\
                 tenant_id = \"4242\"\nscheduled_delay_ms = 50\n",
                grafana.endpoint()
            ));
            let context = export_synthetic_trace(&table, &lookup(&[status_env])).await;
            for request in grafana.trace_requests() {
                assert_eq!(
                    request.metadata.get("x-scope-orgid").map(String::as_str),
                    Some("4242")
                );
            }
            let metrics: Vec<_> =
                grafana.metrics_requests().into_iter().map(|r| r.message).collect();
            assert_exemplars_name(&metrics, &context);
            // Grafana Cloud over OTLP/HTTP: Basic auth from the instance id.
            let cloud = OtlpHttpReceiver::start().await;
            let table = table_from_user(&format!(
                "[telemetry.otel]\nenabled = true\npreset = \"grafana\"\nprotocol = \"otlp-http\"\n\
                 endpoint = \"{}\"\napi_key_env = \"GRAFANA_CLOUD_TOKEN\"\nscheduled_delay_ms = 50\n",
                cloud.endpoint()
            ));
            let env = lookup(&[
                ("GRAFANA_CLOUD_TOKEN", "glc-wire"),
                ("GRAFANA_INSTANCE_ID", "77"),
                status_env,
            ]);
            let context = export_synthetic_trace(&table, &env).await;
            for headers in cloud.metric_request_headers() {
                // base64("77:glc-wire")
                assert_eq!(
                    header(&headers, "authorization").as_deref(),
                    Some("Basic Nzc6Z2xjLXdpcmU=")
                );
            }
            assert_exemplars_name(&cloud.metrics_requests(), &context);

            // --- Honeycomb: team and dataset headers, flat bubble-up columns --
            for grpc in [false, true] {
                let (endpoint, http, rpc) = if grpc {
                    let receiver = OtlpGrpcReceiver::start().await;
                    (receiver.endpoint().to_string(), None, Some(receiver))
                } else {
                    let receiver = OtlpHttpReceiver::start().await;
                    (receiver.endpoint().to_string(), Some(receiver), None)
                };
                let protocol = if grpc { "otlp-grpc" } else { "otlp-http" };
                let table = table_from_user(&format!(
                    "[telemetry.otel]\nenabled = true\npreset = \"honeycomb\"\nprotocol = \"{protocol}\"\n\
                     endpoint = \"{endpoint}\"\ndataset = \"agent-harbor\"\nscheduled_delay_ms = 50\n"
                ));
                let env = lookup(&[("HONEYCOMB_API_KEY", "hc-wire-key"), status_env]);
                export_synthetic_trace(&table, &env).await;
                let spans = match (&http, &rpc) {
                    (Some(http), _) => {
                        for headers in http.trace_request_headers() {
                            assert_eq!(
                                header(&headers, "x-honeycomb-team").as_deref(),
                                Some("hc-wire-key")
                            );
                            assert_eq!(
                                header(&headers, "x-honeycomb-dataset").as_deref(),
                                Some("agent-harbor")
                            );
                        }
                        http.spans()
                    }
                    (_, Some(rpc)) => {
                        for request in rpc.trace_requests() {
                            assert_eq!(
                                request.metadata.get("x-honeycomb-team").map(String::as_str),
                                Some("hc-wire-key")
                            );
                            assert_eq!(
                                request.metadata.get("x-honeycomb-dataset").map(String::as_str),
                                Some("agent-harbor")
                            );
                        }
                        rpc.spans()
                    }
                    _ => unreachable!(),
                };
                let llm = chat(&spans);
                assert_eq!(
                    span_string_attribute(llm, "ah.cost.miss_reason"),
                    Some("cold_start")
                );
                for key in [
                    "ah.campaign_id",
                    "ah.milestone_id",
                    "ah.session_id",
                    "ah.snapshot_provider",
                ] {
                    assert!(
                        span_string_attribute(llm, key).is_some(),
                        "{key} is a flat string column"
                    );
                }
            }

            // --- Negative control: a missing API-key variable fails validation,
            // naming it ---------------------------------------------------------
            for (toml_text, variable) in [
                (
                    "[telemetry.otel]\nenabled = true\npreset = \"langfuse\"\n\
                     public_key_env = \"LANGFUSE_PUBLIC_KEY\"\nsecret_key_env = \"LANGFUSE_SECRET_KEY\"\n",
                    "LANGFUSE_SECRET_KEY",
                ),
                (
                    "[telemetry.otel]\nenabled = true\npreset = \"datadog\"\napi_key_env = \"DD_API_KEY\"\n",
                    "DD_API_KEY",
                ),
                (
                    "[telemetry.otel]\nenabled = true\npreset = \"honeycomb\"\napi_key_env = \"HONEYCOMB_API_KEY\"\n",
                    "HONEYCOMB_API_KEY",
                ),
            ] {
                let table = table_from_user(toml_text);
                let env = lookup(&[("LANGFUSE_PUBLIC_KEY", "pk-only"), status_env]);
                let error = ah_otel::ExporterSettings::from_config(&table, &env).unwrap_err();
                assert!(error.to_string().contains(variable), "{error}");
                // The recorder installs nothing, and `ah telemetry status` says why.
                let refused = crate::telemetry::recorder_otel_setup_for(&table, &env).unwrap_err();
                assert!(refused.to_string().contains(variable), "{refused}");
                let described = ah_otel::status::ConfiguredExporter::describe(
                    &table,
                    ah_otel::launch::TableSource::Configured,
                    &env,
                );
                assert!(described.error.unwrap_or_default().contains(variable));
            }
        }
    }
}
