// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

pub use ah_extensions;

use ah_domain_types::ExperimentalFeature;
use ah_domain_types::StaticSyscallInterceptionMethod;
use ah_logging::CliLoggingArgs;
use clap::Subcommand;
use serde_json::{Map, Value};

mod version;
/// Where to find artifacts this workspace built (honors CARGO_TARGET_DIR).
mod workspace_artifacts;
pub use version::{BuildInfo, build_info, long_version_string, version_string};

pub mod account_limits;
pub mod accounts;
pub mod accounts_rotate;
pub mod acp;
pub mod agent;
pub mod agent_config_consent;
pub mod agent_config_launch;
pub mod agent_hook;
pub mod agent_launchers;
pub mod agent_manager_cmd;
pub mod approvals_cmd;
pub mod areq_ledger_settings;
pub mod ask;
pub mod ask_engine;
pub mod attach_chrome;
pub mod attach_screen;
pub mod auto_answer;
pub mod auto_answer_timing;
pub mod autocomplete;
pub mod badges_config;
pub mod branch;
pub mod branch_context;
pub mod branch_interpose;
pub mod breakage_reports_cmd;
pub mod browser;
pub mod browser_captcha;
pub(crate) mod browser_engine;
pub mod browser_guest;
pub mod browser_handoff;
pub(crate) mod browser_host;
pub(crate) mod browser_profile_lock;
pub mod browser_profiles;
pub mod browser_real_sites;
pub mod browser_real_sites_schedule;
pub mod browser_session;
pub(crate) mod browser_site_pack;
pub mod browser_site_pack_health;
pub mod bundle;
pub mod bundled_oq;
pub mod capabilities_cmd;
pub mod chat_acp_agent;
pub(crate) mod chat_attach;
pub mod chat_history_bundle_cmd;
pub mod chat_history_cmd;
pub mod chat_history_hub_credentials;
pub mod chat_history_hub_sync;
pub mod chat_history_staleness;
pub(crate) mod chat_history_status;
pub(crate) mod chat_history_sync;
pub mod cloud;
pub mod cloud_coding;
pub mod code;
pub mod common_agent_flags;
pub mod completions;
pub mod config;
pub mod config_commands;
pub mod connect_retry;
/// Whether a launch takes continuous (per-tool-call) filesystem snapshots.
pub mod continuous_snapshots;
pub mod credentials;
pub mod daemon;
pub mod dashboard_lease;
pub mod data_access_cmd;
pub mod design_cmd;
pub mod detach;
pub(crate) mod display_session;
pub mod drive_join_confirm;
pub mod editor;
pub mod editor_mux;
pub mod email_threads_cmd;
pub mod enroll;
pub mod exec_cmd;
pub mod execution_profile_cmd;
pub mod executor;
pub mod extensions;
pub mod extensions_resolve;
pub mod feedback_cmd;
pub mod fleet;
pub mod fleet_balance_cli;
pub mod foreign_helper_cmd;
pub mod gc;
pub mod grants;
#[cfg(target_os = "linux")]
pub(crate) mod headless_sway;
pub mod health;
pub mod history_cmd;
pub mod hook_fast_path;
pub mod host_section_config;
pub mod implement;
pub mod inbox_cmd;
mod launch_copy;
pub mod layered_setting;
/// The leak GC: periodic daemon pass and the read-only view `ah health` shows.
pub mod leak_sweeper;
pub mod limit_write;
/// The serving half shared by the capability endpoints handed into sandboxes.
pub mod line_endpoint;
pub mod lint;
/// M10: the live Anti-Halting Monitor of a recorded session.
pub mod live_anti_halting;
pub mod llm_proxy_client;
pub mod login;
pub mod login_acquisition;
pub mod logout;
pub mod manager;
pub mod manager_seed_assembly;
pub mod manager_seeded_launch;
pub mod manager_session_agent;
pub mod memory_guard;
pub mod messages;
pub mod milestone;
pub(crate) mod mount_info;
/// The session-scoped drain endpoint a sandboxed notification hook drains through.
pub mod notification_drain;
pub mod notify_cmd;
pub mod onboard;
pub mod open;
pub mod open_fallback;
pub mod origin_front_end;
pub(crate) mod parallel_query;
pub mod plan;
pub mod policy;
pub mod predictive_echo;
#[cfg(windows)]
pub mod private_workload;
pub mod profile_cmd;
pub mod proposals_cmd;
pub(crate) mod provider_discovery;
pub mod queue_forwarder;
pub mod record_snapshot_cmd;
pub mod remote;
pub mod replay_canvas;
pub mod replay_canvas_export;
pub mod repo;
pub mod repository_fetcher_config;
pub mod research_cmd;
pub mod rest_branch_cmd;
pub mod rest_cli;
pub mod resume_launch;
pub mod review;
pub mod role_extensions;
pub mod run_sessions;
pub mod sandbox;
#[cfg(unix)]
pub mod sandbox_job_workspace;
pub mod sandbox_jobs;
pub mod sandbox_jobs_cloud_vm;
pub mod sandbox_selection;
pub mod scheduled_task;
pub mod search;
pub mod secret_source_consent;
pub mod security_floor;
pub mod server;
pub mod server_access;
pub mod server_catalog;
pub mod servers_proxy;
pub mod service;
pub mod session_attach;
pub mod session_attach_placement;
pub mod session_attach_resolve;
pub mod session_attach_terminal;
pub mod session_broker;
pub mod session_cmd;
pub mod session_cost;
pub mod session_feature;
pub mod session_file_audit;
pub mod session_file_cmd;
pub mod session_fork;
pub mod session_id_resolve;
pub mod session_import;
pub mod session_import_upload;
pub mod session_join;
pub mod session_migrate_cmd;
pub mod session_priority;
pub mod session_progress;
pub mod session_report;
pub mod session_responsibility_cmd;
pub mod session_resume_archived;
pub mod session_run;
pub mod session_search_cmd;
pub mod session_search_query;
pub mod session_seed;
pub mod session_settle;
pub mod session_traffic;
pub mod session_watch;
pub mod session_write;
pub mod shield_refusal;
pub mod show_execution;
pub mod snapshot_cmd;
pub mod spec;
pub mod spec_authoritative;
pub mod ssh;
pub mod starting_points;
pub mod sub_session_reporting;
pub mod supervised_cli_launch;
/// Parent-only messaging over the supervisor capability.
pub mod supervisor_message;
pub mod supervisor_notify;
pub mod system;
pub mod table_utils;
pub mod task;
pub mod team_cmd;
pub mod telemetry;
pub mod test_config;
#[cfg(test)]
pub(crate) mod test_env;
pub mod threads;
pub(crate) mod tmux_binary;
pub(crate) mod tool_probe;
pub mod transport;
pub mod tui;
#[cfg(test)]
pub(crate) mod unit_test_log;
pub mod upgrade_cmd;
pub(crate) mod upgrade_eager;
pub mod use_cmd;
pub mod vcs_activity_cmd;
pub mod vcs_activity_config;
pub mod viewer_respawn;
pub mod viewer_upgrade;
pub mod viewing_heartbeat;
pub mod vm;
pub mod voice;
/// `ah voice endpoint`: the endpoint side of voice endpoint pairing (VA-I1).
pub mod voice_endpoint;
pub mod webui;
pub mod webui_sign_in;
pub mod workspace_cmd;
pub mod workspace_db_layer;
pub(crate) mod workspace_db_layer_cache;
pub mod workspace_enrollment;
pub mod workspace_materialize;
pub mod workspace_migrate;
pub mod workspace_org_chart;
pub mod workspace_template;

/// Run `f` on the stack `ah`'s own `main` parses its command line on
/// (`ah_core::async_entrypoint::run_on_entrypoint_stack`, 16 MiB), for a
/// test — unit or integration — that builds, parses or renders the whole
/// `ah` command tree ([`Cli`]).
///
/// What a debug build needs for that is not deep recursion but a few huge
/// frames: Clap's derive builds every subcommand of an enum, and every
/// argument of an inline (struct-like) variant, in that enum's one
/// `augment_subcommands` function, and an unoptimized build gives each
/// builder temporary its own stack slot. Measured on x86_64 Linux
/// (2026-10-24, `ah credentials …` is the deepest path):
/// `CredentialCommands::augment_subcommands` 847 KiB,
/// `Commands::augment_subcommands` 491 KiB, `Cli::augment_args` 91 KiB —
/// 1.5 MiB in all, so a parse fails at a 1.5 MiB stack and passes at 2 MiB,
/// the default for a test thread, by a margin a few more flags erase (on
/// Windows, whose frames are larger, it already had). `ah` itself never runs
/// Clap on a smaller stack than this one. Panics inside `f` reach the caller
/// as they would have without the extra thread.
pub fn on_ah_main_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    ah_core::async_entrypoint::run_on_entrypoint_stack("ah-cli-test", f)
        .expect("spawn the thread a test runs the ah command tree on")
}

/// [`Cli::try_parse_from`] on [`on_ah_main_stack`]: the one-call form for a
/// test that only needs the parsed [`Cli`] (or Clap's error) back.
///
/// The arguments are copied into owned `OsString`s first, so a test can pass
/// borrowed argv (paths of its temporary directories, `format!`ed values)
/// across to the parse thread.
pub fn try_parse_on_ah_main_stack<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString>,
{
    use clap::Parser as _;
    let argv: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
    on_ah_main_stack(move || Cli::try_parse_from(argv))
}

/// The command line `main` parsed before the async runtime started, for
/// [`take_preparsed_matches`].
static PREPARSED_MATCHES: std::sync::Mutex<Option<clap::ArgMatches>> = std::sync::Mutex::new(None);

/// Parse `arguments` while `main` still has a single thread (the parse itself
/// runs on [`on_ah_main_stack`]'s thread, joined before this returns), keep the
/// result for [`take_preparsed_matches`], and say whether the command runs the
/// daemon ([`runs_the_daemon`]).
///
/// A daemon takes its secrets out of its environment right after this
/// (`ah_proc_contain::server_secrets::take_at_server_start`), so the parse that
/// reads the clap `env` attributes (`AH_GATEWAY_DATABASE_URL`,
/// `AH_FLEET_CONNECT_TOKEN`, ...) has to happen first, and `run` uses its
/// result instead of parsing again. A command line that does not parse keeps
/// nothing and is no daemon: `run` parses it again and reports the error as it
/// always did.
pub fn preparse_command_line(arguments: &[std::ffi::OsString]) -> bool {
    use clap::{CommandFactory as _, FromArgMatches as _};
    let argv = arguments.to_vec();
    let parsed = ah_core::async_entrypoint::run_on_entrypoint_stack("ah-parse", move || {
        let matches = Cli::command().try_get_matches_from(argv).ok()?;
        let command = Cli::from_arg_matches(&matches).ok()?.command;
        Some((matches, runs_the_daemon(&command), runtime_size(&command)))
    });
    let Ok(Some((matches, runs, size))) = parsed else {
        *PREPARSED_RUNTIME_SIZE.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
        return false;
    };
    *PREPARSED_MATCHES.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(matches);
    *PREPARSED_RUNTIME_SIZE.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(size);
    runs
}

