// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon serve` — the unified daemon's serve loop. Binds the
//! control socket, REST listener, optional ACP IPC endpoint, and recording
//! aggregator's task-manager IPC endpoint; writes the PID file once every
//! advertised endpoint is bound; then races the accept loop against the
//! platform's shutdown request (SIGTERM / SIGINT on POSIX, console control
//! events on Windows) for graceful shutdown.

#[cfg(unix)]
use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use clap::Args;
use tokio::net::TcpListener;
use tracing::warn;

use super::default_webui_pid_shim_path;

/// Default REST port. Mirrors the convention webui used historically.
const DEFAULT_REST_PORT: u16 = 3001;
/// Maximum number of sequential ports to try before giving up.
const MAX_REST_PORT_ATTEMPTS: u16 = 100;
const DAEMON_SERVE_DEPRECATION_BANNER: &str = "`ah daemon serve` is deprecated; use `ah server start` instead. Auto-redispatching for backward compatibility - this alias will be removed in the next release.";

/// Arguments for `ah daemon serve`.
#[derive(Args, Debug, Clone)]
pub struct ServeArgs {
    /// Idle shutdown timer in seconds, overriding `daemon.idle-timeout-secs`
    /// (default 86400; `0` disables idle shutdown). The daemon exits after
    /// this long without a client, a request or a running session, and never
    /// while it holds an active fleet enrollment.
    #[arg(long)]
    pub idle_timeout: Option<u64>,

    /// Internal: marks the process as a daemon Agent Harbor spawned itself
    /// (the on-demand spawn, `specs/Auto-Daemonization.md` § On-demand spawn),
    /// not one a person started. Every internal spawner passes it; it
    /// suppresses the deprecation banner, which is addressed to a person who
    /// typed `ah daemon serve` (`specs/Auto-Daemonization.md` AD-AREQ7,
    /// `specs/CLI/server.md` § Planned Changes).
    #[arg(long, hide = true)]
    pub daemon_child: bool,

    /// Override the PID file path (test/dev helper). When unset, the
    /// platform-specific default from `ah_server::paths` is used.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Override the control socket path (test/dev helper). When unset,
    /// the platform-specific default is used.
    #[arg(long, hide = true)]
    pub control_sock: Option<PathBuf>,

    /// REST host. Honors `AH_REST_HOST` env var; defaults to `127.0.0.1`.
    #[arg(long, default_value = "127.0.0.1")]
    pub rest_host: IpAddr,

    /// REST port. Honors `AH_REST_PORT` env var; when unset and not
    /// overridden, allocates the first free port starting at 3001.
    #[arg(long)]
    pub rest_port: Option<u16>,

    /// Disable the REST server. The daemon still binds the control
    /// socket; the legacy `webui.pid` shim is NOT written when this is
    /// set. Useful for daemon-only test configurations.
    #[arg(long, hide = true)]
    pub no_rest: bool,

    /// Override the legacy `webui.pid` shim path (test/dev helper).
    /// When unset, `AH_WEBUI_PID_FILE`/`AH_HOME`/platform defaults
    /// apply.
    #[arg(long, hide = true)]
    pub webui_pid_file: Option<PathBuf>,

    /// Override the ACP IPC path (test/dev helper). When unset, the
    /// `ah_acp_bridge::default_uds_path()` value is used.
    #[arg(long, hide = true)]
    pub acp_sock: Option<PathBuf>,

    /// Disable the ACP IPC listener. When set the daemon does not bind
    /// `acp_sock` and the PID file's `acp_sock` field is left unset.
    #[arg(long, hide = true)]
    pub no_acp: bool,

    /// Override the recording aggregator's task-manager IPC path
    /// (test/dev helper). When unset, `task_manager_socket_path()` from
    /// `ah_core::task_manager_wire` is used.
    #[arg(long, hide = true)]
    pub task_manager_sock: Option<PathBuf>,

    /// Internal/test helper for daemon hot upgrades. When set, a live
    /// daemon recorded in this PID file is asked to drain via SIGTERM and
    /// this process takes over the same advertised sockets after it exits.
    #[arg(long, hide = true)]
    pub upgrade_from: Option<PathBuf>,

    /// Disable the recording aggregator's task-manager UDS listener.
    /// When set the daemon does not bind `task_manager_sock` and the PID
    /// file's `task_manager_sock` field is left unset. The shared
    /// `RecordingAggregator` is not constructed.
    #[arg(long, hide = true)]
    pub no_recording: bool,

    /// Override the recordings root directory (test/dev helper).
    /// Each session gets a `{recordings_dir}/{session_id}/events.ahr`
    /// file. When unset, `${data_dir}/agent-harbor/recordings/` is used.
    #[arg(long, hide = true)]
    pub recordings_dir: Option<PathBuf>,

    /// Upstream URL the ACP bridge forwards to. WebSocket URLs (`ws://`,
    /// `wss://`) and REST base URLs (`http://`, `https://`) are
    /// supported. When unset the daemon falls back to an inline ACP
    /// gateway equivalent to `--daemonize=never`.
    #[arg(long = "remote-server")]
    pub remote_server: Option<String>,