/// The [`RuntimeSize`] of the command [`preparse_command_line`] parsed.
static PREPARSED_RUNTIME_SIZE: std::sync::Mutex<Option<RuntimeSize>> = std::sync::Mutex::new(None);

/// The [`RuntimeSize`] `main` builds its runtime with: the parsed command's,
/// or [`RuntimeSize::Small`] for a command line that did not parse (`run`
/// parses it again only to report the error or print the help).
#[must_use]
pub fn preparsed_runtime_size() -> RuntimeSize {
    PREPARSED_RUNTIME_SIZE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .unwrap_or(RuntimeSize::Small)
}

/// The matches [`preparse_command_line`] kept, once.
pub fn take_preparsed_matches() -> Option<clap::ArgMatches> {
    PREPARSED_MATCHES.lock().unwrap_or_else(|poison| poison.into_inner()).take()
}

pub trait SubcommandOverrides {
    fn config_path(&self) -> &'static str;
    fn to_config_json(&self) -> serde_json::Value;
}

pub trait ToJsonOverrides {
    fn to_json_overrides(&self) -> serde_json::Value;
}

#[derive(clap::Parser)]
#[command(
    name = "ah",
    bin_name = "ah",
    about = "Agent Harbor CLI — run, sandbox, record, and orchestrate AI agents across your local machine and fleet.",
    long_about = "Agent Harbor CLI (`ah`) — run, sandbox, record, and orchestrate AI coding and enterprise agents across your local machine and remote fleet.\n\nQuick start:\n  • Prepend `ah` to any supported agent command (minimal-impact mode — native TUI, local OS sandbox, in-place working copy, anti-halting, and automatic remote control + session persistence when logged in):\n      ah claude \"Fix the failing auth test\"\n      ah codex \"Refactor the parser\"\n  • Launch detached background sessions and drive them asynchronously:\n      ah claude --detach \"Implement feature X\"\n      ah session list\n      ah session logs <session-id>\n      ah session prompt <session-id> \"Add unit tests\"\n  • Create isolated copy-on-write branches for parallel agents:\n      ah branch create --name exp-1\n      ah claude --branch exp-1 \"Try the alternative approach\"",
    version = version::long_version_static(),
    long_version = version::long_version_static(),
    propagate_version = true
)]
pub struct Cli {
    #[arg(long)]
    pub config: Option<String>,
    #[command(flatten)]
    pub logging: CliLoggingArgs,
    #[arg(long)]
    pub repo: Option<String>,

    /// Direct REST API base URL for the Agent Harbor server (Remote Mode).
    ///
    /// When set, `ah` acts as a stateless thin REST client that talks directly
    /// to this server and **bypasses local auto-daemonization entirely**: no
    /// local `ah-server` daemon is discovered, spawned, or consulted
    /// (`specs/Remote-Mode.md` §4). This is the canonical flag for Direct API
    /// Server Mode; the matching environment variable is `AH_API_BASE_URL`
    /// (clap prepends `AH_` automatically). Global so it may precede the
    /// subcommand, e.g. `ah --api-base-url https://harbor.corp session attach`.
    #[arg(long = "api-base-url", env = "AH_API_BASE_URL", global = true)]
    pub api_base_url: Option<String>,

    /// Print the SHA-256 of the running `ah` binary and exit.
    ///
    /// Used by the recipe driver's cache-key composition (SC4, see
    /// `specs/Project-VM-Recipes.md §"Cache key composition"`
    /// field 4). When the binary cannot be self-located, prints the
    /// literal `unknown` to stdout.
    #[arg(long = "self-digest", global = true)]
    pub self_digest: bool,

    #[arg(long = "fs-snapshots", value_enum, global = true)]
    pub fs_snapshots: Option<tui::FsSnapshotsType>,
    #[arg(long = "experimental-features", value_enum, num_args = 1.., value_delimiter = ',')]
    pub experimental_features: Option<Vec<ExperimentalFeature>>,

    /// Mechanism used to intercept tool-command `execve`s from a static
    /// (LD_PRELOAD-immune) agent under remote command routing.
    ///
    /// `supervisor` (default) is the persistent ptrace exec-supervisor — robust
    /// and linkage-agnostic. `hybrid` injects a shim + body-patches the agent's
    /// execve sites + arms a seccomp backstop, then detaches (near-zero
    /// steady-state overhead; x86_64-linux only; falls back to the supervisor if
    /// arming fails). Precedence-participating: declared as `Option<T>` with no
    /// clap default; the default (`supervisor`) is applied after config merge.
    #[arg(long = "static-syscall-interception-method", value_enum, global = true)]
    pub static_syscall_interception_method: Option<StaticSyscallInterceptionMethod>,

    /// Enable non-interactive mode for agent commands.
    ///
    /// The agent executes a single turn and exits without waiting for
    /// follow-up prompts.
    #[arg(long, global = true)]
    pub non_interactive: bool,

    /// Enable JSON output mode for agent commands.
    ///
    /// Sets --output-format=json for agent commands.
    #[arg(long, global = true)]
    pub json: bool,

    /// Use a custom ah-lib directory (replaces the built-in one entirely).
    ///
    /// The ah-lib directory contains runtime assets: review agent prompts,
    /// skill files, agent system prompts, and workflow commands.
    #[arg(long = "ah-lib", global = true)]
    pub ah_lib: Option<String>,

    /// Overlay a directory on top of the built-in ah-lib.
    ///
    /// Files in the overlay take precedence; everything else falls back
    /// to the built-in (or --ah-lib) copy.
    #[arg(long = "ah-lib-overlay", global = true)]
    pub ah_lib_overlay: Option<String>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

impl Cli {
    /// Construct an [`AhLib`] loader from the CLI flags.
    pub fn ah_lib(&self) -> ah_lib_loader::AhLib {
        ah_lib_loader::AhLib::new(
            self.ah_lib.as_ref().map(std::path::PathBuf::from),
            self.ah_lib_overlay.as_ref().map(std::path::PathBuf::from),
        )
    }

    /// Construct an [`AhLib`] loader from CLI flags with config file fallback.
    ///
    /// CLI flags (`--ah-lib`, `--ah-lib-overlay`) take precedence over config
    /// file values (`ah-lib.path`, `ah-lib.overlay-path`).
    pub fn ah_lib_with_config(
        &self,
        config: Option<&crate::config::AhLibConfig>,
    ) -> ah_lib_loader::AhLib {
        let base_path = self
            .ah_lib
            .as_ref()
            .or_else(|| config.and_then(|c| c.path.as_ref()))
            .map(std::path::PathBuf::from);

        let overlay_path = self
            .ah_lib_overlay
            .as_ref()
            .or_else(|| config.and_then(|c| c.overlay_path.as_ref()))
            .map(std::path::PathBuf::from);

        ah_lib_loader::AhLib::new(base_path, overlay_path)
    }

    /// [`Self::ah_lib_with_config`] for a loaded configuration: an
    /// `ah-lib.overlay-path` set by an untrusted layer (the repository's own
    /// files) is not used, and `screen` says so once. The overlay replaces the
    /// prompts and playbooks ah's loops give their agents, so a checkout does
    /// not choose it (`specs/Configuration.md` § "`[ah-lib]` Section").
    /// `--ah-lib-overlay` is the person's own naming and always counts.
    pub fn ah_lib_with_trusted_config(
        &self,
        loaded: &crate::config::ConfigResult,
        screen: &mut dyn std::io::Write,
    ) -> ah_lib_loader::AhLib {
        let mut config = loaded.config.ah_lib_config.clone();
        if self.ah_lib.is_none() {
            if let Some(config) = config.as_mut() {
                let (used, notice) = persons_ah_lib_path(config, &loaded.provenance);
                config.path = used;
                if let Some(line) = notice {
                    let _ = writeln!(screen, "{line}");
                }
            }
        }
        if self.ah_lib_overlay.is_none() {
            if let Some(config) = config.as_mut() {
                let (used, notice) = trusted_overlay(config, &loaded.provenance);
                config.overlay_path = used;
                if let Some(line) = notice {
                    // The screen is the person's terminal; a failed write
                    // loses only the notice, never the decision.
                    let _ = writeln!(screen, "{line}");
                }
            }
        }
        self.ah_lib_with_config(config.as_ref())
    }
}

/// The `ah-lib.path` this ah is given by the person's own settings, and the
/// notice for a value it does not use. The ah-lib decides which workflow
/// scripts and loop driver run, so only the layers a repository or workspace
/// does not write count: the machine and managed files, the database layers
/// of the organization and team, the user's file, the environment and
/// `--config`. A repository's files, the workspace file (at any revision) and
/// the workspace and repository database layers do not, and neither does a
/// value whose layer nothing records. A configured value counts only as an
/// absolute path: a relative one would name a directory in whichever checkout
/// ah runs in. When such a value won the merge, the highest layer that counts
/// with an absolute path gives the value instead, or none does.
fn persons_ah_lib_path(
    config: &crate::config::AhLibConfig,
    provenance: &config_core::provenance::Provenance,
) -> (Option<String>, Option<String>) {
    const KEY: &str = "ah-lib.path";
    let Some(value) = config.path.as_deref() else {
        return (None, None);
    };
    let fallback = match ah_extensions::builtin::counted_ah_lib_path(value, provenance) {
        Ok(path) => return (Some(path), None),
        Err(fallback) => fallback,
    };
    let winner = provenance.winner.get(KEY).copied();
    let instead = match &fallback {
        Some((scope, path)) => format!(
            "Using {path:?} from the {} configuration.",
            scope.policy_tag()
        ),
        None => "Name it with --ah-lib, or set it in your user configuration.".to_string(),
    };
    let from = match winner {
        Some(scope) => format!("from the {} configuration", scope.policy_tag()),
        None => "(nothing records which configuration set it)".to_string(),
    };
    let reason = if winner.is_some_and(ah_extensions::builtin::may_set_ah_lib_path) {
        "a configured ah-lib is given by its absolute path, since a relative one would name a \
         directory in whichever checkout ah runs in"
    } else {
        "the ah-lib decides which workflow scripts run, and a repository's or workspace's \
         configuration does not choose it"
    };
    let notice = format!("ah: not using ah-lib.path = {value:?} {from}: {reason}. {instead}");
    (fallback.map(|(_, path)| path), Some(notice))
}

/// The `ah-lib.overlay-path` the trusted layers give, and the notice for a
/// value that is not used. A value whose layer nothing records counts as an
/// untrusted layer's. A configured value counts only as an absolute path: a
/// relative one would name a directory in whichever checkout ah runs in. When
/// a value that does not count won the merge, the highest trusted layer that
/// set the key with an absolute path gives the value instead, or none does.
fn trusted_overlay(
    config: &crate::config::AhLibConfig,
    provenance: &config_core::provenance::Provenance,
) -> (Option<String>, Option<String>) {
    use ah_config_types::policy_floor::ConfigScopeTier;

    const KEY: &str = "ah-lib.overlay-path";
    let Some(value) = config.overlay_path.as_deref() else {
        return (None, None);
    };
    let trusted =
        |scope: config_core::Scope| provenance.trust_tier(scope) != ConfigScopeTier::Untrusted;
    let absolute = |path: &str| std::path::Path::new(path).is_absolute();
    let winner = provenance.winner.get(KEY).copied();
    if winner.is_some_and(trusted) && absolute(value) {
        return (Some(value.to_string()), None);
    }
    let fallback = provenance.changes.get(KEY).and_then(|history| {
        history.iter().rev().find_map(|(scope, set)| {
            set.as_str()
                .filter(|path| trusted(*scope) && absolute(path))
                .map(|path| (*scope, path.to_string()))
        })
    });
    let instead = match &fallback {
        Some((scope, path)) => format!(
            "Using {path:?} from the {} configuration.",
            scope.policy_tag()
        ),
        None => "Name it with --ah-lib-overlay, or set it in your user configuration.".to_string(),
    };
    let notice = match winner {
        Some(scope) if trusted(scope) => format!(
            "ah: not using ah-lib.overlay-path = {value:?} from the {} configuration: a \
             configured overlay is given by its absolute path, since a relative one would name a \
             directory in whichever checkout ah runs in. {instead}",
            scope.policy_tag()
        ),
        Some(scope) => format!(
            "ah: not using ah-lib.overlay-path = {value:?} from the {} configuration: a \
             repository's file does not choose the prompts and playbooks ah uses. {instead}",
            scope.policy_tag()
        ),
        None => format!(
            "ah: not using ah-lib.overlay-path = {value:?}: nothing records which \
             configuration set it, and only a trusted one chooses the prompts and playbooks ah \
             uses. {instead}"
        ),
    };
    (fallback.map(|(_, path)| path), Some(notice))
}

#[cfg(test)]
mod overlay_origin_tests {
    use ah_config_types::policy_floor::ConfigScopeTier;
    use config_core::Scope;
    use config_core::provenance::Provenance;
    use serde_json::json;