    /// Target tokens-per-second value reported in the M8 tray feed.
    /// Honors `AH_TARGET_TOKENS_PER_SEC` env var; defaults to 0.
    #[arg(long = "target-tokens-per-sec")]
    pub target_tokens_per_sec: Option<f64>,
}

impl ServeArgs {
    pub async fn run(self) -> Result<()> {
        run_serve(self).await
    }
}

async fn run_serve(args: ServeArgs) -> Result<()> {
    // A person who runs `ah daemon serve` is told it is deprecated, before
    // anything else, so the notice is seen even when the daemon's own log is
    // not being tailed. The on-demand spawn (`--daemon-child`) is Agent
    // Harbor's own use of the hidden command, the argv every internal spawner
    // runs (AD-AREQ7): nobody can act on the notice there, and it would be
    // written into every spawned daemon's log.
    if deprecation_banner_applies(&args) {
        emit_daemon_serve_deprecation_banner();
    }

    // Translate the legacy `ServeArgs` into the SC2
    // `AccessPointArgs` shape and delegate. The daemon-mode flags
    // that are conceptually access-point-private
    // (`--acp-sock`/`--no-acp`/`--task-manager-sock`/
    // `--no-recording`/`--webui-pid-file`/`--recordings-dir`/
    // `--pid-file`/`--control-sock`/`--upgrade-from`) cannot be
    // expressed directly on `AccessPointArgs` because they belong to
    // the daemon-side surface; we resolve them here and pass the
    // resolved [`crate::daemon::runtime::UnifiedServerConfig`] into
    // `run_unified_server` exactly as we always did. The deprecation
    // notice above is the user-visible change; the runtime path is
    // unchanged so behavioral parity stays intact.
    use super::resolve_control_socket_path;
    use super::resolve_pid_file_path;
    use crate::daemon::runtime::{UnifiedServerConfig, run_unified_server};

    let pid_file_path = resolve_pid_file_path(args.pid_file.as_deref());
    let control_sock_path = resolve_control_socket_path(args.control_sock.as_deref());

    let acp_sock_path = if args.no_acp {
        None
    } else {
        Some(args.acp_sock.clone().unwrap_or_else(ah_acp_bridge::default_uds_path))
    };

    let task_manager_sock_path = if args.no_recording {
        None
    } else {
        Some(
            args.task_manager_sock
                .clone()
                .unwrap_or_else(ah_core::task_manager_wire::task_manager_socket_path),
        )
    };

    let rest_host = resolve_rest_host(args.rest_host)?;
    let rest_port_pref = resolve_rest_port_pref(args.rest_port);
    let target_tokens_per_sec = resolve_target_tokens_per_sec(args.target_tokens_per_sec);

    let config = UnifiedServerConfig {
        pid_file_path,
        startup_service: false,
        control_sock_path,
        acp_sock_path,
        task_manager_sock_path,
        rest_host,
        rest_port_pref,
        no_rest: args.no_rest,
        rest_tls_dir: None,
        rest_allow_plain_http: false,
        webui_pid_file: args.webui_pid_file.clone(),
        recordings_dir: args.recordings_dir.clone(),
        remote_server: args.remote_server.clone(),
        target_tokens_per_sec,
        // The deprecated alias takes no `--manager-*` flags (`ah server
        // start` does); the environment and the files still set them.
        manager_forks: Default::default(),
        idle_shutdown: crate::daemon::idle::IdleShutdownPolicy::PerUserDaemon {
            timeout_override_secs: args.idle_timeout,
        },
        upgrade_from: args.upgrade_from.clone(),
        // `ah daemon serve` runs the REST stack on its own; there is
        // no peer subsystem in this process that needs to share the
        // EnrollmentService's in-process CA. The default
        // `new_for_tests` ephemeral CA is correct here.
        svid_issuer: None,
        // `ah daemon serve` does NOT host a fleet QUIC listener, so
        // there is no second writer to the presence registry. Let the
        // default REST-internal registry stand.
        executor_presence: None,
        host_registry: None,
        // SC22 D1: no fleet listener → no peer that would need to share
        // a router. The unified runtime mints its own private
        // `StaticExecutorRouter`.
        executor_session_router: None,
        // Signed as `ah server start --no-access-point-loop` signs: the
        // on-demand spawn moved here from that command (AD-AREQ7), and an
        // API-key daemon's exchanged sessions keep surviving its restarts.
        token_signing_key: crate::agent::access_point::per_user_daemon_token_signing_key().await?,
        // Derived by the REST stack from its session secret, as with no
        // fleet listener `ah server start --no-access-point-loop` does.
        recording_upload_tokens: None,
        // A device daemon: it runs the account limits refresh scheduler (AL10).
        account_limits_scheduler: true,
        // Loaded when the server starts.
        llm_proxy: None,
        fleet_server_leaf: Default::default(),
        // No fleet listener in this process waits for the PID file.
        pid_file_written: None,
        // The deprecated `ah daemon serve` takes no in-place hand-over; the
        // per-user daemon is `ah server start --no-access-point-loop`.
        exec_in_place: false,
        // The per-user daemon serves no metrics; a hub does
        // (`ah server start --metrics-listen`).
        metrics_listen: None,
        // The per-user daemon reports its build at `GET /metrics` on its
        // REST listener, for a collector on the same host.
        build_info_component: Some("daemon"),
    };

    run_unified_server(config).await
}

/// Whether `ah daemon serve` was run by a person (who is told it is
/// deprecated) rather than spawned by Agent Harbor (`--daemon-child`).
fn deprecation_banner_applies(args: &ServeArgs) -> bool {
    !args.daemon_child
}

fn emit_daemon_serve_deprecation_banner() {
    let _ = writeln!(
        std::io::stderr().lock(),
        "{DAEMON_SERVE_DEPRECATION_BANNER}"
    );
    warn!("{DAEMON_SERVE_DEPRECATION_BANNER}");
}

#[cfg(unix)]
pub(super) struct RuntimeRootLiveReferenceGuard {
    store: ah_activation_store::ActivationStore,
    reference_id: String,
}

#[cfg(unix)]
impl Drop for RuntimeRootLiveReferenceGuard {
    fn drop(&mut self) {
        if let Err(err) = self.store.remove_live_reference(&self.reference_id) {
            warn!(
                reference_id = %self.reference_id,
                error = %err,
                "failed to remove daemon runtime-root live reference"
            );
        }
    }
}

#[cfg(unix)]
pub(super) fn pin_daemon_runtime_root_if_configured()
-> Result<Option<RuntimeRootLiveReferenceGuard>> {
    let Some(store_path) = std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from) else {
        return Ok(None);
    };
    let Some(runtime_root) = runtime_root_from_env("AH_DAEMON_PAYLOAD_ROOT") else {
        return Ok(None);
    };
    let runtime_gc_root = std::env::var_os("AH_RUNTIME_GC_ROOT").map(PathBuf::from);
    let runtime_channel =
        std::env::var("AH_RUNTIME_ROOT_CHANNEL").unwrap_or_else(|_| "package".to_string());

    let store = ah_activation_store::ActivationStore::open(&store_path)
        .with_context(|| format!("opening activation store {}", store_path.display()))?;
    let reference_id = format!("daemon-{}", std::process::id());
    let mut metadata = BTreeMap::new();
    metadata.insert(
        "runtime_root".to_string(),
        runtime_root.to_string_lossy().into_owned(),
    );
    metadata.insert(
        "runtime_version".to_string(),
        std::env::var("AH_RUNTIME_VERSION")
            .or_else(|_| std::env::var("AH_DAEMON_PAYLOAD_VERSION"))
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string()),
    );
    store
        .record_immutable_live_reference(ah_activation_store::ImmutableLiveReferenceRecord {
            reference_id: reference_id.clone(),
            kind: ah_activation_store::LiveReferenceKind::Daemon,
            pid: std::process::id(),
            channel: runtime_channel,
            root: runtime_root,
            gc_root: runtime_gc_root,
            metadata,
        })
        .context("recording daemon runtime-root live reference")?;
    Ok(Some(RuntimeRootLiveReferenceGuard {
        store,
        reference_id,
    }))
}

#[cfg(unix)]
fn runtime_root_from_env(legacy_fallback: &str) -> Option<PathBuf> {
    std::env::var_os("AH_RUNTIME_ROOT")
        .or_else(|| std::env::var_os(legacy_fallback))
        .map(PathBuf::from)
}

/// The `[inbox]` options the daemon's server orders the inbox with
/// (`specs/Inbox-Prioritization.md` § "Configuration"). A section or value
/// that cannot be used is reported, naming the key, and the defaults apply:
/// a typo in an ordering preference must not keep the daemon from starting.
/// The embedding provider the daemon's semantic searches rank with
/// (`specs/Semantic-Index.md` § Configuration), from the host's own layers:
/// the daemon serves every repository, so no repository's configuration
/// decides where document text is sent (SI-AREQ6). `None`, with a warning,
/// when it cannot be configured; searches then rank by keywords and say so.
pub(super) fn configured_semantic_index_embedding() -> Option<ah_semantic_index::EmbeddingSettings>
{
    let config = match crate::config::load_host_config() {
        Ok(config) => config,
        Err(err) => {
            warn!(error = %format!("{err:#}"), "could not load configuration; semantic search ranks by keywords");
            return None;
        }
    };
    match crate::search::search_settings(&config) {
        Ok(settings) => {
            for line in &settings.ignored {
                warn!("{line}");
            }
            if let Some(why) = &settings.embedding_unavailable {
                warn!("semantic search ranks by keywords: {why}");
            }
            settings.embedding
        }
        Err(err) => {
            warn!(error = %format!("{err:#}"), "[semantic-index]: semantic search ranks by keywords");
            None
        }
    }
}

pub(super) fn configured_inbox_settings() -> ah_rest_server::inbox::InboxSettings {
    // The host's own layers: the daemon's inbox orders every repository's
    // sessions, so the directory it was started in decides nothing.
    let resolved = match crate::config::load_host_config() {
        Ok(config) => config.resolved_json,
        Err(err) => {
            warn!(error = %format!("{err:#}"), "could not load configuration; [inbox] ordering uses its defaults");
            return ah_rest_server::inbox::InboxSettings::default();
        }
    };
    let settings =
        ah_config_types::inbox::InboxConfig::from_resolved(&resolved).and_then(|section| {
            ah_rest_server::inbox::InboxSettings::from_config(&section)
                .map_err(|error| error.to_string())
        });
    settings.unwrap_or_else(|error| {
        warn!(%error, "[inbox] ordering uses its defaults");
        ah_rest_server::inbox::InboxSettings::default()
    })
}