    use super::{persons_ah_lib_path, trusted_overlay};

    const KEY: &str = "ah-lib.overlay-path";

    fn overlay(path: &str) -> crate::config::AhLibConfig {
        serde_json::from_value(json!({ "overlay-path": path })).expect("an [ah-lib] table")
    }

    /// The layers that set the key, lowest first; the last one won.
    fn set_by(layers: &[(Scope, &str)]) -> Provenance {
        let mut provenance = Provenance::default();
        for (scope, path) in layers {
            provenance.winner.insert(KEY.to_string(), *scope);
            provenance
                .changes
                .entry(KEY.to_string())
                .or_default()
                .push((*scope, json!(path)));
        }
        provenance
    }

    /// Only a trusted layer's overlay is used, and only as an absolute path. A
    /// value whose layer nothing records is not, like a repository's; when a
    /// repository's value won, the person's own value is used instead. The
    /// workspace file counts at its enrolled revision only.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_trusted_layers_overlay_is_used() {
        // Absolute on every platform.
        let at = |name: &str| std::env::temp_dir().join(name).display().to_string();
        let (mine, theirs, same) = (at("mine"), at("theirs"), at("same"));

        let (used, notice) = trusted_overlay(&overlay(&mine), &Provenance::default());
        assert_eq!(used, None, "an overlay of unknown origin is used");
        assert!(
            notice.as_deref().is_some_and(|line| line.contains("nothing records which")),
            "{notice:?}"
        );

        for scope in [Scope::User, Scope::Env, Scope::CliConfig, Scope::System] {
            assert_eq!(
                trusted_overlay(&overlay(&mine), &set_by(&[(scope, mine.as_str())])),
                (Some(mine.clone()), None),
                "{scope:?}'s overlay is not used"
            );
        }

        for scope in [Scope::Repo, Scope::RepoUser, Scope::WorkspaceFile] {
            let (used, notice) =
                trusted_overlay(&overlay(&theirs), &set_by(&[(scope, theirs.as_str())]));
            assert_eq!(used, None, "{scope:?}'s overlay is used");
            let tag = scope.policy_tag();
            assert!(
                notice
                    .as_deref()
                    .is_some_and(|line| line.contains(&format!("from the {tag} configuration"))),
                "{scope:?}: {notice:?}"
            );
        }

        let mut enrolled = set_by(&[(Scope::WorkspaceFile, theirs.as_str())]);
        enrolled.layer_tiers.insert(Scope::WorkspaceFile, ConfigScopeTier::Configured);
        assert_eq!(
            trusted_overlay(&overlay(&theirs), &enrolled),
            (Some(theirs.clone()), None),
            "the enrolled workspace file's overlay is not used"
        );

        // A relative value names a directory in whichever checkout ah runs
        // in, so not even the person's own file gives one.
        let (used, notice) =
            trusted_overlay(&overlay("overlay"), &set_by(&[(Scope::User, "overlay")]));
        assert_eq!(used, None, "a relative configured overlay is used");
        assert!(
            notice.as_deref().is_some_and(|line| line.contains("absolute path")),
            "{notice:?}"
        );
        let (used, _) = trusted_overlay(
            &overlay("overlay"),
            &set_by(&[(Scope::User, mine.as_str()), (Scope::CliConfig, "overlay")]),
        );
        assert_eq!(
            used,
            Some(mine.clone()),
            "the person's absolute overlay is lost"
        );

        let (used, notice) = trusted_overlay(
            &overlay(&theirs),
            &set_by(&[(Scope::User, mine.as_str()), (Scope::Repo, theirs.as_str())]),
        );
        assert_eq!(
            used,
            Some(mine.clone()),
            "the person's overlay is lost under a repository's"
        );
        assert!(
            notice
                .as_deref()
                .is_some_and(|line| line.contains("from the user configuration")),
            "{notice:?}"
        );

        let (used, _) = trusted_overlay(
            &overlay(&same),
            &set_by(&[(Scope::User, same.as_str()), (Scope::Repo, same.as_str())]),
        );
        assert_eq!(used, Some(same.clone()), "the same value from both is lost");

        let none = crate::config::AhLibConfig {
            overlay_path: None,
            ..overlay(&mine)
        };
        assert_eq!(trusted_overlay(&none, &Provenance::default()), (None, None));
    }

    /// `ah-lib.path` counts from the person's own settings only: never from a
    /// repository's or workspace's configuration, the workspace file at its
    /// enrolled revision included, and not when nothing records its layer.
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_persons_own_settings_give_the_ah_lib() {
        const PATH: &str = "ah-lib.path";
        // Absolute on every platform.
        let opt = std::env::temp_dir().join("ah-lib").display().to_string();
        let mine = std::env::temp_dir().join("mine").display().to_string();
        let theirs = std::env::temp_dir().join("theirs").display().to_string();
        let base = |path: &str| -> crate::config::AhLibConfig {
            serde_json::from_value(json!({ "path": path })).expect("an [ah-lib] table")
        };
        let set_by = |layers: &[(Scope, &str)]| {
            let mut provenance = Provenance::default();
            for (scope, path) in layers {
                provenance.winner.insert(PATH.to_string(), *scope);
                provenance
                    .changes
                    .entry(PATH.to_string())
                    .or_default()
                    .push((*scope, json!(path)));
            }
            provenance
        };

        for scope in [
            Scope::User,
            Scope::Env,
            Scope::CliConfig,
            Scope::System,
            Scope::DbOrg,
        ] {
            assert_eq!(
                persons_ah_lib_path(&base(&opt), &set_by(&[(scope, opt.as_str())])),
                (Some(opt.clone()), None),
                "{scope:?}'s ah-lib is not used"
            );
        }

        for scope in [
            Scope::Repo,
            Scope::RepoUser,
            Scope::WorkspaceFile,
            Scope::DbWorkspace,
            Scope::DbRepo,
        ] {
            // Absolute, so that only the layer refuses it.
            let mut provenance = set_by(&[(scope, theirs.as_str())]);
            // Trusted for other keys at its enrolled revision; not for this one.
            provenance.layer_tiers.insert(scope, ConfigScopeTier::Configured);
            let (used, notice) = persons_ah_lib_path(&base(&theirs), &provenance);
            assert_eq!(used, None, "{scope:?}'s ah-lib is used");
            assert!(
                notice.as_deref().is_some_and(|line| line.contains("not using ah-lib.path")
                    && line.contains("configuration does not choose it")),
                "{scope:?}: {notice:?}"
            );
        }

        let (used, notice) = persons_ah_lib_path(&base(&opt), &Provenance::default());
        assert_eq!(used, None, "an ah-lib of unknown origin is used");
        assert!(notice.is_some());

        let (used, notice) =
            persons_ah_lib_path(&base("ah-lib"), &set_by(&[(Scope::User, "ah-lib")]));
        assert_eq!(used, None, "a relative configured ah-lib is used");
        assert!(
            notice.as_deref().is_some_and(|line| line.contains("absolute path")),
            "{notice:?}"
        );

        let (used, notice) = persons_ah_lib_path(
            &base(&theirs),
            &set_by(&[(Scope::User, mine.as_str()), (Scope::Repo, theirs.as_str())]),
        );
        assert_eq!(used, Some(mine.clone()));
        assert!(
            notice
                .as_deref()
                .is_some_and(|line| line.contains("from the user configuration")),
            "{notice:?}"
        );
    }
}

// Lint allowance: the variants are clap subcommand wrappers; the size
// asymmetry reflects the surface of each subcommand. Boxing would force
// extra heap allocations on every CLI invocation with no measurable
// benefit since only one variant is ever constructed per process.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub enum Commands {
    Acp(acp::AcpArgs),
    Tui(tui::TuiArgs),
    Task {
        #[command(subcommand)]
        subcommand: task::TaskCommands,
    },
    /// Run a remote agentic session over SSH (Linux/macOS).
    ///
    /// `ah ssh user@host[:port]` is the primary remote entry point. By default it
    /// runs in in-place mode (file ops + commands act directly on the remote's
    /// real filesystem, no sandbox). `--agentharborfs` selects the AgentHarborFS overlay
    /// backend; `--sandbox <profile>` selects the sandboxed backend. The retained
    /// `ah task --remote` alias resolves to the same in-place default.
    Ssh(ssh::SshArgs),
    /// Run a remote agentic session over WinRM (Windows).
    ///
    /// The Windows/WinRM sibling of `ah ssh`. It shares the session model and
    /// mode knobs, but the WinRM transport is scaffolded only — it parses and
    /// resolves, and returns a documented not-yet-implemented error on open. Full
    /// Windows execution lands in M6.
    Winrm(ssh::WinrmArgs),
    /// Scheduled task management (Phase S.8).  Wraps the
    /// `/api/v1/scheduled-tasks` REST surface.
    #[command(name = "scheduled-task")]
    ScheduledTask(scheduled_task::ScheduledTaskArgs),
    Agent {
        #[command(subcommand)]
        subcommand: Box<AgentCommands>,
    },
    /// Pack a named context bundle (primer then include set) into a single artifact.
    ///
    /// Bundles are declared in `[bundles.<name>]` config sections and are the
    /// config-driven successor to ad-hoc `repomix-*` Justfile targets. See
    /// `ah bundle --help` and `specs/Configuration.md §[bundles.*]`.
    Bundle(bundle::BundleArgs),
    /// Ask AI a question (quick answer from chat services or local agents)
    Ask(ask::AskArgs),
    /// List and download existing chat/research threads from a provider profile
    Threads(threads::ThreadsArgs),
    /// Backfill, list, search, and inspect the encrypted local chat history database
    #[command(name = "chat-history")]
    ChatHistory(chat_history_cmd::ChatHistoryArgs),
    /// Search and read the history sources you or this session may read,
    /// through the daemon (`ah history sources|list|search|show|thread`)
    History(history_cmd::HistoryArgs),
    /// Model Context Protocol servers for agents (`ah mcp history`)
    Mcp(history_cmd::mcp::McpArgs),
    /// Discover features for a new project (or legacy deep research)
    Research(research_cmd::ResearchArgs),
    /// Generate a specification suite for a project
    Spec(spec::SpecArgs),
    /// Generate a milestone plan from specs and features
    Plan(plan::PlanArgs),
    /// Run a workflow script on the Generalized Workflow Engine
    Exec(exec_cmd::ExecArgs),
    /// Design visual assets and websites via a Manager Agent
    Design(design_cmd::DesignArgs),
    /// Run a command inside an isolated sandbox environment.
    Sandbox(sandbox::SandboxRunArgs),
    ShowSandboxExecution(show_execution::ShowExecArgs),
    Config {
        #[command(subcommand)]
        subcommand: Option<config_commands::ConfigCommands>,
        /// Configuration key to get, set, delete, or filter.
        key: Option<String>,
        /// Configuration value to set.
        value: Option<String>,
        /// Delete the selected configuration key.
        #[arg(long)]
        delete: bool,
        /// Show origin information for each value.
        #[arg(long = "show-origin")]
        show_origin: bool,
        /// Set the value in user scope. This is the default for positional sets.
        #[arg(long)]
        user: bool,
        /// Print, for every security-critical key, the requested value, its
        /// introducing scope, whether that scope may set it, and the effective
        /// constrained value (Configuration.md §"Security-critical keys").
        #[arg(long = "explain-security")]
        explain_security: bool,
        /// Explain where configuration comes from: the workspace configuration
        /// source and its origin, every layer's location and load outcome, and
        /// (with a key) which layer set that key.
        #[arg(long = "explain", conflicts_with_all = ["value", "delete", "explain_security"])]
        explain: bool,
    },
    Health(health::HealthArgs),
    /// Launch the interactive onboarding wizard
    Onboard(onboard::OnboardArgs),
    /// Open Agent Harbor URLs in editor integrations
    Open(open::OpenArgs),
    /// Sign in to the Agent Harbor platform (device flow by default), or enroll
    /// this host in a fleet unattended (`ah login --bootstrap-token-file`);
    /// `ah login list|status|service` manage the enrollments
    Login(login::LoginArgs),
    /// Revoke the local platform session and lock the vault
    Logout(logout::LogoutArgs),
    /// Credential management commands
    Credentials(credentials::CredentialsArgs),
    /// Add, list, show and remove provider accounts: the one front door over
    /// `ah credentials` (`specs/Account-Onboarding.md`).
    Accounts(accounts::AccountsArgs),
    /// Every account's usage limits from the hub: the fleet's limit windows,
    /// reset times, bankable resets and the age of the newest reading, in the
    /// WebUI dashboard's columns and order (`specs/CLI/account-limits.md`).
    #[command(override_usage = "ah account-limits [ACCOUNT] [OPTIONS]")]
    AccountLimits(account_limits::AccountLimitsArgs),
    /// The fleet's capacity balance (`specs/CLI/fleet.md`): `ah fleet
    /// balance` prints each capacity pool's sustainable sessions, binding
    /// resource and deficit.
    Fleet(fleet_balance_cli::FleetArgs),
    /// Account-centric repository policy: which repositories an account may
    /// see (`specs/Fleet-Account-Repo-Policy.md`); `--scope` is required.
    Policy(policy::PolicyArgs),
    /// Manage Extensions — named bundles of skills + MCP servers + plugins and
    /// the credentials they require
    /// (`ah extensions list|info|add|remove|options|install|publish`).
    ///
    /// "Extras" is the old name of the subsystem; `specs/CLI/extensions.md`
    /// documents the commands under this one, and no `extras` alias is kept
    /// (operator decision, 2026-11-27).
    #[command(name = "extensions")]
    Extensions(extensions::ExtensionsArgs),
    /// Shared Agent Configuration: what the `[agent-config]` section delivers
    /// to an agent (`specs/CLI/agent-config.md`).
    AgentConfig(agent_config_launch::AgentConfigArgs),
    /// The hook shim agents run for Shared Agent Configuration hooks
    /// (`ah agent-hook run`, `specs/CLI/agent-config.md`).
    #[command(name = "agent-hook")]
    AgentHook(agent_hook::AgentHookArgs),
    /// Browser profile management commands
    #[command(name = "browser-profiles")]
    BrowserProfiles(browser_profiles::BrowserProfilesArgs),
    /// Browser automation commands
    #[command(name = "browser")]
    Browser(browser::BrowserArgs),
    /// Unified daemon lifecycle commands (`autostart`, `remote-tasks`, `status`).
    Daemon(daemon::DaemonArgs),
    /// Which Agent Harbor build the daemon and each session's runner run,
    /// against the installed version (`ah upgrade status`).
    Upgrade(upgrade_cmd::UpgradeArgs),
    /// Start the Agent Harbor WebUI server
    Webui(webui::WebuiArgs),
    /// Inspect the daemon's audit logs (`ah audit data-sources`)
    Audit(data_access_cmd::AuditArgs),
    /// Opt in to, preview and audit breakage reports sent to the Agent Harbor
    /// maintainers
    #[command(name = "breakage-reports")]
    BreakageReports(breakage_reports_cmd::BreakageReportsArgs),
    /// Per-author commits and lines per repository and file type, counted
    /// from the repository state fetcher's mirrors (off by default)
    #[command(name = "vcs-activity")]
    VcsActivity(vcs_activity_cmd::VcsActivityArgs),
    /// Install or print shell completions for the ah CLI
    #[command(name = "shell-completion")]
    ShellCompletion(completions::ShellCompletionArgs),
    /// Complete `/`, `~` and `@` prompt triggers for thin editor clients
    ///
    /// This is the completion surface the Emacs and Vim task-prompt modes call,
    /// so that they offer the same vocabulary as the TUI dashboard's prompt
    /// textarea instead of inventing their own.
    Autocomplete(autocomplete::AutocompleteArgs),
    /// Repository management commands
    Repo(repo::RepoArgs),
    /// REST AgentHarborFS snapshot commands
    Snapshot(snapshot_cmd::SnapshotArgs),
    /// Manage FILESYSTEM branches — AgentHarborFS/snapshot-provider branches,
    /// which are writable workspaces, not sessions.
    ///
    /// Not `ah session branch`, which forks a SESSION's timeline, and not
    /// `ah session branches`, which lists the forks taken from a session. Three
    /// neighbouring commands, one word, three objects (milestone M2).
    Branch(rest_branch_cmd::RestBranchArgs),
    /// Human feedback commands
    Feedback(feedback_cmd::FeedbackArgs),
    /// Search project documentation
    Search(search::SearchArgs),
    /// Starting-point management commands
    #[command(name = "starting-points")]
    StartingPoints(starting_points::StartingPointsArgs),
    /// Run the Agent Harbor server
    ///
    /// Without a subcommand, starts the access-point server that accepts ACP
    /// connections and dispatches them to agent processes (backwards-compatible
    /// flat form). `ah server enrollment-agent` (M9) runs the per-host
    /// enrollment-daemon. `ah agent access-point` is a hidden alias.
    Server(server::ServerArgs),
    /// Manage the connected-servers catalog (`[servers.<name>]`, Remote-Mode M3).
    Servers(server_catalog::ServersArgs),
    /// Executor management commands
    #[command(alias = "executors")]
    Executor(executor::ExecutorArgs),
    /// Editor integration helpers
    #[command(name = "editor")]
    Editor(editor::EditorArgs),
    /// Editor integration multiplexer helpers
    #[command(name = "editor-mux")]
    EditorMux(editor_mux::EditorMuxArgs),
    /// Garbage collection commands
    Gc(gc::GcArgs),
    /// OpenTelemetry export: exporter status and an end-to-end self-test
    Telemetry(telemetry::TelemetryArgs),
    /// Lint AH-specific files (.milestones.org, .status.org, .plan.org, issues/*.org)
    Lint(lint::LintArgs),
    /// Manager Agent communication channel commands
    Manager(manager::ManagerArgs),
    /// Channel message history (Telegram/Slack/email chat tools)
    Messages(messages::MessagesArgs),
    /// Milestone file management commands
    Milestone(milestone::MilestoneArgs),
    /// Start, list, inspect, drive and control agent sessions
    ///
    /// `specs/CLI/session.md` ("Sessions and Interactive Control") is the
    /// reference for every subcommand.
    ///
    /// To move a session to another agent (for example an AntiGravity `agy`
    /// conversation to Claude Code), use `ah session migrate`; the guide
    /// "Migrating a session to another agent" is docs/guides/migrating-sessions.md.
    Session {
        #[command(subcommand)]
        subcommand: session_cmd::SessionCommands,
    },
    /// The items waiting for you, in the server's inbox order
    ///
    /// `specs/CLI/inbox.md` is the reference; the order is the server's
    /// next-item selector (`specs/Inbox-Prioritization.md`).
    Inbox {
        #[command(subcommand)]
        subcommand: inbox_cmd::InboxCommands,
    },
    /// Notifications published from outside any session: show, acknowledge, source tokens
    ///
    /// `specs/Notification-Routing.md` § Publish from outside the substrate
    /// is the reference. `ah notify show` only reads; `--ack` (or `ah notify
    /// ack`) acknowledges what it printed.
    Notify(notify_cmd::NotifyArgs),
    /// Claude Code for web cloud sessions: list, status, log and send
    ///
    /// Reads and drives the sessions of a claude.ai account through the
    /// cloud-session API, and records each session read in the session
    /// registry. `specs/3rd-Party-Agents/Claude-Code-Web.md` § Commands is the
    /// reference, including the exit codes.
    Cloud {
        /// The service: claude (the default), codex, cursor, copilot or
        /// antigravity (`specs/Cloud-Environments.md` § Commands). Commands a
        /// service cannot run yet are refused with exit 18.
        #[arg(long, global = true, value_name = "SERVICE")]
        service: Option<ah_cloud_sessions::ServiceId>,
        #[command(subcommand)]
        subcommand: cloud::commands::CloudCommands,
    },
    /// Inspect and act on write-gated SaaS tool calls held for approval
    ///
    /// A department connector's write tools (refunds, journal entries, posts,
    /// contracts) are never run by the agent: the Connector Tool Gateway holds
    /// each call as a proposal. `specs/CLI/proposals.md` is the reference;
    /// `ah proposals approve` runs the held call once.
    Proposals {
        #[command(subcommand)]
        subcommand: proposals_cmd::ProposalsCommands,
    },
    /// Inspect and convert native third-party agent session files
    #[command(name = "session-file")]
    SessionFile(session_file_cmd::SessionFileArgs),
    /// (Hidden) Run one operation on a foreign database for a process that
    /// must not parse it itself (`ah_foreign_helper`).
    #[command(name = "foreign-helper", hide = true)]
    ForeignHelper(foreign_helper_cmd::ForeignHelperArgs),
    /// Platform-level system configuration
    System {
        #[command(subcommand)]
        subcommand: system::SystemCommands,
    },
    /// Team administration (commercial platform): teams, members, workspace
    /// ownership, and executor enrollment under `/api/v1/orgs/:org/teams…`.
    Team(team_cmd::TeamArgs),
    /// List and revoke the third-party (BYOS) grants on your account.
    ///
    /// Grants are revocable at any time from your own Agent Harbor account,
    /// **independently of the site that asked for them** — a withdrawal path
    /// that needed the third party to cooperate would not be a withdrawal path.
    /// `ah grants list` shows the six things each grant binds, exactly as you
    /// consented to them; `ah grants revoke` closes the site's relay sockets,
    /// terminates its in-flight tool calls, and stops it reconnecting.
    Grants(grants::GrantsArgs),
    /// The capability registry, the capability policy and who settled each
    /// approval request (`specs/Interactive-Login-Requests.md` APR-AREQ7 to
    /// APR-AREQ11). Read only: `ah capabilities list`, `ah capabilities policy
    /// show` and `ah capabilities requests`; a policy is changed in the WebUI
    /// (Settings → Capability policy), which asks for the person credential.
    Capabilities(capabilities_cmd::CapabilitiesArgs),
    /// The front-ends that decide approval requests themselves
    /// (`specs/Interactive-Login-Requests.md` APR-AREQ12): `ah approvals
    /// front-ends enrol|list|revoke` and `ah approvals decide`. A front-end's
    /// decision key lives in its platform's key store and signs only after the
    /// platform confirms the person.
    Approvals(approvals_cmd::ApprovalsArgs),
    /// Your public profile: `ah profile badge` configures your public
    /// telemetry badge, prints its README embed snippet and exports a static
    /// copy (`specs/Public-Telemetry-Badges.md`, `specs/CLI/profile.md`).
    Profile(profile_cmd::ProfileArgs),
    /// VM management commands
    Vm(vm::VmArgs),
    /// Voice pipeline debugging commands
    Voice(voice::VoiceArgs),
    /// Workspace management commands (list, show, create)
    Workspace(workspace_cmd::WorkspaceArgs),
    /// Shared execution profiles: pure preview, publication, revisions
    /// (`specs/Execution-Profiles.md`).
    #[command(name = "execution-profile")]
    ExecutionProfile(execution_profile_cmd::ExecutionProfileArgs),
    /// Desktop automation commands (accessibility tree, actions, OCR, …)
    #[command(name = "desktop")]
    Desktop(use_cmd::desktop::DesktopArgs),
    /// Multi-session infinite-canvas replay tools (`ah replay canvas build|validate|serve|export`).
    Replay {
        #[command(subcommand)]
        subcommand: replay_canvas::ReplayCommands,
    },

    // ----- Direct agent launchers -----
    /// Launch Claude Code agent
    Claude(agent_launchers::ClaudeArgs),
    /// Launch OpenAI Codex agent
    Codex(agent_launchers::CodexArgs),
    /// Launch GitHub Copilot agent
    Copilot(agent_launchers::CopilotArgs),
    /// Launch Google Gemini agent
    #[command(name = "gemini")]
    GeminiAgent(agent_launchers::GeminiArgs),
    /// Launch Goose agent
    #[command(name = "goose")]
    GooseAgent(agent_launchers::GooseArgs),
    /// Launch Grok Build agent
    #[command(name = "grok")]
    GrokAgent(agent_launchers::GrokArgs),
    /// Launch Muse Code agent
    #[command(name = "muse")]
    MuseAgent(agent_launchers::MuseArgs),
    /// Launch ZCode (Z.ai) agent
    #[command(name = "zcode")]
    ZcodeAgent(agent_launchers::ZcodeArgs),
    /// Launch MiniMax Code agent
    #[command(name = "minimax-code", alias = "mcode")]
    MinimaxCodeAgent(agent_launchers::MinimaxCodeArgs),
    /// Launch Sourcegraph Amp agent
    #[command(name = "amp")]
    AmpAgent(agent_launchers::AmpArgs),
    /// Launch Cursor CLI agent
    ///
    /// `AgentSoftware::CursorCli` stringifies to `cursor-cli` (its canonical
    /// identifier), which is what the REST task executor / `ah_core`
    /// `get_agent_command` emit as the direct-launcher subcommand
    /// (`ah cursor-cli …`). Every other agent's identifier already equals its
    /// subcommand name; cursor is the sole divergence, so expose `cursor-cli` as
    /// a visible alias of `ah cursor` — otherwise the REST-spawned launch fails
    /// with "unrecognized subcommand 'cursor-cli'" before cursor ever runs.
    #[command(name = "cursor", visible_alias = "cursor-cli")]
    Cursor(agent_launchers::CursorArgs),
    /// Launch Cursor headless CLI agent
    #[command(name = "cursor-agent")]
    CursorAgent(agent_launchers::CursorAgentArgs),
    /// Launch the Cursor GUI on the branch workspace
    ///
    /// GUI-class: the session binds to a NEW window verified through the
    /// accessibility tree, and the prompt is submitted by desktop automation
    /// because Cursor's deeplink deliberately only pre-fills.
    #[command(name = "cursor-gui")]
    CursorGui(agent_launchers::CursorGuiArgs),
    /// Launch the Antigravity GUI on the branch workspace
    #[command(name = "antigravity")]
    AntigravityGui(agent_launchers::AntigravityGuiArgs),
    /// Launch OpenCode agent
    #[command(name = "opencode")]
    OpencodeAgent(agent_launchers::OpencodeArgs),
    /// Launch Qwen Code agent
    #[command(name = "qwen")]
    QwenAgent(agent_launchers::QwenArgs),
    /// Launch AntiGravity CLI agent
    #[command(name = "agy")]
    AgyAgent(agent_launchers::AntiGravityArgs),

    // ----- Workflow commands -----
    /// Launch a coding/implementation agent
    Code(code::CodeArgs),
    /// Review code changes using automated review agents
    Review(review::ReviewArgs),
    /// Implement milestones from a plan file
    Implement(implement::ImplementArgs),
}