/// The `[fleet-balance]` burn priors the daemon's balance aggregator reads
/// (`specs/Fleet-Balance/Balance-Model.md` § Inference supply `I`), from the
/// host's own layers as [`configured_inbox_settings`] reads `[inbox]`: the
/// daemon's balance covers every repository on the host. A section or value
/// that cannot be used is reported, naming the key, and the defaults apply.
pub(super) fn configured_fleet_balance_priors() -> ah_rest_server::fleet_balance::signal2::BurnPriors
{
    let resolved = match crate::config::load_host_config() {
        Ok(config) => config.resolved_json,
        Err(err) => {
            warn!(error = %format!("{err:#}"), "could not load configuration; [fleet-balance] uses its defaults");
            return ah_rest_server::fleet_balance::signal2::BurnPriors::default();
        }
    };
    fleet_balance_priors_from(&resolved)
}

/// [`configured_fleet_balance_priors`] over an already resolved document.
fn fleet_balance_priors_from(
    resolved: &serde_json::Value,
) -> ah_rest_server::fleet_balance::signal2::BurnPriors {
    match ah_config_types::fleet_balance::FleetBalanceConfig::from_resolved(resolved) {
        Ok(section) => {
            let priors = section.burn_priors();
            for refused in &priors.refused {
                warn!(%refused, "[fleet-balance] value refused");
            }
            ah_rest_server::fleet_balance::signal2::BurnPriors::from_config(&priors)
        }
        Err(error) => {
            warn!(%error, "[fleet-balance] uses its defaults");
            ah_rest_server::fleet_balance::signal2::BurnPriors::default()
        }
    }
}

/// The daemon's Manager settings (`specs/Configuration.md` → `[manager]`
/// Section), read from the host's own layers: the daemon serves every
/// repository on the host, so the directory it was started in decides
/// nothing ([`crate::config::load_host_config`]).
/// The daemon's `[manager]` settings, as [`configured_manager`] read them.
#[derive(Debug)]
pub(super) struct HostManagerSettings {
    /// `manager.agent` and `manager.model`, or why there is no Manager agent.
    pub agent: Result<
        ah_core::agent_selection::ManagerAgentChoice,
        ah_rest_server::evaluation_scheduler::ManagerAgentUnresolved,
    >,
    /// The claims, lasting `manager.claim-lifetime`.
    pub claims: ah_rest_server::inbox_claims::InboxClaims,
    /// `manager.account`.
    pub account: Option<String>,
    /// `manager.model-fallback` (`true` when unset or malformed).
    pub model_fallback: bool,
    /// `manager.executor`.
    pub executor: Option<String>,
    /// `manager.acp-command`.
    pub acp_command: Option<String>,
    /// `task.agent-ui-style`, which the Manager's sessions follow.
    pub agent_ui_style: ah_domain_types::AgentUiStyle,
    /// How long the Manager's sessions live (`manager.event-forking-ttl`,
    /// `manager.max-tokens-in-fork`, `manager.busy-fork-policy`,
    /// `conversation-stickiness-secs`).
    pub event_forks: ah_rest_server::manager_event_forks::EventForkSettings,
    /// The evaluation scheduler's `manager.acting-lifetime` and
    /// `manager.acting-bias`; a key no layer sets, or one whose value is
    /// malformed, is left unset and the scheduler's default applies.
    pub schedule: ah_rest_server::evaluation_scheduler::ManagerScheduleSettings,
}

pub(super) fn configured_manager(
    flags: &crate::manager_session_agent::ManagerForkFlags,
) -> HostManagerSettings {
    manager_from_host_config(
        crate::config::load_host_config(),
        // Looks for the executable and starts nothing.
        &|agent| ah_core::agent_binary::AgentBinary::locate(&agent).is_some(),
        flags,
    )
}