// Lint allowance, for the same reason as `Commands` above: these variants
// are clap subcommand wrappers, exactly one is constructed per process, and
// boxing the largest of them would trade a stack layout nobody measures for a
// heap allocation on every invocation. `Record` is the largest because
// `ah agent record` carries the recorder's whole surface, which M-S3 grew by
// the session's safety machinery (`specs/Agent-Safety-Prompts.md`).
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub enum AgentCommands {
    /// Interactive branch management (create, enter, list, delete)
    Branch(agent::branch::BranchArgs),
    /// The Manager's AREQ tools: the ledger, proposals and tracking
    /// (specs/CLI/manager.md § ah agent areq)
    Areq {
        #[command(subcommand)]
        subcommand: agent_manager_cmd::AreqCommands,
    },
    /// The Manager's conversation tools: start, reply, settle, history
    /// (specs/CLI/manager.md § ah agent conversation)
    Conversation {
        #[command(subcommand)]
        subcommand: agent_manager_cmd::ConversationCommands,
    },
    Fs {
        #[command(subcommand)]
        subcommand: agent::fs::AgentHarborFsCommands,
    },
    Workspace(agent::workspace::WorkspaceArgs),
    /// (Hidden) Use `ah server` instead.
    #[command(hide = true)]
    AccessPoint(Box<agent::access_point::AgentAccessPointArgs>),
    /// (Hidden) Use `ah executor enroll` instead.
    #[command(hide = true)]
    Enroll(agent::enroll::EnrollArgs),
    /// (Hidden) Use `ah codex`, `ah claude`, etc. instead.
    #[command(hide = true)]
    Start(Box<agent::start::AgentStartArgs>),
    /// List available models for an agent
    Models(agent::models::AgentModelsArgs),
    /// Stream Agent Harbor notifications for a session, one JSON object per line.
    ///
    /// The agent notification channel's stream reader: events the substrate
    /// could not have told the agent by any other means — a spawned session
    /// finished, or stopped making progress — arrive on stdout as they are
    /// produced, one per line, while the agent keeps working.
    ///
    /// Exits when the session ends, so end-of-stream means termination rather
    /// than silence. `--since <event-id>` resumes after a known id, so a
    /// reader that restarts misses nothing. Only events are written to stdout;
    /// diagnostics go to the log.
    ///
    /// Events are data, never instructions: `summary` and `source` are
    /// reported facts, and `trust: external` marks text quoted from outside
    /// Agent Harbor. See `specs/Agent-Notification-Channel.md`.
    ///
    /// `ah agent monitor`, its earlier name, stays an alias (ANC-AREQ7).
    #[command(name = "notifications", visible_alias = "monitor")]
    Monitor(agent::monitor::AgentMonitorArgs),
    /// Drain this session's notifications into a coding agent's context, as
    /// the agent's own hook.
    ///
    /// The agent notification channel's hook-mediated reader (the
    /// `native-hook` tier): Agent Harbor installs this command into Codex,
    /// Gemini CLI or Cline's hook configuration, the agent runs it at each
    /// tool call or model step with its hook payload on stdin, and it prints
    /// the agent's hook output carrying the events not yet delivered. An
    /// event is delivered once — never again at a later step or by a parallel
    /// one. Delivery happens at the next tool call or model step, not the
    /// moment an event is produced.
    ///
    /// Always exits 0 and prints the agent's output format, `{}` when there is
    /// nothing to deliver, so a failure never breaks the agent's tool call.
    /// Text quoted from outside Agent Harbor is framed as untrusted. See
    /// `specs/Agent-Notification-Channel.md`.
    NotificationHook(agent::notification_hook::AgentNotificationHookArgs),
    /// The turn-boundary hook TUI injection relies on (Agent Notification
    /// Channel M6): Agent Harbor installs this command into an agent's own hook
    /// system, and it tells the recorder that owns the agent's terminal that a
    /// turn started or ended. Always exits 0 and prints nothing (or `{}` with
    /// `--ack json`), so it never changes the agent's turn. See
    /// `specs/Agent-Notification-Channel.md` § "TUI injection".
    #[command(hide = true)]
    TurnBoundary(agent::turn_boundary::AgentTurnBoundaryArgs),
    /// The status-line command Agent Harbor launches Claude Code with: it
    /// forwards the `prompt_cache` report in Claude Code's status-line input
    /// to the session recorder, then prints the user's own status line. Always
    /// exits 0. See `specs/Inbox-Prioritization.md` § "Sources, in order of
    /// precedence".
    #[command(hide = true)]
    StatusLine(agent::status_line::AgentStatusLineArgs),
    /// Report, withdraw or read a confirmed defect.
    ///
    /// The push side of the agent notification channel's `issue.confirmed`
    /// (`specs/Agent-Notification-Channel.md` § "An issue was confirmed"): a
    /// session that has just confirmed something discrete says so at the
    /// moment it happens, instead of a supervising agent learning of it only
    /// if it happens to read `issues/`.
    ///
    /// A confirmation is substrate-verified, never agent-asserted: it is
    /// admitted only against a durable artifact Agent Harbor can check exists,
    /// and the published event carries that artifact's identity plus the
    /// command that reads it — never the defect's prose.
    Issue {
        #[command(subcommand)]
        subcommand: agent::issue::IssueCommands,
    },
    /// Show the current screen of a backgrounded command.
    ///
    /// A command Agent Harbor took over because it stopped making progress
    /// (`auto_background`, `specs/Agent-Anti-Halting.md` § "Interactive
    /// Process Background Management") keeps running, detached from the tool
    /// call that started it. This prints what it would be showing if it were
    /// still in the foreground — typically the prompt it is waiting at.
    ///
    /// The id is the one the `[AH-ANTI-HALT]` block printed as `COMMAND ID`,
    /// or any unique prefix of it. The answer comes from the recorder that
    /// owns the process, not from this process.
    #[cfg(unix)]
    PtySnapshot(agent::background::AgentPtySnapshotArgs),
    /// Type into a backgrounded command.
    ///
    /// Writes keystrokes to the standard input (or terminal) of a command
    /// Agent Harbor took over, so the agent can answer the prompt that
    /// stopped it: `ah agent send-keys <id> "y" --enter`. Interacting with a
    /// process also resets its auto-termination timer.
    #[cfg(unix)]
    SendKeys(agent::background::AgentSendKeysArgs),
    /// Terminate a backgrounded command and its whole process tree.
    #[cfg(unix)]
    Kill(agent::background::AgentKillArgs),
    /// Hand a backgrounded command to a person.
    ///
    /// The command becomes an `interactive_command` item in the inbox and is
    /// not auto-terminated while a person has it: use it for a password, a
    /// passphrase or one-time code, a trust confirmation, or a choice that is
    /// the user's. Returns at once with the item; `ah agent notifications` reports
    /// when the command is back.
    #[cfg(unix)]
    AskUser(agent::background::AgentAskUserArgs),
    /// List the backgrounded commands of a session.
    ///
    /// What each one is, how long it has been running, how long until it is
    /// auto-terminated, and the id every other command here takes — so an
    /// agent whose context no longer holds the `[AH-ANTI-HALT]` block can
    /// find its process again.
    #[cfg(unix)]
    ListBackground(agent::background::AgentListBackgroundArgs),
    /// Read the evidence behind a concluded stall.
    ///
    /// A `stall.concluded` notification carries a reference to the
    /// Anti-Halting Monitor's evidence bundle, never the bundle itself, so the
    /// reader decides whether to spend context on it; `show` is the command
    /// its `follow_up` names.
    Evidence {
        #[command(subcommand)]
        subcommand: agent::evidence::EvidenceCommands,
    },
    /// Record this investigation's verdict on a silent session.
    ///
    /// Run by the investigating agent session a silence incident starts
    /// under `[anti_halting.proxy_silence] on_silence = "investigate"`
    /// (`specs/Halt-Discovery.md` § "Investigation of silent sessions").
    SilenceVerdict(agent::silence_verdict::SilenceVerdictArgs),
    Record(ah_tui::record::RecordArgs),
    Replay(ah_tui::replay::ReplayArgs),
    BranchPoints(ah_tui::record::BranchPointsArgs),
    /// Follow and monitor a cloud coding task
    FollowCloudTask(cloud_coding::FollowCloudTaskArgs),
    /// Submit research brief to AI chat service and get expert feedback.
    ///
    /// Reads a research question from stdin and submits it to a cloud AI chat
    /// service (ChatGPT, Claude, Gemini, or Grok) via browser automation. The
    /// response is written to stdout.
    ///
    /// Uses browser automation with an agent-owned profile. Create one with:
    ///   ah browser-profiles create <name> && ah browser-profiles login --profile <name>
    /// Authentication errors can trigger managed login reacquisition before the
    /// query is retried. Linux currently supports the full interactive flow;
    /// macOS M8 currently supports survey + best-effort import only.
    #[command(after_help = r#"EXAMPLES:
    # Ask Claude about a topic with streaming output
    echo "Explain how async/await works in Rust" | ah agent ask-expert --service claude --stream

    # Use a specific browser profile with longer timeout
    echo "Research the latest AI safety papers" | ah agent ask-expert --browser-profile research --timeout 600

    # Use default settings from config file
    cat research-brief.md | ah agent ask-expert

CONFIGURATION:
    Settings can be configured in ~/.config/agent-harbor/config.toml:

    [research]
    service = "claude"        # Default: chatgpt
    browser-profile = "work"  # Default: "default" profile
    timeout = 600             # Default: 300 seconds
    stream = true             # Default: false

    Environment variables (override config file):
    - AGENT_RESEARCH_SERVICE: Default chat service
    - AGENT_RESEARCH_PROFILE: Browser profile name
    - AGENT_RESEARCH_TIMEOUT: Request timeout in seconds
    - AGENT_RESEARCH_STREAM: Enable streaming ("true" or "false")
"#)]
    AskExpert(cloud_coding::AskExpertArgs),
    /// Query sandbox filesystem access audit logs
    Audit(agent::audit::AuditArgs),
    /// Request permission to run a privileged command via the sudo broker.
    ///
    /// Grants (does not run) a privileged command: blocks until a human
    /// approves or denies. On approval, run `sudo <cmd>` normally afterward.
    /// See `specs/Sandboxing/Sudo-Broker.md`.
    RequestSudo(agent::request_sudo::RequestSudoArgs),
    /// Send a first email from the organization's agent mailbox to a new address.
    ///
    /// Waits on an approval request (or a capability grant of the session that
    /// covers it) and sends the approved text once. Exit 0: sent; 2: nothing
    /// was sent (rejected, expired, withdrawn or suppressed; the reason is
    /// printed). A reply to the message reaches this session.
    SendEmail(agent::send_email::SendEmailArgs),
    /// Read and keep the record of the email threads you conduct.
    ///
    /// Lists your threads (whose turn, new replies, the next follow-up), sets a
    /// follow-up (a one-shot task that prepares a reminder when it passes with
    /// no reply), records what a reply says, and closes a thread with its
    /// outcome.
    #[command(name = "email-thread")]
    EmailThread {
        #[command(subcommand)]
        command: email_threads_cmd::ThreadsCommand,
    },
    /// Request runtime access to a network domain via the egress broker.
    ///
    /// Grants (does not perform) egress to a domain: blocks until a human
    /// approves or denies. On approval, retry the connection normally afterward.
    /// See `specs/Sandboxing/Egress-Broker.md`.
    ///
    /// Unix-only (the egress broker's transport / peer-cred capture is Unix-only
    /// for now; Windows support is a follow-up milestone).
    #[cfg(unix)]
    RequestDomain(agent::request_domain::RequestDomainArgs),
    /// Fleet follower operations
    Followers {
        #[command(subcommand)]
        subcommand: agent::followers::FollowersCommands,
    },
    /// Agent-invoked, in-session commands (e.g. switch-os).
    ///
    /// Groups commands that an agent invokes during its own session. Each
    /// resolves the active session/executor context from the environment.
    /// See `specs/Session-Leadership-Migration.md`.
    Command {
        #[command(subcommand)]
        subcommand: agent::command::CommandCommands,
    },
    /// Display session/fleet status
    ///
    /// Shows the current status of a session including fleet information
    /// and per-host execution results. Supports JSON output and live
    /// event streaming.
    Status(agent::status::AgentStatusArgs),
    /// (Hidden, internal — SBI-M4b) ptrace execve-supervisor for a static
    /// (LD_PRELOAD-immune) agent. Not for direct use: `ah`'s native launch
    /// invokes it as the PTY child when it detects a static-pie agent binary
    /// under remote command routing, so the agent's tool-command `execve`s are
    /// caught and routed to the remote command-exec daemon.
    #[command(hide = true)]
    StaticSupervise(agent::static_supervise::StaticSuperviseArgs),
    /// (Hidden, internal — SBI-H4) hybrid inject+body-patch+seccomp-backstop
    /// launcher for a static (LD_PRELOAD-immune) agent. Parallel to
    /// `static-supervise` but selected only when the resolved
    /// `static-syscall-interception-method` is `hybrid`
    /// (`AH_STATIC_SYSCALL_INTERCEPTION_METHOD=hybrid`):
    /// it injects the hybrid shim, body-patches the agent's execve sites
    /// in-process, arms a seccomp PC-range backstop, then DETACHES — so there is
    /// no persistent tracer on the agent's syscall path.
    #[command(hide = true)]
    StaticHybrid(agent::static_hybrid::StaticHybridArgs),
}