/// [`configured_manager`] over a loaded configuration.
///
/// - The Manager agent and model (`manager.agent`, `manager.model`), resolved
///   against the agents `is_available` reports, or why there is none. The
///   server reports the reason in `GET /api/v1/manager/status` and logs it;
///   it starts either way (operator decision, 2026-11-12). A configuration
///   that did not load, or a layer of it the loader dropped, is reported as
///   unreadable: the keys it may have set are unknown, so any resolution
///   from the other layers could name the wrong agent.
/// - The Managers' claims, lasting `manager.claim-lifetime` (default 10
///   minutes). A value that is not a duration, or is zero, is logged naming
///   its layer, and the default applies: like an `[inbox]` preference, it
///   never keeps the server from starting.
/// - The account every Manager launch names (`manager.account`), or none. A
///   blank value is logged naming its layer and no account is named; a
///   configuration that did not load names none either.
/// - The executor an unpinned Manager session runs on (`manager.executor`),
///   read the same way.
/// - The ACP agent command (`manager.acp-command`), read the same way.
/// - The agent UI style (`task.agent-ui-style`), which picks the Manager's
///   mode; a value that is not a style is logged and the native one used.
/// - How long the Manager's sessions live, from `flags` and then the layers
///   ([`crate::manager_session_agent::resolve_event_forks`]); a malformed
///   value is logged and its default applies, as is every default when the
///   configuration did not load.
/// - The evaluation scheduler's acting lifetime and acting bias
///   (`manager.acting-lifetime`, `manager.acting-bias`). A malformed value
///   is logged naming its layer and the scheduler's default applies, as for
///   `manager.claim-lifetime`.
fn manager_from_host_config(
    loaded: anyhow::Result<crate::config::ConfigResult>,
    is_available: &dyn Fn(ah_domain_types::AgentSoftware) -> bool,
    flags: &crate::manager_session_agent::ManagerForkFlags,
) -> HostManagerSettings {
    use ah_rest_server::evaluation_scheduler::ManagerAgentUnresolved;
    use ah_rest_server::inbox_claims::InboxClaims;
    let config = match loaded {
        Ok(config) => config,
        Err(err) => {
            let error = format!("{err:#}");
            warn!(%error, "could not load configuration; manager.claim-lifetime uses its default");
            return HostManagerSettings {
                agent: Err(ManagerAgentUnresolved::Unreadable(error)),
                claims: InboxClaims::default(),
                account: None,
                model_fallback: true,
                executor: None,
                acp_command: None,
                agent_ui_style: Default::default(),
                event_forks: Default::default(),
                schedule: Default::default(),
            };
        }
    };
    let dropped = config
        .layer_errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    let agent = if dropped.is_empty() {
        crate::manager_session_agent::resolve_manager_agent(None, None, &config, is_available)
            .map_err(|err| ManagerAgentUnresolved::Unreadable(format!("{err:#}")))
            .and_then(|resolved| resolved.map_err(ManagerAgentUnresolved::NoAgent))
    } else {
        Err(ManagerAgentUnresolved::Unreadable(dropped.clone()))
    };
    let claims = match crate::manager_session_agent::layered_claim_lifetime(&config.provenance) {
        Ok(Some(lifetime)) => InboxClaims::with_lifetime(lifetime),
        Ok(None) => InboxClaims::default(),
        Err(err) => {
            warn!(
                error = %format!("{err:#}"),
                "manager.claim-lifetime: the 10-minute default applies"
            );
            InboxClaims::default()
        }
    };
    if !dropped.is_empty() {
        warn!(
            error = %dropped,
            "a configuration layer did not load; manager.claim-lifetime is read from the others"
        );
    }
    let account = crate::manager_session_agent::layered_manager_account(&config.provenance)
        .unwrap_or_else(|err| {
            warn!(error = %format!("{err:#}"), "manager.account: no account is named");
            None
        });
    let model_fallback = crate::manager_session_agent::layered_model_fallback(&config.provenance)
        .unwrap_or_else(|err| {
            warn!(
                error = %format!("{err:#}"),
                "manager.model-fallback: Claude Code keeps its model fallback"
            );
            true
        });
    let executor = crate::manager_session_agent::layered_manager_executor(&config.provenance)
        .unwrap_or_else(|err| {
            warn!(error = %format!("{err:#}"), "manager.executor: no executor is named");
            None
        });
    let acp_command = crate::manager_session_agent::layered_manager_acp_command(&config.provenance)
        .unwrap_or_else(|err| {
            warn!(error = %format!("{err:#}"), "manager.acp-command: no command is named");
            None
        });
    let agent_ui_style = crate::manager_session_agent::layered_agent_ui_style(
        &config.resolved_json,
    )
    .unwrap_or_else(|err| {
        warn!(error = %format!("{err:#}"), "the Manager's sessions use the native UI style");
        Default::default()
    });
    let event_forks = crate::manager_session_agent::resolve_event_forks(flags, &config);
    let schedule = ah_rest_server::evaluation_scheduler::ManagerScheduleSettings {
        acting_lifetime: crate::manager_session_agent::layered_acting_lifetime(&config.provenance)
            .unwrap_or_else(|err| {
                warn!(
                    error = %format!("{err:#}"),
                    "manager.acting-lifetime: the 1-hour default applies"
                );
                None
            }),
        acting_bias: crate::manager_session_agent::layered_acting_bias(&config.provenance)
            .unwrap_or_else(|err| {
                warn!(error = %format!("{err:#}"), "manager.acting-bias: the 0.5 default applies");
                None
            }),
    };
    HostManagerSettings {
        agent,
        claims,
        account,
        model_fallback,
        executor,
        acp_command,
        agent_ui_style,
        event_forks,
        schedule,
    }
}

pub(super) fn load_daemon_rendezvous_url() -> Option<String> {
    let paths = config_core::paths::discover_paths(None);
    match config_core::load_all(&paths, None) {
        Ok(resolved) => resolved
            .json
            .pointer("/rendezvous/url")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        Err(err) => {
            warn!(error = %err, "failed to load daemon rendezvous configuration");
            None
        }
    }
}