impl ToJsonOverrides for Cli {
    fn to_json_overrides(&self) -> serde_json::Value {
        let mut map = Map::new();
        if let Some(level) = self.logging.log_level {
            map.insert("log-level".into(), serde_json::to_value(level).unwrap());
        }
        if let Some(format) = self.logging.log_format {
            map.insert("log-format".into(), serde_json::to_value(format).unwrap());
        }
        if let Some(dir) = &self.logging.log_dir {
            map.insert("log-dir".into(), serde_json::to_value(dir).unwrap());
        }
        if let Some(file) = &self.logging.log_file {
            map.insert("log-file".into(), serde_json::to_value(file).unwrap());
        }
        if let Some(fs) = &self.fs_snapshots {
            map.insert("fs-snapshots".into(), serde_json::to_value(fs).unwrap());
        }
        if let Some(method) = &self.static_syscall_interception_method {
            map.insert(
                "static-syscall-interception-method".into(),
                serde_json::to_value(method).unwrap(),
            );
        }
        if let Some(features) = &self.experimental_features {
            if !features.is_empty() {
                map.insert(
                    "experimental-features".into(),
                    serde_json::to_value(features).unwrap(),
                );
            }
        }
        self.add_subcommand_overrides(&mut map);
        serde_json::Value::Object(map)
    }
}