pub(super) async fn handle_acp_connection(
    stream: ah_ipc::BoxedIpcStream,
    upstream: Option<crate::acp::DaemonUpstream>,
    auth: ah_rest_client::auth::AuthConfig,
    idle_timeout: u64,
) -> Result<()> {
    if let Some(up) = upstream {
        crate::acp::handle_daemon_connection(stream, up, auth, idle_timeout).await
    } else {
        // No upstream configured: bridge the accepted ACP connection through
        // the inline gateway's stdio interface.
        crate::acp::run_inline_acp_for_stream(stream, idle_timeout).await
    }
}

pub(super) fn resolve_rest_host(default_from_clap: IpAddr) -> Result<IpAddr> {
    if let Ok(s) = std::env::var("AH_REST_HOST") {
        let parsed: IpAddr =
            s.parse().with_context(|| format!("invalid AH_REST_HOST value: {s}"))?;
        return Ok(parsed);
    }
    Ok(default_from_clap)
}

pub(super) fn resolve_active_threshold() -> Duration {
    if let Ok(s) = std::env::var("AH_TRAY_ACTIVE_THRESHOLD_MS") {
        if let Ok(ms) = s.parse::<u64>() {
            return Duration::from_millis(ms);
        }
    }
    ah_rest_server::tray_metrics::DEFAULT_ACTIVE_THRESHOLD
}

pub(super) fn resolve_target_tokens_per_sec(cli: Option<f64>) -> f64 {
    if let Some(v) = cli {
        return v;
    }
    if let Ok(s) = std::env::var("AH_TARGET_TOKENS_PER_SEC") {
        if let Ok(v) = s.parse::<f64>() {
            return v;
        }
    }
    0.0
}

pub(super) fn resolve_rest_port_pref(default_from_clap: Option<u16>) -> Option<u16> {
    if let Ok(s) = std::env::var("AH_REST_PORT") {
        if let Ok(p) = s.parse::<u16>() {
            return Some(p);
        }
    }
    default_from_clap
}

pub(super) async fn bind_rest_listener(
    host: IpAddr,
    port_pref: Option<u16>,
) -> std::io::Result<TcpListener> {
    if let Some(port) = port_pref {
        return TcpListener::bind((host, port)).await;
    }
    let mut last_err: Option<std::io::Error> = None;
    for offset in 0..MAX_REST_PORT_ATTEMPTS {
        let port = DEFAULT_REST_PORT.saturating_add(offset);
        match TcpListener::bind((host, port)).await {
            Ok(l) => return Ok(l),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AddrInUse, "no REST port available")
    }))
}