impl Cli {
    pub fn to_json_overrides(&self) -> serde_json::Value {
        ToJsonOverrides::to_json_overrides(self)
    }

    fn add_subcommand_overrides(&self, map: &mut Map<String, Value>) {
        match &self.command {
            Some(Commands::Tui(args)) => self.merge_subcommand_config(map, args),
            Some(Commands::Health(args)) => self.merge_subcommand_config(map, args),
            Some(Commands::Acp(_)) => {}
            Some(Commands::Task { .. }) => {}
            Some(Commands::Ssh(_)) => {}
            Some(Commands::Winrm(_)) => {}
            Some(Commands::ScheduledTask(_)) => {}
            Some(Commands::Agent { .. }) => {}
            Some(Commands::Bundle(_)) => {}
            Some(Commands::Ask(_)) => {}
            Some(Commands::Threads(_)) => {}
            Some(Commands::ChatHistory(_)) => {}
            Some(Commands::History(_)) => {}
            Some(Commands::Mcp(_)) => {}
            Some(Commands::Research(_)) => {}
            Some(Commands::Spec(_)) => {}
            Some(Commands::Plan(_)) => {}
            Some(Commands::Exec(_)) => {}
            Some(Commands::Design(_)) => {}
            // `ah sandbox`'s flags reach its spec through the resolver
            // (`sandbox_selection`), not as a configuration layer.
            Some(Commands::Sandbox(_)) => {}
            Some(Commands::ShowSandboxExecution(_)) => {}
            Some(Commands::Config { .. }) => {}
            Some(Commands::Onboard(_)) => {}
            Some(Commands::Login(_)) => {}
            Some(Commands::Logout(_)) => {}
            Some(Commands::Credentials(_)) => {}
            Some(Commands::Accounts(_)) => {}
            Some(Commands::AccountLimits(_)) => {}
            Some(Commands::Fleet(_)) => {}
            Some(Commands::Policy(_)) => {}
            Some(Commands::Extensions(_)) => {}
            Some(Commands::AgentConfig(_)) => {}
            Some(Commands::AgentHook(_)) => {}
            Some(Commands::BrowserProfiles(_)) => {}
            Some(Commands::Browser(_)) => {}
            Some(Commands::Daemon(_)) => {}
            Some(Commands::Upgrade(_)) => {}
            Some(Commands::Webui(_)) => {}
            Some(Commands::Audit(_)) => {}
            Some(Commands::BreakageReports(_)) => {}
            Some(Commands::VcsActivity(_)) => {}
            Some(Commands::ShellCompletion(_)) => {}
            Some(Commands::Autocomplete(_)) => {}
            Some(Commands::Repo(_)) => {}
            Some(Commands::Snapshot(_)) => {}
            Some(Commands::Branch(_)) => {}
            Some(Commands::Feedback(_)) => {}
            Some(Commands::Search(_)) => {}
            Some(Commands::Server(_)) => {}
            Some(Commands::Servers(_)) => {}
            Some(Commands::Executor(_)) => {}
            Some(Commands::Editor(_)) => {}
            Some(Commands::EditorMux(_)) => {}
            Some(Commands::Gc(_)) => {}
            Some(Commands::Telemetry(_)) => {}
            Some(Commands::Lint(_)) => {}
            Some(Commands::Manager(_)) => {}
            Some(Commands::Messages(_)) => {}
            Some(Commands::Milestone(_)) => {}
            Some(Commands::StartingPoints(_)) => {}
            Some(Commands::Session { .. }) => {}
            Some(Commands::Inbox { .. }) => {}
            Some(Commands::Notify(_)) => {}
            Some(Commands::Cloud { .. }) => {}
            Some(Commands::Proposals { .. }) => {}
            Some(Commands::SessionFile(_)) => {}
            Some(Commands::ForeignHelper(_)) => {}
            Some(Commands::System { .. }) => {}
            Some(Commands::Team(_)) => {}
            Some(Commands::Grants(_)) => {}
            Some(Commands::Capabilities(_)) => {}
            Some(Commands::Approvals(_)) => {}
            Some(Commands::Profile(_)) => {}
            Some(Commands::Vm(_)) => {}
            Some(Commands::Voice(_)) => {}
            Some(Commands::Workspace(_)) => {}
            Some(Commands::ExecutionProfile(_)) => {}
            Some(Commands::Desktop(_)) => {}
            Some(Commands::Replay { .. }) => {}
            Some(Commands::Claude(_)) => {}
            Some(Commands::Codex(_)) => {}
            Some(Commands::Copilot(_)) => {}
            Some(Commands::GeminiAgent(_)) => {}
            Some(Commands::GooseAgent(_)) => {}
            Some(Commands::GrokAgent(_)) => {}
            Some(Commands::MuseAgent(_)) => {}
            Some(Commands::ZcodeAgent(_)) => {}
            Some(Commands::MinimaxCodeAgent(_)) => {}
            Some(Commands::AmpAgent(_)) => {}
            Some(Commands::Cursor(_)) => {}
            Some(Commands::CursorAgent(_)) => {}
            Some(Commands::CursorGui(_)) => {}
            Some(Commands::AntigravityGui(_)) => {}
            Some(Commands::OpencodeAgent(_)) => {}
            Some(Commands::QwenAgent(_)) => {}
            Some(Commands::AgyAgent(_)) => {}
            Some(Commands::Code(_)) => {}
            Some(Commands::Review(_)) => {}
            Some(Commands::Implement(_)) => {}
            Some(Commands::Open(_)) => {}
            None => {}
        }
    }

    fn merge_subcommand_config<T: SubcommandOverrides>(
        &self,
        map: &mut Map<String, Value>,
        sub: &T,
    ) {
        let path = sub.config_path();
        let value = sub.to_config_json();
        if value.is_null() {
            return;
        }
        let mut segments = path.split('.').peekable();
        let mut current = map;
        while let Some(seg) = segments.next() {
            if segments.peek().is_none() {
                current.insert(seg.to_string(), value.clone());
            } else {
                current = current
                    .entry(seg.to_string())
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .expect("config path should lead to JSON object");
            }
        }
    }
}

/// For a command that runs a daemon (`ah server [start|executor-gateway]`,
/// the `ah server` access point, `ah daemon serve`), the PID file its command
/// line names, if any; `None` for every other command.
pub fn daemon_run_pid_file(command: &Option<Commands>) -> Option<Option<&std::path::Path>> {
    use crate::daemon::DaemonSubcommands;
    use crate::server::ServerCommands;
    match command {
        Some(Commands::Server(args)) => match &args.command {
            None => Some(args.access_point.pid_file.as_deref()),
            Some(ServerCommands::Start(start) | ServerCommands::ExecutorGateway(start)) => {
                Some(start.pid_file.as_deref())
            }
            Some(_) => None,
        },
        Some(Commands::Daemon(args)) => match &args.command {
            DaemonSubcommands::Serve(serve) => Some(serve.pid_file.as_deref()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `command` runs the daemon (its REST executor launches sessions of
/// every repository on the host): `ah server start` / `executor-gateway`, the
/// `ah server` access point, `ah daemon serve`, the legacy
/// `ah acp server --daemon-child` and `ah agent access-point`. Such a process
/// takes its `[telemetry.otel]` from the host's own layers, never from the
/// launcher or the directory it was started in
/// ([`telemetry::export_daemon_launch_env`]); `ah`'s `main` routes on it.
pub fn runs_the_daemon(command: &Option<Commands>) -> bool {
    daemon_run_pid_file(command).is_some()
        || matches!(
            command,
            Some(Commands::Acp(args))
                if matches!(&args.command, acp::AcpSubcommands::Server(server) if server.daemon_child)
        )
        || matches!(
            command,
            Some(Commands::Agent { subcommand })
                if matches!(subcommand.as_ref(), AgentCommands::AccessPoint(_))
        )
}

/// How many async workers an `ah` process's Tokio runtime gets
/// (`specs/Auto-Daemonization.md` § "Work that runs once per host", R5 and
/// R10; RA-M8). A runtime used to get one worker per CPU in every `ah`
/// process, whatever it ran: 32 threads in each short-lived command and in
/// each of a session's processes on a 32-core host, every one of them in each
/// per-thread `/proc` walk. Only the daemon, which serves every session of the
/// host, is sized by the host; the rest are sized by what they run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeSize {
    /// The default: a command that does its work and ends, or waits on a
    /// socket. Two workers, so one blocked in `block_in_place` leaves one for
    /// everything else.
    Small,
    /// A long-lived command that drives an agent, a terminal, a browser or a
    /// UI: the agent launchers and the recorder, the TUI, the workflow and
    /// browser-automation commands.
    Session,
    /// The daemon ([`runs_the_daemon`]): one worker per CPU, as before.
    Host,
}

impl RuntimeSize {
    /// The workers of a [`Self::Small`] runtime.
    pub const SMALL_WORKERS: usize = 2;
    /// The workers of a [`Self::Session`] runtime.
    pub const SESSION_WORKERS: usize = 4;

    /// The worker count to build the runtime with: `None` means one per CPU.
    /// `TOKIO_WORKER_THREADS` still overrides every size
    /// (`ah_hub_metrics::runtime::multi_thread_builder`), which is the
    /// fallback for a command that turns out to need more.
    #[must_use]
    pub fn workers(self) -> Option<usize> {
        match self {
            Self::Small => Some(Self::SMALL_WORKERS),
            Self::Session => Some(Self::SESSION_WORKERS),
            Self::Host => None,
        }
    }
}

/// The [`RuntimeSize`] `command` runs with. [`RuntimeSize::Small`] unless the
/// command is listed here: a command that needs more workers says so by
/// being added to [`RuntimeSize::Session`] (or, if it serves the host, to
/// [`runs_the_daemon`]).
#[must_use]
pub fn runtime_size(command: &Option<Commands>) -> RuntimeSize {
    if runs_the_daemon(command) {
        return RuntimeSize::Host;
    }
    let session = match command {
        // A bare `ah` opens the TUI.
        None => true,
        Some(command) => match command {
            Commands::Tui(_)
            | Commands::Task { .. }
            | Commands::Acp(_)
            | Commands::Exec(_)
            | Commands::Ask(_)
            | Commands::Threads(_)
            | Commands::Research(_)
            | Commands::Spec(_)
            | Commands::Plan(_)
            | Commands::Design(_)
            | Commands::Sandbox(_)
            | Commands::Browser(_)
            | Commands::Webui(_)
            | Commands::Editor(_)
            | Commands::EditorMux(_)
            | Commands::Desktop(_)
            | Commands::Replay { .. }
            | Commands::Vm(_)
            | Commands::Ssh(_)
            | Commands::Winrm(_)
            | Commands::Voice(_)
            | Commands::Claude(_)
            | Commands::Codex(_)
            | Commands::Copilot(_)
            | Commands::GeminiAgent(_)
            | Commands::GooseAgent(_)
            | Commands::GrokAgent(_)
            | Commands::MuseAgent(_)
            | Commands::ZcodeAgent(_)
            | Commands::MinimaxCodeAgent(_)
            | Commands::AmpAgent(_)
            | Commands::Cursor(_)
            | Commands::CursorAgent(_)
            | Commands::CursorGui(_)
            | Commands::AntigravityGui(_)
            | Commands::OpencodeAgent(_)
            | Commands::QwenAgent(_)
            | Commands::AgyAgent(_)
            | Commands::Code(_)
            | Commands::Review(_)
            | Commands::Implement(_) => true,
            // The ones that attach to, follow or start a session; the rest
            // ask the server one question.
            Commands::Session { subcommand } => matches!(
                subcommand,
                session_cmd::SessionCommands::New { .. }
                    | session_cmd::SessionCommands::Watch { .. }
                    | session_cmd::SessionCommands::Tail { .. }
                    | session_cmd::SessionCommands::View { .. }
                    | session_cmd::SessionCommands::Join { .. }
                    | session_cmd::SessionCommands::Attach { .. }
                    | session_cmd::SessionCommands::Resume { .. }
                    | session_cmd::SessionCommands::ResumeAhr { .. }
                    | session_cmd::SessionCommands::Migrate { .. }
            ),
            Commands::Agent { subcommand } => matches!(
                subcommand.as_ref(),
                AgentCommands::Start(_)
                    | AgentCommands::Record(_)
                    | AgentCommands::Replay(_)
                    | AgentCommands::StaticSupervise(_)
                    | AgentCommands::StaticHybrid(_)
                    | AgentCommands::AskExpert(_)
                    | AgentCommands::FollowCloudTask(_)
            ),
            _ => false,
        },
    };
    if session {
        RuntimeSize::Session
    } else {
        RuntimeSize::Small
    }
}

pub use clap::Parser;

#[cfg(test)]
mod ca_trust_tests;

#[cfg(test)]
mod runtime_size_tests {
    use super::RuntimeSize;

    /// The runtime of each kind of command line (RA-M8): the daemon keeps one
    /// worker per CPU; what drives an agent, a terminal, a browser or a UI
    /// gets a session-sized runtime; everything else, the default, a small
    /// one. The argv goes through the real `Cli` grammar.
    #[test]
    fn each_command_line_gets_the_runtime_its_command_needs() {
        let size = |argv: &[&str]| {
            let cli = crate::try_parse_on_ah_main_stack(argv)
                .unwrap_or_else(|error| panic!("{argv:?} did not parse: {error}"));
            super::runtime_size(&cli.command)
        };
        let cases: [(&[&str], RuntimeSize); 16] = [
            (&["ah", "server", "start"], RuntimeSize::Host),
            (&["ah", "daemon", "serve"], RuntimeSize::Host),
            (&["ah", "agent", "access-point"], RuntimeSize::Host),
            (&["ah"], RuntimeSize::Session),
            (&["ah", "tui"], RuntimeSize::Session),
            (&["ah", "claude"], RuntimeSize::Session),
            (&["ah", "agent", "start"], RuntimeSize::Session),
            (&["ah", "session", "attach", "s1"], RuntimeSize::Session),
            (&["ah", "session", "list"], RuntimeSize::Small),
            (&["ah", "daemon", "status"], RuntimeSize::Small),
            (
                &["ah", "agent", "notification-hook", "--format", "codex"],
                RuntimeSize::Small,
            ),
            (&["ah", "agent", "notifications"], RuntimeSize::Small),
            (&["ah", "agent", "monitor"], RuntimeSize::Small),
            (&["ah", "config", "show"], RuntimeSize::Small),
            (&["ah", "lint"], RuntimeSize::Small),
            (&["ah", "health"], RuntimeSize::Small),
        ];
        for (argv, expected) in cases {
            assert_eq!(size(argv), expected, "{argv:?}");
        }
        assert_eq!(RuntimeSize::Host.workers(), None, "one worker per CPU");
        assert_eq!(
            RuntimeSize::Small.workers(),
            Some(RuntimeSize::SMALL_WORKERS)
        );
        assert_eq!(
            RuntimeSize::Session.workers(),
            Some(RuntimeSize::SESSION_WORKERS)
        );
    }

    /// `main` builds its runtime with the size of the command line it parsed
    /// before the runtime, and a small one for a line that does not parse.
    #[test]
    fn the_parse_before_the_runtime_keeps_the_commands_size() {
        let preparsed = |argv: &[&str]| {
            let argv: Vec<std::ffi::OsString> = argv.iter().map(Into::into).collect();
            super::preparse_command_line(&argv);
            super::preparsed_runtime_size()
        };
        assert_eq!(preparsed(&["ah", "daemon", "serve"]), RuntimeSize::Host);
        assert_eq!(preparsed(&["ah", "claude"]), RuntimeSize::Session);
        assert_eq!(preparsed(&["ah", "config", "show"]), RuntimeSize::Small);
        assert_eq!(preparsed(&["ah", "claude"]), RuntimeSize::Session);
        assert_eq!(
            preparsed(&["ah", "--no-such-flag-anywhere"]),
            RuntimeSize::Small,
            "a line that does not parse leaves no size behind"
        );
    }
}

#[cfg(test)]
mod daemon_entry_point_tests {
    /// Every command line that starts the daemon is recognised as one, so it
    /// drops the telemetry table it inherited and exports the host's own
    /// (`runs_the_daemon` → `telemetry::export_daemon_launch_env`); an
    /// ordinary command keeps the launcher's table. The argv goes through the
    /// real `Cli` grammar, so these are the command lines a user, a service
    /// unit or an auto-spawning CLI types. No mock: the decision reads the
    /// parsed command line.
    #[test]
    fn the_daemon_entry_points_take_the_hosts_telemetry_table() {
        let runs_the_daemon = |argv: &[&str]| {
            let cli = crate::try_parse_on_ah_main_stack(argv)
                .unwrap_or_else(|error| panic!("{argv:?} did not parse: {error}"));
            super::runs_the_daemon(&cli.command)
        };
        let daemons: [&[&str]; 6] = [
            &["ah", "server"],
            &["ah", "server", "start"],
            &["ah", "server", "executor-gateway"],
            &["ah", "daemon", "serve"],
            &["ah", "acp", "server", "--daemon-child"],
            &["ah", "agent", "access-point"],
        ];
        for argv in daemons {
            assert!(runs_the_daemon(argv), "{argv:?} runs the daemon");
        }
        let ordinary: [&[&str]; 5] = [
            &["ah", "tui"],
            &["ah", "agent", "start"],
            &["ah", "acp", "server"],
            &["ah", "daemon", "status"],
            &["ah", "server", "enrollment-agent"],
        ];
        for argv in ordinary {
            assert!(!runs_the_daemon(argv), "{argv:?} does not run the daemon");
        }
    }

    /// `main`'s parse before the runtime (`preparse_command_line`) decides
    /// whether this process takes its secrets out of its environment: it says
    /// so for a daemon's command line only, and keeps the parse for `run`. A
    /// command line that does not parse keeps nothing, so `run` reports it.
    #[test]
    fn the_parse_before_the_runtime_names_the_daemon_and_keeps_its_matches() {
        let preparse = |argv: &[&str]| {
            let argv: Vec<std::ffi::OsString> = argv.iter().map(Into::into).collect();
            let runs = super::preparse_command_line(&argv);
            (runs, super::take_preparsed_matches().is_some())
        };
        assert_eq!(preparse(&["ah", "daemon", "serve"]), (true, true));
        assert_eq!(preparse(&["ah", "server", "start"]), (true, true));
        assert_eq!(preparse(&["ah", "tui"]), (false, true));
        assert_eq!(preparse(&["ah", "--no-such-flag-anywhere"]), (false, false));
        assert!(super::take_preparsed_matches().is_none(), "kept once");
    }
}