/// Bind a hand-over successor's REST listener on its predecessor's `port`.
///
/// The predecessor releases its PID file and instance lock at the end of its
/// shutdown phases, but its REST listener stays bound until its runtime
/// teardown ends (a graceful server keeps the listener while long-lived
/// streams finish), up to its shutdown deadline. A successor that binds at
/// once gets `EADDRINUSE` and exits after commit: every hand-over of the
/// 0.6.24 and 0.6.25 rollouts failed that way (issue
/// `2026-12-06-a-hand-overs-successor-exits-1-after-commit-and-leaves-no-trace-of-why`).
/// So while the port is in use and `predecessor_pid` still runs, the bind is
/// retried, for at most `wait`. A port in use with no live predecessor is
/// someone else's, and fails at once.
pub(super) async fn bind_successor_rest_listener(
    host: IpAddr,
    port: u16,
    predecessor_pid: u32,
    wait: std::time::Duration,
) -> std::io::Result<TcpListener> {
    let started = std::time::Instant::now();
    loop {
        match TcpListener::bind((host, port)).await {
            Ok(listener) => return Ok(listener),
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse
                    && started.elapsed() < wait
                    && ah_server::pidfile::is_pid_alive(predecessor_pid)
                    && !ah_server::pidfile::is_zombie(predecessor_pid) =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// How long a hand-over successor waits for its predecessor's REST port: the
/// predecessor's shutdown deadline (15 s) and a margin.
pub(super) const SUCCESSOR_REST_PORT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub(super) fn resolve_webui_shim_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    default_webui_pid_shim_path()
}

#[cfg(test)]
mod manager_config_tests {
    use super::*;
    use ah_domain_types::AgentSoftware;
    use ah_rest_server::evaluation_scheduler::ManagerAgentUnresolved;

    /// A daemon that starts finds its Manager agent without starting it: the
    /// configured agent's executable, a stand-in that records every start, is
    /// found and leaves no record. Control: run, it leaves one.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_manager_agent_is_found_without_starting_it() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("started");
        let claude = dir.path().join("claude");
        std::fs::write(
            &claude,
            format!("#!/bin/sh\necho started >> '{}'\n", marker.display()),
        )
        .expect("write the stand-in");
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
            .expect("chmod the stand-in");
        // SAFETY: serialized with the other tests that touch the environment.
        unsafe {
            std::env::set_var("AH_HOME", dir.path());
            std::env::set_var("AH_CLAUDE_BINARY", &claude);
            std::env::set_var(
                crate::manager_session_agent::MANAGER_AGENT_ENV_VAR,
                "claude",
            );
        }

        let settings =
            configured_manager(&crate::manager_session_agent::ManagerForkFlags::default());
        assert!(!marker.exists(), "resolving the Manager agent started it");
        assert_eq!(
            settings.agent.expect("vacuity: the stand-in is found").agent,
            AgentSoftware::Claude
        );
        let status = std::process::Command::new(&claude).status().expect("run the stand-in");
        assert!(
            status.success() && marker.exists(),
            "vacuity: a start is recorded"
        );
    }

    /// [`manager_from_host_config`] over the host's layers, with the user
    /// layer at a file holding `user` (`$AH_HOME/config.toml`, which outranks
    /// every other user location) and every agent installed. `#[serial]`: the loader reads the process environment.
    fn from_user_file(user: &str) -> HostManagerSettings {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, user).expect("write user layer");
        for var in [
            crate::manager_session_agent::MANAGER_AGENT_ENV_VAR,
            crate::manager_session_agent::MANAGER_MODEL_ENV_VAR,
            crate::manager_session_agent::MANAGER_CLAIM_LIFETIME_ENV_VAR,
            crate::manager_session_agent::MANAGER_ACCOUNT_ENV_VAR,
            crate::manager_session_agent::MANAGER_MODEL_FALLBACK_ENV_VAR,
            crate::manager_session_agent::MANAGER_EXECUTOR_ENV_VAR,
            crate::manager_session_agent::MANAGER_ACP_COMMAND_ENV_VAR,
            crate::manager_session_agent::MANAGER_EVENT_FORKING_TTL_ENV_VAR,
            crate::manager_session_agent::MANAGER_MAX_TOKENS_IN_FORK_ENV_VAR,
            crate::manager_session_agent::MANAGER_BUSY_FORK_POLICY_ENV_VAR,
            crate::manager_session_agent::MANAGER_ACTING_LIFETIME_ENV_VAR,
            crate::manager_session_agent::MANAGER_ACTING_BIAS_ENV_VAR,
        ] {
            unsafe { std::env::remove_var(var) };
        }
        unsafe { std::env::set_var("AH_HOME", dir.path()) };
        manager_from_host_config(
            crate::config::load_host_config(),
            &|_| true,
            &crate::manager_session_agent::ManagerForkFlags::default(),
        )
    }

    /// The daemon reads `manager.agent`, `manager.model`,
    /// `manager.claim-lifetime`, `manager.account`, `manager.acp-command`,
    /// the event-fork keys, `manager.acting-lifetime`, `manager.acting-bias`
    /// and the fleet manager's `conversation-stickiness-secs` from the
    /// host's user layer.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_the_daemon_reads_the_manager_from_the_host_layers() {
        let HostManagerSettings {
            agent,
            claims,
            account,
            model_fallback: _,
            executor,
            acp_command,
            agent_ui_style,
            event_forks,
            schedule,
        } = from_user_file(
            "[manager]\nagent = \"codex\"\nmodel = \"m\"\nclaim-lifetime = \"5m\"\n\
             account = \"work\"\nexecutor = \"box-1\"\nacp-command = \"claude-code-acp\"\n\
             event-forking-ttl = \"10m\"\nmax-tokens-in-fork = 30000\n\
             busy-fork-policy = \"queue\"\nacting-lifetime = \"30s\"\nacting-bias = 0.25\n\
             [fleet_manager]\nconversation-stickiness-secs = 600\n\
             [task]\nagent-ui-style = \"ah\"\n",
        );
        assert_eq!(
            event_forks,
            ah_rest_server::manager_event_forks::EventForkSettings {
                ttl: Duration::from_secs(600),
                max_tokens_in_fork: 30_000,
                busy_fork_policy: ah_rest_server::manager_event_forks::BusyForkPolicy::Queue,
                conversation_stickiness: Duration::from_secs(600),
            }
        );
        let agent = agent.expect("the agent resolves");
        assert_eq!(agent.agent, AgentSoftware::Codex);
        assert_eq!(agent.model.as_deref(), Some("m"));
        assert_eq!(claims.lifetime(), Duration::from_secs(5 * 60));
        assert_eq!(account.as_deref(), Some("work"));
        assert_eq!(executor.as_deref(), Some("box-1"));
        assert_eq!(acp_command.as_deref(), Some("claude-code-acp"));
        assert_eq!(agent_ui_style, ah_domain_types::AgentUiStyle::Ah);
        assert_eq!(
            schedule,
            ah_rest_server::evaluation_scheduler::ManagerScheduleSettings {
                acting_lifetime: Some(Duration::from_secs(30)),
                acting_bias: Some(0.25),
            }
        );

        // A blank account or ACP command names none, and the server still
        // starts.
        let settings =
            from_user_file("[manager]\nagent = \"codex\"\naccount = \"\"\nacp-command = \"\"\n");
        assert!(settings.agent.is_ok(), "{:?}", settings.agent);
        assert_eq!(settings.account, None);
        assert_eq!(settings.executor, None);
        assert_eq!(settings.acp_command, None);
        assert_eq!(
            settings.event_forks,
            Default::default(),
            "unset: the defaults"
        );
        assert!(
            settings.schedule.is_empty(),
            "unset: the scheduler's defaults"
        );

        // A malformed or zero value is logged and its default applies.
        let settings = from_user_file(
            "[manager]\nagent = \"codex\"\nevent-forking-ttl = \"soon\"\n\
             max-tokens-in-fork = 0\nbusy-fork-policy = \"wait\"\n\
             acting-lifetime = \"0s\"\nacting-bias = 2\n",
        );
        assert!(settings.agent.is_ok(), "{:?}", settings.agent);
        assert_eq!(settings.event_forks, Default::default());
        assert!(
            settings.schedule.is_empty(),
            "a malformed acting key: the scheduler's default, {:?}",
            settings.schedule
        );
    }

    /// A `--manager-*` flag outranks the layers, and a malformed one is
    /// logged with its default applied (`specs/Configuration.md` →
    /// `[manager]` Section).
    #[test]
    #[serial_test::serial(env)]
    fn test_the_manager_fork_flags_outrank_the_layers() {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("config.toml"),
            "[manager]\nevent-forking-ttl = \"10m\"\nbusy-fork-policy = \"queue\"\n",
        )
        .expect("write user layer");
        unsafe { std::env::set_var("AH_HOME", dir.path()) };
        unsafe {
            std::env::remove_var(crate::manager_session_agent::MANAGER_EVENT_FORKING_TTL_ENV_VAR)
        };
        let flags = crate::manager_session_agent::ManagerForkFlags {
            event_forking_ttl: Some("2m".into()),
            max_tokens_in_fork: Some("many".into()),
            busy_fork_policy: None,
        };
        let settings =
            manager_from_host_config(crate::config::load_host_config(), &|_| true, &flags)
                .event_forks;
        assert_eq!(settings.ttl, Duration::from_secs(120), "the flag wins");
        assert_eq!(
            settings.max_tokens_in_fork, 60_000,
            "a malformed flag: the default"
        );
        assert_eq!(
            settings.busy_fork_policy,
            ah_rest_server::manager_event_forks::BusyForkPolicy::Queue,
            "no flag: the layer"
        );
    }

    /// A user layer the loader drops leaves the Manager agent unreadable,
    /// naming the file, rather than resolving it from the other layers; the
    /// claims keep their default. The twin of
    /// [`test_the_daemon_reads_the_manager_from_the_host_layers`] with the
    /// file broken.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/REST-Service/API.md#manager-status
    #[test]
    #[serial_test::serial(env)]
    fn test_a_dropped_layer_leaves_the_manager_agent_unreadable() {
        let HostManagerSettings { agent, claims, .. } = from_user_file(
            "[manager]\nagent = \"codex\"\nclaim-lifetime = \"5m\"\nthis is not toml\n",
        );
        match agent {
            Err(ManagerAgentUnresolved::Unreadable(error)) => {
                assert!(error.contains("config.toml"), "{error}");
            }
            other => panic!("expected an unreadable configuration, got {other:?}"),
        }
        assert_eq!(
            claims.lifetime(),
            ah_rest_server::inbox_claims::DEFAULT_CLAIM_LIFETIME
        );
    }
}

#[cfg(test)]
mod successor_rest_port_tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, Instant};

    const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    /// The predecessor's port, held for `hold` and then released, as a
    /// draining predecessor's REST listener stays bound until its runtime
    /// teardown ends, after it released its PID file and instance lock.
    fn predecessor_holding_its_port(hold: Duration) -> (u16, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind((LOOPBACK, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(hold);
            drop(listener);
        });
        (port, holder)
    }

    /// Issue `2026-12-06-a-hand-overs-successor-exits-1-after-commit-and-leaves-no-trace-of-why`,
    /// root cause (strace -f, 0.6.25 rollout): the successor bound its
    /// predecessor's REST port about 3 s after commit, while the draining
    /// predecessor still held it, and exited 1 with "binding REST listener
    /// for daemon-hosted server: Address already in use". The successor
    /// waits for the port while its predecessor lives.
    #[tokio::test]
    async fn a_successor_binds_the_port_its_draining_predecessor_releases() {
        let mut predecessor = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
        let (port, holder) = predecessor_holding_its_port(Duration::from_millis(1500));
        let started = Instant::now();
        let bound =
            bind_successor_rest_listener(LOOPBACK, port, predecessor.id(), Duration::from_secs(20))
                .await;
        let _ = predecessor.kill();
        let _ = predecessor.wait();
        holder.join().expect("holder");
        let listener = bound.expect("the successor binds once the predecessor releases the port");
        assert_eq!(listener.local_addr().expect("addr").port(), port);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    /// Negative control: a port held by something that is not a live
    /// predecessor is not waited for; the bind fails at once, as before.
    #[tokio::test]
    async fn a_port_held_without_a_live_predecessor_fails_at_once() {
        let mut gone = std::process::Command::new("true").spawn().expect("true");
        let gone_pid = gone.id();
        gone.wait().expect("wait");
        let (port, holder) = predecessor_holding_its_port(Duration::from_secs(3));
        let started = Instant::now();
        let bound =
            bind_successor_rest_listener(LOOPBACK, port, gone_pid, Duration::from_secs(20)).await;
        let took = started.elapsed();
        holder.join().expect("holder");
        let error = bound.expect_err("the port is taken");
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        assert!(
            took < Duration::from_secs(1),
            "no wait without a live predecessor: {took:?}"
        );
    }
}
